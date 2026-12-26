//! The rule for ignoring case.
//!
//! Each character is mapped to upper case and then to lower case. A mapping that would produce
//! more than one character is skipped. Going through upper case makes variants such as Greek
//! final sigma equal. Accents are kept, and composed and decomposed forms stay different.
//! Bytes that are not valid UTF-8 are left as they are.

pub fn fold_char(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_lowercase();
    }
    let upper = single(c.to_uppercase(), c);
    single(upper.to_lowercase(), upper)
}

fn single(mut mapped: impl Iterator<Item = char>, original: char) -> char {
    match (mapped.next(), mapped.next()) {
        (Some(c), None) => c,
        _ => original,
    }
}

/// Appends the folded form of `name` to `out`.
pub(crate) fn fold_into(name: &[u8], out: &mut Vec<u8>) {
    if name.is_ascii() {
        let start = out.len();
        out.extend_from_slice(name);
        out[start..].make_ascii_lowercase();
        return;
    }
    for chunk in name.utf8_chunks() {
        for c in chunk.valid().chars() {
            out.extend_from_slice(fold_char(c).encode_utf8(&mut [0; 4]).as_bytes());
        }
        out.extend_from_slice(chunk.invalid());
    }
}

pub(crate) fn fold(name: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(name.len());
    fold_into(name, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_pairs() {
        for (a, b) in [("ÉCOLE", "école"), ("ΣΊΣΥΦΟΣ", "σίσυφος"), ("ДОМ", "дом"), ("\u{212A}", "k")]
        {
            assert_eq!(fold(a.as_bytes()), fold(b.as_bytes()), "{a} {b}");
        }
        assert_ne!(fold("é".as_bytes()), fold(b"e"));
        assert_ne!(fold("ß".as_bytes()), fold(b"ss"));
    }

    #[test]
    fn folding_twice_changes_nothing() {
        for c in '\0'..=char::MAX {
            assert_eq!(fold_char(fold_char(c)), fold_char(c), "{c:?}");
        }
    }

    #[test]
    fn invalid_bytes_survive() {
        assert_eq!(fold(b"A\xED\xA0\x80B\xFF"), b"a\xED\xA0\x80b\xFF");
    }
}
