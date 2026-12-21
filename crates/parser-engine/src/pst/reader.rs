//! `outlook-pst` (microsoft/outlook-pst-rs) üzerinden PST okuyucu.
//!
//! `outlook-pst` `Rc` tabanlıdır (`Send` değil); bu yüzden tüm okuma özel bir
//! iş parçacığında yapılır ve öğeler sınırlı bir kanalla (geri basınçlı)
//! asenkron tarafa aktarılır. Bellekte aynı anda yalnızca birkaç öğe bulunur.
//! Bozuk bir klasör veya öğe tüm aktarımı durdurmaz; uyarı olarak bildirilir.

use super::props::{NamedId, PS_MAPI, PS_PUBLIC_STRINGS, PropBag, PropSet, PropValue, decode_codepage, filetime_to_unix_ms};
use super::{PstAttachment, PstAttachmentData, PstEvent, PstFolderInfo, PstItem, PstReadOptions, PstStoreInfo, PstSummary};
use rustlook_core::{DomainError, DomainResult};
use outlook_pst::ltp::prop_context::PropertyValue;
use outlook_pst::ltp::table_context::TableContext;
use outlook_pst::messaging::attachment::{AnsiAttachment, Attachment, AttachmentData, UnicodeAttachment};
use outlook_pst::messaging::folder::Folder;
use outlook_pst::messaging::message::{AnsiMessage, Message, UnicodeMessage};
use outlook_pst::messaging::named_prop::{NamedPropertyGuid, NamedPropertyId, NamedPropertyMap};
use outlook_pst::messaging::store::{AnsiStore, Store, UnicodeStore};
use outlook_pst::ndb::node_id::NodeId;
use outlook_pst::{AnsiPstFile, UnicodePstFile};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use tokio::sync::mpsc;

/// Kanaldaki en fazla bekleyen olay (bellek sınırı).
const CHANNEL_DEPTH: usize = 4;
/// En derin klasör ağacı.
const MAX_DEPTH: usize = 64;

/// PST dosyasını arka plan iş parçacığında okumaya başlar. Olaylar
/// sırayla gelir: `Store`, sonra her klasör için `Folder` ve ardından o
/// klasörün öğeleri. Alıcı bırakılırsa okuma durur.
#[must_use]
pub fn read_pst(path: PathBuf, options: PstReadOptions) -> (mpsc::Receiver<PstEvent>, std::thread::JoinHandle<DomainResult<PstSummary>>) {
    let (tx, rx) = mpsc::channel(CHANNEL_DEPTH);
    let handle = std::thread::Builder::new()
        .name("pst-reader".into())
        .spawn(move || {
            let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&path, &options, &tx)));
            match caught {
                Ok(result) => result,
                Err(_) => Err(DomainError::Validation("PST okuyucu beklenmedik biçimde durdu (bozuk dosya)".into())),
            }
        });
    let handle = match handle {
        Ok(handle) => handle,
        Err(e) => {
            let message = format!("PST okuyucu başlatılamadı: {e}");
            std::thread::spawn(move || Err(DomainError::Validation(message)))
        }
    };
    (rx, handle)
}

fn io_err(context: &'static str) -> impl Fn(std::io::Error) -> DomainError {
    move |e| DomainError::Validation(format!("{context}: {e}"))
}

/// Dosya başlığındaki istemci imzası ([MS-PST] 2.2.2.6 `wMagicClient`).
fn check_magic(path: &std::path::Path) -> DomainResult<()> {
    use std::io::Read;
    let mut header = [0_u8; 10];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut header))
        .map_err(|e| DomainError::Validation(format!("dosya okunamadı: {e}")))?;
    match header {
        [b'!', b'B', b'D', b'N', _, _, _, _, b'S', b'M'] => Ok(()),
        [b'!', b'B', b'D', b'N', _, _, _, _, b'S', b'O'] => Err(DomainError::Validation(
            "bu bir OST (çevrimdışı Exchange önbelleği) dosyası; OST biçimi desteklenmiyor. Hesabı doğrudan \
             (Exchange/Graph) ekleyin ya da Outlook'ta Dosya > Aç ve Dışa Aktar > İçeri/Dışarı Aktar ile PST'ye aktarın"
                .into(),
        )),
        [b'!', b'B', b'D', b'N', ..] => Err(DomainError::Validation("desteklenmeyen Outlook veri dosyası türü (PAB?)".into())),
        _ => Err(DomainError::Validation("dosya bir Outlook veri dosyası (.pst) değil".into())),
    }
}

fn run(path: &std::path::Path, options: &PstReadOptions, tx: &mpsc::Sender<PstEvent>) -> DomainResult<PstSummary> {
    check_magic(path)?;
    if let Ok(file) = UnicodePstFile::open(path) {
        let store = UnicodeStore::read(Rc::new(file)).map_err(io_err("PST deposu okunamadı"))?;
        return Walker::new(store, options, tx, true, open_unicode_message).walk();
    }
    let file = AnsiPstFile::open(path).map_err(|e| {
        DomainError::Validation(format!("PST/OST dosyası açılamadı (desteklenmeyen biçim veya bozuk dosya): {e}"))
    })?;
    let store = AnsiStore::read(Rc::new(file)).map_err(io_err("PST deposu okunamadı"))?;
    Walker::new(store, options, tx, false, open_ansi_message).walk()
}

/// Açılmış ileti, okunabilen ekleri ve okunamayan ekler için uyarılar.
type OpenedMessage = (Rc<dyn Message>, Vec<Rc<dyn Attachment>>, Vec<String>);

fn open_unicode_message(store: &Rc<UnicodeStore>, node: u32) -> std::io::Result<OpenedMessage> {
    let entry = store.properties().make_entry_id(NodeId::from(node))?;
    let message = UnicodeMessage::read(store.clone(), &entry, None)?;
    let mut attachments: Vec<Rc<dyn Attachment>> = Vec::new();
    let mut warnings = Vec::new();
    if let Some(table) = message.attachment_table() {
        for row in table.rows_matrix() {
            match UnicodeAttachment::read(message.clone(), NodeId::from(u32::from(row.id())), None) {
                Ok(attachment) => attachments.push(attachment),
                Err(e) => warnings.push(format!("öğe {node:#x}: bir ek okunamadı ({e})")),
            }
        }
    }
    Ok((message, attachments, warnings))
}

fn open_ansi_message(store: &Rc<AnsiStore>, node: u32) -> std::io::Result<OpenedMessage> {
    let entry = store.properties().make_entry_id(NodeId::from(node))?;
    let message = AnsiMessage::read(store.clone(), &entry, None)?;
    let mut attachments: Vec<Rc<dyn Attachment>> = Vec::new();
    let mut warnings = Vec::new();
    if let Some(table) = message.attachment_table() {
        for row in table.rows_matrix() {
            match AnsiAttachment::read(message.clone(), NodeId::from(u32::from(row.id())), None) {
                Ok(attachment) => attachments.push(attachment),
                Err(e) => warnings.push(format!("öğe {node:#x}: bir ek okunamadı ({e})")),
            }
        }
    }
    Ok((message, attachments, warnings))
}

struct Walker<'a, S: Store + 'static> {
    store: Rc<S>,
    options: &'a PstReadOptions,
    tx: &'a mpsc::Sender<PstEvent>,
    named: HashMap<u16, (PropSet, NamedId)>,
    open_message: fn(&Rc<S>, u32) -> std::io::Result<OpenedMessage>,
    summary: PstSummary,
}

impl<'a, S: Store + 'static> Walker<'a, S> {
    fn new(
        store: Rc<S>,
        options: &'a PstReadOptions,
        tx: &'a mpsc::Sender<PstEvent>,
        unicode: bool,
        open_message: fn(&Rc<S>, u32) -> std::io::Result<OpenedMessage>,
    ) -> Self {
        let named = match store.named_property_map() {
            Ok(map) => named_table(map.as_ref()),
            Err(e) => {
                tracing::warn!(error = %e, "adlandırılmış özellik haritası okunamadı");
                HashMap::new()
            }
        };
        Self { store, options, tx, named, open_message, summary: PstSummary { unicode, ..PstSummary::default() } }
    }

    fn send(&self, event: PstEvent) -> DomainResult<()> {
        self.tx.blocking_send(event).map_err(|_| DomainError::Validation("PST okuma iptal edildi".into()))
    }

    fn warn(&mut self, message: String) -> DomainResult<()> {
        self.summary.warnings += 1;
        self.send(PstEvent::Warning(message))
    }

    fn walk(mut self) -> DomainResult<PstSummary> {
        let properties = self.store.properties();
        let display_name = properties.display_name().unwrap_or_else(|_| "Outlook Veri Dosyası".into());
        let fingerprint = properties.record_key().map(|k| hex_lower(k.record_key())).map_err(io_err("PST kimliği okunamadı"))?;
        let root_entry = properties.ipm_sub_tree_entry_id().map_err(io_err("PST kök klasörü bulunamadı"))?;
        self.send(PstEvent::Store(PstStoreInfo { display_name, fingerprint, unicode: self.summary.unicode }))?;
        let root = self.store.open_folder(&root_entry).map_err(io_err("PST kök klasörü açılamadı"))?;
        let root_node = u32::from(root.properties().node_id());
        self.walk_children(root.as_ref(), root_node, 0)?;
        Ok(self.summary)
    }

    fn walk_children(&mut self, folder: &dyn Folder, parent: u32, depth: usize) -> DomainResult<()> {
        if depth >= MAX_DEPTH {
            return self.warn("klasör ağacı çok derin; alt klasörler atlandı".into());
        }
        let Some(table) = folder.hierarchy_table() else { return Ok(()) };
        let nodes: Vec<u32> = table.rows_matrix().map(|row| u32::from(row.id())).collect();
        for node in nodes {
            let opened = self.store.properties().make_entry_id(NodeId::from(node)).and_then(|entry| self.store.open_folder(&entry));
            let child = match opened {
                Ok(child) => child,
                Err(e) => {
                    self.warn(format!("klasör {node:#x} açılamadı: {e}"))?;
                    continue;
                }
            };
            let props = convert_bag(child.properties().iter(), &self.named, self.options.ansi_codepage);
            let name = child.properties().display_name().unwrap_or_else(|_| format!("Klasör {node:#x}"));
            let info = PstFolderInfo {
                key: node,
                parent: (depth > 0).then_some(parent),
                name,
                container_class: props.text(0x3613).map(str::to_owned),
                item_count: child.properties().content_count().ok().and_then(|c| u32::try_from(c).ok()).unwrap_or(0),
            };
            self.summary.folders += 1;
            self.send(PstEvent::Folder(info))?;
            self.walk_items(child.as_ref(), node)?;
            self.walk_children(child.as_ref(), node, depth + 1)?;
        }
        Ok(())
    }

    fn walk_items(&mut self, folder: &dyn Folder, folder_key: u32) -> DomainResult<()> {
        let Some(table) = folder.contents_table() else { return Ok(()) };
        // İçerik tablosu satırları, iletisi açılamayan öğeler için yedek
        // (konu, sınıf, tarihler, gönderen) olarak tutulur.
        let rows = table_rows(table.as_ref(), &self.named, self.options.ansi_codepage);
        for (node, row) in rows {
            match (self.open_message)(&self.store, node) {
                Ok((message, attachments, warnings)) => {
                    for warning in warnings {
                        self.warn(warning)?;
                    }
                    let item = self.convert_item(folder_key, node, message.as_ref(), &attachments, 0);
                    self.summary.items += 1;
                    self.send(PstEvent::Item(Box::new(item)))?;
                }
                Err(e) => match row {
                    Some(props) if props.text(0x001A).is_some() => {
                        self.warn(format!("öğe {node:#x} tam okunamadı ({e}); içerik tablosundaki özet alındı"))?;
                        self.summary.items += 1;
                        let item = PstItem { folder: folder_key, key: node, props, recipients: Vec::new(), attachments: Vec::new() };
                        self.send(PstEvent::Item(Box::new(item)))?;
                    }
                    _ => self.warn(format!("öğe {node:#x} okunamadı: {e}"))?,
                },
            }
        }
        Ok(())
    }

    fn convert_item(&mut self, folder: u32, key: u32, message: &dyn Message, attachments: &[Rc<dyn Attachment>], depth: u8) -> PstItem {
        let codepage = message_codepage(message.properties().iter(), self.options.ansi_codepage);
        let props = convert_bag(message.properties().iter(), &self.named, codepage);
        let recipients = message.recipient_table().map(|t| table_bags(t.as_ref(), &self.named, codepage)).unwrap_or_default();
        let mut converted = Vec::with_capacity(attachments.len());
        for attachment in attachments {
            let attachment_props = convert_bag(attachment.properties().iter(), &self.named, codepage);
            let data = match attachment.data() {
                Some(AttachmentData::Binary(binary)) => {
                    if binary.buffer().len() > self.options.max_attachment_bytes {
                        self.summary.warnings += 1;
                        PstAttachmentData::TooLarge(binary.buffer().len() as u64)
                    } else {
                        PstAttachmentData::Bytes(binary.buffer().to_vec())
                    }
                }
                Some(AttachmentData::Message(inner)) if depth < 3 => {
                    // Gömülü iletinin kendi ekleri `outlook-pst`'in somut türleri
                    // gerektirdiği için okunamaz; özellik ve alıcılar alınır.
                    PstAttachmentData::Embedded(Box::new(self.convert_item(folder, key, inner.as_ref(), &[], depth + 1)))
                }
                _ => PstAttachmentData::None,
            };
            converted.push(PstAttachment { props: attachment_props, data });
        }
        PstItem { folder, key, props, recipients, attachments: converted }
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn message_codepage<'p>(props: impl Iterator<Item = (&'p u16, &'p PropertyValue)>, default: u16) -> u16 {
    let mut internet = None;
    let mut message = None;
    for (tag, value) in props {
        if let PropertyValue::Integer32(cp) = value {
            match *tag {
                0x3FFD => message = u16::try_from(*cp).ok(),
                0x3FDE => internet = u16::try_from(*cp).ok(),
                _ => {}
            }
        }
    }
    message.or(internet).filter(|cp| *cp != 0 && *cp != 1200 && *cp != 65001).unwrap_or(default)
}

/// Adlandırılmış özellik haritası ([MS-PST] 2.4.7). GUID ve metin akışları
/// `outlook-pst`'in arama yardımcıları yerine burada sınır denetimiyle okunur
/// (crate GUID dizinini 3 kaydırmadan kullanıyor ve kesik akışta paniğe düşüyor).
fn named_table(map: &dyn NamedPropertyMap) -> HashMap<u16, (PropSet, NamedId)> {
    let mut out = HashMap::new();
    let properties = map.properties();
    let Ok(entries) = properties.stream_entry() else { return out };
    let guids: Vec<PropSet> = match properties.get(0x0002) {
        Some(PropertyValue::Binary(b)) => b
            .buffer()
            .as_chunks::<16>()
            .0
            .to_vec(),
        _ => Vec::new(),
    };
    let strings: &[u8] = match properties.get(0x0004) {
        Some(PropertyValue::Binary(b)) => b.buffer(),
        _ => &[],
    };
    for entry in entries {
        let set = match entry.guid() {
            NamedPropertyGuid::None => continue,
            NamedPropertyGuid::Mapi => PS_MAPI,
            NamedPropertyGuid::PublicStrings => PS_PUBLIC_STRINGS,
            NamedPropertyGuid::GuidIndex(index) => match guids.get(usize::from(index)) {
                Some(set) => *set,
                None => continue,
            },
        };
        let id = match entry.id() {
            NamedPropertyId::Number(lid) => NamedId::Lid(lid),
            NamedPropertyId::StringOffset(offset) => match name_at(strings, offset) {
                Some(name) => NamedId::Name(name),
                None => continue,
            },
        };
        out.insert(entry.prop_id(), (set, id));
    }
    out
}

/// Metin akışındaki kayıt: 4 bayt uzunluk + UTF-16LE.
fn name_at(strings: &[u8], offset: u32) -> Option<String> {
    let start = usize::try_from(offset).ok()?;
    let len_bytes = strings.get(start..start.checked_add(4)?)?;
    let len = usize::try_from(u32::from_le_bytes([*len_bytes.first()?, *len_bytes.get(1)?, *len_bytes.get(2)?, *len_bytes.get(3)?])).ok()?;
    let body = strings.get(start + 4..start.checked_add(4)?.checked_add(len)?)?;
    let units: Vec<u16> = body.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    Some(String::from_utf16_lossy(&units))
}

fn convert_bag<'p>(props: impl Iterator<Item = (&'p u16, &'p PropertyValue)>, named: &HashMap<u16, (PropSet, NamedId)>, codepage: u16) -> PropBag {
    let mut bag = PropBag::new();
    for (tag, value) in props {
        let Some(mut value) = convert_value(value, codepage) else { continue };
        if let PropValue::Text(text) = &mut value {
            strip_subject_marker(*tag, text);
        }
        if *tag >= 0x8000 {
            if let Some((set, id)) = named.get(tag) {
                bag.set_named(*set, id.clone(), value);
            }
        } else {
            bag.set(*tag, value);
        }
    }
    bag
}

/// Konu biçimli metinler (`PidTagSubject`, `PidTagNormalizedSubject` …) 0x01
/// ve önek uzunluğu karakteriyle başlayabilir ([MS-OXCMSG] 2.2.1.46); atılır.
fn strip_subject_marker(tag: u16, text: &mut String) {
    if matches!(tag, 0x0037 | 0x0E1D | 0x0070) && text.starts_with('\u{1}') {
        *text = text.chars().skip(2).collect();
    }
}

fn table_bags(table: &dyn TableContext, named: &HashMap<u16, (PropSet, NamedId)>, codepage: u16) -> Vec<PropBag> {
    table_rows(table, named, codepage).into_iter().filter_map(|(_, bag)| bag).collect()
}

/// Tablo satırları: (satır kimliği, okunabildiyse özellikleri).
fn table_rows(table: &dyn TableContext, named: &HashMap<u16, (PropSet, NamedId)>, codepage: u16) -> Vec<(u32, Option<PropBag>)> {
    let context = table.context();
    let mut out = Vec::new();
    for row in table.rows_matrix() {
        let id = u32::from(row.id());
        let Ok(values) = row.columns(context) else {
            out.push((id, None));
            continue;
        };
        let mut pairs: Vec<(u16, PropertyValue)> = Vec::new();
        for (column, value) in context.columns().iter().zip(values) {
            let Some(value) = value else { continue };
            if let Ok(value) = table.read_column(&value, column.prop_type()) {
                pairs.push((column.prop_id(), value));
            }
        }
        out.push((id, Some(convert_bag(pairs.iter().map(|(t, v)| (t, v)), named, codepage))));
    }
    out
}

fn convert_value(value: &PropertyValue, codepage: u16) -> Option<PropValue> {
    Some(match value {
        PropertyValue::Null | PropertyValue::ErrorCode(_) | PropertyValue::Object(_) => return None,
        PropertyValue::Integer16(v) => PropValue::Int(i64::from(*v)),
        PropertyValue::Integer32(v) => PropValue::Int(i64::from(*v)),
        PropertyValue::Integer64(v) | PropertyValue::Currency(v) => PropValue::Int(*v),
        PropertyValue::Floating32(v) => PropValue::Float(f64::from(*v)),
        PropertyValue::Floating64(v) | PropertyValue::FloatingTime(v) => PropValue::Float(*v),
        PropertyValue::Boolean(v) => PropValue::Bool(*v),
        PropertyValue::Time(v) => PropValue::Time(filetime_to_unix_ms(*v)?),
        PropertyValue::String8(v) => PropValue::Text(decode_codepage(v.buffer(), codepage)),
        PropertyValue::Unicode(v) => {
            let units = v.buffer();
            let units = units.strip_suffix(&[0]).unwrap_or(units);
            PropValue::Text(String::from_utf16_lossy(units))
        }
        PropertyValue::Binary(v) => PropValue::Binary(v.buffer().to_vec()),
        PropertyValue::Guid(g) => PropValue::Guid(super::props::guid(g.data1(), g.data2(), g.data3(), *g.data4())),
        PropertyValue::MultipleUnicode(list) => PropValue::TextList(
            list.iter().map(|v| String::from_utf16_lossy(v.buffer().strip_suffix(&[0]).unwrap_or(v.buffer()))).collect(),
        ),
        PropertyValue::MultipleString8(list) => PropValue::TextList(list.iter().map(|v| decode_codepage(v.buffer(), codepage)).collect()),
        PropertyValue::MultipleInteger32(list) => PropValue::IntList(list.iter().map(|v| i64::from(*v)).collect()),
        PropertyValue::MultipleInteger64(list) => PropValue::IntList(list.clone()),
        PropertyValue::MultipleBinary(list) => PropValue::BinaryList(list.iter().map(|v| v.buffer().to_vec()).collect()),
        _ => return None,
    })
}
