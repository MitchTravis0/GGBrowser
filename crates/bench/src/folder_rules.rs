//! The permissions of every folder in an index, each different set stored once.

use std::collections::{BTreeMap, HashMap};
use std::error::Error;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use ggb_core::{Index, Visible};
use rayon::prelude::*;

use ggb_service::access::{Rule, User};

/// How many folders to ask about for each number. One would do; more show whether they agree.
const EXAMPLES: usize = 3;

#[derive(Default)]
pub struct FolderRules {
    /// Folder IDs, and a number for their permissions.
    folders: Vec<(u32, u32)>,
    /// The permissions for each number. `None` if they are unknown, which counts as closed.
    rules: BTreeMap<u32, Option<Rule>>,
    /// Numbers whose example folders had different permissions.
    pub disagreements: usize,
}

fn folder_path(index: &Index, id: u32) -> PathBuf {
    let path = String::from_utf8_lossy(&index.path(id, b'\\')).into_owned();
    // "C:" alone would mean the current folder on that drive.
    let end = if index.parent(id).is_none() { "\\" } else { "" };
    format!(r"\\?\{path}{end}").into()
}

impl FolderRules {
    /// Asks Windows about a few folders for each number that NTFS gave.
    pub fn from_numbers(index: &Index, folders: Vec<(u32, u32)>) -> Self {
        let mut examples = BTreeMap::<u32, Vec<u32>>::new();
        for &(id, number) in &folders {
            examples.entry(number).or_default().push(id);
        }
        let found: Vec<_> = examples
            .into_par_iter()
            .map(|(number, ids)| {
                // Spread out, since neighbours are the likeliest to agree.
                let step = ids.len().div_ceil(EXAMPLES);
                let mut rules = ids.iter().step_by(step).filter_map(|&id| Rule::of(&folder_path(index, id)).ok());
                let first = rules.next();
                let agree = rules.all(|rule| Some(rule) == first);
                (number, first.filter(|_| agree), agree)
            })
            .collect();
        let disagreements = found.iter().filter(|(_, _, agree)| !agree).count();
        Self { folders, rules: found.into_iter().map(|(number, rule, _)| (number, rule)).collect(), disagreements }
    }

    /// Asks Windows directly about folders that have no number, such as the top folder of some drives.
    /// Returns how many there were.
    pub fn add_missing(&mut self, index: &Index) -> usize {
        let mut known = vec![false; index.len()];
        for &(id, _) in &self.folders {
            known[id as usize] = true;
        }
        let missing: Vec<_> = (0..index.len() as u32).filter(|&id| index.is_dir(id) && !known[id as usize]).collect();
        // NTFS counts up from 256, so numbers from the top down are free.
        let free = (0..=u32::MAX).rev().filter(|number| !self.rules.contains_key(number));
        let numbers: Vec<_> = free.take(missing.len()).collect();
        for (&id, number) in missing.iter().zip(numbers) {
            self.rules.insert(number, Rule::of(&folder_path(index, id)).ok());
            self.folders.push((id, number));
        }
        missing.len()
    }

    /// Asks Windows about every folder. Much slower, but needs no numbers from NTFS.
    pub fn from_folders(index: &Index) -> Self {
        let found: Vec<_> = (0..index.len() as u32)
            .into_par_iter()
            .filter(|&id| index.is_dir(id))
            .map(|id| (id, Rule::of(&folder_path(index, id)).ok()))
            .collect();
        let mut numbers = HashMap::new();
        let mut rules = Self::default();
        for (id, rule) in found {
            let next = numbers.len() as u32;
            let number = *numbers.entry(rule.clone()).or_insert(next);
            rules.rules.entry(number).or_insert(rule);
            rules.folders.push((id, number));
        }
        rules
    }

    pub fn numbers(&self) -> &[(u32, u32)] {
        &self.folders
    }

    pub fn folders(&self) -> usize {
        self.folders.len()
    }

    pub fn different(&self) -> usize {
        self.rules.len()
    }

    pub fn unknown(&self) -> usize {
        self.rules.values().filter(|rule| rule.is_none()).count()
    }

    pub fn visible_to(&self, user: &User, index: &Index) -> io::Result<Visible> {
        let open = self.open_to(user, index)?;
        Ok(index.visible(|id| open[id as usize]))
    }

    /// Whether the user can list each entry, if it is a folder.
    pub fn open_to(&self, user: &User, index: &Index) -> io::Result<Vec<bool>> {
        let mut open = HashMap::new();
        for (&number, rule) in &self.rules {
            open.insert(number, rule.as_ref().map_or(Ok(false), |rule| user.can_list(rule))?);
        }
        let mut can_list = vec![false; index.len()];
        for (id, number) in &self.folders {
            if let Some(folder) = can_list.get_mut(*id as usize) {
                *folder = open.get(number).copied().unwrap_or(false);
            }
        }
        Ok(can_list)
    }

    /// Saves as text: `rule NUMBER HEX`, with `-` for unknown, and `folder ID NUMBER`.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let mut out = io::BufWriter::new(std::fs::File::create(path)?);
        for (number, rule) in &self.rules {
            write!(out, "rule {number} ")?;
            match rule {
                Some(rule) => rule.bytes().iter().try_for_each(|byte| write!(out, "{byte:02x}"))?,
                None => write!(out, "-")?,
            }
            writeln!(out)?;
        }
        for (id, number) in &self.folders {
            writeln!(out, "folder {id} {number}")?;
        }
        out.flush()
    }

    pub fn load(path: &Path) -> Result<Self, Box<dyn Error>> {
        let mut rules = Self::default();
        for line in io::BufReader::new(std::fs::File::open(path)?).lines() {
            let line = line?;
            match line.split(' ').collect::<Vec<_>>()[..] {
                ["rule", number, "-"] => {
                    rules.rules.insert(number.parse()?, None);
                }
                ["rule", number, hex] => {
                    let digits: Option<Vec<_>> = hex.chars().map(|c| c.to_digit(16).map(|d| d as u8)).collect();
                    let bytes =
                        digits.ok_or("not hex")?.chunks(2).map(|pair| pair.iter().fold(0, |a, b| a << 4 | b)).collect();
                    rules.rules.insert(number.parse()?, Some(Rule::from_bytes(bytes)?));
                }
                ["folder", id, number] => rules.folders.push((id.parse()?, number.parse()?)),
                _ => return Err(format!("strange line in the permissions file: {line:.40}").into()),
            }
        }
        Ok(rules)
    }
}
