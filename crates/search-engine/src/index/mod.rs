//! Hesap başına tantivy indeksi.
//!
//! Her hesap `<kök>/<hesap-uuid>/` altında kendi indeksine sahiptir: bir hesabın
//! silinmesi dizinin silinmesidir, hesaplar arası sızıntı olmaz ve biri bozulursa
//! yalnız o yeniden kurulur. Tüm çağrılar engelleyicidir; [`crate::engine`] bunları
//! `spawn_blocking` içinde çalıştırır.

mod encrypted;

pub use encrypted::{EncryptedDirectory, IndexKey};

use crate::analyzer;
use crate::document::{DocKind, DocumentLimits, ItemDocument, MessageDocument};
use crate::error;
use crate::schema::{SCHEMA_VERSION, SearchSchema};
use rustlook_core::ids::{AccountId, MessageId};
use rustlook_core::{DomainError, DomainResult};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tantivy::collector::TopDocs;
use tantivy::directory::{Directory, MmapDirectory};
use tantivy::query::Query;
use tantivy::schema::Value;
use tantivy::{DateTime, DocAddress, Index, IndexReader, IndexWriter, Order, ReloadPolicy, Searcher, TantivyDocument, Term};

/// Şema sürüm dosyasının adı (indeks dizininde).
pub const VERSION_FILE: &str = "outlookrs-schema-version";

/// tantivy'nin iş parçacığı başına en düşük yazıcı belleği.
pub const MIN_WRITER_MEMORY: usize = 15_000_000;

/// İndeks işlemi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexOp {
    /// Ekle veya değiştir.
    Upsert(MessageId, MessageDocument),
    /// Kaldır.
    Delete(MessageId),
    /// Takvim/kişi/görev/not belgesi ekle veya değiştir.
    UpsertItem(uuid::Uuid, ItemDocument),
    /// Anahtarı verilen belgeyi kaldır.
    DeleteKey(uuid::Uuid),
}

/// Öğe aramasından gelen aday.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ItemCandidate {
    /// Tür.
    pub kind: DocKind,
    /// Öğe kimliği.
    pub id: uuid::Uuid,
    /// Puan.
    pub score: f32,
}

/// Sıralama ölçütü.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    /// Puan (azalan).
    Score,
    /// Tarih (azalan).
    DateDesc,
    /// Tarih (artan).
    DateAsc,
}

/// İndeksten gelen aday.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Candidate {
    /// E-posta.
    pub message_id: MessageId,
    /// Puan (tarih sıralamasında 0).
    pub score: f32,
    /// Tarih (puan sıralamasında `None`).
    pub date_ms: Option<i64>,
}

/// Tek hesabın indeksi.
pub struct AccountIndex {
    account_id: AccountId,
    index: Index,
    reader: IndexReader,
    writer: Mutex<Option<IndexWriter>>,
    schema: Arc<SearchSchema>,
    writer_memory: usize,
    rebuilt: AtomicBool,
    dir: Option<PathBuf>,
}

impl std::fmt::Debug for AccountIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountIndex").field("account_id", &self.account_id).field("dir", &self.dir).finish_non_exhaustive()
    }
}

fn io_error(context: &'static str, e: &std::io::Error) -> DomainError {
    DomainError::Io { context, kind: e.kind(), message: e.to_string() }
}

impl AccountIndex {
    /// Diskteki indeksi açar; yoksa, şema sürümü farklıysa veya açılamıyorsa
    /// dizini temizleyip yeniden oluşturur ([`Self::take_rebuilt`] `true` döner).
    ///
    /// # Errors
    /// Dizin oluşturulamaz veya tantivy açamazsa.
    pub fn open(
        root: &Path,
        account_id: AccountId,
        schema: Arc<SearchSchema>,
        writer_memory: usize,
        key: Option<&IndexKey>,
    ) -> DomainResult<Self> {
        let dir = root.join(account_id.to_string());
        let version_path = dir.join(VERSION_FILE);
        // Şifreleme durumu sürüm dosyasında: düz ↔ şifreli geçişte indeks
        // SQLite'tan yeniden kurulur (eski düz dosyalar silinir).
        let expected = if key.is_some() { format!("{SCHEMA_VERSION}+aes256gcm") } else { SCHEMA_VERSION.to_string() };
        let account_key = key.map(|k| k.for_account(account_id)).transpose()?;
        let existing = std::fs::read_to_string(&version_path).ok();

        let opened = match existing.as_deref().map(str::trim) {
            Some(v) if v == expected => Self::directory(&dir, account_key.as_ref())
                .ok()
                .and_then(|d| Index::open(d).ok())
                .filter(|i| i.schema() == schema.schema),
            _ => None,
        };
        let (index, rebuilt) = match opened {
            Some(index) => (index, false),
            None => {
                if dir.exists() {
                    tracing::warn!(account = %account_id, "arama indeksi uyumsuz veya bozuk; yeniden kuruluyor");
                    std::fs::remove_dir_all(&dir).map_err(|e| io_error("arama indeksini silme", &e))?;
                }
                std::fs::create_dir_all(&dir).map_err(|e| io_error("arama indeksi dizini", &e))?;
                let directory = Self::directory(&dir, account_key.as_ref())?;
                let index = Index::create(directory, schema.schema.clone(), tantivy::IndexSettings::default())
                    .map_err(|e| error::tantivy("arama indeksi oluşturma", &e))?;
                std::fs::write(&version_path, &expected).map_err(|e| io_error("şema sürüm dosyası", &e))?;
                (index, true)
            }
        };
        Self::finish(index, account_id, schema, writer_memory, rebuilt, Some(dir))
    }

    fn directory(dir: &Path, key: Option<&IndexKey>) -> DomainResult<Box<dyn Directory>> {
        let mmap = MmapDirectory::open(dir)
            .map_err(|e| DomainError::Storage { context: "arama indeksi dizini", message: e.to_string(), transient: false })?;
        Ok(match key {
            Some(key) => Box::new(EncryptedDirectory::new(Box::new(mmap), key)?),
            None => Box::new(mmap),
        })
    }

    /// Bellek içi indeks (testler).
    ///
    /// # Errors
    /// tantivy okuyucusu açılamazsa.
    pub fn in_memory(account_id: AccountId, schema: Arc<SearchSchema>, writer_memory: usize) -> DomainResult<Self> {
        let index = Index::create_in_ram(schema.schema.clone());
        Self::finish(index, account_id, schema, writer_memory, true, None)
    }

    fn finish(
        index: Index,
        account_id: AccountId,
        schema: Arc<SearchSchema>,
        writer_memory: usize,
        rebuilt: bool,
        dir: Option<PathBuf>,
    ) -> DomainResult<Self> {
        analyzer::register(&index);
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()
            .map_err(|e| error::tantivy("arama okuyucusu", &e))?;
        Ok(Self {
            account_id,
            index,
            reader,
            writer: Mutex::new(None),
            schema,
            writer_memory: writer_memory.max(MIN_WRITER_MEMORY),
            rebuilt: AtomicBool::new(rebuilt),
            dir,
        })
    }

    /// Hesap.
    #[must_use]
    pub const fn account_id(&self) -> AccountId {
        self.account_id
    }

    /// İndeks yeni oluşturulduysa bir kez `true` döner (çağıran tüm belgeleri
    /// yeniden indekslemeye işaretlemelidir).
    pub fn take_rebuilt(&self) -> bool {
        self.rebuilt.swap(false, Ordering::SeqCst)
    }

    /// İşlemleri uygular, commit eder ve okuyucuyu yeniler. Silme ve ekleme aynı
    /// commit'tedir: yarıda kalan bir toplu iş hiç görünmez.
    ///
    /// # Errors
    /// tantivy yazamaz veya commit edemezse (indeks değişmemiş kalır).
    pub fn apply(&self, ops: Vec<IndexOp>) -> DomainResult<u64> {
        let mut guard = self
            .writer
            .lock()
            .map_err(|_| DomainError::TaskFailed { context: "arama yazıcısı", message: "kilit zehirlendi".into() })?;
        if guard.is_none() {
            let writer = self
                .index
                .writer_with_num_threads(1, self.writer_memory)
                .map_err(|e| error::tantivy("arama yazıcısı", &e))?;
            *guard = Some(writer);
        }
        let Some(writer) = guard.as_mut() else {
            return Err(DomainError::TaskFailed { context: "arama yazıcısı", message: "yazıcı yok".into() });
        };
        for op in ops {
            match op {
                IndexOp::Upsert(id, doc) => {
                    writer.delete_term(Term::from_field_bytes(self.schema.key, &id.to_bytes()));
                    writer
                        .add_document(doc.to_tantivy(id, &self.schema))
                        .map_err(|e| error::tantivy("arama belgesi ekleme", &e))?;
                }
                IndexOp::Delete(id) => {
                    writer.delete_term(Term::from_field_bytes(self.schema.key, &id.to_bytes()));
                }
                IndexOp::UpsertItem(id, doc) => {
                    writer.delete_term(Term::from_field_bytes(self.schema.key, id.as_bytes()));
                    writer
                        .add_document(doc.to_tantivy(id, &self.schema, &DocumentLimits::default()))
                        .map_err(|e| error::tantivy("arama belgesi ekleme", &e))?;
                }
                IndexOp::DeleteKey(id) => {
                    writer.delete_term(Term::from_field_bytes(self.schema.key, id.as_bytes()));
                }
            }
        }
        let committed = writer.commit();
        let opstamp = match committed {
            Ok(opstamp) => opstamp,
            Err(e) => {
                // Başarısız commit sonrası yazıcı kullanılmaz; geri alınır ve bırakılır.
                let _rolled_back = writer.rollback();
                *guard = None;
                return Err(error::tantivy("arama commit", &e));
            }
        };
        self.reader.reload().map_err(|e| error::tantivy("arama okuyucusu yenileme", &e))?;
        Ok(opstamp)
    }

    /// Boşta kalan yazıcıyı (ve belleğini, kilit dosyasını) bırakır.
    pub fn release_writer(&self) {
        if let Ok(mut guard) = self.writer.lock() {
            *guard = None;
        }
    }

    /// Anlık görüntü (aramalar arasında tutarlı).
    #[must_use]
    pub fn searcher(&self) -> Searcher {
        self.reader.searcher()
    }

    /// Şema.
    #[must_use]
    pub fn schema(&self) -> &SearchSchema {
        &self.schema
    }

    /// İndeksteki belge sayısı.
    #[must_use]
    pub fn num_docs(&self) -> u64 {
        self.reader.searcher().num_docs()
    }

    /// Sorgu adaylarını `[offset, offset + limit)` aralığında döndürür.
    ///
    /// # Errors
    /// tantivy araması veya belge okuma başarısız olursa.
    pub fn candidates(
        &self,
        searcher: &Searcher,
        query: &dyn Query,
        sort: SortKey,
        offset: usize,
        limit: usize,
    ) -> DomainResult<Vec<Candidate>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let top = TopDocs::with_limit(limit).and_offset(offset);
        let found: Vec<(f32, Option<i64>, DocAddress)> = match sort {
            SortKey::Score => searcher
                .search(query, &top.order_by_score())
                .map_err(|e| error::tantivy("arama", &e))?
                .into_iter()
                .map(|(score, addr)| (score, None, addr))
                .collect(),
            SortKey::DateDesc | SortKey::DateAsc => {
                let order = if sort == SortKey::DateDesc { Order::Desc } else { Order::Asc };
                searcher
                    .search(query, &top.order_by_fast_field::<DateTime>(crate::schema::names::DATE, order))
                    .map_err(|e| error::tantivy("arama", &e))?
                    .into_iter()
                    .map(|(date, addr)| (0.0, Some(date.map_or(0, DateTime::into_timestamp_millis)), addr))
                    .collect()
            }
        };
        let mut out = Vec::with_capacity(found.len());
        for (score, date_ms, addr) in found {
            let doc: TantivyDocument = searcher.doc(addr).map_err(|e| error::tantivy("arama belgesi okuma", &e))?;
            let Some(bytes) = doc.get_first(self.schema.key).and_then(|v| v.as_bytes()) else {
                continue;
            };
            out.push(Candidate { message_id: MessageId::from_slice(bytes)?, score, date_ms });
        }
        Ok(out)
    }
}

impl AccountIndex {
    /// Öğe (takvim/kişi/görev/not) adayları; puana göre en fazla `limit`.
    ///
    /// # Errors
    /// tantivy araması veya belge okuma başarısız olursa.
    pub fn item_candidates(&self, searcher: &Searcher, query: &dyn Query, limit: usize) -> DomainResult<Vec<ItemCandidate>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let found = searcher
            .search(query, &TopDocs::with_limit(limit).order_by_score())
            .map_err(|e| error::tantivy("öğe araması", &e))?;
        let mut out = Vec::with_capacity(found.len());
        for (score, addr) in found {
            let doc: TantivyDocument = searcher.doc(addr).map_err(|e| error::tantivy("arama belgesi okuma", &e))?;
            let kind = doc.get_first(self.schema.kind).and_then(|v| v.as_u64()).and_then(DocKind::from_code);
            let id = doc.get_first(self.schema.key).and_then(|v| v.as_bytes()).and_then(|b| uuid::Uuid::from_slice(b).ok());
            if let (Some(kind), Some(id)) = (kind, id) {
                out.push(ItemCandidate { kind, id, score });
            }
        }
        Ok(out)
    }
}

/// Hesap indeks dizinini siler (hesap silindiğinde).
///
/// # Errors
/// Dizin silinemezse.
pub fn remove_account_dir(root: &Path, account_id: AccountId) -> DomainResult<()> {
    let dir = root.join(account_id.to_string());
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_error("arama indeksini silme", &e)),
    }
}
