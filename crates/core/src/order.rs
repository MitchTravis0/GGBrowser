//! What the results of a search are sorted by.

use std::cmp::Ordering;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum By {
    /// How well the name fits the words.
    #[default]
    Best,
    /// The way people count: `2` before `10`.
    Name,
    /// Folders come last either way, because nobody knows their size.
    Size,
    Modified,
}

/// Ties go to the first name, whichever way the rest is sorted.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Order {
    pub by: By,
    /// The last name, the largest or the newest first. Means nothing for the best.
    pub is_down: bool,
}

impl Order {
    pub const ALL: [Self; 7] = [
        Self::new(By::Best, false),
        Self::new(By::Name, false),
        Self::new(By::Name, true),
        Self::new(By::Size, false),
        Self::new(By::Size, true),
        Self::new(By::Modified, false),
        Self::new(By::Modified, true),
    ];

    pub const fn new(by: By, is_down: bool) -> Self {
        Self { by, is_down }
    }
}

/// Where something belongs in a sorted list. Lower comes first. Only comparable within the same order.
#[derive(Clone, Copy, Debug)]
pub struct Rank<Text> {
    pub(crate) first: (u8, u64),
    /// Empty if it doesn't matter.
    pub(crate) folded: Text,
    pub(crate) is_down: bool,
    pub(crate) name: Text,
}

impl Rank<&[u8]> {
    pub fn to_owned(self) -> Rank<Vec<u8>> {
        let Self { first, folded, is_down, name } = self;
        Rank { first, folded: folded.into(), is_down, name: name.into() }
    }
}

impl<Text: AsRef<[u8]>> Ord for Rank<Text> {
    fn cmp(&self, other: &Self) -> Ordering {
        let names = || {
            let order = natural(self.folded.as_ref(), other.folded.as_ref());
            if self.is_down { order.reverse() } else { order }
        };
        self.first.cmp(&other.first).then_with(names).then_with(|| self.name.as_ref().cmp(other.name.as_ref()))
    }
}

impl<Text: AsRef<[u8]>> PartialOrd for Rank<Text> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<Text: AsRef<[u8]>> PartialEq for Rank<Text> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl<Text: AsRef<[u8]>> Eq for Rank<Text> {}

/// Compares folded names the way people count. Names that only differ in zeros in front of a number are equal.
pub fn natural(mut a: &[u8], mut b: &[u8]) -> Ordering {
    loop {
        match (a.first(), b.first()) {
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let (x, y);
                (x, a) = number(a);
                (y, b) = number(b);
                // Without zeros in front, a longer number is a larger one.
                let order = x.len().cmp(&y.len()).then_with(|| x.cmp(y));
                if order.is_ne() {
                    return order;
                }
            }
            (Some(x), Some(y)) if x == y => (a, b) = (&a[1..], &b[1..]),
            (x, y) => return x.cmp(&y),
        }
    }
}

/// The digits at the start without leading zeros, and the rest.
fn number(text: &[u8]) -> (&[u8], &[u8]) {
    let end = text.iter().position(|byte| !byte.is_ascii_digit()).unwrap_or(text.len());
    let zeros = text[..end].iter().position(|byte| *byte != b'0').unwrap_or(end);
    (&text[zeros..end], &text[end..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn huge_numbers_and_ends() {
        assert_eq!(natural(b"a99999999999999999999999", b"a100000000000000000000000"), Ordering::Less);
        assert_eq!(natural(b"a", b"a1"), Ordering::Less);
        assert_eq!(natural(b"a0", b"a00"), Ordering::Equal);
        assert_eq!(natural(b"a2b10", b"a02b9"), Ordering::Greater);
    }
}
