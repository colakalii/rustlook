-- =============================================================================
-- 0002_pim.sql — Takvimler, etkinlikler, kişiler, görevler, notlar, hatırlatıcılar
-- =============================================================================

-- -----------------------------------------------------------------------------
-- Takvimler
-- -----------------------------------------------------------------------------
CREATE TABLE calendars (
    id           BLOB    NOT NULL PRIMARY KEY CHECK (length(id) = 16),
    account_id   BLOB    NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    remote_id    TEXT,
    name         TEXT    NOT NULL,
    color        TEXT,
    timezone     TEXT    NOT NULL DEFAULT 'UTC',
    is_default   INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0, 1)),
    can_edit     INTEGER NOT NULL DEFAULT 1 CHECK (can_edit IN (0, 1)),
    is_visible   INTEGER NOT NULL DEFAULT 1 CHECK (is_visible IN (0, 1)),
    revision     INTEGER NOT NULL DEFAULT 0,
    created_at   INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL
) STRICT;

CREATE UNIQUE INDEX ux_calendars_account_remote ON calendars (account_id, remote_id) WHERE remote_id IS NOT NULL;
CREATE UNIQUE INDEX ux_calendars_account_default ON calendars (account_id) WHERE is_default = 1;
CREATE INDEX ix_calendars_account ON calendars (account_id);

-- -----------------------------------------------------------------------------
-- Etkinlikler. Tekrarlayan seri = master satır (rrule dolu, recurrence_id NULL);
-- değiştirilmiş tekil oluşum = istisna satırı (series_master_id + recurrence_id).
-- Zamanlar UTC ms; orijinal saat dilimi start_tz/end_tz'de (DST doğru açılım için).
-- -----------------------------------------------------------------------------
CREATE TABLE calendar_events (
    id                  BLOB    NOT NULL PRIMARY KEY CHECK (length(id) = 16),
    calendar_id         BLOB    NOT NULL REFERENCES calendars(id) ON DELETE CASCADE,
    series_master_id    BLOB             REFERENCES calendar_events(id) ON DELETE CASCADE,
    remote_id           TEXT,
    ical_uid            TEXT    NOT NULL,
    recurrence_id       INTEGER,
    summary             TEXT    NOT NULL DEFAULT '',
    description         TEXT,
    location            TEXT,
    start_utc           INTEGER NOT NULL,
    end_utc             INTEGER NOT NULL,
    start_tz            TEXT    NOT NULL DEFAULT 'UTC',
    end_tz              TEXT    NOT NULL DEFAULT 'UTC',
    is_all_day          INTEGER NOT NULL DEFAULT 0 CHECK (is_all_day IN (0, 1)),
    rrule               TEXT,
    status              TEXT    NOT NULL DEFAULT 'confirmed'
                        CHECK (status IN ('tentative', 'confirmed', 'cancelled')),
    show_as             TEXT    NOT NULL DEFAULT 'busy'
                        CHECK (show_as IN ('free', 'tentative', 'busy', 'oof', 'working_elsewhere')),
    visibility          TEXT    NOT NULL DEFAULT 'public' CHECK (visibility IN ('public', 'private', 'confidential')),
    organizer_address   TEXT,
    my_response         TEXT    NOT NULL DEFAULT 'none'
                        CHECK (my_response IN ('none', 'needs_action', 'accepted', 'declined', 'tentative', 'organizer')),
    itip_sequence       INTEGER NOT NULL DEFAULT 0 CHECK (itip_sequence >= 0),
    online_meeting_url  TEXT,
    source_message_id   BLOB             REFERENCES messages(id) ON DELETE SET NULL,
    ics_blob_hash       BLOB             REFERENCES blobs(hash)  ON DELETE RESTRICT,
    etag                TEXT,
    revision            INTEGER NOT NULL DEFAULT 0,
    created_at          INTEGER NOT NULL,
    updated_at          INTEGER NOT NULL,
    CHECK (end_utc >= start_utc),
    -- Master: rrule olabilir, recurrence_id ve series_master_id NULL.
    -- İstisna: recurrence_id ve series_master_id birlikte dolu, kendi rrule'u yok.
    CHECK ((series_master_id IS NULL AND recurrence_id IS NULL)
        OR (series_master_id IS NOT NULL AND recurrence_id IS NOT NULL AND rrule IS NULL)),
    CHECK (series_master_id IS NULL OR series_master_id <> id)
) STRICT;

-- UNIQUE(calendar_id, ical_uid, recurrence_id) NULL'lar yüzünden masterlar için
-- çalışmaz; bu nedenle iki kısmi eşsiz indeks.
CREATE UNIQUE INDEX ux_events_master    ON calendar_events (calendar_id, ical_uid) WHERE recurrence_id IS NULL;
CREATE UNIQUE INDEX ux_events_exception ON calendar_events (calendar_id, ical_uid, recurrence_id) WHERE recurrence_id IS NOT NULL;
CREATE UNIQUE INDEX ux_events_remote    ON calendar_events (calendar_id, remote_id) WHERE remote_id IS NOT NULL;
-- Tekil (tekrarsız) etkinliklerde aralık sorgusu.
CREATE INDEX ix_events_range        ON calendar_events (calendar_id, start_utc, end_utc);
-- Açılması gereken seriler.
CREATE INDEX ix_events_series       ON calendar_events (calendar_id) WHERE rrule IS NOT NULL;
CREATE INDEX ix_events_master_child ON calendar_events (series_master_id);
CREATE INDEX ix_events_source_msg   ON calendar_events (source_message_id);
CREATE INDEX ix_events_ics_blob     ON calendar_events (ics_blob_hash);

-- RDATE / EXDATE (RFC 5545).
CREATE TABLE event_recurrence_dates (
    event_id   BLOB    NOT NULL REFERENCES calendar_events(id) ON DELETE CASCADE,
    kind       TEXT    NOT NULL CHECK (kind IN ('rdate', 'exdate')),
    value_utc  INTEGER NOT NULL,
    PRIMARY KEY (event_id, kind, value_utc)
) STRICT, WITHOUT ROWID;

-- Açılmış oluşum önbelleği (takvim ızgarası + Free/Busy için). Yeniden
-- üretilebilir türetilmiş veri: pim-core seriyi [şimdi-1 yıl, şimdi+2 yıl]
-- penceresinde açar, master değişince ilgili satırları yeniden yazar.
CREATE TABLE event_instances (
    event_id         BLOB    NOT NULL REFERENCES calendar_events(id) ON DELETE CASCADE,
    calendar_id      BLOB    NOT NULL REFERENCES calendars(id)       ON DELETE CASCADE,
    occurrence_start INTEGER NOT NULL,
    occurrence_end   INTEGER NOT NULL,
    show_as          TEXT    NOT NULL
                     CHECK (show_as IN ('free', 'tentative', 'busy', 'oof', 'working_elsewhere')),
    PRIMARY KEY (event_id, occurrence_start),
    CHECK (occurrence_end >= occurrence_start)
) STRICT, WITHOUT ROWID;

CREATE INDEX ix_event_instances_range ON event_instances (calendar_id, occurrence_start, occurrence_end);

-- Katılımcılar (iTIP/iMIP). Kişi eşlemesi address_normalized ile join.
CREATE TABLE event_attendees (
    event_id            BLOB    NOT NULL REFERENCES calendar_events(id) ON DELETE CASCADE,
    address_normalized  TEXT    NOT NULL,
    address             TEXT    NOT NULL,
    display_name        TEXT,
    role                TEXT    NOT NULL DEFAULT 'req_participant'
                        CHECK (role IN ('chair', 'req_participant', 'opt_participant', 'non_participant')),
    partstat            TEXT    NOT NULL DEFAULT 'needs_action'
                        CHECK (partstat IN ('needs_action', 'accepted', 'declined', 'tentative', 'delegated')),
    rsvp                INTEGER NOT NULL DEFAULT 0 CHECK (rsvp IN (0, 1)),
    is_organizer        INTEGER NOT NULL DEFAULT 0 CHECK (is_organizer IN (0, 1)),
    responded_at        INTEGER,
    PRIMARY KEY (event_id, address_normalized)
) STRICT, WITHOUT ROWID;

CREATE INDEX ix_event_attendees_address ON event_attendees (address_normalized);

CREATE TABLE event_categories (
    event_id     BLOB NOT NULL REFERENCES calendar_events(id) ON DELETE CASCADE,
    category_id  BLOB NOT NULL REFERENCES categories(id)      ON DELETE CASCADE,
    PRIMARY KEY (event_id, category_id)
) STRICT, WITHOUT ROWID;

CREATE INDEX ix_event_categories_category ON event_categories (category_id);

-- -----------------------------------------------------------------------------
-- Kişiler (RFC 6350 vCard)
-- -----------------------------------------------------------------------------
CREATE TABLE address_books (
    id          BLOB    NOT NULL PRIMARY KEY CHECK (length(id) = 16),
    account_id  BLOB    NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    remote_id   TEXT,
    name        TEXT    NOT NULL,
    is_default  INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0, 1)),
    revision    INTEGER NOT NULL DEFAULT 0,
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
) STRICT;

CREATE UNIQUE INDEX ux_address_books_remote ON address_books (account_id, remote_id) WHERE remote_id IS NOT NULL;
CREATE INDEX ix_address_books_account ON address_books (account_id);

CREATE TABLE contacts (
    id               BLOB    NOT NULL PRIMARY KEY CHECK (length(id) = 16),
    address_book_id  BLOB    NOT NULL REFERENCES address_books(id) ON DELETE CASCADE,
    remote_id        TEXT,
    vcard_uid        TEXT,
    display_name     TEXT    NOT NULL,
    given_name       TEXT,
    family_name      TEXT,
    company          TEXT,
    job_title        TEXT,
    birthday         TEXT,
    notes            TEXT,
    photo_blob_hash  BLOB    REFERENCES blobs(hash) ON DELETE RESTRICT,
    vcard_blob_hash  BLOB    REFERENCES blobs(hash) ON DELETE RESTRICT,
    etag             TEXT,
    revision         INTEGER NOT NULL DEFAULT 0,
    created_at       INTEGER NOT NULL,
    updated_at       INTEGER NOT NULL
) STRICT;

CREATE UNIQUE INDEX ux_contacts_remote ON contacts (address_book_id, remote_id) WHERE remote_id IS NOT NULL;
CREATE UNIQUE INDEX ux_contacts_uid    ON contacts (address_book_id, vcard_uid) WHERE vcard_uid IS NOT NULL;
CREATE INDEX ix_contacts_book_name     ON contacts (address_book_id, display_name);
CREATE INDEX ix_contacts_photo_blob    ON contacts (photo_blob_hash);
CREATE INDEX ix_contacts_vcard_blob    ON contacts (vcard_blob_hash);

CREATE TABLE contact_emails (
    contact_id          BLOB    NOT NULL REFERENCES contacts(id) ON DELETE CASCADE,
    address_normalized  TEXT    NOT NULL,
    address             TEXT    NOT NULL,
    label               TEXT,
    is_primary          INTEGER NOT NULL DEFAULT 0 CHECK (is_primary IN (0, 1)),
    PRIMARY KEY (contact_id, address_normalized)
) STRICT, WITHOUT ROWID;

-- Alıcı otomatik tamamlama ve gönderen → kişi eşlemesi.
CREATE INDEX ix_contact_emails_address ON contact_emails (address_normalized);

CREATE TABLE contact_phones (
    contact_id  BLOB    NOT NULL REFERENCES contacts(id) ON DELETE CASCADE,
    position    INTEGER NOT NULL CHECK (position >= 0),
    number      TEXT    NOT NULL,
    label       TEXT,
    PRIMARY KEY (contact_id, position)
) STRICT, WITHOUT ROWID;

-- -----------------------------------------------------------------------------
-- Görevler (To-Do)
-- -----------------------------------------------------------------------------
CREATE TABLE task_lists (
    id          BLOB    NOT NULL PRIMARY KEY CHECK (length(id) = 16),
    account_id  BLOB    NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    remote_id   TEXT,
    name        TEXT    NOT NULL,
    is_default  INTEGER NOT NULL DEFAULT 0 CHECK (is_default IN (0, 1)),
    revision    INTEGER NOT NULL DEFAULT 0,
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
) STRICT;

CREATE UNIQUE INDEX ux_task_lists_remote ON task_lists (account_id, remote_id) WHERE remote_id IS NOT NULL;
CREATE INDEX ix_task_lists_account ON task_lists (account_id);

CREATE TABLE tasks (
    id                 BLOB    NOT NULL PRIMARY KEY CHECK (length(id) = 16),
    task_list_id       BLOB    NOT NULL REFERENCES task_lists(id) ON DELETE CASCADE,
    parent_task_id     BLOB             REFERENCES tasks(id)      ON DELETE CASCADE,
    remote_id          TEXT,
    title              TEXT    NOT NULL,
    body               TEXT,
    status             TEXT    NOT NULL DEFAULT 'not_started'
                       CHECK (status IN ('not_started', 'in_progress', 'completed', 'waiting', 'deferred')),
    priority           TEXT    NOT NULL DEFAULT 'normal' CHECK (priority IN ('low', 'normal', 'high')),
    start_at           INTEGER,
    due_at             INTEGER,
    due_tz             TEXT,
    completed_at       INTEGER,
    rrule              TEXT,
    -- E-postadan tek tıkla görev: kaynak e-posta silinse de görev kalır.
    source_message_id  BLOB             REFERENCES messages(id)   ON DELETE SET NULL,
    sort_order         INTEGER NOT NULL DEFAULT 0,
    revision           INTEGER NOT NULL DEFAULT 0,
    created_at         INTEGER NOT NULL,
    updated_at         INTEGER NOT NULL,
    CHECK (parent_task_id IS NULL OR parent_task_id <> id),
    CHECK ((status = 'completed') = (completed_at IS NOT NULL))
) STRICT;

CREATE UNIQUE INDEX ux_tasks_remote   ON tasks (task_list_id, remote_id) WHERE remote_id IS NOT NULL;
CREATE INDEX ix_tasks_list           ON tasks (task_list_id, sort_order);
CREATE INDEX ix_tasks_list_open       ON tasks (task_list_id, due_at) WHERE status <> 'completed';
CREATE INDEX ix_tasks_parent          ON tasks (parent_task_id);
CREATE INDEX ix_tasks_source_message  ON tasks (source_message_id);

CREATE TABLE task_categories (
    task_id      BLOB NOT NULL REFERENCES tasks(id)      ON DELETE CASCADE,
    category_id  BLOB NOT NULL REFERENCES categories(id) ON DELETE CASCADE,
    PRIMARY KEY (task_id, category_id)
) STRICT, WITHOUT ROWID;

CREATE INDEX ix_task_categories_category ON task_categories (category_id);

-- -----------------------------------------------------------------------------
-- Notlar. account_id NULL = yalnızca yerel not.
-- -----------------------------------------------------------------------------
CREATE TABLE notes (
    id           BLOB    NOT NULL PRIMARY KEY CHECK (length(id) = 16),
    account_id   BLOB             REFERENCES accounts(id) ON DELETE CASCADE,
    remote_id    TEXT,
    title        TEXT    NOT NULL DEFAULT '',
    body_format  TEXT    NOT NULL DEFAULT 'html' CHECK (body_format IN ('plain', 'html', 'markdown')),
    body         TEXT    NOT NULL DEFAULT '',
    color        TEXT,
    is_pinned    INTEGER NOT NULL DEFAULT 0 CHECK (is_pinned IN (0, 1)),
    revision     INTEGER NOT NULL DEFAULT 0,
    created_at   INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL
) STRICT;

CREATE UNIQUE INDEX ux_notes_remote ON notes (account_id, remote_id) WHERE remote_id IS NOT NULL;
CREATE INDEX ix_notes_updated       ON notes (account_id, is_pinned DESC, updated_at DESC);

-- -----------------------------------------------------------------------------
-- Hatırlatıcılar: etkinlik VEYA görev (tam olarak biri). Arka plan daemon'u
-- ix_reminders_due üzerinden yalnızca sıradaki tetiklemeyi okur.
-- -----------------------------------------------------------------------------
CREATE TABLE reminders (
    id              BLOB    NOT NULL PRIMARY KEY CHECK (length(id) = 16),
    event_id        BLOB             REFERENCES calendar_events(id) ON DELETE CASCADE,
    task_id         BLOB             REFERENCES tasks(id)           ON DELETE CASCADE,
    offset_minutes  INTEGER,
    absolute_at     INTEGER,
    next_fire_at    INTEGER,
    snoozed_until   INTEGER,
    state           TEXT    NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'fired', 'dismissed')),
    CHECK ((event_id IS NULL) <> (task_id IS NULL)),
    CHECK ((offset_minutes IS NULL) <> (absolute_at IS NULL))
) STRICT;

CREATE INDEX ix_reminders_due   ON reminders (next_fire_at) WHERE state = 'active';
CREATE INDEX ix_reminders_event ON reminders (event_id);
CREATE INDEX ix_reminders_task  ON reminders (task_id);
