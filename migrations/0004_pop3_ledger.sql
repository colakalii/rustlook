-- =============================================================================
-- 0004: POP3 UIDL defteri.
--
-- POP3'te sunucu tarafında klasör, bayrak veya değişiklik bildirimi yoktur;
-- tek kalıcı kimlik UIDL'dir (RFC 1939). Defter e-postadan bağımsız tutulur:
-- kullanıcı iletiyi yerelde kalıcı olarak silse bile (message_id → NULL) UIDL
-- kalır ve ileti sunucudan bir daha indirilmez. Sunucu UIDL'i artık
-- listelemediğinde satır silinir.
-- =============================================================================

CREATE TABLE pop3_uidls (
    account_id     BLOB    NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    -- RFC 1939: 1-70 karakter, 0x21-0x7E.
    uidl           TEXT    NOT NULL CHECK (length(uidl) BETWEEN 1 AND 70),
    message_id     BLOB             REFERENCES messages(id) ON DELETE SET NULL,
    first_seen_at  INTEGER NOT NULL,
    PRIMARY KEY (account_id, uidl)
) STRICT, WITHOUT ROWID;

-- FK alt kolonu: kısmi OLMAYAN indeks (e-posta silinirken SET NULL araması).
CREATE INDEX ix_pop3_uidls_message ON pop3_uidls (message_id);
