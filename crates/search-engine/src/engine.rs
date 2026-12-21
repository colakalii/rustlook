//! Çoklu hesap arama motoru.

use crate::error;
use crate::document::DocKind;
use crate::index::{AccountIndex, Candidate, IndexKey, IndexOp, ItemCandidate, SortKey, remove_account_dir};
use crate::query::{CompileOptions, ParsedQuery, QueryContext, parse_query, to_tantivy};
use crate::schema::SearchSchema;
use crate::state::{MessageState, MessageStateSource};
use rustlook_core::ids::{AccountId, FolderId, MessageId};
use rustlook_core::{DomainError, DomainResult};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

/// Motor yapılandırması.
#[derive(Debug, Clone)]
pub struct SearchEngineConfig {
    /// İndeks kök dizini (`None` = bellek içi; yalnız testler).
    pub root: Option<PathBuf>,
    /// Diskteki indeks dosyalarının şifreleme anahtarı. Üretimde her zaman
    /// verilmelidir ([`IndexKey::from_database_key`]); `None` yalnız
    /// geliştirme içindir ve diskte düz metin bırakır.
    pub encryption_key: Option<Arc<IndexKey>>,
    /// Hesap başına yazıcı belleği (en az 15 MB).
    pub writer_memory_bytes: usize,
    /// Sorgu derleme seçenekleri.
    pub compile: CompileOptions,
    /// Durum filtresi uygulanırken indeksten bir seferde okunacak aday sayısı.
    pub candidate_batch: usize,
    /// `offset + limit` üst sınırı (derin sayfalama koruması).
    pub max_window: usize,
}

impl Default for SearchEngineConfig {
    fn default() -> Self {
        Self {
            root: None,
            encryption_key: None,
            writer_memory_bytes: 32 * 1024 * 1024,
            compile: CompileOptions::default(),
            candidate_batch: 256,
            max_window: 10_000,
        }
    }
}

/// Sonuç sıralaması.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortOrder {
    /// İlgililik (metin içeren sorguların varsayılanı).
    Relevance,
    /// Yeniden eskiye (yalnız filtre içeren sorguların varsayılanı).
    NewestFirst,
    /// Eskiden yeniye.
    OldestFirst,
}

/// Arama isteği.
#[derive(Debug, Clone)]
pub struct SearchRequest {
    /// Sorgu metni (bkz. [`crate::query`]).
    pub query: String,
    /// Aranacak hesaplar (boş = motorun bildiği tüm hesaplar).
    pub accounts: Vec<AccountId>,
    /// Yalnız bu klasörlerdeki e-postalar (boş = tüm klasörler).
    pub folders: Vec<FolderId>,
    /// Sıralama (`None` = sorguya göre otomatik).
    pub sort: Option<SortOrder>,
    /// Atlanacak sonuç sayısı.
    pub offset: usize,
    /// Sayfa boyutu.
    pub limit: usize,
    /// Tarih bağlamı.
    pub context: QueryContext,
}

/// Arama sonucu.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SearchHit {
    /// E-posta.
    pub message_id: MessageId,
    /// Hesap.
    pub account_id: AccountId,
    /// İlgililik puanı (tarih sıralamasında 0).
    pub score: f32,
    /// Tarih (tarih sıralamasında).
    pub date_ms: Option<i64>,
}

/// Sonuç sayfası.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchPage {
    /// Sonuçlar.
    pub hits: Vec<SearchHit>,
    /// Sonraki sayfa var mı.
    pub has_more: bool,
    /// Uygulanan sıralama.
    pub sort: SortOrder,
}

/// Çoklu hesap arama motoru. Hesap indeksleri ilk kullanımda açılır.
pub struct SearchEngine {
    config: SearchEngineConfig,
    schema: Arc<SearchSchema>,
    indexes: Mutex<HashMap<AccountId, Arc<AccountIndex>>>,
    states: Arc<dyn MessageStateSource>,
}

impl std::fmt::Debug for SearchEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SearchEngine").field("config", &self.config).finish_non_exhaustive()
    }
}

impl SearchEngine {
    /// Yeni motor.
    #[must_use]
    pub fn new(config: SearchEngineConfig, states: Arc<dyn MessageStateSource>) -> Self {
        Self { config, schema: Arc::new(SearchSchema::build()), indexes: Mutex::new(HashMap::new()), states }
    }

    /// Hesabın indeksini (gerekirse açarak) döndürür.
    ///
    /// # Errors
    /// İndeks açılamaz veya oluşturulamazsa.
    pub async fn account(&self, account_id: AccountId) -> DomainResult<Arc<AccountIndex>> {
        let mut map = self.indexes.lock().await;
        if let Some(index) = map.get(&account_id) {
            return Ok(Arc::clone(index));
        }
        let schema = Arc::clone(&self.schema);
        let memory = self.config.writer_memory_bytes;
        let root = self.config.root.clone();
        let key = self.config.encryption_key.clone();
        let index = tokio::task::spawn_blocking(move || match root {
            Some(root) => AccountIndex::open(&root, account_id, schema, memory, key.as_deref()),
            None => AccountIndex::in_memory(account_id, schema, memory),
        })
        .await
        .map_err(|e| error::join("arama indeksi açma", &e))??;
        let index = Arc::new(index);
        map.insert(account_id, Arc::clone(&index));
        Ok(index)
    }

    /// Açık hesapların listesi.
    pub async fn open_accounts(&self) -> Vec<AccountId> {
        let mut ids: Vec<AccountId> = self.indexes.lock().await.keys().copied().collect();
        ids.sort();
        ids
    }

    /// İşlemleri hesabın indeksine uygular ve commit opstamp'ini döndürür.
    ///
    /// # Errors
    /// Yazma veya commit başarısız olursa.
    pub async fn apply(&self, account_id: AccountId, ops: Vec<IndexOp>) -> DomainResult<u64> {
        let index = self.account(account_id).await?;
        tokio::task::spawn_blocking(move || index.apply(ops))
            .await
            .map_err(|e| error::join("arama indeksleme", &e))?
    }

    /// Boştaki tüm yazıcıları bırakır (bellek ve dosya kilitleri).
    pub async fn release_writers(&self) {
        for index in self.indexes.lock().await.values() {
            index.release_writer();
        }
    }

    /// Hesabın indeksini kapatır ve diskten siler (hesap silindi).
    ///
    /// # Errors
    /// Dizin silinemezse.
    pub async fn remove_account(&self, account_id: AccountId) -> DomainResult<()> {
        let removed = self.indexes.lock().await.remove(&account_id);
        if let Some(index) = removed {
            index.release_writer();
        }
        if let Some(root) = self.config.root.clone() {
            tokio::task::spawn_blocking(move || remove_account_dir(&root, account_id))
                .await
                .map_err(|e| error::join("arama indeksini silme", &e))??;
        }
        Ok(())
    }

    /// Arar.
    ///
    /// # Errors
    /// Sorgu geçersizse [`DomainError::Validation`]; indeks veya durum okunamazsa ilgili hata.
    pub async fn search(&self, request: SearchRequest) -> DomainResult<SearchPage> {
        let parsed = parse_query(&request.query, &request.context)?;
        self.search_parsed(&parsed, &request).await
    }

    /// Önceden ayrıştırılmış sorguyla arar (`request.query` yok sayılır).
    ///
    /// # Errors
    /// Bkz. [`Self::search`].
    pub async fn search_parsed(&self, parsed: &ParsedQuery, request: &SearchRequest) -> DomainResult<SearchPage> {
        let window = request.offset.saturating_add(request.limit);
        if window > self.config.max_window {
            return Err(DomainError::Validation(format!(
                "sayfalama sınırı aşıldı (en fazla {} sonuç)",
                self.config.max_window
            )));
        }
        let sort = request.sort.unwrap_or(if parsed.has_text() { SortOrder::Relevance } else { SortOrder::NewestFirst });
        if request.limit == 0 {
            return Ok(SearchPage { hits: Vec::new(), has_more: false, sort });
        }
        let accounts = if request.accounts.is_empty() { self.open_accounts().await } else { request.accounts.clone() };

        let mut searches = Vec::with_capacity(accounts.len());
        for account_id in accounts {
            let index = self.account(account_id).await?;
            searches.push(self.search_account(index, parsed, &request.folders, sort, window + 1));
        }
        let mut hits: Vec<SearchHit> = futures::future::try_join_all(searches).await?.into_iter().flatten().collect();
        hits.sort_by(|a, b| compare(sort, a, b));
        let has_more = hits.len() > window;
        let hits = hits.into_iter().skip(request.offset).take(request.limit).collect();
        Ok(SearchPage { hits, has_more, sort })
    }

    /// Takvim, kişi, görev ve notlarda arar (ilgililiğe göre). Sorgu dili
    /// e-postayla aynıdır; durum filtreleri (`is:`, `in:`, `category:`) yalnız
    /// e-postada anlamlı olduğu için reddedilir.
    ///
    /// # Errors
    /// Sorgu geçersizse, durum filtresi içeriyorsa veya indeks okunamazsa.
    pub async fn search_items(&self, request: &ItemSearchRequest) -> DomainResult<Vec<ItemHit>> {
        let parsed = parse_query(&request.query, &request.context)?;
        if parsed.state.is_some() {
            return Err(DomainError::Validation("durum filtreleri (is:, in:, category:) yalnız e-postada kullanılabilir".into()));
        }
        let kinds: Vec<DocKind> = if request.kinds.is_empty() {
            vec![DocKind::Event, DocKind::Contact, DocKind::Task, DocKind::Note]
        } else {
            request.kinds.iter().copied().filter(|k| k.is_item()).collect()
        };
        let limit = request.limit.min(self.config.max_window);
        if limit == 0 || kinds.is_empty() {
            return Ok(Vec::new());
        }
        let mut accounts = if request.accounts.is_empty() { self.open_accounts().await } else { request.accounts.clone() };
        if request.include_local_notes && !accounts.contains(&LOCAL_NOTES_ACCOUNT) {
            accounts.push(LOCAL_NOTES_ACCOUNT);
        }
        let mut hits = Vec::new();
        for account_id in accounts {
            let index = self.account(account_id).await?;
            let (expr, options, kinds) = (parsed.index.clone(), self.config.compile, kinds.clone());
            let found: Vec<ItemCandidate> = tokio::task::spawn_blocking(move || {
                let query = with_kinds(to_tantivy(expr.as_ref(), index.schema(), options), index.schema(), &kinds);
                index.item_candidates(&index.searcher(), query.as_ref(), limit)
            })
            .await
            .map_err(|e| error::join("öğe araması", &e))??;
            hits.extend(found.into_iter().map(|c| ItemHit { account_id, kind: c.kind, id: c.id, score: c.score }));
        }
        hits.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal).then_with(|| a.id.cmp(&b.id)));
        hits.truncate(limit);
        Ok(hits)
    }

    /// Tek hesapta, durum filtresi uygulanmış ilk `wanted` sonuç.
    async fn search_account(
        &self,
        index: Arc<AccountIndex>,
        parsed: &ParsedQuery,
        folders: &[FolderId],
        sort: SortOrder,
        wanted: usize,
    ) -> DomainResult<Vec<SearchHit>> {
        let account_id = index.account_id();
        let key = match sort {
            SortOrder::Relevance => SortKey::Score,
            SortOrder::NewestFirst => SortKey::DateDesc,
            SortOrder::OldestFirst => SortKey::DateAsc,
        };
        let batch = self.config.candidate_batch.max(wanted).max(1);
        let searcher = index.searcher();
        let mut out = Vec::new();
        let mut raw_offset = 0usize;
        loop {
            let (idx, s, expr, options) =
                (Arc::clone(&index), searcher.clone(), parsed.index.clone(), self.config.compile);
            let candidates: Vec<Candidate> = tokio::task::spawn_blocking(move || {
                let query = with_kinds(to_tantivy(expr.as_ref(), idx.schema(), options), idx.schema(), &[DocKind::Message]);
                idx.candidates(&s, query.as_ref(), key, raw_offset, batch)
            })
            .await
            .map_err(|e| error::join("arama", &e))??;
            let fetched = candidates.len();
            let ids: Vec<MessageId> = candidates.iter().map(|c| c.message_id).collect();
            let states: HashMap<MessageId, MessageState> =
                if ids.is_empty() { HashMap::new() } else { self.states.states(&ids).await? };
            for candidate in candidates {
                let visible = states.get(&candidate.message_id).is_some_and(|state| {
                    state.account_id == account_id
                        && (folders.is_empty() || folders.contains(&state.folder_id))
                        && parsed.state.as_ref().is_none_or(|f| f.matches(state))
                });
                if visible {
                    out.push(SearchHit {
                        message_id: candidate.message_id,
                        account_id,
                        score: candidate.score,
                        date_ms: candidate.date_ms,
                    });
                }
            }
            if out.len() >= wanted || fetched < batch {
                out.truncate(wanted);
                return Ok(out);
            }
            raw_offset = raw_offset.saturating_add(fetched);
        }
    }
}

/// Hesaplar arası birleştirme sırası; eşitlikte kimlik (deterministik).
fn compare(sort: SortOrder, a: &SearchHit, b: &SearchHit) -> Ordering {
    let primary = match sort {
        SortOrder::Relevance => b.score.total_cmp(&a.score),
        SortOrder::NewestFirst => b.date_ms.cmp(&a.date_ms),
        SortOrder::OldestFirst => a.date_ms.cmp(&b.date_ms),
    };
    primary.then_with(|| match sort {
        SortOrder::OldestFirst => a.message_id.cmp(&b.message_id),
        _ => b.message_id.cmp(&a.message_id),
    })
}

/// Yalnız yerel notların (hesapsız) indeksinin bağlı olduğu sözde hesap.
pub const LOCAL_NOTES_ACCOUNT: AccountId = AccountId::from_uuid(uuid::Uuid::nil());

/// Takvim/kişi/görev/not arama isteği.
#[derive(Debug, Clone)]
pub struct ItemSearchRequest {
    /// Sorgu metni.
    pub query: String,
    /// Aranacak türler (boş = tümü).
    pub kinds: Vec<DocKind>,
    /// Hesaplar (boş = açık tüm hesaplar).
    pub accounts: Vec<AccountId>,
    /// Hesapsız yerel notlar da aransın mı.
    pub include_local_notes: bool,
    /// En fazla sonuç.
    pub limit: usize,
    /// Tarih ifadeleri için bağlam.
    pub context: QueryContext,
}

/// Öğe arama sonucu.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ItemHit {
    /// Hesap (yerel notlarda [`LOCAL_NOTES_ACCOUNT`]).
    pub account_id: AccountId,
    /// Tür.
    pub kind: DocKind,
    /// Öğe kimliği (`EventId`, `ContactId`, `TaskId`, `NoteId`).
    pub id: uuid::Uuid,
    /// Puan.
    pub score: f32,
}

/// Sorguyu verilen belge türleriyle sınırlar.
fn with_kinds(query: Box<dyn tantivy::query::Query>, schema: &SearchSchema, kinds: &[DocKind]) -> Box<dyn tantivy::query::Query> {
    use tantivy::query::{BooleanQuery, Occur, TermQuery};
    use tantivy::schema::IndexRecordOption;
    let kind_clauses: Vec<(Occur, Box<dyn tantivy::query::Query>)> = kinds
        .iter()
        .map(|k| {
            let term = tantivy::Term::from_field_u64(schema.kind, k.code());
            (Occur::Should, Box::new(TermQuery::new(term, IndexRecordOption::Basic)) as Box<dyn tantivy::query::Query>)
        })
        .collect();
    Box::new(BooleanQuery::new(vec![(Occur::Must, query), (Occur::Must, Box::new(BooleanQuery::new(kind_clauses)))]))
}
