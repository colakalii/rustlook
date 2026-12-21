//! Eklerden metin çıkarımı (arama indeksi için).
//!
//! Desteklenen biçimler: PDF, DOCX, PPTX, ODT/ODP, XLSX, XLS, ODS, düz metin
//! (UTF-8, değilse Windows-1254/Türkçe), HTML.
//!
//! ## Güvenlik ve kaynak sınırları
//!
//! - Girdi en fazla [`ExtractLimits::max_input_bytes`]; daha büyükse [`ExtractOutcome::TooLarge`].
//! - Arşiv içi her dosya en fazla [`ExtractLimits::max_entry_bytes`] açılır (zip bombası).
//! - Çıktı en fazla [`ExtractLimits::max_output_bytes`].
//! - Arşiv/PDF biçimleri rastgele erişim ister: akış, yapılandırılan geçici
//!   dizinde bir dosyaya biriktirilir ve iş bitince silinir. Ayrıştırma
//!   `spawn_blocking` içindedir; üçüncü taraf ayrıştırıcının paniği
//!   [`ExtractOutcome::Failed`] olur, süreç düşmez.

mod ooxml;
mod plain;
mod sheet;
pub mod worker;

pub use worker::{ExtractionReport, ExtractionResult, ExtractionStore, ExtractionWorker, PendingExtraction};

use crate::error;
use rustlook_core::ports::BoxedAsyncRead;
use rustlook_core::{DomainError, DomainResult};
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt;

/// Çıkarılabilen biçimler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractFormat {
    /// PDF.
    Pdf,
    /// Word 2007+.
    Docx,
    /// PowerPoint 2007+.
    Pptx,
    /// OpenDocument metin/sunum.
    OpenDocument,
    /// Excel 2007+.
    Xlsx,
    /// Excel 97-2003.
    Xls,
    /// OpenDocument hesap tablosu.
    Ods,
    /// Düz metin (txt, csv, md, log, ics, vcf ...).
    PlainText,
    /// HTML.
    Html,
}

impl ExtractFormat {
    /// Rastgele erişim (geçici dosya) gerektiriyor mu.
    const fn needs_file(self) -> bool {
        !matches!(self, Self::PlainText | Self::Html)
    }
}

/// MIME tipi ve dosya adından biçimi belirler. Dosya adı uzantısı, genel
/// `application/octet-stream` tiplerinde belirleyicidir.
#[must_use]
pub fn detect(content_type: &str, filename: Option<&str>) -> Option<ExtractFormat> {
    let mime = content_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    let by_mime = match mime.as_str() {
        "application/pdf" => Some(ExtractFormat::Pdf),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => Some(ExtractFormat::Docx),
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => Some(ExtractFormat::Pptx),
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => Some(ExtractFormat::Xlsx),
        "application/vnd.ms-excel" => Some(ExtractFormat::Xls),
        "application/vnd.oasis.opendocument.text" | "application/vnd.oasis.opendocument.presentation" => {
            Some(ExtractFormat::OpenDocument)
        }
        "application/vnd.oasis.opendocument.spreadsheet" => Some(ExtractFormat::Ods),
        "text/html" => Some(ExtractFormat::Html),
        m if m.starts_with("text/") => Some(ExtractFormat::PlainText),
        _ => None,
    };
    by_mime.or_else(|| {
        let ext = Path::new(filename?).extension()?.to_str()?.to_ascii_lowercase();
        Some(match ext.as_str() {
            "pdf" => ExtractFormat::Pdf,
            "docx" | "docm" => ExtractFormat::Docx,
            "pptx" | "pptm" => ExtractFormat::Pptx,
            "odt" | "odp" => ExtractFormat::OpenDocument,
            "xlsx" | "xlsm" => ExtractFormat::Xlsx,
            "xls" => ExtractFormat::Xls,
            "ods" => ExtractFormat::Ods,
            "htm" | "html" => ExtractFormat::Html,
            "txt" | "csv" | "tsv" | "md" | "log" | "json" | "xml" | "ics" | "vcf" | "eml" => ExtractFormat::PlainText,
            _ => return None,
        })
    })
}

/// Kaynak sınırları.
#[derive(Debug, Clone)]
pub struct ExtractLimits {
    /// Girdi üst sınırı (bayt).
    pub max_input_bytes: u64,
    /// Arşiv içi dosya başına açılan en fazla bayt.
    pub max_entry_bytes: u64,
    /// Çıktı üst sınırı (bayt).
    pub max_output_bytes: usize,
    /// Geçici dosya dizini. Üretimde [`ExtractLimits::in_data_dir`] ile uygulama
    /// veri dizini altına alınmalıdır; `None` sistem geçici dizinidir (yalnız
    /// testler). Ek içeriği burada yalnız ayrıştırma süresince durur.
    pub temp_dir: Option<PathBuf>,
}

impl Default for ExtractLimits {
    fn default() -> Self {
        Self {
            max_input_bytes: 64 * 1024 * 1024,
            max_entry_bytes: 64 * 1024 * 1024,
            max_output_bytes: 1024 * 1024,
            temp_dir: None,
        }
    }
}

/// Uygulama veri dizini altındaki geçici çıkarım klasörü.
pub const TEMP_SUBDIR: &str = "tmp/extract";
const TEMP_PREFIX: &str = "orsx-";

impl ExtractLimits {
    /// Varsayılan sınırlar; geçici dosyalar `<veri dizini>/tmp/extract` altında.
    /// Böylece ek içeriği sistem geçici dizinine (başka kullanıcıların veya
    /// temizleyicilerin gördüğü yere) hiç yazılmaz ve uygulama verisiyle aynı
    /// diskte/profilde kalır.
    #[must_use]
    pub fn in_data_dir(data_dir: &Path) -> Self {
        Self { temp_dir: Some(data_dir.join(TEMP_SUBDIR)), ..Self::default() }
    }
}

/// Geçici çıkarım dizinini hazırlar: yoksa oluşturur, Unix'te yalnız sahibine
/// açar (0700) ve önceki bir çökmeden kalmış geçici dosyaları siler. Uygulama
/// açılışında, işçi başlamadan önce bir kez çağrılır. Silinen dosya sayısını
/// döndürür.
///
/// # Errors
/// Dizin oluşturulamaz veya izinleri ayarlanamazsa.
pub async fn prepare_temp_dir(dir: PathBuf) -> DomainResult<u64> {
    tokio::task::spawn_blocking(move || -> std::io::Result<u64> {
        std::fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        }
        let mut removed = 0;
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with(TEMP_PREFIX) && entry.file_type()?.is_file() {
                std::fs::remove_file(entry.path())?;
                removed += 1;
            }
        }
        Ok(removed)
    })
    .await
    .map_err(|e| error::join("geçici dizin hazırlama", &e))?
    .map_err(|e| DomainError::Io { context: "geçici çıkarım dizini", kind: e.kind(), message: e.to_string() })
}

/// Çıkarım sonucu (`attachments.text_extract_state` ile eşlenir).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtractOutcome {
    /// Metin (boş olabilir: ör. yalnız görüntü içeren PDF).
    Text(String),
    /// Biçim desteklenmiyor.
    Unsupported,
    /// Girdi sınırı aşıldı.
    TooLarge,
    /// Dosya bozuk veya ayrıştırıcı başarısız.
    Failed(String),
}

/// Sınırlı metin biriktirici.
#[derive(Debug)]
pub(crate) struct TextSink {
    text: String,
    max: usize,
}

impl TextSink {
    pub(crate) fn new(max: usize) -> Self {
        Self { text: String::new(), max }
    }

    /// Sınıra ulaşıldı mı.
    pub(crate) fn full(&self) -> bool {
        self.text.len() >= self.max
    }

    pub(crate) fn push(&mut self, value: &str) {
        if self.full() {
            return;
        }
        self.text.push_str(value);
        crate::html_text::truncate(&mut self.text, self.max);
    }

    /// Ayırıcı (art arda boşluk eklemez).
    pub(crate) fn separator(&mut self, sep: char) {
        if !self.text.is_empty() && !self.text.ends_with(char::is_whitespace) {
            self.push(sep.encode_utf8(&mut [0; 4]));
        }
    }

    pub(crate) fn finish(self) -> String {
        self.text
    }
}

/// Akıştan metin çıkarır.
///
/// # Errors
/// Yalnız kendi G/Ç hatalarımız (geçici dosya, okuma). Bozuk dosyalar
/// `Ok(ExtractOutcome::Failed)` döner.
pub async fn extract_text(
    reader: BoxedAsyncRead,
    format: ExtractFormat,
    limits: &ExtractLimits,
) -> DomainResult<ExtractOutcome> {
    if !format.needs_file() {
        return plain::extract(reader, format, limits).await;
    }
    let spooled = spool(reader, limits).await?;
    let Some(file) = spooled else { return Ok(ExtractOutcome::TooLarge) };
    let limits = limits.clone();
    let result = tokio::task::spawn_blocking(move || {
        let path = file.path();
        let outcome = match format {
            ExtractFormat::Pdf => pdf(path, &limits),
            ExtractFormat::Docx | ExtractFormat::Pptx | ExtractFormat::OpenDocument => ooxml::extract(path, format, &limits),
            ExtractFormat::Xlsx | ExtractFormat::Xls | ExtractFormat::Ods => sheet::extract(path, format, &limits),
            ExtractFormat::PlainText | ExtractFormat::Html => ExtractOutcome::Unsupported,
        };
        drop(file);
        outcome
    })
    .await;
    match result {
        Ok(outcome) => Ok(outcome),
        Err(e) if e.is_panic() => {
            tracing::warn!(?format, "ek ayrıştırıcısı panikledi");
            Ok(ExtractOutcome::Failed("ayrıştırıcı beklenmedik şekilde durdu".into()))
        }
        Err(e) => Err(error::join("ek metni çıkarma", &e)),
    }
}

/// Akışı geçici dosyaya yazar; sınırı aşarsa `None`.
async fn spool(mut reader: BoxedAsyncRead, limits: &ExtractLimits) -> DomainResult<Option<tempfile::NamedTempFile>> {
    let io = |context: &'static str| move |e: std::io::Error| DomainError::Io { context, kind: e.kind(), message: e.to_string() };
    let dir = limits.temp_dir.clone();
    let named = tokio::task::spawn_blocking(move || match dir {
        Some(dir) => {
            std::fs::create_dir_all(&dir)?;
            tempfile::Builder::new().prefix(TEMP_PREFIX).tempfile_in(dir)
        }
        None => tempfile::Builder::new().prefix(TEMP_PREFIX).tempfile(),
    })
    .await
    .map_err(|e| error::join("geçici dosya", &e))?
    .map_err(io("geçici dosya oluşturma"))?;
    let std_file = named.reopen().map_err(io("geçici dosya açma"))?;
    let mut file = tokio::fs::File::from_std(std_file);
    let mut limited = tokio::io::AsyncReadExt::take(&mut reader, limits.max_input_bytes.saturating_add(1));
    let copied = tokio::io::copy(&mut limited, &mut file).await.map_err(io("ek biriktirme"))?;
    file.flush().await.map_err(io("ek biriktirme"))?;
    if copied > limits.max_input_bytes {
        return Ok(None);
    }
    Ok(Some(named))
}

fn pdf(path: &Path, limits: &ExtractLimits) -> ExtractOutcome {
    match pdf_extract::extract_text(path) {
        Ok(text) => {
            let mut sink = TextSink::new(limits.max_output_bytes);
            sink.push(&text);
            ExtractOutcome::Text(normalize_whitespace(&sink.finish()))
        }
        Err(e) => ExtractOutcome::Failed(format!("PDF: {e}")),
    }
}

/// Art arda boşlukları teke indirir.
pub(crate) fn normalize_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests;
