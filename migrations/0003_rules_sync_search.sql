-- =============================================================================
-- 0003_rules_sync_search.sql — Kural motoru, çevrimdışı komut kuyruğu,
-- senkronizasyon imleçleri / çökme kurtarma, arama indeksi eşleme anahtarları
-- =============================================================================

-- -----------------------------------------------------------------------------
-- Kurallar. Koşul/eylemler JSON yerine normalize tablolarda: hedef klasör ve
-- kategori FK ile korunur (klasör silinirse eylem NULL'a düşer ve kural
-- motoru o eylemi "geçersiz" olarak raporlar).
-- -----------------------------------------------------------------------------
CREATE TABLE rules (
    id               BLOB    NOT NULL PRIMARY KEY CHECK (length(id) = 16),
    account_id       BLOB             REFERENCES accounts(id) ON DELETE CASCADE,  -- NULL = tüm hesaplar
    name             TEXT    NOT NULL,
    direction        TEXT    NOT NULL DEFAULT 'incoming' CHECK (direction IN ('incoming', 'outgoing')),
    match_mode       TEXT    NOT NULL DEFAULT 'all' CHECK (match_mode IN ('all', 'any')),
    priority         INTEGER NOT NULL,
    is_enabled       INTEGER NOT NULL DEFAULT 1 CHECK (is_enabled IN (0, 1)),
    stop_processing  INTEGER NOT NULL DEFAULT 0 CHECK (stop_processing IN (0, 1)),
    rule_version     INTEGER NOT NULL DEFAULT 1 CHECK (rule_version >= 1),
    created_at       INTEGER NOT NULL,
    updated_at       INTEGER NOT NULL
) STRICT;

-- Deterministik sıra: (direction, priority, id).
CREATE INDEX ix_rules_eval ON rules (direction, priority, id) WHERE is_enabled = 1;
CREATE INDEX ix_rules_account ON rules (account_id);

CREATE TABLE rule_conditions (
    rule_id     BLOB    NOT NULL REFERENCES rules(id) ON DELETE CASCADE,
    position    INTEGER NOT NULL CHECK (position >= 0),
    field       TEXT    NOT NULL CHECK (field IN ('from', 'to', 'cc', 'any_recipient', 'subject', 'body',
                                                  'header', 'size', 'has_attachment', 'importance', 'account')),
    operator    TEXT    NOT NULL CHECK (operator IN ('contains', 'equals', 'starts_with', 'ends_with',
                                                     'matches_regex', 'greater_than', 'less_than', 'exists')),
    header_name TEXT,
    value       TEXT,
    negate      INTEGER NOT NULL DEFAULT 0 CHECK (negate IN (0, 1)),
    PRIMARY KEY (rule_id, position),
    CHECK ((field = 'header') = (header_name IS NOT NULL))
) STRICT, WITHOUT ROWID;

CREATE TABLE rule_actions (
    rule_id             BLOB    NOT NULL REFERENCES rules(id) ON DELETE CASCADE,
    position            INTEGER NOT NULL CHECK (position >= 0),
    action              TEXT    NOT NULL CHECK (action IN ('move_to_folder', 'copy_to_folder', 'delete',
                                                           'mark_read', 'flag', 'set_category', 'set_importance',
                                                           'forward_to', 'auto_reply', 'notify')),
    target_folder_id    BLOB             REFERENCES folders(id)    ON DELETE SET NULL,
    target_category_id  BLOB             REFERENCES categories(id) ON DELETE SET NULL,
    argument            TEXT,
    PRIMARY KEY (rule_id, position)
) STRICT, WITHOUT ROWID;

CREATE INDEX ix_rule_actions_folder   ON rule_actions (target_folder_id);
CREATE INDEX ix_rule_actions_category ON rule_actions (target_category_id);

-- İdempotentlik: aynı kural sürümü aynı e-postaya bir kez uygulanır
-- (senkronizasyon tekrarı veya çökme sonrası yeniden işleme güvenli).
CREATE TABLE rule_applications (
    rule_id       BLOB    NOT NULL REFERENCES rules(id)    ON DELETE CASCADE,
    message_id    BLOB    NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    rule_version  INTEGER NOT NULL,
    applied_at    INTEGER NOT NULL,
    outcome       TEXT    NOT NULL CHECK (outcome IN ('matched', 'not_matched', 'error')),
    PRIMARY KEY (rule_id, message_id, rule_version)
) STRICT, WITHOUT ROWID;

CREATE INDEX ix_rule_applications_message ON rule_applications (message_id);

-- -----------------------------------------------------------------------------
-- Çevrimdışı komut kuyruğu (Outbox / Command Queue).
-- * id UUIDv7 → doğal FIFO sırası.
-- * idempotency_key sunucuya da iletilir (Graph: client-request-id, SMTP:
--   Message-ID, IMAP APPEND: Message-ID ile varlık kontrolü).
-- * coalesce_key: aynı hedefe ardışık "okundu/okunmadı" gibi işlemleri tek
--   komuta indirger (yalnız 'pending' durumda eşsiz).
-- * lease_*: işçi çökerse süresi dolan 'in_flight' komutlar 'pending'e döner.
-- * base_revision: kuyruğa alınırken hedefin revision'ı → çatışma tespiti.
-- * rollback_json: kalıcı hata ('dead') durumunda yerel durumu geri almak
--   için ters işlem / önceki değerler.
-- -----------------------------------------------------------------------------
CREATE TABLE sync_queue (
    id                BLOB    NOT NULL PRIMARY KEY CHECK (length(id) = 16),
    account_id        BLOB    NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    op_kind           TEXT    NOT NULL CHECK (op_kind IN (
                          'set_flags', 'move', 'copy', 'delete', 'expunge',
                          'save_draft', 'send', 'append',
                          'create_folder', 'rename_folder', 'delete_folder',
                          'event_upsert', 'event_delete', 'event_respond',
                          'contact_upsert', 'contact_delete',
                          'task_upsert', 'task_delete', 'note_upsert', 'note_delete')),
    target_kind       TEXT    NOT NULL CHECK (target_kind IN ('message', 'folder', 'event', 'contact', 'task', 'note')),
    target_id         BLOB    NOT NULL CHECK (length(target_id) = 16),
    payload_json      TEXT    NOT NULL CHECK (json_valid(payload_json)),
    rollback_json     TEXT             CHECK (rollback_json IS NULL OR json_valid(rollback_json)),
    idempotency_key   TEXT    NOT NULL UNIQUE,
    coalesce_key      TEXT,
    depends_on        BLOB             REFERENCES sync_queue(id) ON DELETE CASCADE,
    base_revision     INTEGER,
    state             TEXT    NOT NULL DEFAULT 'pending'
                      CHECK (state IN ('pending', 'in_flight', 'succeeded', 'failed', 'dead', 'cancelled', 'conflict')),
    attempt_count     INTEGER NOT NULL DEFAULT 0 CHECK (attempt_count >= 0),
    max_attempts      INTEGER NOT NULL DEFAULT 8 CHECK (max_attempts >= 1),
    next_attempt_at   INTEGER NOT NULL,
    lease_owner       TEXT,
    lease_expires_at  INTEGER,
    last_error        TEXT,
    created_at        INTEGER NOT NULL,
    updated_at        INTEGER NOT NULL,
    completed_at      INTEGER,
    CHECK ((state = 'in_flight') = (lease_expires_at IS NOT NULL)),
    CHECK (depends_on IS NULL OR depends_on <> id)
) STRICT;

-- Zamanlayıcı: sıradaki çalıştırılabilir komutlar (hesap başına).
CREATE INDEX ix_sync_queue_ready      ON sync_queue (account_id, next_attempt_at, id) WHERE state IN ('pending', 'failed');
-- Çökme kurtarma: süresi dolmuş kiralamalar.
CREATE INDEX ix_sync_queue_lease      ON sync_queue (lease_expires_at) WHERE state = 'in_flight';
-- Bir hedefe ait bekleyen komutlar (UI'da "gönderiliyor" rozeti, çatışma denetimi).
CREATE INDEX ix_sync_queue_target     ON sync_queue (target_kind, target_id) WHERE state IN ('pending', 'in_flight', 'failed');
CREATE UNIQUE INDEX ux_sync_queue_coalesce ON sync_queue (coalesce_key) WHERE state = 'pending' AND coalesce_key IS NOT NULL;
CREATE INDEX ix_sync_queue_depends    ON sync_queue (depends_on);
CREATE INDEX ix_sync_queue_account    ON sync_queue (account_id, state);
-- Tamamlanmış kayıtların periyodik temizliği.
CREATE INDEX ix_sync_queue_done       ON sync_queue (completed_at) WHERE state IN ('succeeded', 'cancelled');

-- Graph/EWS delta token'ları, CardDAV/CalDAV sync-token'ları (opak imleçler).
CREATE TABLE sync_cursors (
    account_id     BLOB    NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    resource_kind  TEXT    NOT NULL CHECK (resource_kind IN ('folder_tree', 'folder', 'calendar', 'address_book', 'task_list')),
    resource_id    BLOB    NOT NULL,          -- ilgili yerel varlık; folder_tree için account_id
    cursor         TEXT    NOT NULL,
    updated_at     INTEGER NOT NULL,
    PRIMARY KEY (account_id, resource_kind, resource_id)
) STRICT, WITHOUT ROWID;

-- Senkronizasyon çalıştırma günlüğü + checkpoint. Açılışta state='running'
-- kalmış satırlar yarım kalmış senkronizasyondur: checkpoint'ten devam edilir.
CREATE TABLE sync_runs (
    id               BLOB    NOT NULL PRIMARY KEY CHECK (length(id) = 16),
    account_id       BLOB    NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    folder_id        BLOB             REFERENCES folders(id)  ON DELETE CASCADE,
    kind             TEXT    NOT NULL CHECK (kind IN ('full', 'delta', 'idle_push', 'backfill')),
    state            TEXT    NOT NULL DEFAULT 'running' CHECK (state IN ('running', 'completed', 'failed', 'aborted')),
    checkpoint_json  TEXT             CHECK (checkpoint_json IS NULL OR json_valid(checkpoint_json)),
    items_applied    INTEGER NOT NULL DEFAULT 0,
    started_at       INTEGER NOT NULL,
    finished_at      INTEGER,
    error            TEXT
) STRICT;

CREATE INDEX ix_sync_runs_account ON sync_runs (account_id, started_at DESC);
CREATE INDEX ix_sync_runs_running ON sync_runs (account_id) WHERE state = 'running';
CREATE INDEX ix_sync_runs_folder  ON sync_runs (folder_id, started_at DESC);

-- -----------------------------------------------------------------------------
-- Tam metin arama eşleme anahtarları (SQLite ↔ tantivy).
-- tantivy'de her belge (doc_kind, entity_id) çiftini bayt alanı olarak taşır;
-- hesap başına ayrı indeks dizini (account_id NULL = yerel notlar indeksi).
-- Tetikleyiciler (aşağıda) her içerik değişikliğinde satırı 'pending' yapar;
-- indeksleyici toplu commit sonrası indexed_rev = source_rev ve opstamp yazar.
-- Çökmeden sonra: state='pending' veya indexed_rev < source_rev olanlar
-- yeniden indekslenir → SQLite her zaman doğruluk kaynağıdır.
-- Değişken durum (okundu, bayrak, klasör, kategori) tantivy'ye yazılmaz;
-- "is:unread" gibi filtreler SQLite tarafında uygulanır.
-- -----------------------------------------------------------------------------
CREATE TABLE search_documents (
    doc_kind        TEXT    NOT NULL CHECK (doc_kind IN ('message', 'attachment', 'event', 'contact', 'task', 'note')),
    entity_id       BLOB    NOT NULL CHECK (length(entity_id) = 16),
    account_id      BLOB             REFERENCES accounts(id) ON DELETE CASCADE,
    source_rev      INTEGER NOT NULL DEFAULT 0,
    indexed_rev     INTEGER,
    index_opstamp   INTEGER,
    state           TEXT    NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'indexed', 'failed', 'deleted')),
    attempt_count   INTEGER NOT NULL DEFAULT 0,
    updated_at      INTEGER NOT NULL,
    PRIMARY KEY (doc_kind, entity_id)
) STRICT, WITHOUT ROWID;

CREATE INDEX ix_search_documents_account ON search_documents (account_id, state);
CREATE INDEX ix_search_documents_work    ON search_documents (account_id, updated_at) WHERE state IN ('pending', 'deleted');

-- Ortak not: zaman damgası tetikleyicide unixepoch('subsec')*1000 ile üretilir.
-- Silme tetikleyicileri yalnızca UPDATE yapar (INSERT değil): hesap silinirken
-- CASCADE sırası ne olursa olsun accounts FK ihlali oluşmaz.

-- Mesajlar: yalnızca aranabilir içerik değişince yeniden indeksle.
CREATE TRIGGER trg_search_message_ins AFTER INSERT ON messages BEGIN
    INSERT INTO search_documents (doc_kind, entity_id, account_id, source_rev, state, updated_at)
    VALUES ('message', NEW.id, NEW.account_id, NEW.revision, 'pending', CAST(unixepoch('subsec') * 1000 AS INTEGER))
    ON CONFLICT (doc_kind, entity_id) DO UPDATE SET
        source_rev = excluded.source_rev, state = 'pending', updated_at = excluded.updated_at;
END;

CREATE TRIGGER trg_search_message_upd
AFTER UPDATE OF subject, snippet, from_name, from_address, body_text_blob_hash, body_html_blob_hash ON messages BEGIN
    UPDATE search_documents
       SET source_rev = NEW.revision, state = 'pending', updated_at = CAST(unixepoch('subsec') * 1000 AS INTEGER)
     WHERE doc_kind = 'message' AND entity_id = NEW.id;
END;

CREATE TRIGGER trg_search_message_del AFTER DELETE ON messages BEGIN
    UPDATE search_documents
       SET state = 'deleted', updated_at = CAST(unixepoch('subsec') * 1000 AS INTEGER)
     WHERE doc_kind = 'message' AND entity_id = OLD.id;
END;

-- Ekler: dosya adı + çıkarılmış metin.
CREATE TRIGGER trg_search_attachment_ins AFTER INSERT ON attachments BEGIN
    INSERT INTO search_documents (doc_kind, entity_id, account_id, source_rev, state, updated_at)
    VALUES ('attachment', NEW.id, (SELECT account_id FROM messages WHERE id = NEW.message_id),
            NEW.revision, 'pending', CAST(unixepoch('subsec') * 1000 AS INTEGER))
    ON CONFLICT (doc_kind, entity_id) DO UPDATE SET
        source_rev = excluded.source_rev, state = 'pending', updated_at = excluded.updated_at;
END;

CREATE TRIGGER trg_search_attachment_upd AFTER UPDATE OF filename, text_blob_hash ON attachments BEGIN
    UPDATE search_documents
       SET source_rev = NEW.revision, state = 'pending', updated_at = CAST(unixepoch('subsec') * 1000 AS INTEGER)
     WHERE doc_kind = 'attachment' AND entity_id = NEW.id;
END;

CREATE TRIGGER trg_search_attachment_del AFTER DELETE ON attachments BEGIN
    UPDATE search_documents
       SET state = 'deleted', updated_at = CAST(unixepoch('subsec') * 1000 AS INTEGER)
     WHERE doc_kind = 'attachment' AND entity_id = OLD.id;
END;

-- Takvim etkinlikleri.
CREATE TRIGGER trg_search_event_ins AFTER INSERT ON calendar_events BEGIN
    INSERT INTO search_documents (doc_kind, entity_id, account_id, source_rev, state, updated_at)
    VALUES ('event', NEW.id, (SELECT account_id FROM calendars WHERE id = NEW.calendar_id),
            NEW.revision, 'pending', CAST(unixepoch('subsec') * 1000 AS INTEGER))
    ON CONFLICT (doc_kind, entity_id) DO UPDATE SET
        source_rev = excluded.source_rev, state = 'pending', updated_at = excluded.updated_at;
END;

CREATE TRIGGER trg_search_event_upd AFTER UPDATE OF revision ON calendar_events BEGIN
    UPDATE search_documents
       SET source_rev = NEW.revision, state = 'pending', updated_at = CAST(unixepoch('subsec') * 1000 AS INTEGER)
     WHERE doc_kind = 'event' AND entity_id = NEW.id;
END;

CREATE TRIGGER trg_search_event_del AFTER DELETE ON calendar_events BEGIN
    UPDATE search_documents
       SET state = 'deleted', updated_at = CAST(unixepoch('subsec') * 1000 AS INTEGER)
     WHERE doc_kind = 'event' AND entity_id = OLD.id;
END;

-- Kişiler.
CREATE TRIGGER trg_search_contact_ins AFTER INSERT ON contacts BEGIN
    INSERT INTO search_documents (doc_kind, entity_id, account_id, source_rev, state, updated_at)
    VALUES ('contact', NEW.id, (SELECT account_id FROM address_books WHERE id = NEW.address_book_id),
            NEW.revision, 'pending', CAST(unixepoch('subsec') * 1000 AS INTEGER))
    ON CONFLICT (doc_kind, entity_id) DO UPDATE SET
        source_rev = excluded.source_rev, state = 'pending', updated_at = excluded.updated_at;
END;

CREATE TRIGGER trg_search_contact_upd AFTER UPDATE OF revision ON contacts BEGIN
    UPDATE search_documents
       SET source_rev = NEW.revision, state = 'pending', updated_at = CAST(unixepoch('subsec') * 1000 AS INTEGER)
     WHERE doc_kind = 'contact' AND entity_id = NEW.id;
END;

CREATE TRIGGER trg_search_contact_del AFTER DELETE ON contacts BEGIN
    UPDATE search_documents
       SET state = 'deleted', updated_at = CAST(unixepoch('subsec') * 1000 AS INTEGER)
     WHERE doc_kind = 'contact' AND entity_id = OLD.id;
END;

-- Görevler.
CREATE TRIGGER trg_search_task_ins AFTER INSERT ON tasks BEGIN
    INSERT INTO search_documents (doc_kind, entity_id, account_id, source_rev, state, updated_at)
    VALUES ('task', NEW.id, (SELECT account_id FROM task_lists WHERE id = NEW.task_list_id),
            NEW.revision, 'pending', CAST(unixepoch('subsec') * 1000 AS INTEGER))
    ON CONFLICT (doc_kind, entity_id) DO UPDATE SET
        source_rev = excluded.source_rev, state = 'pending', updated_at = excluded.updated_at;
END;

CREATE TRIGGER trg_search_task_upd AFTER UPDATE OF revision ON tasks BEGIN
    UPDATE search_documents
       SET source_rev = NEW.revision, state = 'pending', updated_at = CAST(unixepoch('subsec') * 1000 AS INTEGER)
     WHERE doc_kind = 'task' AND entity_id = NEW.id;
END;

CREATE TRIGGER trg_search_task_del AFTER DELETE ON tasks BEGIN
    UPDATE search_documents
       SET state = 'deleted', updated_at = CAST(unixepoch('subsec') * 1000 AS INTEGER)
     WHERE doc_kind = 'task' AND entity_id = OLD.id;
END;

-- Notlar.
CREATE TRIGGER trg_search_note_ins AFTER INSERT ON notes BEGIN
    INSERT INTO search_documents (doc_kind, entity_id, account_id, source_rev, state, updated_at)
    VALUES ('note', NEW.id, NEW.account_id, NEW.revision, 'pending', CAST(unixepoch('subsec') * 1000 AS INTEGER))
    ON CONFLICT (doc_kind, entity_id) DO UPDATE SET
        source_rev = excluded.source_rev, state = 'pending', updated_at = excluded.updated_at;
END;

CREATE TRIGGER trg_search_note_upd AFTER UPDATE OF revision ON notes BEGIN
    UPDATE search_documents
       SET source_rev = NEW.revision, state = 'pending', updated_at = CAST(unixepoch('subsec') * 1000 AS INTEGER)
     WHERE doc_kind = 'note' AND entity_id = NEW.id;
END;

CREATE TRIGGER trg_search_note_del AFTER DELETE ON notes BEGIN
    UPDATE search_documents
       SET state = 'deleted', updated_at = CAST(unixepoch('subsec') * 1000 AS INTEGER)
     WHERE doc_kind = 'note' AND entity_id = OLD.id;
END;

-- Hedef satır gerçekten silindiğinde (ör. klasör silme CASCADE'i) o hedefe ait
-- bekleyen komutlar iptal edilir: polimorfik target_id FK taşıyamaz.
CREATE TRIGGER trg_sync_queue_cancel_message AFTER DELETE ON messages BEGIN
    UPDATE sync_queue
       SET state = 'cancelled', updated_at = CAST(unixepoch('subsec') * 1000 AS INTEGER),
           completed_at = CAST(unixepoch('subsec') * 1000 AS INTEGER)
     WHERE target_kind = 'message' AND target_id = OLD.id AND state IN ('pending', 'failed');
END;

CREATE TRIGGER trg_sync_queue_cancel_folder AFTER DELETE ON folders BEGIN
    UPDATE sync_queue
       SET state = 'cancelled', updated_at = CAST(unixepoch('subsec') * 1000 AS INTEGER),
           completed_at = CAST(unixepoch('subsec') * 1000 AS INTEGER)
     WHERE target_kind = 'folder' AND target_id = OLD.id AND state IN ('pending', 'failed')
       AND op_kind <> 'delete_folder';
END;

-- -----------------------------------------------------------------------------
-- Blob çöp toplayıcı: hiçbir yerden referans almayan blob'lar.
-- GC, yazıcı aktörde: önce state='orphan' işaretler, bir sonraki turda hâlâ
-- referanssızsa dosyayı ve satırı siler (iki aşamalı, yarış güvenli).
-- -----------------------------------------------------------------------------
CREATE VIEW v_blob_references AS
          SELECT raw_blob_hash       AS hash FROM messages        WHERE raw_blob_hash       IS NOT NULL
UNION ALL SELECT body_text_blob_hash        FROM messages        WHERE body_text_blob_hash IS NOT NULL
UNION ALL SELECT body_html_blob_hash        FROM messages        WHERE body_html_blob_hash IS NOT NULL
UNION ALL SELECT blob_hash                  FROM attachments     WHERE blob_hash           IS NOT NULL
UNION ALL SELECT text_blob_hash             FROM attachments     WHERE text_blob_hash      IS NOT NULL
UNION ALL SELECT ics_blob_hash              FROM calendar_events WHERE ics_blob_hash       IS NOT NULL
UNION ALL SELECT photo_blob_hash            FROM contacts        WHERE photo_blob_hash     IS NOT NULL
UNION ALL SELECT vcard_blob_hash            FROM contacts        WHERE vcard_blob_hash     IS NOT NULL;

CREATE VIEW v_orphan_blobs AS
SELECT b.hash, b.size_stored, b.created_at
  FROM blobs b
 WHERE b.state = 'committed'
   AND NOT EXISTS (SELECT 1 FROM v_blob_references r WHERE r.hash = b.hash);
