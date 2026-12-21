//! Tip-güvenli çeviri anahtarları.
//!
//! Çekirdek kullanıcıya metin değil anahtar gönderir; çeviri UI katmanında yapılır.

str_enum! {
    /// Çekirdeğin UI'a gönderebileceği mesaj anahtarları.
    pub enum I18nKey {
        /// Ağ bağlantısı yok.
        ErrorOffline => "error.offline",
        /// Yeniden oturum açılmalı.
        ErrorAuthRequired => "error.auth_required",
        /// Beklenmeyen depolama hatası.
        ErrorStorage => "error.storage",
        /// E-posta gönderiliyor.
        OutboxSending => "outbox.sending",
        /// E-posta gönderilemedi.
        OutboxSendFailed => "outbox.send_failed",
        /// Değişiklik sunucuya iletilemedi ve geri alındı.
        SyncChangeRolledBack => "sync.change_rolled_back",
    }
}
