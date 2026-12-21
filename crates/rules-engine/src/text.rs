//! Metin yardımcıları.

/// Büyük/küçük harf duyarsız karşılaştırma için katlama. Türkçe `İ`, `I` ve `ı`
/// tek `i`'ye iner (aksi halde `"İSTANBUL".to_lowercase()` birleşik nokta
/// karakteri taşır ve `"istanbul"` ile eşleşmez).
pub(crate) fn fold(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            'İ' | 'I' | 'ı' => out.push('i'),
            '\u{307}' => {}
            other => out.extend(other.to_lowercase()),
        }
    }
    out
}

/// `"10mb"`, `"500 KB"`, `"1024"` → bayt. Ondalık yok; 1 KB = 1024 bayt.
pub(crate) fn parse_size(value: &str) -> Option<u64> {
    let trimmed = value.trim().to_ascii_lowercase();
    let digits_end = trimmed.find(|c: char| !c.is_ascii_digit()).unwrap_or(trimmed.len());
    let (number, unit) = trimmed.split_at(digits_end);
    let number: u64 = number.parse().ok()?;
    let multiplier: u64 = match unit.trim() {
        "" | "b" => 1,
        "k" | "kb" => 1024,
        "m" | "mb" => 1024 * 1024,
        "g" | "gb" => 1024 * 1024 * 1024,
        _ => return None,
    };
    number.checked_mul(multiplier)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_handles_turkish_i() {
        assert_eq!(fold("İSTANBUL"), "istanbul");
        assert_eq!(fold("ISPARTA"), "isparta");
        assert_eq!(fold("Işık"), "işik");
        assert_eq!(fold("Çağrı"), "çağri");
    }

    #[test]
    fn size_units() {
        assert_eq!(parse_size("10mb"), Some(10 * 1024 * 1024));
        assert_eq!(parse_size(" 500 KB "), Some(500 * 1024));
        assert_eq!(parse_size("1024"), Some(1024));
        assert_eq!(parse_size("1g"), Some(1 << 30));
        assert_eq!(parse_size("abc"), None);
        assert_eq!(parse_size("5tb"), None);
        assert_eq!(parse_size("99999999999999999999gb"), None);
    }
}
