//! EWS SOAP yardımcıları: XML kaçışı, zarf, küçük yanıtlar için asgari DOM
//! ve yanıt sınıfı (`ResponseClass`/`ResponseCode`) denetimi.
//!
//! Büyük içerik (MIME) bu DOM'dan geçmez; bkz. [`super::mime`].

use rustlook_core::{DomainError, DomainResult};
use quick_xml::events::Event;
use quick_xml::reader::Reader;

/// Hedeflenen en düşük sunucu sürümü (`item:Flag` için Exchange 2013).
pub(crate) const SERVER_VERSION: &str = "Exchange2013_SP1";

const NS: &str = "xmlns:soap=\"http://schemas.xmlsoap.org/soap/envelope/\" \
xmlns:t=\"http://schemas.microsoft.com/exchange/services/2006/types\" \
xmlns:m=\"http://schemas.microsoft.com/exchange/services/2006/messages\"";

/// En fazla DOM boyutu (küçük yanıtlar).
pub(crate) const MAX_RESPONSE: usize = 16 * 1024 * 1024;

/// XML metni/özniteliği için kaçış.
pub(crate) fn escape(text: &str) -> String {
    quick_xml::escape::escape(text).into_owned()
}

/// Gövdeyi SOAP zarfına sarar.
pub(crate) fn envelope(body: &str) -> String {
    format!("{}{body}{}", envelope_head(), envelope_tail())
}

/// Zarfın başı (akışlı gövdeler için ayrı).
pub(crate) fn envelope_head() -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><soap:Envelope {NS}><soap:Header>\
         <t:RequestServerVersion Version=\"{SERVER_VERSION}\"/></soap:Header><soap:Body>"
    )
}

/// Zarfın sonu.
pub(crate) const fn envelope_tail() -> &'static str {
    "</soap:Body></soap:Envelope>"
}

/// Asgari XML öğesi (ön ekler atılmış yerel adlarla).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Element {
    pub(crate) name: String,
    pub(crate) attrs: Vec<(String, String)>,
    pub(crate) text: String,
    pub(crate) children: Vec<Element>,
}

impl Element {
    /// Öznitelik değeri.
    pub(crate) fn attr(&self, name: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    /// Adı verilen ilk doğrudan alt öğe.
    pub(crate) fn child(&self, name: &str) -> Option<&Element> {
        self.children.iter().find(|c| c.name == name)
    }

    /// Yol boyunca ilk eşleşen alt öğe.
    pub(crate) fn path(&self, names: &[&str]) -> Option<&Element> {
        names.iter().try_fold(self, |node, name| node.child(name))
    }

    /// Ağaçta adı verilen ilk öğe (derinlik öncelikli).
    pub(crate) fn find(&self, name: &str) -> Option<&Element> {
        if self.name == name {
            return Some(self);
        }
        self.children.iter().find_map(|c| c.find(name))
    }

    /// Alt öğenin metni.
    pub(crate) fn child_text(&self, name: &str) -> Option<&str> {
        self.child(name).map(|c| c.text.as_str())
    }
}

fn local(name: &str) -> String {
    name.rsplit_once(':').map_or(name, |(_, l)| l).to_owned()
}

/// Açılış etiketinden (ön eksiz adlı) öğe.
fn element_of(start: &quick_xml::events::BytesStart<'_>) -> DomainResult<Element> {
    let mut element = Element {
        name: local(start.name().as_ref()),
        ..Element::default()
    };
    for attr in start.attributes() {
        let attr = attr.map_err(xml_err)?;
        let value = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0).map_err(xml_err)?.into_owned();
        element.attrs.push((local(attr.key.as_ref()), value));
    }
    Ok(element)
}

fn xml_err(error: impl std::fmt::Display) -> DomainError {
    DomainError::Integrity(format!("EWS XML yanıtı bozuk: {error}"))
}

/// Küçük bir yanıtı DOM'a çevirir. DTD/varlık tanımı kabul edilmez (XXE yok).
pub(crate) fn parse(xml: &str) -> DomainResult<Element> {
    if xml.len() > MAX_RESPONSE {
        return Err(DomainError::Integrity("EWS yanıtı çok büyük".into()));
    }
    let mut reader = Reader::from_str(xml);
    // trim_text kullanılmaz: varlıkların (&amp; vb.) çevresindeki boşlukları da silerdi.
    let mut stack: Vec<Element> = vec![Element::default()];
    loop {
        match reader.read_event().map_err(xml_err)? {
            Event::Start(start) => stack.push(element_of(&start)?),
            Event::Empty(start) => {
                let element = element_of(&start)?;
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(element);
                }
            }
            Event::Text(text) => {
                if let Some(current) = stack.last_mut() {
                    current.text.push_str(&text.xml10_content());
                }
            }
            Event::CData(data) => {
                if let Some(current) = stack.last_mut() {
                    current.text.push_str(data.as_ref());
                }
            }
            Event::GeneralRef(reference) => {
                let resolved = match reference.resolve_char_ref().map_err(xml_err)? {
                    Some(ch) => ch.to_string(),
                    None => quick_xml::escape::resolve_xml_entity(&reference.xml10_content())
                        .ok_or_else(|| xml_err("bilinmeyen varlık"))?
                        .to_owned(),
                };
                if let Some(current) = stack.last_mut() {
                    current.text.push_str(&resolved);
                }
            }
            Event::End(_) => {
                let mut element = stack.pop().ok_or_else(|| xml_err("dengesiz etiket"))?;
                let trimmed = element.text.trim();
                if trimmed.len() != element.text.len() {
                    element.text = trimmed.to_owned();
                }
                stack
                    .last_mut()
                    .ok_or_else(|| xml_err("dengesiz etiket"))?
                    .children
                    .push(element);
            }
            Event::DocType(_) => return Err(DomainError::Integrity("EWS yanıtında DTD kabul edilmez".into())),
            Event::Eof => break,
            _ => {}
        }
    }
    let mut root = stack.pop().ok_or_else(|| xml_err("boş belge"))?;
    if !stack.is_empty() {
        return Err(xml_err("kapanmamış etiket"));
    }
    root.children.pop().ok_or_else(|| xml_err("kök öğe yok"))
}

/// `ResponseCode` değerini domain hatasına çevirir.
pub(crate) fn code_to_error(code: &str, message: &str) -> DomainError {
    let text = format!("EWS {code}: {message}");
    match code {
        "ErrorInvalidSyncStateData" | "ErrorSyncStateNotFound" | "ErrorIrresolvableConflict" | "ErrorChangeKeyRequiredForWriteOperations" => {
            DomainError::Conflict(text)
        }
        "ErrorItemNotFound" | "ErrorFolderNotFound" => DomainError::NotFound {
            entity: "ews",
            id: message.to_owned(),
        },
        "ErrorServerBusy" | "ErrorTimeoutExpired" | "ErrorInternalServerTransientError" | "ErrorMailboxMoveInProgress"
        | "ErrorConnectionFailed" => DomainError::Network(text),
        "ErrorAccessDenied" | "ErrorInvalidLicense" | "ErrorNonExistentMailbox" => DomainError::AuthRequired(text),
        _ => DomainError::Validation(text),
    }
}

/// Yanıt içindeki ilk `*ResponseMessage` öğesini denetler ve döndürür.
pub(crate) fn response_message(root: &Element) -> DomainResult<&Element> {
    if let Some(fault) = root.find("Fault") {
        let code = fault.find("ResponseCode").map_or("", |e| e.text.as_str());
        let message = fault.child_text("faultstring").unwrap_or_default();
        return Err(code_to_error(if code.is_empty() { "SoapFault" } else { code }, message));
    }
    let messages = root
        .find("ResponseMessages")
        .ok_or_else(|| xml_err("ResponseMessages yok"))?;
    let message = messages.children.first().ok_or_else(|| xml_err("yanıt iletisi yok"))?;
    if message.attr("ResponseClass") == Some("Error") {
        let code = message.child_text("ResponseCode").unwrap_or("ErrorUnknown");
        let text = message.child_text("MessageText").unwrap_or_default();
        return Err(code_to_error(code, text));
    }
    Ok(message)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

    use super::*;

    #[test]
    fn parses_prefixed_xml_with_entities_and_rejects_dtd() {
        let root = parse(
            "<s:Envelope xmlns:s=\"x\"><s:Body><m:R a=\"1 &amp; 2\"><t:Name>A &lt;B&gt; &#231;</t:Name><t:E Id=\"x\"/></m:R></s:Body></s:Envelope>",
        )
        .unwrap();
        let r = root.path(&["Body", "R"]).unwrap();
        assert_eq!(r.attr("a"), Some("1 & 2"));
        assert_eq!(r.child_text("Name"), Some("A <B> ç"));
        assert_eq!(r.child("E").unwrap().attr("Id"), Some("x"));
        assert!(parse("<!DOCTYPE x [<!ENTITY e SYSTEM \"file:///etc/passwd\">]><x>&e;</x>").is_err());
    }

    #[test]
    fn error_responses_are_classified() {
        let xml = "<Envelope><Body><R><ResponseMessages><M ResponseClass=\"Error\"><MessageText>eski</MessageText>\
                   <ResponseCode>ErrorInvalidSyncStateData</ResponseCode></M></ResponseMessages></R></Body></Envelope>";
        assert!(matches!(response_message(&parse(xml).unwrap()), Err(DomainError::Conflict(_))));
        assert!(matches!(code_to_error("ErrorServerBusy", ""), DomainError::Network(_)));
        assert_eq!(escape("a<b&\"c\""), "a&lt;b&amp;&quot;c&quot;");
    }
}
