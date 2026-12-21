//! # search-engine
//!
//! tantivy tabanlı, hesap başına izole tam metin arama.
//!
//! - [`analyzer`]: Türkçe duyarlı katlama (`İ/I/ı → i`, `ş → s` ...) yapan çözümleyici.
//! - [`schema`]: indeks şeması ve sürümü (şema değişirse indeks yeniden kurulur).
//! - [`document`]: indekslenecek e-posta belgesi.
//! - [`query`]: `from:deniz has:attachment is:unread after:2026-01-01 "tam ifade" fatura~` dilinin
//!   ayrıştırıcısı ve tantivy sorgusuna derleyicisi.
//! - [`state`]: değişken durum filtreleri (`is:`, `in:`, `category:`) — SQLite'tan okunur.
//! - [`index`]: hesap başına indeks dizini, toplu commit (`spawn_blocking`); diskteki
//!   dosyalar AES-256-GCM ile şifrelenir ([`index::EncryptedDirectory`]).
//! - [`engine`]: çoklu hesap arama ve birleştirme.
//! - [`indexer`]: `search_documents` tablosunu indeksle eşitleyen arka plan işçisi.
//! - [`storage_adapter`]: portların `storage-sync` üzerindeki üretim uygulamaları.
//! - [`extract`]: PDF, DOCX, PPTX, ODT, XLSX/XLS/ODS ve düz metin eklerden metin çıkarımı.
//!
//! ## Doğruluk kaynağı
//!
//! SQLite (`search_documents`) her zaman doğruluk kaynağıdır; indeks ondan yeniden
//! kurulabilir. Değişken durum (okundu, bayrak, klasör, kategori) indekse yazılmaz:
//! bayrak değişikliği gövdenin yeniden indekslenmesini gerektirmez.

pub mod analyzer;
pub mod document;
pub mod engine;
mod error;
pub mod extract;
pub mod html_text;
pub mod index;
pub mod indexer;
mod item_loader;
pub mod ports;
pub mod query;
pub mod schema;
pub mod state;
pub mod storage_adapter;

pub use document::{DocKind, ItemDocument};
pub use engine::{
    ItemHit, ItemSearchRequest, LOCAL_NOTES_ACCOUNT, SearchEngine, SearchEngineConfig, SearchHit, SearchPage, SearchRequest,
    SortOrder,
};
pub use index::IndexKey;
pub use query::{ParsedQuery, QueryContext, parse_query};
