//! İndeks şeması.
//!
//! Metin alanları saklanmaz (`STORED` değil): indeks yalnız terim sözlüğü ve
//! konum listeleri içerir, içerik SQLite/blob deposunda kalır. Yalnızca belge
//! anahtarı saklanır.

use crate::analyzer::ANALYZER_NAME;
use tantivy::schema::{
    DateOptions, DateTimePrecision, FAST, Field, INDEXED, IndexRecordOption, STORED, Schema, TextFieldIndexing,
    TextOptions,
};

/// Şema sürümü. Alan eklenir/çıkarılırsa artırılır; açılışta farklıysa indeks
/// silinip `search_documents` üzerinden yeniden kurulur.
pub const SCHEMA_VERSION: u32 = 2;

/// Alan adları (sorgu dilindeki `field:` önekleriyle karıştırılmamalı).
pub mod names {
    /// Belge anahtarı (16 baytlık kimlik).
    pub const KEY: &str = "key";
    /// Belge türü.
    pub const KIND: &str = "kind";
    /// Konu / başlık.
    pub const SUBJECT: &str = "subject";
    /// Gövde.
    pub const BODY: &str = "body";
    /// Gönderen (ad + adres).
    pub const FROM: &str = "from";
    /// `To`.
    pub const TO: &str = "to";
    /// `Cc` (+ `Bcc`, yalnız kendi gönderdiklerimizde bilinir).
    pub const CC: &str = "cc";
    /// Ek dosya adları.
    pub const ATTACHMENT_NAME: &str = "attachment_name";
    /// Eklerden çıkarılmış metin.
    pub const ATTACHMENT_TEXT: &str = "attachment_text";
    /// Tarih (gönderim, yoksa alınma).
    pub const DATE: &str = "date";
    /// Boyut (bayt).
    pub const SIZE: &str = "size";
    /// Ek var mı.
    pub const HAS_ATTACHMENT: &str = "has_attachment";
    /// Şema sürüm işareti (her belgede).
    pub const SCHEMA: &str = "schema_v";
}

/// Alan tutamaçları.
#[derive(Debug, Clone)]
pub struct SearchSchema {
    /// tantivy şeması.
    pub schema: Schema,
    /// [`names::KEY`].
    pub key: Field,
    /// [`names::KIND`].
    pub kind: Field,
    /// [`names::SUBJECT`].
    pub subject: Field,
    /// [`names::BODY`].
    pub body: Field,
    /// [`names::FROM`].
    pub from: Field,
    /// [`names::TO`].
    pub to: Field,
    /// [`names::CC`].
    pub cc: Field,
    /// [`names::ATTACHMENT_NAME`].
    pub attachment_name: Field,
    /// [`names::ATTACHMENT_TEXT`].
    pub attachment_text: Field,
    /// [`names::DATE`].
    pub date: Field,
    /// [`names::SIZE`].
    pub size: Field,
    /// [`names::HAS_ATTACHMENT`].
    pub has_attachment: Field,
    /// [`names::SCHEMA`].
    pub schema_version: Field,
}

impl SearchSchema {
    /// Şemayı kurar.
    #[must_use]
    pub fn build() -> Self {
        let text = TextOptions::default().set_indexing_options(
            TextFieldIndexing::default()
                .set_tokenizer(ANALYZER_NAME)
                .set_index_option(IndexRecordOption::WithFreqsAndPositions),
        );
        let mut builder = Schema::builder();
        let key = builder.add_bytes_field(names::KEY, INDEXED | STORED);
        let kind = builder.add_u64_field(names::KIND, INDEXED | STORED);
        let subject = builder.add_text_field(names::SUBJECT, text.clone());
        let body = builder.add_text_field(names::BODY, text.clone());
        let from = builder.add_text_field(names::FROM, text.clone());
        let to = builder.add_text_field(names::TO, text.clone());
        let cc = builder.add_text_field(names::CC, text.clone());
        let attachment_name = builder.add_text_field(names::ATTACHMENT_NAME, text.clone());
        let attachment_text = builder.add_text_field(names::ATTACHMENT_TEXT, text);
        let date = builder.add_date_field(
            names::DATE,
            DateOptions::from(INDEXED).set_fast().set_precision(DateTimePrecision::Seconds),
        );
        let size = builder.add_u64_field(names::SIZE, INDEXED | FAST);
        let has_attachment = builder.add_bool_field(names::HAS_ATTACHMENT, INDEXED);
        let schema_version = builder.add_u64_field(names::SCHEMA, INDEXED);
        Self {
            schema: builder.build(),
            key,
            kind,
            subject,
            body,
            from,
            to,
            cc,
            attachment_name,
            attachment_text,
            date,
            size,
            has_attachment,
            schema_version,
        }
    }
}
