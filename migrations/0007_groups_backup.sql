-- =============================================================================
-- 0007: Kişi grupları (Outlook dağıtım listeleri) ve zamanlanmış yedek ayarı.
-- =============================================================================

-- Kişi grubu: üyeleri ya adres defterindeki bir kişiye bağlıdır ya da yalnız
-- adres taşır (Outlook "tek seferlik" üye). Kişi silinirse üye adresiyle kalır.
CREATE TABLE contact_groups (
    id               BLOB    NOT NULL PRIMARY KEY CHECK (length(id) = 16),
    address_book_id  BLOB    NOT NULL REFERENCES address_books(id) ON DELETE CASCADE,
    remote_id        TEXT,
    name             TEXT    NOT NULL CHECK (length(trim(name)) > 0),
    notes            TEXT,
    revision         INTEGER NOT NULL DEFAULT 0,
    created_at       INTEGER NOT NULL,
    updated_at       INTEGER NOT NULL
) STRICT;

CREATE INDEX ix_contact_groups_book_name ON contact_groups (address_book_id, name);
CREATE UNIQUE INDEX ux_contact_groups_remote ON contact_groups (address_book_id, remote_id) WHERE remote_id IS NOT NULL;

CREATE TABLE contact_group_members (
    group_id            BLOB    NOT NULL REFERENCES contact_groups(id) ON DELETE CASCADE,
    position            INTEGER NOT NULL CHECK (position >= 0),
    contact_id          BLOB             REFERENCES contacts(id) ON DELETE SET NULL,
    display_name        TEXT,
    address             TEXT    NOT NULL,
    address_normalized  TEXT    NOT NULL,
    PRIMARY KEY (group_id, position)
) STRICT, WITHOUT ROWID;

-- FK alt kolonu (kişi silinirken SET NULL araması) ve adresten grup bulma.
CREATE INDEX ix_contact_group_members_contact ON contact_group_members (contact_id);
CREATE INDEX ix_contact_group_members_address ON contact_group_members (address_normalized);

-- Zamanlanmış otomatik yedek (kurulum başına tek satır). Parola veritabanında
-- değil, işletim sistemi kasasındadır (`secret_ref`).
CREATE TABLE backup_schedule (
    id              INTEGER PRIMARY KEY CHECK (id = 1),
    enabled         INTEGER NOT NULL DEFAULT 0 CHECK (enabled IN (0, 1)),
    interval_hours  INTEGER NOT NULL DEFAULT 168 CHECK (interval_hours BETWEEN 1 AND 8760),
    target_dir      TEXT    NOT NULL,
    keep_count      INTEGER NOT NULL DEFAULT 4 CHECK (keep_count BETWEEN 1 AND 100),
    secret_ref      TEXT    NOT NULL,
    last_run_at     INTEGER,
    last_status     TEXT    CHECK (last_status IN ('ok', 'failed')),
    last_error      TEXT,
    last_file       TEXT,
    updated_at      INTEGER NOT NULL
) STRICT;

-- İçe aktarma defteri: dağıtım listeleri artık kişi grubu olarak aktarılır.
-- SQLite CHECK kısıtını değiştiremediği için tablo yeniden kurulur (başka
-- tablo buna başvurmaz).
CREATE TABLE import_items_new (
    run_id       BLOB    NOT NULL REFERENCES import_runs(id) ON DELETE CASCADE,
    item_key     TEXT    NOT NULL CHECK (length(item_key) BETWEEN 1 AND 200),
    target_kind  TEXT    NOT NULL CHECK (target_kind IN ('message', 'event', 'contact', 'contact_group', 'task', 'note', 'skipped')),
    -- Çok biçimli hedef (FK yok): e-posta, etkinlik, kişi, grup, görev veya not.
    target_id    BLOB,
    imported_at  INTEGER NOT NULL,
    PRIMARY KEY (run_id, item_key)
) STRICT, WITHOUT ROWID;

INSERT INTO import_items_new (run_id, item_key, target_kind, target_id, imported_at)
    SELECT run_id, item_key, target_kind, target_id, imported_at FROM import_items;
DROP TABLE import_items;
ALTER TABLE import_items_new RENAME TO import_items;
CREATE INDEX ix_import_items_target ON import_items (target_id);
