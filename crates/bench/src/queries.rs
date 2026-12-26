//! Random queries, as text plus what the text means.

use ggb_core::Index;

use crate::reference::Meaning;
use crate::rng::Rng;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Empty,
    OneLetter,
    CommonWord,
    RareWord,
    NoMatch,
    SeveralWords,
    Extension,
    Size,
    Date,
    Under,
    Mixed,
}

impl Kind {
    pub const ALL: [Self; 11] = [
        Self::Empty,
        Self::OneLetter,
        Self::CommonWord,
        Self::RareWord,
        Self::NoMatch,
        Self::SeveralWords,
        Self::Extension,
        Self::Size,
        Self::Date,
        Self::Under,
        Self::Mixed,
    ];
}

#[derive(Debug, Default)]
pub struct Sample {
    pub text: String,
    pub meaning: Meaning,
}

impl Sample {
    fn add(&mut self, text: &str) {
        if !self.text.is_empty() {
            self.text.push(' ');
        }
        self.text.push_str(text);
    }

    fn add_word(&mut self, word: String, rng: &mut Rng) {
        let changed: String = match rng.below(3) {
            0 => word.to_ascii_uppercase(),
            1 => word.chars().map(|c| if rng.one_in(2) { swap_case(c) } else { c }).collect(),
            _ => word.clone(),
        };
        // Quotes are needed for spaces, and sometimes added for no reason.
        let quote = word.contains(char::is_whitespace) || word.contains(':') || rng.one_in(10);
        self.add(&if quote { format!("\"{changed}\"") } else { changed });
        self.meaning.words.push(word);
    }
}

fn swap_case(c: char) -> char {
    let swapped: Vec<char> = if c.is_lowercase() { c.to_uppercase().collect() } else { c.to_lowercase().collect() };
    // Skip characters that don't survive the trip, such as dotless i.
    let back: Vec<char> = swapped.iter().flat_map(|c| c.to_uppercase()).flat_map(char::to_lowercase).collect();
    let direct: Vec<char> = c.to_uppercase().flat_map(char::to_lowercase).collect();
    if swapped.len() == 1 && back == direct { swapped[0] } else { c }
}

pub fn sample(index: &Index, kind: Kind, rng: &mut Rng) -> Sample {
    let mut sample = Sample::default();
    match kind {
        Kind::Empty => {}
        Kind::OneLetter => {
            let letter = char::from(*rng.pick(b"etaoinsrhldcumfpgwybvkxjqz0123456789.-_"));
            sample.add_word(letter.into(), rng);
        }
        Kind::CommonWord => {
            let words = ["data", "config", "win", "microsoft", "json", "test", "img_20", "index", "in", "system"];
            sample.add_word((*rng.pick(&words)).into(), rng);
        }
        Kind::RareWord => {
            let length = 8 + rng.below(12);
            sample.add_word(piece(index, length, rng).0, rng);
        }
        Kind::NoMatch => sample.add_word(format!("zq{:x}xj", rng.next_u64()), rng),
        Kind::SeveralWords => {
            let (_, id) = piece(index, 1, rng);
            for _ in 0..2 + rng.below(2) {
                let length = 1 + rng.below(5);
                if let Some(word) = piece_of(index, id, length, rng) {
                    sample.add_word(word, rng);
                }
            }
        }
        Kind::Extension => add_extensions(&mut sample, rng),
        Kind::Size => add_size(&mut sample, rng),
        Kind::Date => add_date(&mut sample, rng),
        Kind::Under => add_under(&mut sample, index, rng),
        Kind::Mixed => {
            let length = 1 + rng.below(4);
            sample.add_word(piece(index, length, rng).0, rng);
            if rng.one_in(2) {
                add_extensions(&mut sample, rng);
            }
            if rng.one_in(2) {
                add_size(&mut sample, rng);
            }
            if rng.one_in(2) {
                add_date(&mut sample, rng);
            }
            if rng.one_in(2) {
                add_under(&mut sample, index, rng);
            }
        }
    }
    sample
}

/// Part of a random name, with the ID of the entry it came from. Shorter than asked if long names are scarce.
fn piece(index: &Index, length: usize, rng: &mut Rng) -> (String, u32) {
    for _ in 0..1000 {
        let id = rng.below(index.len()) as u32;
        if let Some(text) = piece_of(index, id, length, rng) {
            return (text, id);
        }
    }
    piece(index, length - 1, rng)
}

fn piece_of(index: &Index, id: u32, length: usize, rng: &mut Rng) -> Option<String> {
    let name: Vec<char> = std::str::from_utf8(index.name(id)).ok()?.chars().collect();
    // Skip names that are too short, so that a rare word is never cut down to a common letter.
    let start = rng.below((name.len() + 1).checked_sub(length)?.max(1));
    Some(name.get(start..start + length)?.iter().collect())
}

fn add_extensions(sample: &mut Sample, rng: &mut Rng) {
    let choices = ["pdf", "JS", "dll", "jpg", "json", "txt", "d.ts", "none"];
    let picked: Vec<_> = (0..1 + rng.below(2)).map(|_| *rng.pick(&choices)).collect();
    sample.add(&format!("ext:{}", picked.join(if rng.one_in(2) { "," } else { ",." })));
    sample.meaning.extensions = picked.into_iter().map(String::from).collect();
}

fn add_size(sample: &mut Sample, rng: &mut Rng) {
    let (unit, factor) = *rng.pick(&[("", 1), ("k", 1 << 10), ("MB", 1 << 20)]);
    let a = rng.below(500) as u64;
    let b = a + rng.below(5000) as u64;
    let (text, range) = match rng.below(5) {
        0 => (format!(">{a}{unit}"), (a * factor + 1, u64::MAX)),
        1 => (format!(">={a}{unit}"), (a * factor, u64::MAX)),
        2 => (format!("<{}{unit}", a + 1), (0, (a + 1) * factor - 1)),
        3 => (format!("<={a}{unit}"), (0, a * factor)),
        _ => (format!("{a}{unit}..{b}{unit}"), (a * factor, b * factor)),
    };
    sample.add(&format!("size:{text}"));
    sample.meaning.size = Some(range);
}

fn add_date(sample: &mut Sample, rng: &mut Rng) {
    // Walk a calendar a day at a time from 2010-01-01, instead of using a formula.
    let mut starts = Vec::new();
    let mut second = 1_262_304_000_i64;
    for year in 2010..2026 {
        for month in 1..=12 {
            let days = match month {
                2 => {
                    if [2012, 2016, 2020, 2024].contains(&year) {
                        29
                    } else {
                        28
                    }
                }
                4 | 6 | 9 | 11 => 30,
                _ => 31,
            };
            for day in 1..=days {
                starts.push((format!("{year}-{month:02}-{day:02}"), second));
                second += 86_400;
            }
        }
    }
    let a = rng.below(starts.len());
    let b = a + rng.below(starts.len() - a);
    let ((first, start), (last, end)) = (&starts[a], &starts[b]);
    let (text, range) = match rng.below(4) {
        0 => (format!(">{first}"), (start + 86_400, i64::MAX)),
        1 => (format!("<{first}"), (i64::MIN, start - 1)),
        2 => (first.clone(), (*start, start + 86_399)),
        _ => (format!("{first}..{last}"), (*start, end + 86_399)),
    };
    sample.add(&format!("date:{text}"));
    sample.meaning.date = Some(range);
}

fn add_under(sample: &mut Sample, index: &Index, rng: &mut Rng) {
    let path = loop {
        let mut id = rng.below(index.len()) as u32;
        // Climb some of the way up, to get large folders as well as small ones.
        for _ in 0..rng.below(12) {
            id = index.parent(id).unwrap_or(id);
        }
        if index.is_dir(id)
            && let Ok(path) = String::from_utf8(index.path(id, b'\\'))
        {
            break path;
        }
    };
    let text = if rng.one_in(2) { path.to_ascii_uppercase().replace('\\', "/") } else { path.clone() };
    sample.add(&format!("under:\"{text}\""));
    sample.meaning.under = Some(path);
}
