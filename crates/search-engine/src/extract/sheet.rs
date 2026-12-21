//! Hesap tabloları: XLSX (hücre akışıyla), XLS ve ODS (sayfa aralığıyla).

use super::{ExtractFormat, ExtractLimits, ExtractOutcome, TextSink};
use calamine::{DataRef, Ods, Reader, Xls, Xlsx};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

/// Okunacak en fazla sayfa.
const MAX_SHEETS: usize = 256;

pub(super) fn extract(path: &Path, format: ExtractFormat, limits: &ExtractLimits) -> ExtractOutcome {
    let result = match format {
        ExtractFormat::Xlsx => xlsx(path, limits),
        ExtractFormat::Xls => ranged::<Xls<_>>(path, limits),
        _ => ranged::<Ods<_>>(path, limits),
    };
    match result {
        Ok(text) => ExtractOutcome::Text(text),
        Err(e) => ExtractOutcome::Failed(e),
    }
}

fn open(path: &Path) -> Result<BufReader<File>, String> {
    File::open(path).map(BufReader::new).map_err(|e| e.to_string())
}

/// XLSX: hücreler tek tek okunur; dev sayfa belleğe alınmaz.
fn xlsx(path: &Path, limits: &ExtractLimits) -> Result<String, String> {
    let mut book: Xlsx<_> = Xlsx::new(open(path)?).map_err(|e| format!("xlsx: {e}"))?;
    let names: Vec<String> = book.sheet_names().into_iter().take(MAX_SHEETS).collect();
    let mut sink = TextSink::new(limits.max_output_bytes);
    for name in names {
        if sink.full() {
            break;
        }
        sink.push(&name);
        sink.separator('\n');
        let mut cells = book.worksheet_cells_reader(&name).map_err(|e| format!("xlsx {name}: {e}"))?;
        let mut row = None;
        while let Some(cell) = cells.next_cell().map_err(|e| format!("xlsx {name}: {e}"))? {
            if sink.full() {
                break;
            }
            let (r, _) = cell.get_position();
            if row.is_some_and(|prev| prev != r) {
                sink.separator('\n');
            }
            row = Some(r);
            if let Some(text) = data_ref_text(cell.get_value()) {
                sink.separator(' ');
                sink.push(&text);
            }
        }
        sink.separator('\n');
    }
    Ok(sink.finish().trim().to_owned())
}

fn data_ref_text(value: &DataRef<'_>) -> Option<String> {
    match value {
        DataRef::String(s) => Some(s.clone()),
        DataRef::SharedString(s) => Some((*s).to_owned()),
        DataRef::Int(i) => Some(i.to_string()),
        DataRef::Float(f) => Some(f.to_string()),
        DataRef::Bool(b) => Some(b.to_string()),
        DataRef::DateTimeIso(s) | DataRef::DurationIso(s) => Some(s.clone()),
        _ => None,
    }
}

/// XLS/ODS: calamine yalnız sayfa aralığı sunar (girdi zaten sınırlıdır).
fn ranged<R>(path: &Path, limits: &ExtractLimits) -> Result<String, String>
where
    R: Reader<BufReader<File>>,
    R::Error: std::fmt::Display,
{
    let mut book = R::new(open(path)?).map_err(|e| format!("tablo: {e}"))?;
    let names: Vec<String> = book.sheet_names().into_iter().take(MAX_SHEETS).collect();
    let mut sink = TextSink::new(limits.max_output_bytes);
    for name in names {
        if sink.full() {
            break;
        }
        let range = book.worksheet_range(&name).map_err(|e| format!("tablo {name}: {e}"))?;
        sink.push(&name);
        sink.separator('\n');
        for row in range.rows() {
            if sink.full() {
                break;
            }
            for cell in row {
                let text = cell.to_string();
                if !text.is_empty() {
                    sink.separator(' ');
                    sink.push(&text);
                }
            }
            sink.separator('\n');
        }
    }
    Ok(sink.finish().trim().to_owned())
}
