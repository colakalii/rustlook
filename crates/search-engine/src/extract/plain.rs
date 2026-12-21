//! Düz metin ve HTML: akıştan doğrudan, geçici dosya olmadan.

use super::{ExtractFormat, ExtractLimits, ExtractOutcome};
use crate::html_text::html_to_text;
use rustlook_core::ports::BoxedAsyncRead;
use rustlook_core::{DomainError, DomainResult};
use tokio::io::AsyncReadExt;

pub(super) async fn extract(
    reader: BoxedAsyncRead,
    format: ExtractFormat,
    limits: &ExtractLimits,
) -> DomainResult<ExtractOutcome> {
    // HTML'de etiketler yer kaplar: çıktı sınırının dört katına kadar oku.
    let factor: usize = if format == ExtractFormat::Html { 4 } else { 1 };
    let max = limits.max_output_bytes.saturating_mul(factor);
    let mut buf = Vec::with_capacity(max.min(64 * 1024));
    reader
        .take(u64::try_from(max).unwrap_or(u64::MAX))
        .read_to_end(&mut buf)
        .await
        .map_err(|e| DomainError::Io { context: "ek metni okuma", kind: e.kind(), message: e.to_string() })?;
    let text = decode(&buf);
    Ok(ExtractOutcome::Text(match format {
        ExtractFormat::Html => html_to_text(&text, limits.max_output_bytes),
        _ => {
            let mut text = text;
            crate::html_text::truncate(&mut text, limits.max_output_bytes);
            text
        }
    }))
}

/// UTF-8 (BOM'lu/BOM'suz) veya UTF-16 BOM'lu; değilse Windows-1254 (Türkçe).
/// Kesilmiş son çok baytlı karakter yok sayılır.
pub(crate) fn decode(bytes: &[u8]) -> String {
    if let Some((encoding, bom)) = encoding_rs::Encoding::for_bom(bytes) {
        let (text, _) = encoding.decode_without_bom_handling(bytes.get(bom..).unwrap_or_default());
        return text.into_owned();
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(e) if e.error_len().is_none() => {
            // Yalnız sondaki karakter yarım kalmış (sınırda kesildi).
            String::from_utf8_lossy(bytes.get(..e.valid_up_to()).unwrap_or_default()).into_owned()
        }
        Err(_) => encoding_rs::WINDOWS_1254.decode_without_bom_handling(bytes).0.into_owned(),
    }
}
