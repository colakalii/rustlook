//! Hesap modeli.

use crate::ids::AccountId;

str_enum! {
    /// Hesabın konuştuğu protokol ailesi.
    pub enum AccountKind {
        /// IMAP ile alma, SMTP ile gönderme.
        ImapSmtp => "imap_smtp",
        /// POP3 ile alma, SMTP ile gönderme.
        Pop3Smtp => "pop3_smtp",
        /// Microsoft Graph.
        Graph => "graph",
        /// Exchange Web Services.
        Ews => "ews",
    }
}

str_enum! {
    /// Kimlik doğrulama yöntemi.
    pub enum AuthKind {
        /// Kullanıcı adı + parola.
        Password => "password",
        /// OAuth2 yetkilendirme kodu + PKCE.
        OAuth2Pkce => "oauth2_pkce",
        /// IMAP/SMTP üzerinde XOAUTH2.
        XOAuth2 => "xoauth2",
        /// NTLM (eski Exchange).
        Ntlm => "ntlm",
    }
}

str_enum! {
    /// Hesabın UI'da gösterilen senkronizasyon durumu.
    pub enum AccountSyncState {
        /// Boşta.
        Idle => "idle",
        /// Senkronize ediliyor.
        Syncing => "syncing",
        /// Ağ yok.
        Offline => "offline",
        /// Kullanıcının yeniden oturum açması gerekiyor.
        AuthRequired => "auth_required",
        /// Kalıcı hata.
        Error => "error",
    }
}

/// Yeni hesap ya da hesap güncellemesi. Gizli bilgi içermez: parola ve
/// token'lar işletim sistemi kasasında, `credential_ref` anahtarıyla durur.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct NewAccount {
    /// Kimlik.
    pub id: AccountId,
    /// Protokol ailesi.
    pub kind: AccountKind,
    /// Görünen ad.
    pub display_name: String,
    /// E-posta adresi.
    pub email_address: String,
    /// Kimlik doğrulama yöntemi.
    pub auth_kind: AuthKind,
    /// Kasadaki girdinin anahtarı.
    pub credential_ref: String,
    /// Sunucu, port, TLS, proxy ayarları (JSON).
    pub config: serde_json::Value,
}
