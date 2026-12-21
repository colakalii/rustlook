//! Klavye kısayolu motoru.
//!
//! - Tuş ifadesi: `Ctrl+Shift+R`, `Alt+Enter`, `Delete`, `F9`; büyük/küçük
//!   harf ve değiştirici sırası önemsizdir (`shift+ctrl+r` = `Ctrl+Shift+R`).
//! - Akor: boşlukla ayrılmış ardışık tuşlar (`G I` → Gelen Kutusu). Akor
//!   [`CHORD_TIMEOUT_MS`] içinde tamamlanmazsa sıfırlanır.
//! - Bağlam: aynı tuş odaktaki bölüme göre farklı eylem olabilir; önce bağlam,
//!   sonra genel ([`ShortcutContext::Global`]) eşleme aranır.
//! - Varsayılanlar Outlook masaüstü kısayollarıdır; kullanıcı eşlemeleri
//!   üzerine yazar. Çakışma (aynı bağlamda aynı tuş iki eylem) kayıtta
//!   reddedilir.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Akorun ikinci tuşu için süre.
pub const CHORD_TIMEOUT_MS: i64 = 1_500;

/// Odaktaki bölüm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShortcutContext {
    /// Her yerde.
    Global,
    /// E-posta listesi.
    MessageList,
    /// Okuma bölmesi.
    Reader,
    /// Takvim.
    Calendar,
    /// Yazma penceresi.
    Compose,
}

/// Kısayol eylemi.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShortcutAction {
    /// Yeni ileti.
    NewMessage,
    /// Yanıtla.
    Reply,
    /// Tümünü yanıtla.
    ReplyAll,
    /// İlet.
    Forward,
    /// Sil.
    Delete,
    /// Okundu işaretle.
    MarkRead,
    /// Okunmadı işaretle.
    MarkUnread,
    /// Bayrakla.
    ToggleFlag,
    /// Gönder/Al.
    SyncNow,
    /// Aramaya odaklan.
    FocusSearch,
    /// Posta görünümü.
    GoMail,
    /// Takvim görünümü.
    GoCalendar,
    /// Kişiler görünümü.
    GoContacts,
    /// Görevler görünümü.
    GoTasks,
    /// Gelen Kutusu'na git.
    GoInbox,
    /// Sonraki öğe.
    NextItem,
    /// Önceki öğe.
    PreviousItem,
    /// Öğeyi aç.
    OpenItem,
    /// Gönder (yazma penceresi).
    Send,
    /// Takvimde bugün.
    Today,
    /// Yeni randevu.
    NewAppointment,
}

/// Değiştiriciler + tuş (normalize).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeyStroke {
    ctrl: bool,
    alt: bool,
    shift: bool,
    meta: bool,
    key: String,
}

impl KeyStroke {
    /// `Ctrl+Shift+R` biçimini çözer.
    ///
    /// # Errors
    /// Boş tuş veya bilinmeyen değiştirici.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut stroke = Self { ctrl: false, alt: false, shift: false, meta: false, key: String::new() };
        let parts: Vec<&str> = text.split('+').map(str::trim).collect();
        let Some((key, modifiers)) = parts.split_last() else { return Err("boş kısayol".into()) };
        for modifier in modifiers {
            match modifier.to_ascii_lowercase().as_str() {
                "ctrl" | "control" | "cmdorctrl" => stroke.ctrl = true,
                "alt" | "option" => stroke.alt = true,
                "shift" => stroke.shift = true,
                "meta" | "cmd" | "super" | "win" => stroke.meta = true,
                other => return Err(format!("bilinmeyen değiştirici: {other}")),
            }
        }
        let key = match key.to_ascii_lowercase().as_str() {
            "" => return Err("tuş yok".into()),
            "del" => "delete".to_owned(),
            "esc" => "escape".to_owned(),
            "return" => "enter".to_owned(),
            "arrowdown" => "down".to_owned(),
            "arrowup" => "up".to_owned(),
            " " | "spacebar" => "space".to_owned(),
            other => other.to_owned(),
        };
        stroke.key = key;
        Ok(stroke)
    }
}

impl std::fmt::Display for KeyStroke {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (on, name) in [(self.ctrl, "Ctrl+"), (self.alt, "Alt+"), (self.shift, "Shift+"), (self.meta, "Meta+")] {
            if on {
                f.write_str(name)?;
            }
        }
        let mut chars = self.key.chars();
        if let Some(first) = chars.next() {
            write!(f, "{}{}", first.to_uppercase(), chars.as_str())?;
        }
        Ok(())
    }
}

type Sequence = Vec<KeyStroke>;

fn parse_sequence(text: &str) -> Result<Sequence, String> {
    let sequence: Result<Sequence, String> = text.split_whitespace().map(KeyStroke::parse).collect();
    match sequence {
        Ok(s) if s.is_empty() => Err("boş kısayol".into()),
        Ok(s) if s.len() > 2 => Err("en fazla iki tuşlu akor".into()),
        other => other,
    }
}

/// Outlook masaüstü varsayılanları.
const DEFAULTS: &[(ShortcutContext, &str, ShortcutAction)] = {
    use ShortcutAction as A;
    use ShortcutContext as C;
    &[
        (C::Global, "Ctrl+N", A::NewMessage),
        (C::Global, "Ctrl+Shift+A", A::NewAppointment),
        (C::Global, "F9", A::SyncNow),
        (C::Global, "Ctrl+E", A::FocusSearch),
        (C::Global, "F3", A::FocusSearch),
        (C::Global, "Ctrl+1", A::GoMail),
        (C::Global, "Ctrl+2", A::GoCalendar),
        (C::Global, "Ctrl+3", A::GoContacts),
        (C::Global, "Ctrl+4", A::GoTasks),
        (C::Global, "G I", A::GoInbox),
        (C::MessageList, "Ctrl+R", A::Reply),
        (C::MessageList, "Ctrl+Shift+R", A::ReplyAll),
        (C::MessageList, "Ctrl+F", A::Forward),
        (C::MessageList, "Delete", A::Delete),
        (C::MessageList, "Ctrl+D", A::Delete),
        (C::MessageList, "Ctrl+Q", A::MarkRead),
        (C::MessageList, "Ctrl+U", A::MarkUnread),
        (C::MessageList, "Insert", A::ToggleFlag),
        (C::MessageList, "Down", A::NextItem),
        (C::MessageList, "Up", A::PreviousItem),
        (C::MessageList, "Enter", A::OpenItem),
        (C::Reader, "Ctrl+R", A::Reply),
        (C::Reader, "Ctrl+Shift+R", A::ReplyAll),
        (C::Reader, "Ctrl+F", A::Forward),
        (C::Reader, "Delete", A::Delete),
        (C::Reader, "Ctrl+.", A::NextItem),
        (C::Reader, "Ctrl+,", A::PreviousItem),
        (C::Calendar, "Alt+H", A::Today),
        (C::Calendar, "Ctrl+N", A::NewAppointment),
        (C::Compose, "Ctrl+Enter", A::Send),
        (C::Compose, "Alt+S", A::Send),
    ]
};

/// Kısayol motoru (akor durumunu tutar).
#[derive(Debug, Clone, Default)]
pub struct ShortcutEngine {
    bindings: HashMap<(ShortcutContext, Sequence), ShortcutAction>,
    pending: Option<(ShortcutContext, KeyStroke, i64)>,
}

impl ShortcutEngine {
    /// Outlook varsayılanlarıyla motor.
    #[must_use]
    pub fn with_defaults() -> Self {
        let mut engine = Self::default();
        for (context, keys, action) in DEFAULTS {
            if let Ok(sequence) = parse_sequence(keys) {
                engine.bindings.insert((*context, sequence), *action);
            }
        }
        engine
    }

    /// Kullanıcı eşlemesi ekler/değiştirir. Aynı bağlamda tuş başka eyleme
    /// bağlıysa reddedilir; önce [`Self::unbind`] gerekir.
    ///
    /// # Errors
    /// Tuş çözülemezse veya çakışma varsa.
    pub fn bind(&mut self, context: ShortcutContext, keys: &str, action: ShortcutAction) -> Result<(), String> {
        let sequence = parse_sequence(keys)?;
        // Tek tuş başka bir akorun ilk tuşuysa akor hiç tamamlanamaz.
        let first = sequence.first().cloned();
        let shadows = self.bindings.keys().any(|(c, s)| {
            (*c == context || *c == ShortcutContext::Global || context == ShortcutContext::Global)
                && s.len() != sequence.len()
                && s.first() == first.as_ref()
        });
        if shadows {
            return Err(format!("{keys}: başka bir akorla çakışıyor"));
        }
        match self.bindings.get(&(context, sequence.clone())) {
            Some(existing) if *existing != action => Err(format!("{keys}: zaten {existing:?} eylemine bağlı")),
            _ => {
                self.bindings.insert((context, sequence), action);
                Ok(())
            }
        }
    }

    /// Eşlemeyi kaldırır.
    ///
    /// # Errors
    /// Tuş çözülemezse.
    pub fn unbind(&mut self, context: ShortcutContext, keys: &str) -> Result<bool, String> {
        Ok(self.bindings.remove(&(context, parse_sequence(keys)?)).is_some())
    }

    /// Tuş basımını işler. Akorun ilk tuşuysa `None` döner ve ikinciyi bekler.
    pub fn press(&mut self, context: ShortcutContext, chord: &str, now_ms: i64) -> Option<ShortcutAction> {
        let stroke = KeyStroke::parse(chord).ok()?;
        if let Some((pending_context, first, at)) = self.pending.take()
            && pending_context == context
            && now_ms.saturating_sub(at) <= CHORD_TIMEOUT_MS
            && let Some(action) = self.lookup(context, &[first, stroke.clone()])
        {
            return Some(action);
        }
        if let Some(action) = self.lookup(context, std::slice::from_ref(&stroke)) {
            return Some(action);
        }
        let starts_chord = self
            .bindings
            .keys()
            .any(|(c, s)| (*c == context || *c == ShortcutContext::Global) && s.len() == 2 && s.first() == Some(&stroke));
        if starts_chord {
            self.pending = Some((context, stroke, now_ms));
        }
        None
    }

    fn lookup(&self, context: ShortcutContext, sequence: &[KeyStroke]) -> Option<ShortcutAction> {
        let sequence = sequence.to_vec();
        self.bindings
            .get(&(context, sequence.clone()))
            .or_else(|| self.bindings.get(&(ShortcutContext::Global, sequence)))
            .copied()
    }

    /// UI'daki yardım/ayar ekranı için tüm eşlemeler (bağlam, tuş, eylem).
    #[must_use]
    pub fn bindings(&self) -> Vec<(ShortcutContext, String, ShortcutAction)> {
        let mut out: Vec<(ShortcutContext, String, ShortcutAction)> = self
            .bindings
            .iter()
            .map(|((context, sequence), action)| {
                let keys: Vec<String> = sequence.iter().map(ToString::to_string).collect();
                (*context, keys.join(" "), *action)
            })
            .collect();
        out.sort_by(|a, b| format!("{:?}{}", a.0, a.1).cmp(&format!("{:?}{}", b.0, b.1)));
        out
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::ShortcutAction as A;
    use super::ShortcutContext as C;
    use super::*;

    #[test]
    fn context_then_global_and_normalization() {
        let mut engine = ShortcutEngine::with_defaults();
        assert_eq!(engine.press(C::MessageList, "shift+ctrl+r", 0), Some(A::ReplyAll));
        assert_eq!(engine.press(C::MessageList, "Ctrl+N", 0), Some(A::NewMessage), "genel eşleme");
        assert_eq!(engine.press(C::Calendar, "Ctrl+N", 0), Some(A::NewAppointment), "bağlam önce gelir");
        assert_eq!(engine.press(C::MessageList, "Del", 0), Some(A::Delete));
        assert_eq!(engine.press(C::Compose, "Delete", 0), None);
        assert_eq!(KeyStroke::parse("shift+ctrl+r").unwrap().to_string(), "Ctrl+Shift+R");
        assert!(KeyStroke::parse("Hyper+X").is_err());
    }

    #[test]
    fn chords_complete_within_timeout() {
        let mut engine = ShortcutEngine::with_defaults();
        assert_eq!(engine.press(C::MessageList, "G", 0), None);
        assert_eq!(engine.press(C::MessageList, "I", 500), Some(A::GoInbox));
        assert_eq!(engine.press(C::MessageList, "G", 1_000), None);
        assert_eq!(engine.press(C::MessageList, "I", 1_000 + CHORD_TIMEOUT_MS + 1), None, "zaman aşımı");
    }

    #[test]
    fn conflicts_are_rejected() {
        let mut engine = ShortcutEngine::with_defaults();
        assert!(engine.bind(C::MessageList, "Ctrl+R", A::Forward).is_err());
        assert!(engine.bind(C::Global, "G", A::GoMail).is_err(), "G akorun ilk tuşu");
        assert!(engine.unbind(C::MessageList, "Ctrl+R").unwrap());
        engine.bind(C::MessageList, "Ctrl+R", A::Forward).unwrap();
        assert_eq!(engine.press(C::MessageList, "Ctrl+R", 0), Some(A::Forward));
        assert!(engine.bindings().iter().any(|(c, k, a)| *c == C::Global && k == "G I" && *a == A::GoInbox));
    }
}
