-- =============================================================================
-- 0006: Yerel veri göçü (PST/OST içe aktarma) defteri.
--
-- Bir kaynak dosya hesap başına tek çalıştırmadır: aynı dosya yeniden
-- seçildiğinde çalıştırma sürdürülür ve import_items'taki öğeler atlanır.
-- Öğe ekleme ile defter kaydı aynı savepoint'te yapılır (POP3 UIDL defteri
-- gibi): çökme sonrası öğe ne kaybolur ne de iki kez aktarılır. Hedef kayıt
-- kullanıcı tarafından silinse bile defter satırı kalır; yeniden aktarım onu
-- geri getirmez.
-- =============================================================================

CREATE TABLE import_runs (
    id                  BLOB    PRIMARY KEY,
    account_id          BLOB    NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    source_kind         TEXT    NOT NULL CHECK (source_kind IN ('pst', 'mbox')),
    source_fingerprint  TEXT    NOT NULL CHECK (length(source_fingerprint) BETWEEN 1 AND 200),
    source_name         TEXT    NOT NULL,
    state               TEXT    NOT NULL CHECK (state IN ('running', 'completed', 'failed', 'cancelled')),
    items_total         INTEGER NOT NULL DEFAULT 0 CHECK (items_total >= 0),
    items_imported      INTEGER NOT NULL DEFAULT 0 CHECK (items_imported >= 0),
    items_skipped       INTEGER NOT NULL DEFAULT 0 CHECK (items_skipped >= 0),
    warnings            INTEGER NOT NULL DEFAULT 0 CHECK (warnings >= 0),
    last_error          TEXT,
    started_at          INTEGER NOT NULL,
    updated_at          INTEGER NOT NULL,
    finished_at         INTEGER,
    UNIQUE (account_id, source_kind, source_fingerprint)
) STRICT;

CREATE TABLE import_items (
    run_id       BLOB    NOT NULL REFERENCES import_runs(id) ON DELETE CASCADE,
    item_key     TEXT    NOT NULL CHECK (length(item_key) BETWEEN 1 AND 200),
    target_kind  TEXT    NOT NULL CHECK (target_kind IN ('message', 'event', 'contact', 'task', 'note', 'skipped')),
    -- Çok biçimli hedef (FK yok): e-posta, etkinlik, kişi, görev veya not.
    target_id    BLOB,
    imported_at  INTEGER NOT NULL,
    PRIMARY KEY (run_id, item_key)
) STRICT, WITHOUT ROWID;

CREATE INDEX ix_import_items_target ON import_items (target_id);
