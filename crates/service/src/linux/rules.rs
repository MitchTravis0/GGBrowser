//! The numbers that the follower gives to rules.

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key(pub u32);

impl Key {
    /// Folders with the same number have the same rule, and no number is used twice.
    pub fn new(_: u64, number: u32) -> Self {
        Self(number)
    }
}
