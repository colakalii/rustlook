-- =============================================================================
-- 0001_core_mail.sql — Hesaplar, klasörler, blob deposu, konuşmalar, e-postalar
-- =============================================================================
-- Sözleşmeler (tüm migrasyonlar için geçerli):
--   * Tüm tablolar STRICT: SQLite tip denetimi zorunlu.
--   * Kimlikler: UUIDv7, 16 baytlık BLOB (zaman sıralı → B-tree dostu ekleme).
--   * Zaman: UTC Unix epoch milisaniye (INTEGER). Saat dilimi ayrı TEXT kolonda (IANA).
--   * Boolean: INTEGER 0/1 + CHECK.
--   * Blob referansı: 32 baytlık içerik anahtarı (HMAC-SHA-256), blobs(hash) FK.
--   * PRAGMA foreign_keys=ON, journal_mode=WAL, synchronous=NORMAL, busy_timeout
--     migrasyonda değil, bağlantı açılışında (SqliteConnectOptions) ayarlanır.
--   * `revision`: her yerel değişiklikte yazıcı aktör tarafından +1 yapılır;
--     çatışma tespiti (sync_queue.base_revision) ve arama eşlemesi için kullanılır.
-- =============================================================================

CREATE TABLE app_meta (
    key         TEXT    NOT NULL PRIMARY KEY,
    value       TEXT    NOT NULL,
    updated_at  INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

-- -----------------------------------------------------------------------------
-- Hesaplar. Parola / OAuth token ASLA burada tutulmaz: credential_ref,
-- işletim sistemi kasasındaki (keyring) girdinin anahtarıdır.
-- -----------------------------------------------------------------------------
CREATE TABLE accounts (
    id               BLOB    NOT NULL PRIMARY KEY CHECK (length(id) = 16),
    kind             TEXT    NOT NULL CHECK (kind IN ('imap_smtp', 'pop3_smtp', 'graph', 'ews')),
    display_name     TEXT    NOT NULL,
    email_address    TEXT    NOT NULL,
    auth_kind        TEXT    NOT NULL CHECK (auth_kind IN ('password', 'oauth2_pkce', 'xoauth2', 'ntlm')),
    credential_ref   TEXT    NOT NULL,
    -- Sunucu, port, TLS modu, proxy, özel kök CA yolu vb. (gizli bilgi içermez)
    config_json      TEXT    NOT NULL CHECK (json_valid(config_json)),
    color            TEXT,
    sort_order       INTEGER NOT NULL DEFAULT 0,
    is_enabled       INTEGER NOT NULL DEFAULT 1 CHECK (is_enabled IN (0, 1)),
    sync_state       TEXT    NOT NULL DEFAULT 'idle'
                     CHECK (sync_state IN ('idle', 'syncing', 'offline', 'auth_required', 'error')),
    last_error       TEXT,
    revision         INTEGER NOT NULL DEFAULT 0,
    created_at       INTEGER NOT NULL,
    updated_at       INTEGER NOT NULL,
    UNIQUE (kind, email_address)
) STRICT;

-- -----------------------------------------------------------------------------
-- Klasör ağacı. remote_id NULL = henüz sunucuya iletilmemiş yerel klasör.
-- IMAP delta senkronizasyonu (CONDSTORE/QRESYNC) durum kolonları burada;
-- Graph/EWS opak delta token'ları sync_cursors tablosunda (0003).
-- -----------------------------------------------------------------------------
CREATE TABLE folders (
    id               BLOB    NOT NULL PRIMARY KEY CHECK (length(id) = 16),
    account_id       BLOB    NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    parent_id        BLOB             REFERENCES folders(id)  ON DELETE CASCADE,
    remote_id        TEXT,
    name             TEXT    NOT NULL,
    role             TEXT    NOT NULL DEFAULT 'custom'
                     CHECK (role IN ('inbox', 'sent', 'drafts', 'outbox', 'trash', 'junk',
                                     'archive', 'all', 'custom')),
    hierarchy_delim  TEXT,
    uid_validity     INTEGER,
    uid_next         INTEGER,
    highest_modseq   INTEGER,
    sync_enabled     INTEGER NOT NULL DEFAULT 1 CHECK (sync_enabled IN (0, 1)),
    last_synced_at   INTEGER,
    sort_order       INTEGER NOT NULL DEFAULT 0,
    revision         INTEGER NOT NULL DEFAULT 0,
    created_at       INTEGER NOT NULL,
    updated_at       INTEGER NOT NULL,
    CHECK (parent_id IS NULL OR parent_id <> id)
) STRICT;

CREATE UNIQUE INDEX ux_folders_account_remote ON folders (account_id, remote_id)
    WHERE remote_id IS NOT NULL;
-- Her hesapta her özel rol (inbox, sent, ...) en fazla bir kez.
CREATE UNIQUE INDEX ux_folders_account_role ON folders (account_id, role)
    WHERE role <> 'custom';
CREATE INDEX ix_folders_parent ON folders (parent_id);
-- FK alt kolonu: kısmi OLMAYAN indeks (SQLite FK denetimi kısmi indeks kullanamaz).
CREATE INDEX ix_folders_account ON folders (account_id, sort_order);

-- -----------------------------------------------------------------------------
-- İçerik adreslenebilir blob deposu (gövdeler, ekler, ham MIME, .ics, foto).
-- hash = HMAC-SHA-256(yerel_anahtar, düz_metin): düz SHA-256 yerine anahtarlı
-- özet, diskteki dosya adlarından içerik tahminini (confirmation attack) engeller.
-- Dosya yolu hash'ten türetilir: blobs/ab/cd/<hex>. İçerik: zstd → AEAD (parçalı).
-- Yazım sırası: geçici dosya → fsync → rename → state='committed' satırı.
-- -----------------------------------------------------------------------------
CREATE TABLE blobs (
    hash             BLOB    NOT NULL PRIMARY KEY CHECK (length(hash) = 32),
    size_plain       INTEGER NOT NULL CHECK (size_plain >= 0),
    size_stored      INTEGER NOT NULL CHECK (size_stored >= 0),
    compression      TEXT    NOT NULL DEFAULT 'zstd' CHECK (compression IN ('none', 'zstd')),
    encryption       TEXT    NOT NULL DEFAULT 'aes256gcm_stream'
                     CHECK (encryption IN ('none', 'aes256gcm_stream')),
    key_id           TEXT    NOT NULL,
    mime_type        TEXT,
    state            TEXT    NOT NULL DEFAULT 'committed'
                     CHECK (state IN ('writing', 'committed', 'orphan')),
    created_at       INTEGER NOT NULL,
    last_verified_at INTEGER
) STRICT, WITHOUT ROWID;

CREATE INDEX ix_blobs_state ON blobs (state) WHERE state <> 'committed';

-- -----------------------------------------------------------------------------
-- Konuşma zincirleri (threads). Toplu alanlar yazıcı aktör tarafından aynı
-- işlem (transaction) içinde güncellenir.
-- -----------------------------------------------------------------------------
CREATE TABLE threads (
    id                      BLOB    NOT NULL PRIMARY KEY CHECK (length(id) = 16),
    account_id              BLOB    NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    remote_conversation_id  TEXT,
    root_message_id_header  TEXT,
    subject_normalized      TEXT    NOT NULL DEFAULT '',
    first_message_at        INTEGER NOT NULL,
    last_message_at         INTEGER NOT NULL,
    message_count           INTEGER NOT NULL DEFAULT 0 CHECK (message_count >= 0),
    unread_count            INTEGER NOT NULL DEFAULT 0 CHECK (unread_count >= 0),
    has_attachments         INTEGER NOT NULL DEFAULT 0 CHECK (has_attachments IN (0, 1)),
    is_flagged              INTEGER NOT NULL DEFAULT 0 CHECK (is_flagged IN (0, 1)),
    revision                INTEGER NOT NULL DEFAULT 0,
    CHECK (unread_count <= message_count)
) STRICT;

CREATE INDEX ix_threads_account_last ON threads (account_id, last_message_at DESC, id DESC);
CREATE UNIQUE INDEX ux_threads_account_conversation ON threads (account_id, remote_conversation_id)
    WHERE remote_conversation_id IS NOT NULL;
CREATE INDEX ix_threads_account_root ON threads (account_id, root_message_id_header)
    WHERE root_message_id_header IS NOT NULL;

-- -----------------------------------------------------------------------------
-- E-postalar. Liste görünümü için gereken alanlar (gönderen, konu, önizleme,
-- bayraklar) burada denormalize; gövde ve ham MIME blob deposunda.
-- thread_id ertelenmiş (DEFERRABLE) FK: hesap silinirken CASCADE sırası ne olursa
-- olsun commit anında tutarlılık denetlenir.
-- -----------------------------------------------------------------------------
CREATE TABLE messages (
    id                   BLOB    NOT NULL PRIMARY KEY CHECK (length(id) = 16),
    account_id           BLOB    NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    folder_id            BLOB    NOT NULL REFERENCES folders(id)  ON DELETE CASCADE,
    thread_id            BLOB    NOT NULL REFERENCES threads(id)
                                 DEFERRABLE INITIALLY DEFERRED,
    remote_uid           INTEGER,
    remote_id            TEXT,
    modseq               INTEGER,
    message_id_header    TEXT,
    in_reply_to          TEXT,
    subject              TEXT    NOT NULL DEFAULT '',
    snippet              TEXT    NOT NULL DEFAULT '',
    from_name            TEXT,
    from_address         TEXT,
    sent_at              INTEGER,
    received_at          INTEGER NOT NULL,
    size_bytes           INTEGER NOT NULL DEFAULT 0 CHECK (size_bytes >= 0),
    is_read              INTEGER NOT NULL DEFAULT 0 CHECK (is_read      IN (0, 1)),
    is_flagged           INTEGER NOT NULL DEFAULT 0 CHECK (is_flagged   IN (0, 1)),
    is_answered          INTEGER NOT NULL DEFAULT 0 CHECK (is_answered  IN (0, 1)),
    is_forwarded         INTEGER NOT NULL DEFAULT 0 CHECK (is_forwarded IN (0, 1)),
    is_draft             INTEGER NOT NULL DEFAULT 0 CHECK (is_draft     IN (0, 1)),
    -- Yerelde silindi, sunucuya iletilmeyi bekliyor (sync_queue). Listeden gizlenir.
    is_pending_delete    INTEGER NOT NULL DEFAULT 0 CHECK (is_pending_delete IN (0, 1)),
    has_attachments      INTEGER NOT NULL DEFAULT 0 CHECK (has_attachments IN (0, 1)),
    importance           TEXT    NOT NULL DEFAULT 'normal' CHECK (importance IN ('low', 'normal', 'high')),
    follow_up_due_at     INTEGER,
    follow_up_done_at    INTEGER,
    body_state           TEXT    NOT NULL DEFAULT 'headers'
                         CHECK (body_state IN ('headers', 'partial', 'full')),
    raw_blob_hash        BLOB    REFERENCES blobs(hash) ON DELETE RESTRICT,
    body_text_blob_hash  BLOB    REFERENCES blobs(hash) ON DELETE RESTRICT,
    body_html_blob_hash  BLOB    REFERENCES blobs(hash) ON DELETE RESTRICT,
    crypto_kind          TEXT    NOT NULL DEFAULT 'none' CHECK (crypto_kind IN ('none', 'pgp', 'smime')),
    signature_state      TEXT    NOT NULL DEFAULT 'none'
                         CHECK (signature_state IN ('none', 'unverified', 'valid', 'invalid', 'untrusted')),
    list_unsubscribe     TEXT,
    revision             INTEGER NOT NULL DEFAULT 0,
    created_at           INTEGER NOT NULL,
    updated_at           INTEGER NOT NULL
) STRICT;

-- IMAP kimliği: klasör + UID eşsiz (yerel taslakta remote_uid NULL).
CREATE UNIQUE INDEX ux_messages_folder_uid    ON messages (folder_id, remote_uid) WHERE remote_uid IS NOT NULL;
-- Graph/EWS kimliği.
CREATE UNIQUE INDEX ux_messages_account_remote ON messages (account_id, remote_id) WHERE remote_id IS NOT NULL;
-- Sanal kaydırma: (received_at, id) imleçli sayfalama. Kısmi değil: folder_id FK
-- denetimi (klasör silme) de bu indeksi kullanır.
CREATE INDEX ix_messages_folder_list   ON messages (folder_id, received_at DESC, id DESC);
-- Hesap silme CASCADE'i + birleşik gelen kutusu.
CREATE INDEX ix_messages_account_recv  ON messages (account_id, received_at DESC);
-- Okunmamış sayacı ve "is:unread" filtresi.
CREATE INDEX ix_messages_folder_unread ON messages (folder_id, received_at DESC) WHERE is_read = 0 AND is_pending_delete = 0;
CREATE INDEX ix_messages_flagged       ON messages (account_id, follow_up_due_at) WHERE is_flagged = 1;
CREATE INDEX ix_messages_thread        ON messages (thread_id, received_at);
-- Threading: Message-ID / In-Reply-To / References eşlemesi.
CREATE INDEX ix_messages_msgid         ON messages (account_id, message_id_header) WHERE message_id_header IS NOT NULL;
-- IMAP QRESYNC: klasördeki en yüksek MODSEQ'ten sonrası.
CREATE INDEX ix_messages_folder_modseq ON messages (folder_id, modseq) WHERE modseq IS NOT NULL;
-- Blob çöp toplayıcı (GC) + blobs FK denetimi. Kısmi değil.
CREATE INDEX ix_messages_raw_blob  ON messages (raw_blob_hash);
CREATE INDEX ix_messages_text_blob ON messages (body_text_blob_hash);
CREATE INDEX ix_messages_html_blob ON messages (body_html_blob_hash);

-- References başlığı (sıralı). Konuşma birleştirme için ters arama indeksi.
CREATE TABLE message_references (
    message_id      BLOB    NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    position        INTEGER NOT NULL CHECK (position >= 0),
    ref_message_id  TEXT    NOT NULL,
    PRIMARY KEY (message_id, position)
) STRICT, WITHOUT ROWID;

CREATE INDEX ix_message_references_ref ON message_references (ref_message_id);

-- Alıcılar. Kişi eşlemesi FK ile değil, address_normalized üzerinden join ile
-- yapılır (bkz. contact_emails): kişi silinince/değişince bayat bağ kalmaz.
CREATE TABLE message_recipients (
    message_id          BLOB    NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    kind                TEXT    NOT NULL CHECK (kind IN ('from', 'sender', 'reply_to', 'to', 'cc', 'bcc')),
    position            INTEGER NOT NULL CHECK (position >= 0),
    display_name        TEXT,
    address             TEXT    NOT NULL,
    address_normalized  TEXT    NOT NULL,
    PRIMARY KEY (message_id, kind, position)
) STRICT, WITHOUT ROWID;

CREATE INDEX ix_message_recipients_address ON message_recipients (address_normalized, kind);

-- Ekler. blob_hash NULL = henüz indirilmedi (tembel indirme).
CREATE TABLE attachments (
    id                  BLOB    NOT NULL PRIMARY KEY CHECK (length(id) = 16),
    message_id          BLOB    NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    blob_hash           BLOB             REFERENCES blobs(hash)  ON DELETE RESTRICT,
    mime_part_path      TEXT    NOT NULL,
    filename            TEXT,
    content_type        TEXT    NOT NULL DEFAULT 'application/octet-stream',
    content_id          TEXT,
    disposition         TEXT    NOT NULL DEFAULT 'attachment' CHECK (disposition IN ('attachment', 'inline')),
    size_bytes          INTEGER NOT NULL DEFAULT 0 CHECK (size_bytes >= 0),
    is_tnef_extracted   INTEGER NOT NULL DEFAULT 0 CHECK (is_tnef_extracted IN (0, 1)),
    text_extract_state  TEXT    NOT NULL DEFAULT 'none'
                        CHECK (text_extract_state IN ('none', 'pending', 'done', 'unsupported', 'failed')),
    text_blob_hash      BLOB             REFERENCES blobs(hash)  ON DELETE RESTRICT,
    revision            INTEGER NOT NULL DEFAULT 0,
    UNIQUE (message_id, mime_part_path)
) STRICT;

CREATE INDEX ix_attachments_cid       ON attachments (message_id, content_id) WHERE content_id IS NOT NULL;
CREATE INDEX ix_attachments_blob      ON attachments (blob_hash);
CREATE INDEX ix_attachments_text_blob ON attachments (text_blob_hash);
CREATE INDEX ix_attachments_extract   ON attachments (text_extract_state) WHERE text_extract_state = 'pending';

-- Outlook renk kategorileri (posta kutusu başına).
CREATE TABLE categories (
    id          BLOB    NOT NULL PRIMARY KEY CHECK (length(id) = 16),
    account_id  BLOB    NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    name        TEXT    NOT NULL,
    color       TEXT    NOT NULL,
    revision    INTEGER NOT NULL DEFAULT 0,
    UNIQUE (account_id, name)
) STRICT;

CREATE TABLE message_categories (
    message_id   BLOB NOT NULL REFERENCES messages(id)   ON DELETE CASCADE,
    category_id  BLOB NOT NULL REFERENCES categories(id) ON DELETE CASCADE,
    PRIMARY KEY (message_id, category_id)
) STRICT, WITHOUT ROWID;

CREATE INDEX ix_message_categories_category ON message_categories (category_id);
