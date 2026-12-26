//! Which rows are selected.

use std::collections::BTreeSet;

#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct Selection {
    rows: BTreeSet<usize>,
    /// Where the arrow keys go on from. Not selected if it was just taken out.
    at: Option<usize>,
    /// Where a range began.
    anchor: Option<usize>,
}

impl Selection {
    pub fn new(rows: impl IntoIterator<Item = usize>, at: Option<usize>) -> Self {
        Self { rows: rows.into_iter().collect(), at, anchor: at }
    }

    /// Selects this row and no other.
    pub fn only(&mut self, row: usize) {
        *self = Self::new([row], Some(row));
    }

    pub fn toggle(&mut self, row: usize) {
        if !self.rows.remove(&row) {
            self.rows.insert(row);
        }
        (self.at, self.anchor) = (Some(row), Some(row));
    }

    /// Goes to this row and leaves the selection as it is.
    pub fn move_to(&mut self, row: usize) {
        (self.at, self.anchor) = (Some(row), Some(row));
    }

    /// Selects everything from where the range began to here, and keeps the rest only if told to.
    pub fn extend(&mut self, row: usize, keep: bool) {
        let anchor = *self.anchor.get_or_insert(row);
        if !keep {
            self.rows.clear();
        }
        self.rows.extend(anchor.min(row)..=anchor.max(row));
        self.at = Some(row);
    }

    pub fn all(&mut self, count: usize) {
        self.rows = (0..count).collect();
        self.at = self.at.filter(|at| *at < count);
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn contains(&self, row: usize) -> bool {
        self.rows.contains(&row)
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn rows(&self) -> impl Iterator<Item = usize> {
        self.rows.iter().copied()
    }

    pub fn at(&self) -> Option<usize> {
        self.at
    }

    /// The row, if it is the only one.
    pub fn one(&self) -> Option<usize> {
        self.rows.first().copied().filter(|_| self.rows.len() == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_and_single_rows() {
        let mut selection = Selection::default();
        let rows = |selection: &Selection| selection.rows().collect::<Vec<_>>();
        selection.extend(3, false);
        assert_eq!(rows(&selection), [3]);
        selection.extend(5, false);
        assert_eq!(rows(&selection), [3, 4, 5]);
        // Turns around where it began.
        selection.extend(1, false);
        assert_eq!((rows(&selection), selection.at()), (vec![1, 2, 3], Some(1)));
        selection.toggle(2);
        assert_eq!((rows(&selection), selection.at(), selection.one()), (vec![1, 3], Some(2), None));
        selection.toggle(7);
        selection.extend(8, true);
        assert_eq!(rows(&selection), [1, 3, 7, 8]);
        selection.only(4);
        assert_eq!(selection.one(), Some(4));
        selection.toggle(4);
        assert_eq!((selection.len(), selection.at()), (0, Some(4)));
        selection.all(3);
        assert_eq!((rows(&selection), selection.at()), (vec![0, 1, 2], None));
    }
}
