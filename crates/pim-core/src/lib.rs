//! # pim-core
//!
//! Takvim, kişiler, görevler ve notlar iş mantığı.
//!
//! - [`contentline`]: iCalendar/vCard ortak satır sözdizimi.
//! - [`timezone`]: IANA/Windows saat dilimi çözümleme, yaz saati kuralları.
//! - [`ical`]: RFC 5545 `.ics` içe/dışa aktarım.
//! - [`vcard`]: RFC 6350 `.vcf` içe/dışa aktarım (Outlook vCard 2.1 dahil).
//! - [`calendar`]: RRULE/RDATE/EXDATE açılımı, istisnalar, oluşum önbelleği, `.ics` aktarımı.
//! - [`itip`]: iTIP/iMIP davet, iptal ve yanıt işleme; Kabul/Red/Belirsiz.
//! - [`freebusy`]: dolu dönem birleştirme, ortak boş zaman, `VFREEBUSY`.
//! - [`tasks`]: görevler, e-postadan tek tıkla görev, tekrarlayan görev, `VTODO`.
//! - [`contacts`]: `.vcf` içe/dışa aktarım, fotoğraflar, adresten kişi.
//! - [`groups`]: kişi grupları (dağıtım listeleri), alıcılara açma.
//! - [`notes`]: düz/Markdown/HTML notlar, hızlı not.
//! - [`reminders`]: hatırlatıcı zamanlaması ve arka plan daemon'u.
//! - [`migration`]: PST/OST içe aktarma (sürdürülebilir), `.mbox`/`.eml` dışa aktarma.
//! - [`store`]: okuma havuzu sorguları (yazmalar tek yazıcı aktörden).

pub mod calendar;
pub mod contacts;
pub mod contentline;
pub mod follow_up;
pub mod freebusy;
pub mod groups;
pub mod ical;
pub mod itip;
pub mod migration;
pub mod notes;
pub mod reminders;
pub mod store;
pub mod tasks;
pub mod timezone;
pub mod vcard;
