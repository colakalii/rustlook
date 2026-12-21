//! `<style>` blokları için izin listesi tabanlı CSS temizleyici.
//!
//! E-posta bültenleri düzenlerini büyük ölçüde `<style>` bloklarıyla kurar; bu
//! blokları atmak güvenlidir ama görünümü bozar. Bu modül blokları **yeniden
//! yazarak** korur:
//!
//! - Yorumlar önce atılır (`u/**/rl(` gibi gizleme hileleri işe yaramaz).
//! - Yalnızca sıradan kurallar ve `@media` korunur; `@import`, `@font-face`,
//!   `@keyframes`, `@namespace`, `@charset`, `@page`, `@supports` atılır.
//! - Bildirimler satır içi `style` ile aynı özellik listesine tabidir; değerde
//!   `url(`, `expression`, `\`, `@`, `<`, `javascript:` varsa bildirim atılır.
//! - Seçiciler kısıtlı bir karakter kümesine uymalıdır ve hepsi kapsam sınıfının
//!   altına alınır (`.olr-mail td{…}`); `html`, `body`, `:root` kapsamın kendisine
//!   çevrilir. Böylece e-posta CSS'i uygulamanın arayüzüne taşamaz.
//! - `#kimlik` seçicileri, ammonia'nın öznitelik önekiyle (`id_prefix`) aynı
//!   önekle yeniden yazılır.
//! - Çıktıda `<` bulunmaz; `</style>` ile bloktan kaçmak mümkün değildir.

use super::policy::STYLE_PROPERTIES;

/// En fazla iç içe `@media` derinliği.
const MAX_NESTING: usize = 4;
/// Temizlenecek en büyük toplam CSS (bayt); fazlası atılır.
pub(crate) const MAX_STYLESHEET: usize = 512 * 1024;

const FORBIDDEN_IN_VALUE: &[&str] = &[
    "url(", "expression", "\\", "@", "<", "javascript:", "behavior", "binding", "image-set(", "image(",
];

/// CSS yorumlarını atar (kapanmayan yorum sonuna kadar sürer).
fn strip_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(rest.get(..start).unwrap_or_default());
        out.push(' ');
        rest = match rest.get(start + 2..).and_then(|r| r.find("*/").map(|end| (r, end))) {
            Some((r, end)) => r.get(end + 2..).unwrap_or_default(),
            None => "",
        };
    }
    out.push_str(rest);
    out
}

/// `{`'den sonra eşleşen `}`'nin konumu (tırnakları ve iç içe blokları dikkate alır).
fn matching_brace(text: &str, open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    for (i, c) in text.char_indices().skip_while(|(i, _)| *i < open) {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '{') => depth += 1,
            (None, '}') => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn safe_selector_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || " \t\n\r.#-_:>+~*[]=\"'(),|^$".contains(c)
}

/// Tek bir seçiciyi kapsamlı hale getirir; güvensizse `None`.
fn scope_selector(selector: &str, scope: &str, id_prefix: &str) -> Option<String> {
    let selector = selector.split_whitespace().collect::<Vec<_>>().join(" ");
    if selector.is_empty() || !selector.chars().all(safe_selector_char) {
        return None;
    }
    // Baştaki html/body/:root kapsamın kendisi olur.
    let mut rest = selector.as_str();
    loop {
        let lower = rest.to_ascii_lowercase();
        let stripped = ["html", "body", ":root"].iter().find_map(|tag| {
            lower.strip_prefix(tag).filter(|after| {
                after.is_empty() || after.starts_with([' ', '>', '.', '#', ':', '[', '+', '~'])
            })
        });
        match stripped {
            Some(after) => {
                let consumed = rest.len() - after.len();
                rest = rest.get(consumed..).unwrap_or_default().trim_start();
                rest = rest.strip_prefix('>').unwrap_or(rest).trim_start();
            }
            None => break,
        }
    }
    // `#id` → `#<önek>id` (köşeli parantez dışında).
    let mut rewritten = String::with_capacity(rest.len() + 8);
    let mut in_brackets = false;
    for c in rest.chars() {
        match c {
            '[' => in_brackets = true,
            ']' => in_brackets = false,
            _ => {}
        }
        rewritten.push(c);
        if c == '#' && !in_brackets {
            rewritten.push_str(id_prefix);
        }
    }
    let scoped = if rewritten.is_empty() {
        format!(".{scope}")
    } else if rewritten.starts_with([':', '.', '#', '[']) && rest.len() != selector.len() {
        // `body.koyu` → `.olr-mail.koyu`
        format!(".{scope}{rewritten}")
    } else {
        format!(".{scope} {rewritten}")
    };
    Some(scoped)
}

fn split_top_level(text: &str, separator: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut start = 0;
    for (i, c) in text.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '(') => depth += 1,
            (None, ')') => depth = depth.saturating_sub(1),
            (None, c) if c == separator && depth == 0 => {
                parts.push(text.get(start..i).unwrap_or_default());
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(text.get(start..).unwrap_or_default());
    parts
}

/// Bildirim bloğunu temizler (`a:b; c:d`); güvenli bildirimleri döndürür.
pub(crate) fn sanitize_declarations(block: &str) -> String {
    let mut out = String::new();
    for declaration in split_top_level(block, ';') {
        let Some((property, value)) = declaration.split_once(':') else {
            continue;
        };
        let property = property.trim().to_ascii_lowercase();
        let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
        let lower = value.to_ascii_lowercase();
        if value.is_empty()
            || !STYLE_PROPERTIES.contains(&property.as_str())
            || FORBIDDEN_IN_VALUE.iter().any(|bad| lower.contains(bad))
            || value.contains(['{', '}'])
        {
            continue;
        }
        out.push_str(&property);
        out.push(':');
        out.push_str(&value);
        out.push(';');
    }
    out
}

fn safe_media_prelude(prelude: &str) -> bool {
    prelude
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || " \t\n\r():,.-".contains(c))
}

fn sanitize_rules(css: &str, scope: &str, id_prefix: &str, depth: usize, out: &mut String) {
    let mut rest = css;
    loop {
        let trimmed = rest.trim_start();
        if trimmed.is_empty() {
            return;
        }
        let Some(open) = trimmed.find(['{', ';']) else {
            return;
        };
        let prelude = trimmed.get(..open).unwrap_or_default().trim();
        if trimmed.get(open..).is_some_and(|s| s.starts_with(';')) {
            // `@import url(...);`, `@charset "...";` veya bozuk girdi: atla.
            rest = trimmed.get(open + 1..).unwrap_or_default();
            continue;
        }
        let Some(close) = matching_brace(trimmed, open) else {
            return; // Kapanmayan blok: kalanı güvenilmez.
        };
        let body = trimmed.get(open + 1..close).unwrap_or_default();
        rest = trimmed.get(close + 1..).unwrap_or_default();

        if let Some(at_rule) = prelude.strip_prefix('@') {
            let lower = at_rule.to_ascii_lowercase();
            if let Some(media) = lower.strip_prefix("media")
                && depth < MAX_NESTING
                && safe_media_prelude(media)
            {
                let mut inner = String::new();
                sanitize_rules(body, scope, id_prefix, depth + 1, &mut inner);
                if !inner.is_empty() {
                    out.push_str("@media ");
                    out.push_str(media.split_whitespace().collect::<Vec<_>>().join(" ").as_str());
                    out.push('{');
                    out.push_str(&inner);
                    out.push('}');
                }
            }
            continue;
        }

        let selectors: Vec<String> = split_top_level(prelude, ',')
            .into_iter()
            .filter_map(|s| scope_selector(s, scope, id_prefix))
            .collect();
        let declarations = sanitize_declarations(body);
        if !selectors.is_empty() && !declarations.is_empty() {
            out.push_str(&selectors.join(","));
            out.push('{');
            out.push_str(&declarations);
            out.push('}');
        }
    }
}

/// Stil sayfasını temizler ve `.{scope}` altına alır.
#[must_use]
pub fn sanitize_stylesheet(css: &str, scope: &str, id_prefix: &str) -> String {
    let css = css.get(..MAX_STYLESHEET.min(css.len())).map_or_else(|| css.to_owned(), str::to_owned);
    let css = strip_comments(&css).replace("<!--", " ").replace("-->", " ");
    let mut out = String::new();
    sanitize_rules(&css, scope, id_prefix, 0, &mut out);
    // Savunma: çıktıda asla `<` olmasın.
    out.replace('<', "")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean(css: &str) -> String {
        sanitize_stylesheet(css, "olr-mail", "olr-m-")
    }

    #[test]
    fn keeps_layout_rules_scoped() {
        let out = clean(
            "body { margin: 0; background-color: #fff }\n\
             .btn, td > a:hover { color: red !important; padding: 4px 8px }\n\
             #header { font-size: 20px }",
        );
        assert_eq!(
            out,
            ".olr-mail{margin:0;background-color:#fff;}\
             .olr-mail .btn,.olr-mail td > a:hover{color:red !important;padding:4px 8px;}\
             .olr-mail #olr-m-header{font-size:20px;}"
        );
    }

    #[test]
    fn keeps_media_queries() {
        let out = clean("@media only screen and (max-width: 600px) { .col { width: 100% } }");
        assert_eq!(out, "@media only screen and (max-width: 600px){.olr-mail .col{width:100%;}}");
    }

    #[test]
    fn drops_dangerous_constructs() {
        let out = clean(
            "@import url(https://t.example/x.css);\n\
             @font-face { font-family: x; src: url(https://t.example/f.woff) }\n\
             .a { background-image: url(https://t.example/p.gif); color: blue }\n\
             .b { width: expr/**/ession(alert(1)) }\n\
             .c { color: re\\64 }\n\
             .d { position: fixed; top: 0 }\n\
             </style><script>alert(1)</script> .e { color: green }\n\
             .f { b/**/ackground: u/**/rl(x) }",
        );
        for bad in ["url", "import", "font-face", "expression", "position", "<", "script", "\\"] {
            assert!(!out.to_ascii_lowercase().contains(bad), "{bad}: {out}");
        }
        assert!(out.contains(".olr-mail .a{color:blue;}"), "{out}");
    }

    #[test]
    fn rejects_unsafe_selectors_and_handles_garbage() {
        assert_eq!(clean("a\\:b { color: red }"), "");
        assert_eq!(clean("@media screen { @media print { p { color: red } } }"), "@media screen{@media print{.olr-mail p{color:red;}}}");
        assert_eq!(clean(".x { color: red"), "");
        assert_eq!(clean("}}}{{{"), "");
        assert_eq!(clean("body.koyu p { color: #eee }"), ".olr-mail.koyu p{color:#eee;}");
    }
}
