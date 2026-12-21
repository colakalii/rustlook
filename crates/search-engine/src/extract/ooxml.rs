//! ZIP içindeki XML belgeleri: DOCX, PPTX, ODT/ODP.

use super::{ExtractFormat, ExtractLimits, ExtractOutcome, TextSink};
use quick_xml::Reader;
use quick_xml::events::Event;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

/// PPTX'te okunacak en fazla slayt.
const MAX_SLIDES: usize = 1000;

pub(super) fn extract(path: &Path, format: ExtractFormat, limits: &ExtractLimits) -> ExtractOutcome {
    match run(path, format, limits) {
        Ok(text) => ExtractOutcome::Text(text),
        Err(e) => ExtractOutcome::Failed(e),
    }
}

fn run(path: &Path, format: ExtractFormat, limits: &ExtractLimits) -> Result<String, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut zip = zip::ZipArchive::new(BufReader::new(file)).map_err(|e| format!("zip: {e}"))?;
    let entries: Vec<String> = match format {
        ExtractFormat::Docx => vec!["word/document.xml".into()],
        ExtractFormat::OpenDocument => vec!["content.xml".into()],
        _ => {
            let mut slides: Vec<(u32, String)> = zip
                .file_names()
                .filter_map(|name| {
                    let name = name.ok()?;
                    let number = name.strip_prefix("ppt/slides/slide")?.strip_suffix(".xml")?.parse().ok()?;
                    Some((number, name.into_owned()))
                })
                .collect();
            slides.sort();
            slides.into_iter().take(MAX_SLIDES).map(|(_, name)| name).collect()
        }
    };
    if entries.is_empty() {
        return Err("belge gövdesi bulunamadı".into());
    }
    let mut sink = TextSink::new(limits.max_output_bytes);
    for name in entries {
        if sink.full() {
            break;
        }
        let entry = zip.by_name(&name).map_err(|e| format!("{name}: {e}"))?;
        xml_text(BufReader::new(entry.take(limits.max_entry_bytes)), &mut sink)?;
        sink.separator('\n');
    }
    Ok(sink.finish().trim().to_owned())
}

/// XML metin düğümlerini toplar; paragraf/hücre/satır sonlarında ayırıcı ekler.
fn xml_text<R: std::io::BufRead>(input: R, sink: &mut TextSink) -> Result<(), String> {
    let mut reader = Reader::from_reader(input);
    let mut buf = Vec::new();
    loop {
        if sink.full() {
            return Ok(());
        }
        match reader.read_event_into(&mut buf) {
            Ok(Event::Text(t)) => sink.push(&t.xml10_content()),
            Ok(Event::CData(t)) => sink.push(&t.xml10_content()),
            Ok(Event::GeneralRef(r)) => match r.resolve_char_ref() {
                Ok(Some(c)) => sink.push(c.encode_utf8(&mut [0; 4])),
                _ => sink.push(match r.into_inner().as_ref() {
                    "amp" => "&",
                    "lt" => "<",
                    "gt" => ">",
                    "quot" => "\"",
                    "apos" => "'",
                    _ => "",
                }),
            },
            Ok(Event::End(e)) => {
                if matches!(e.local_name().as_ref(), "p" | "h" | "tc" | "tr" | "table-cell" | "br") {
                    sink.separator(' ');
                }
            }
            Ok(Event::Empty(e)) => {
                if matches!(e.local_name().as_ref(), "tab" | "br" | "s" | "line-break" | "cr") {
                    sink.separator(' ');
                }
            }
            Ok(Event::Eof) => return Ok(()),
            Ok(_) => {}
            Err(e) => return Err(format!("xml: {e}")),
        }
        buf.clear();
    }
}
