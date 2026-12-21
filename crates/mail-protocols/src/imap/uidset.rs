//! UID kümeleri: komutlar için sıkıştırılmış gösterim (`1:5,7,9:12`) ve
//! sunucudan gelen aralıkların yerel UID'lerle kesişimi.

use std::ops::RangeInclusive;

/// Sıralı, tekrarsız UID listesini aralıklara sıkıştırır.
#[must_use]
pub fn compress(uids: &[u32]) -> String {
    let mut sorted = uids.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut out = String::new();
    let mut iter = sorted.into_iter().peekable();
    while let Some(start) = iter.next() {
        let mut end = start;
        while iter.peek().is_some_and(|&next| Some(next) == end.checked_add(1)) {
            end = iter.next().unwrap_or(end);
        }
        if !out.is_empty() {
            out.push(',');
        }
        if start == end {
            out.push_str(&start.to_string());
        } else {
            out.push_str(&format!("{start}:{end}"));
        }
    }
    out
}

/// `known` içinden aralıklara düşenler. Sunucu `1:4294967295` gibi dev bir
/// aralık gönderse bile bellek kullanımı yerel UID sayısıyla sınırlıdır.
#[must_use]
pub fn intersect(known: &[u32], ranges: &[RangeInclusive<u32>]) -> Vec<u32> {
    known.iter().copied().filter(|uid| ranges.iter().any(|r| r.contains(uid))).collect()
}

/// Uzun listeleri komut satırı sınırını aşmayacak parçalara böler.
pub fn batches(uids: &[u32], size: usize) -> impl Iterator<Item = &[u32]> {
    uids.chunks(size.max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compresses_runs() {
        assert_eq!(compress(&[9, 1, 2, 3, 5, 10, 11, 3]), "1:3,5,9:11");
        assert_eq!(compress(&[u32::MAX, u32::MAX - 1]), format!("{}:{}", u32::MAX - 1, u32::MAX));
        assert_eq!(compress(&[]), "");
    }

    #[test]
    fn intersects_without_expanding() {
        let everything = std::iter::once(1..=u32::MAX).collect::<Vec<_>>();
        assert_eq!(intersect(&[4, 8], &everything), vec![4, 8]);
        assert_eq!(intersect(&[4, 8], &[5..=7, 8..=8]), vec![8]);
    }
}
