use super::*;
use std::io::{Cursor, Write};
use zip::write::SimpleFileOptions;

fn reader(bytes: Vec<u8>) -> BoxedAsyncRead {
    Box::pin(Cursor::new(bytes))
}

fn zip_of(entries: &[(&str, &str)]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, body) in entries {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(body.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

async fn run(bytes: Vec<u8>, format: ExtractFormat) -> ExtractOutcome {
    extract_text(reader(bytes), format, &ExtractLimits::default()).await.unwrap()
}

fn text(outcome: ExtractOutcome) -> String {
    match outcome {
        ExtractOutcome::Text(t) => t,
        other => panic!("metin bekleniyordu: {other:?}"),
    }
}

#[test]
fn detects_by_mime_then_extension() {
    assert_eq!(detect("application/pdf", None), Some(ExtractFormat::Pdf));
    assert_eq!(detect("application/octet-stream", Some("Rapor.DOCX")), Some(ExtractFormat::Docx));
    assert_eq!(detect("text/plain; charset=utf-8", None), Some(ExtractFormat::PlainText));
    assert_eq!(detect("text/html", Some("a.txt")), Some(ExtractFormat::Html));
    assert_eq!(detect("image/png", Some("resim.png")), None);
    assert_eq!(detect("application/octet-stream", None), None);
}

#[tokio::test]
async fn docx_paragraphs_tables_and_entities() {
    let xml = r#"<?xml version="1.0"?><w:document xmlns:w="w"><w:body>
        <w:p><w:r><w:t>Sözleşme</w:t></w:r><w:r><w:tab/><w:t>Madde&#160;1 &amp; 2</w:t></w:r></w:p>
        <w:tbl><w:tr><w:tc><w:p><w:r><w:t>Hücre</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
        </w:body></w:document>"#;
    let out = text(run(zip_of(&[("word/document.xml", xml)]), ExtractFormat::Docx).await);
    assert!(out.contains("Sözleşme"), "{out}");
    assert!(out.contains("Madde\u{a0}1 & 2"), "{out}");
    assert!(out.contains("Hücre"), "{out}");
}

#[tokio::test]
async fn pptx_slides_in_numeric_order_and_odt() {
    let slide = |t: &str| format!(r#"<p:sld xmlns:a="a" xmlns:p="p"><a:p><a:r><a:t>{t}</a:t></a:r></a:p></p:sld>"#);
    let (s1, s2, s10) = (slide("bir"), slide("iki"), slide("on"));
    let bytes = zip_of(&[("ppt/slides/slide10.xml", &s10), ("ppt/slides/slide2.xml", &s2), ("ppt/slides/slide1.xml", &s1)]);
    let out = text(run(bytes, ExtractFormat::Pptx).await);
    assert_eq!(out.split_whitespace().collect::<Vec<_>>(), vec!["bir", "iki", "on"]);

    let odt = r#"<office:document-content xmlns:office="o" xmlns:text="t"><office:body><office:text>
        <text:h>Başlık</text:h><text:p>Paragraf<text:line-break/>satır</text:p></office:text></office:body></office:document-content>"#;
    let out = text(run(zip_of(&[("content.xml", odt)]), ExtractFormat::OpenDocument).await);
    assert_eq!(out.split_whitespace().collect::<Vec<_>>(), vec!["Başlık", "Paragraf", "satır"]);
}

#[tokio::test]
async fn xlsx_cells_are_streamed() {
    let bytes = zip_of(&[
        (
            "[Content_Types].xml",
            r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#,
        ),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Bütçe" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Kalem</t></is></c><c r="B1" t="inlineStr"><is><t>Tutar</t></is></c></row><row r="2"><c r="A2" t="inlineStr"><is><t>Kira</t></is></c><c r="B2"><v>12500</v></c></row></sheetData></worksheet>"#,
        ),
    ]);
    let out = text(run(bytes, ExtractFormat::Xlsx).await);
    for word in ["Bütçe", "Kalem", "Tutar", "Kira", "12500"] {
        assert!(out.contains(word), "{word} yok: {out}");
    }
}

/// Elle kurulmuş, geçerli xref tablolu tek sayfalık PDF.
fn tiny_pdf(message: &str) -> Vec<u8> {
    let stream = format!("BT /F1 24 Tf 72 720 Td ({message}) Tj ET");
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_owned(),
        format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_owned(),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes());
    out
}

#[tokio::test]
async fn pdf_text_and_corrupt_pdf() {
    let out = text(run(tiny_pdf("Teklif mektubu"), ExtractFormat::Pdf).await);
    assert!(out.contains("Teklif mektubu"), "{out}");
    match run(b"%PDF-1.4 bozuk".to_vec(), ExtractFormat::Pdf).await {
        ExtractOutcome::Failed(_) => {}
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn corrupt_archives_fail_gracefully() {
    for format in [ExtractFormat::Docx, ExtractFormat::Pptx, ExtractFormat::Xlsx, ExtractFormat::Ods, ExtractFormat::Xls] {
        match run(b"PK\x03\x04 kesik".to_vec(), format).await {
            ExtractOutcome::Failed(msg) => assert!(!msg.is_empty()),
            other => panic!("{format:?}: {other:?}"),
        }
    }
    // Gövdesi olmayan docx.
    assert!(matches!(run(zip_of(&[("x.xml", "<a/>")]), ExtractFormat::Docx).await, ExtractOutcome::Failed(_)));
}

#[tokio::test]
async fn limits_input_output_and_zip_bombs() {
    let limits = ExtractLimits { max_input_bytes: 100, ..ExtractLimits::default() };
    let big = zip_of(&[("word/document.xml", &"<w:t>a</w:t>".repeat(100))]);
    assert_eq!(extract_text(reader(big), ExtractFormat::Docx, &limits).await.unwrap(), ExtractOutcome::TooLarge);

    // Arşiv içi dosya sınırı: yüksek oranda sıkışan dev XML yalnız kısmen açılır.
    let bomb = format!("<w:document><w:p><w:t>{}</w:t></w:p></w:document>", "x".repeat(2_000_000));
    let limits = ExtractLimits { max_entry_bytes: 10_000, max_output_bytes: 1_000_000, ..ExtractLimits::default() };
    let out = extract_text(reader(zip_of(&[("word/document.xml", &bomb)])), ExtractFormat::Docx, &limits).await.unwrap();
    match out {
        ExtractOutcome::Text(t) => assert!(t.len() <= 10_000),
        ExtractOutcome::Failed(_) => {} // kesik XML hatası da kabul
        other => panic!("{other:?}"),
    }

    let limits = ExtractLimits { max_output_bytes: 10, ..ExtractLimits::default() };
    let out = extract_text(reader("çok uzun bir metin".as_bytes().to_vec()), ExtractFormat::PlainText, &limits).await.unwrap();
    assert_eq!(text(out), "çok uzun "); // 10 bayt sınırı, karakter sınırında
}

#[tokio::test]
async fn plain_text_encodings_and_html() {
    // Windows-1254: "Şirket ğüşıöç"
    let cp1254 = vec![0xDE, b'i', b'r', b'k', b'e', b't', b' ', 0xF0, 0xFC, 0xFE, 0xFD, 0xF6, 0xE7];
    assert_eq!(text(run(cp1254, ExtractFormat::PlainText).await), "Şirket ğüşıöç");
    let mut utf16 = vec![0xFF, 0xFE];
    for unit in "İş".encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    assert_eq!(text(run(utf16, ExtractFormat::PlainText).await), "İş");
    assert_eq!(
        text(run(b"<p>Merhaba</p><style>x{}</style><b>d&uuml;nya</b>".to_vec(), ExtractFormat::Html).await).trim(),
        "Merhaba dünya"
    );
}
