//! HTML gövdeden indekslenebilir düz metin (yalnız arama için; görüntüleme
//! `security-vault` temizleyicisinden geçer).

/// Etiketleri atar, `<script>`/`<style>`/`<head>` içeriğini yok sayar, blok
/// etiketlerini boşluğa çevirir ve yaygın karakter varlıklarını çözer.
/// Çıktı en fazla `max_bytes` bayttır.
#[must_use]
pub fn html_to_text(html: &str, max_bytes: usize) -> String {
    let mut out = String::with_capacity(html.len().min(max_bytes));
    let mut rest = html;
    let mut skip_until: Option<&'static str> = None;
    while !rest.is_empty() && out.len() < max_bytes {
        let Some(lt) = rest.find('<') else {
            if skip_until.is_none() {
                push_decoded(&mut out, rest, max_bytes);
            }
            break;
        };
        let (text, tail) = rest.split_at(lt);
        if skip_until.is_none() {
            push_decoded(&mut out, text, max_bytes);
        }
        let Some(gt) = tail.find('>') else { break };
        let tag = tail.get(1..gt).unwrap_or_default();
        rest = tail.get(gt + 1..).unwrap_or_default();
        let name: String = tag
            .trim_start_matches('/')
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_lowercase())
            .collect();
        let closing = tag.starts_with('/');
        if let Some(end) = skip_until {
            if closing && name == end {
                skip_until = None;
            }
            continue;
        }
        match name.as_str() {
            "script" | "style" | "head" | "title" if !closing && !tag.ends_with('/') => {
                skip_until = Some(match name.as_str() {
                    "script" => "script",
                    "style" => "style",
                    "head" => "head",
                    _ => "title",
                });
            }
            "br" | "p" | "div" | "tr" | "td" | "th" | "li" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "table"
            | "blockquote"
                if !out.ends_with(char::is_whitespace) && !out.is_empty() =>
            {
                out.push(' ');
            }
            _ => {}
        }
    }
    truncate(&mut out, max_bytes);
    out
}

fn push_decoded(out: &mut String, text: &str, max_bytes: usize) {
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        let (before, tail) = rest.split_at(amp);
        out.push_str(before);
        if out.len() >= max_bytes {
            return;
        }
        let end = tail.find(';').filter(|&i| i <= 10);
        let decoded = end.and_then(|i| tail.get(1..i)).and_then(entity);
        match (decoded, end) {
            (Some(c), Some(i)) => {
                out.push(c);
                rest = tail.get(i + 1..).unwrap_or_default();
            }
            _ => {
                out.push('&');
                rest = tail.get(1..).unwrap_or_default();
            }
        }
    }
    out.push_str(rest);
}

fn entity(name: &str) -> Option<char> {
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        "uuml" => Some('ü'),
        "Uuml" => Some('Ü'),
        "ouml" => Some('ö'),
        "Ouml" => Some('Ö'),
        "ccedil" => Some('ç'),
        "Ccedil" => Some('Ç'),
        "euro" => Some('€'),
        "hellip" => Some('…'),
        "ndash" => Some('–'),
        "mdash" => Some('—'),
        "lsquo" | "rsquo" => Some('\''),
        "ldquo" | "rdquo" | "laquo" | "raquo" => Some('"'),
        "copy" => Some('©'),
        "reg" => Some('®'),
        _ => {
            let code = name.strip_prefix('#')?;
            let value = match code.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => code.parse().ok()?,
            };
            char::from_u32(value)
        }
    }
}

/// Karakter sınırında keser.
pub(crate) fn truncate(text: &mut String, max_bytes: usize) {
    if text.len() <= max_bytes {
        return;
    }
    let mut cut = max_bytes;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.truncate(cut);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_tags_scripts_and_decodes_entities() {
        let html = "<html><head><title>x</title><style>p{}</style></head><body><p>Merhaba&nbsp;D&uuml;nya</p>\
                    <script>alert(1)</script><div>Fiyat &lt; 5&#8364; &amp; &#x15F;</div></body></html>";
        assert_eq!(html_to_text(html, 1000), "Merhaba Dünya Fiyat < 5€ & ş ");
    }

    #[test]
    fn respects_limit_on_char_boundary() {
        let text = html_to_text("<p>şşşşş</p>", 5);
        assert!(text.len() <= 5);
        assert_eq!(text, "şş");
    }
}
