-- =============================================================================
-- 0005_search_rules_runtime.sql — Faz 5: arama ve kural motorunun çalışma
-- zamanı ihtiyaçları.
-- =============================================================================

-- Ek metni çıkarma kuyruğu: blob'u indirilmiş ama metni henüz çıkarılmamış
-- ekler (ingest 'none' yazar; işçi 'done' / 'unsupported' / 'failed' yapar).
CREATE INDEX ix_attachments_extract_todo ON attachments (id)
    WHERE text_extract_state IN ('none', 'pending') AND blob_hash IS NOT NULL;

-- Otomatik yanıt geçmişi: aynı kural aynı göndericiye bir kez yanıt verir
-- (RFC 3834 §2: "aynı göndericiye tekrar tekrar yanıt verilmemeli").
CREATE TABLE rule_auto_replies (
    rule_id      BLOB    NOT NULL REFERENCES rules(id) ON DELETE CASCADE,
    sender       TEXT    NOT NULL,              -- normalize adres (küçük harf)
    message_id   BLOB             REFERENCES messages(id) ON DELETE SET NULL,
    replied_at   INTEGER NOT NULL,
    PRIMARY KEY (rule_id, sender)
) STRICT, WITHOUT ROWID;

CREATE INDEX ix_rule_auto_replies_sender  ON rule_auto_replies (sender);
CREATE INDEX ix_rule_auto_replies_message ON rule_auto_replies (message_id);
