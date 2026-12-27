//! What takes the most space, as a list and as a map.

use std::path::{Path, PathBuf};

use eframe::egui::{Pos2, Rect, vec2};
use ggb_core::Index;
use ggb_service::protocol::{MOST_SHARES, Share};

use crate::folder;
use crate::icons::{self, Icon};

/// How many files and folders to ask for. Half of them can be directly in the open folder.
pub const MOST: u32 = MOST_SHARES;

/// Files that belong together on the map.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Group {
    Video,
    Programs,
    Data,
    Archives,
    Pictures,
    Code,
    Documents,
    Sound,
    Other,
}

impl Group {
    pub const ALL: [(Self, &str); 9] = [
        (Self::Video, "Video"),
        (Self::Pictures, "Pictures"),
        (Self::Sound, "Sound"),
        (Self::Documents, "Documents"),
        (Self::Code, "Code"),
        (Self::Programs, "Programs, system"),
        (Self::Data, "Game and app data"),
        (Self::Archives, "Archives, disk images"),
        (Self::Other, "Other"),
    ];

    pub fn of_file(name: &str) -> Self {
        match icons::of_file(name) {
            Icon::Video => return Self::Video,
            Icon::Picture => return Self::Pictures,
            Icon::Sound => return Self::Sound,
            Icon::Document => return Self::Documents,
            Icon::Code => return Self::Code,
            Icon::Program => return Self::Programs,
            Icon::Archive => return Self::Archives,
            _ => {}
        }
        let Some((_, end)) = name.rsplit_once('.') else { return Self::Other };
        let end = end.to_ascii_lowercase();
        // Numbered parts, such as `data.012`.
        if !end.is_empty() && end.bytes().all(|byte| byte.is_ascii_digit()) {
            return Self::Data;
        }
        ENDS.iter().find(|(_, ends)| ends.split(' ').any(|one| one == end)).map_or(Self::Other, |(group, _)| *group)
    }
}

/// More ends than the list of files has icons for. Games and programs keep most of their bytes in such files.
const ENDS: [(Group, &str); 8] = [
    (Group::Video, "bik bk2 bk2v usm wbm mpg mpeg m2ts mts vob flv 3gp ogv"),
    (Group::Pictures, "dds tga exr hdr ktx ktx2 cr2 cr3 nef arw dng orf rw2 xcf kra jxl jfif ai eps"),
    (Group::Sound, "wem bnk bank fsb aif aiff mid midi ape m4b"),
    (Group::Documents, "tex log mobi azw3 djvu pages numbers key one xps"),
    (Group::Code, "pdb lib rlib rmeta obj o a pch ipch ilk class pyc cc cxx hxx kt swift vue svelte scss map ipynb"),
    (
        Group::Archives,
        "vhd vhdx vmdk vdi qcow2 img dmg wim esd jar war apk aab nupkg vsix whl crate tgz txz tbz2 lz4 lzma br bak",
    ),
    (Group::Programs, "dll sys so dylib node pyd ocx drv efi mui winmd msix appx msp cat"),
    (
        Group::Data,
        "rpf ucas utoc uasset uexp ubulk umap vpk ttpf bsa ba2 esm esp pak pack pck pkg parc carpa forge bif bto bundle \
         assets ress resource asset unity3d big wad mpq casc archive gcf ncf sav mdl bin dat data db db3 sqlite sqlite3 \
         mdb edb idx index cache pf etl evtx fst onnx gguf safetensors ckpt pt pth npy npz parquet h5 asar blob",
    ),
];

/// Where the colours for sizes change, in bytes.
const HEAT: [u64; 5] = [1 << 20, 10 << 20, 100 << 20, 1 << 30, 10 << 30];
pub const HEAT_NAMES: [&str; 6] =
    ["Under 1 MB", "1 to 10 MB", "10 to 100 MB", "100 MB to 1 GB", "1 to 10 GB", "Over 10 GB"];

/// How large a file is, as a step from 0 to 5.
pub fn heat(bytes: u64) -> usize {
    HEAT.iter().filter(|from| bytes >= **from).count()
}

/// A folder with everything in it, or all drives.
#[derive(PartialEq, Eq)]
pub struct Space {
    pub place: Option<PathBuf>,
    /// Each comes after its folder. If there is a place, it is the first.
    shares: Vec<Share>,
    /// Those in the list, the largest first.
    rows: Vec<u32>,
    /// What is in each one, the largest first.
    inside: Vec<Vec<u32>>,
    /// What each one is, and for a folder, what most of it is. Folders without anything listed are `Other`.
    groups: Vec<Group>,
    /// Whether it is known how much of the drive each file takes, and not only how large it is.
    pub is_on_drive: bool,
}

impl Space {
    pub fn new(place: Option<PathBuf>, shares: Vec<Share>, is_on_drive: bool) -> Self {
        let mut inside = vec![Vec::new(); shares.len()];
        for (at, share) in shares.iter().enumerate() {
            if let Some(parent) = share.parent {
                inside[parent as usize].push(at as u32);
            }
        }
        let mut rows = match (&place, inside.first()) {
            (Some(_), Some(first)) => first.clone(),
            _ => (0..shares.len() as u32).filter(|at| shares[*at as usize].parent.is_none()).collect(),
        };
        rows.sort_by_key(|at| std::cmp::Reverse(shares[*at as usize].used));
        let groups = groups(&shares);
        Self { place, shares, rows, inside, groups, is_on_drive }
    }

    pub fn group(&self, at: u32) -> Group {
        self.groups[at as usize]
    }

    /// Like `heat`, and for a folder with the average of what isn't listed in it.
    pub fn heat(&self, at: u32) -> usize {
        let share = self.share(at);
        if !share.is_dir {
            return heat(share.used);
        }
        let (used, files) = match self.unlisted(at) {
            (0, _) => (share.used, share.files),
            unlisted => unlisted,
        };
        heat(used / files.max(1))
    }

    /// The same from an index that is here. `at` are the folders to begin with.
    pub fn of_index(place: Option<PathBuf>, index: &Index, at: &[u32], is_on_drive: bool) -> Self {
        let most = MOST as usize / at.len().max(1);
        let mut shares = Vec::<Share>::new();
        for folder in at {
            let start = shares.len() as u32;
            shares.extend(index.space(*folder, None, |_| None, most / 2, most).into_iter().map(|one| Share {
                parent: one.parent.map(|parent| start + parent),
                name: match one.parent {
                    None => index.path(one.id, std::path::MAIN_SEPARATOR as u8),
                    Some(_) => index.name(one.id).to_vec(),
                },
                size: one.size,
                used: one.used,
                files: one.files,
                modified: index.modified(one.id),
                is_dir: index.is_dir(one.id),
            }));
        }
        Self::new(place, shares, is_on_drive)
    }

    pub fn rows(&self) -> usize {
        self.rows.len()
    }

    pub fn share(&self, at: u32) -> &Share {
        &self.shares[at as usize]
    }

    pub fn row(&self, row: usize) -> &Share {
        self.share(self.rows[row])
    }

    /// Bytes on the drive, and files.
    pub fn total(&self) -> (u64, u64) {
        let tops = match self.place {
            Some(_) => self.shares.first().map(|_| 0).into_iter().collect(),
            None => self.rows.clone(),
        };
        let tops = tops.into_iter().map(|at: u32| self.share(at));
        tops.fold((0u64, 0), |sum, one| (sum.0.saturating_add(one.used), sum.1 + one.files))
    }

    /// Of everything, from 0 to 1.
    pub fn part(&self, row: usize) -> f32 {
        (self.row(row).used as f64 / self.total().0.max(1) as f64) as f32
    }

    /// Whether some things in the folder are too small to be listed.
    pub fn is_cut(&self) -> bool {
        self.place.is_some() && self.rows.iter().map(|row| self.share(*row).files).sum::<u64>() < self.total().1
    }

    pub fn path(&self, at: u32) -> PathBuf {
        let share = self.share(at);
        match (share.parent, &self.place) {
            (None, Some(place)) => place.clone(),
            (None, None) => folder::path_of(&share.name),
            (Some(parent), _) => self.path(parent).join(folder::path_of(&share.name)),
        }
    }

    pub fn path_of_row(&self, row: usize) -> PathBuf {
        self.path(self.rows[row])
    }

    pub fn row_of(&self, path: &Path) -> Option<usize> {
        (0..self.rows()).find(|row| self.path_of_row(*row) == path)
    }

    /// The row that this belongs to.
    pub fn row_around(&self, mut at: u32) -> Option<usize> {
        loop {
            if let Some(row) = self.rows.iter().position(|row| *row == at) {
                return Some(row);
            }
            at = self.share(at).parent?;
        }
    }

    /// The map: where everything goes that is large enough to be seen. A folder comes before what is in it.
    pub fn map(&self, place: Rect) -> Vec<Block> {
        let mut blocks = Vec::new();
        self.fill(&self.rows, self.total().0, place, 0, &mut blocks);
        blocks
    }

    /// Bytes and files in a folder that aren't listed one by one.
    fn unlisted(&self, at: u32) -> (u64, u64) {
        let share = self.share(at);
        let listed = self.inside[at as usize].iter().map(|one| self.share(*one));
        listed.fold((share.used, share.files), |left, one| {
            let files = if one.is_dir { one.files } else { 1 };
            (left.0.saturating_sub(one.used), left.1.saturating_sub(files))
        })
    }

    /// Returns what stays free.
    fn fill(&self, items: &[u32], whole: u64, place: Rect, depth: usize, blocks: &mut Vec<Block>) -> Rect {
        let sizes: Vec<_> = items.iter().map(|at| self.share(*at).used as f64).collect();
        let (places, rest) = squares(&sizes, whole as f64, place);
        for (at, place) in items.iter().zip(places) {
            let share = self.share(*at);
            // The gap between two blocks.
            let place = place.shrink(if depth == 0 { 1.5 } else { 0.5 });
            if place.width() < LEAST || place.height() < LEAST {
                continue;
            }
            let has_title = depth < 3 && place.width() >= 64.0 && place.height() >= 2.0 * TITLE;
            blocks.push(Block { at: *at, place, has_title, depth, is_rest: false });
            let mut inside = place;
            if has_title {
                inside.min.y += TITLE;
            }
            if share.is_dir {
                let inside = if has_title { inside.shrink2(vec2(2.0, 1.0)) } else { inside };
                let before = blocks.len();
                let rest = self.fill(&self.inside[*at as usize], share.used, inside, depth + 1, blocks).shrink(0.5);
                // If nothing else is drawn, the folder itself is.
                let is_seen = rest.width() >= LEAST && rest.height() >= LEAST;
                if is_seen && blocks.len() > before {
                    blocks.push(Block { at: *at, place: rest, has_title: false, depth: depth + 1, is_rest: true });
                }
            }
        }
        rest
    }
}

/// Adds up from the inside out, which works because each comes after its folder.
fn groups(shares: &[Share]) -> Vec<Group> {
    let mut sums = vec![[0u64; Group::ALL.len()]; shares.len()];
    let mut groups = vec![Group::Other; shares.len()];
    for (at, share) in shares.iter().enumerate().rev() {
        if !share.is_dir {
            groups[at] = Group::of_file(&String::from_utf8_lossy(&share.name));
            sums[at][groups[at] as usize] = share.used;
        } else if let Some((group, _)) = Group::ALL
            .iter()
            .max_by_key(|(group, _)| sums[at][*group as usize])
            .filter(|(one, _)| sums[at][*one as usize] > 0)
        {
            groups[at] = *group;
        }
        if let Some(parent) = share.parent {
            for one in 0..Group::ALL.len() {
                sums[parent as usize][one] = sums[parent as usize][one].saturating_add(sums[at][one]);
            }
        }
    }
    groups
}

/// Smaller ones can't be seen or hit.
const LEAST: f32 = 2.0;
/// The area below which a block is too small, together with the gap around it. They are sorted, so all after it are too.
const TOO_SMALL: f64 = 9.0;
/// The height of the line with the name.
pub const TITLE: f32 = 18.0;

pub struct Block {
    pub at: u32,
    pub place: Rect,
    pub has_title: bool,
    /// 0 for what is directly in the open folder.
    pub depth: usize,
    /// What is in the folder `at` without a block of its own, because it is small.
    pub is_rest: bool,
}

/// Divides a place so that each size gets its part of the area, in blocks that are as square as possible. After Bruls,
/// Huizing and van Wijk, "Squarified Treemaps" (2000). The sizes come sorted, the largest first. What they
/// leave of the whole stays free.
fn squares(sizes: &[f64], whole: f64, mut place: Rect) -> (Vec<Rect>, Rect) {
    let mut found = Vec::with_capacity(sizes.len());
    let area = f64::from(place.width()) * f64::from(place.height());
    if whole <= 0.0 || area <= 0.0 {
        return (vec![Rect::from_min_size(place.min, vec2(0.0, 0.0)); sizes.len()], place);
    }
    let scale = area / whole;
    let mut left = sizes;
    while let Some(first) = left.first() {
        let side = f64::from(place.width().min(place.height()));
        if first * scale < TOO_SMALL || side <= 0.0 {
            break;
        }
        // How far from square the worst one in a line of these would be. `most` is the first, because they are sorted.
        let worst = |sum: f64, least: f64| {
            let (sum, most, least) = (sum * scale, first * scale, (least * scale).max(1e-9));
            (side * side * most / (sum * sum)).max(sum * sum / (side * side * least))
        };
        let (mut count, mut sum) = (1, *first);
        while let Some(next) = left.get(count)
            && worst(sum + next, *next) <= worst(sum, left[count - 1])
        {
            sum += next;
            count += 1;
        }
        let depth = (sum * scale / side) as f32;
        let is_wide = place.width() >= place.height();
        let mut at = 0.0;
        for size in &left[..count] {
            let length = (size * scale / f64::from(depth)) as f32;
            let (corner, extent) = match is_wide {
                true => (vec2(0.0, at), vec2(depth, length)),
                false => (vec2(at, 0.0), vec2(length, depth)),
            };
            found.push(Rect::from_min_size(place.min + corner, extent));
            at += length;
        }
        if is_wide {
            place.min.x = (place.min.x + depth).min(place.max.x);
        } else {
            place.min.y = (place.min.y + depth).min(place.max.y);
        }
        left = &left[count..];
    }
    found.resize(sizes.len(), Rect::from_min_size(place.min, vec2(0.0, 0.0)));
    (found, place)
}

/// The smallest block here.
pub fn block_at(blocks: &[Block], at: Pos2) -> Option<&Block> {
    blocks.iter().rev().find(|block| block.place.contains(at))
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::pos2;

    fn share(parent: Option<u32>, name: &str, used: u64, is_dir: bool) -> Share {
        Share { parent, name: name.into(), size: used, used, files: u64::from(!is_dir), modified: 0, is_dir }
    }

    #[test]
    fn blocks_have_the_right_area_and_don_t_overlap() {
        let place = Rect::from_min_size(pos2(10.0, 20.0), vec2(600.0, 400.0));
        for sizes in [vec![6.0, 6.0, 4.0, 3.0, 2.0, 2.0, 1.0], vec![1000.0, 1.0, 1.0], vec![1.0; 100], vec![5.0, 0.0]] {
            let whole = sizes.iter().sum::<f64>() * 1.25;
            let (found, _) = squares(&sizes, whole, place);
            assert_eq!(found.len(), sizes.len());
            for (at, (block, size)) in found.iter().zip(&sizes).enumerate() {
                let area = f64::from(block.area());
                assert!((area - size / whole * 240_000.0).abs() < 60.0, "{size} has {area}");
                assert!(*size == 0.0 || place.expand(0.1).contains_rect(*block), "{block:?}");
                for other in &found[..at] {
                    let both = block.intersect(*other);
                    assert!(!both.is_positive() || both.area() < 1.0, "{block:?} {other:?}");
                }
            }
        }
        // As in the paper: nothing long and thin.
        let (paper, _) = squares(&[6.0, 6.0, 4.0, 3.0, 2.0, 2.0, 1.0], 24.0, place);
        assert!(paper.iter().all(|block| (0.3..3.4).contains(&(block.width() / block.height()))), "{paper:?}");
        assert_eq!(squares(&[1.0], 0.0, place).0[0].area(), 0.0);
    }

    #[test]
    fn rows_paths_and_the_map() {
        let top = if cfg!(windows) { r"C:\" } else { "/" };
        let shares = vec![
            share(None, "ignored", 100, true),
            share(Some(0), "big", 60, true),
            share(Some(0), "small.mp4", 30, false),
            share(Some(1), "inner.zip", 50, false),
        ];
        let space = Space::new(Some(top.into()), shares, true);
        assert_eq!((space.rows(), space.total()), (2, (100, 0)));
        assert_eq!(space.path_of_row(0), Path::new(top).join("big"));
        assert_eq!(space.path(3), Path::new(top).join("big").join("inner.zip"));
        assert_eq!(space.row_of(&Path::new(top).join("small.mp4")), Some(1));
        assert_eq!((space.row_around(3), space.row_around(2), space.row_around(0)), (Some(0), Some(1), None));
        assert_eq!(space.part(0), 0.6);
        let map = space.map(Rect::from_min_size(Pos2::ZERO, vec2(500.0, 300.0)));
        assert_eq!(
            map.iter().map(|block| (block.at, block.depth)).collect::<Vec<_>>(),
            [(1, 0), (3, 1), (1, 1), (2, 0)]
        );
        assert!(map[0].place.contains_rect(map[1].place));
        assert_eq!(block_at(&map, map[1].place.center()).unwrap().at, 3);
        assert!(block_at(&map, pos2(499.0, 299.0)).is_none(), "the rest stays free");

        let drives = Space::new(None, vec![share(None, "C:", 5, true), share(None, "D:", 9, true)], true);
        assert_eq!((drives.total().0, drives.row(0).name.clone()), (14, b"D:".to_vec()));
        assert_eq!(Space::new(Some(top.into()), Vec::new(), true).rows(), 0);
    }

    /// Small files that aren't listed still have their place, with their own size.
    #[test]
    fn what_is_not_listed() {
        let mut folder = share(Some(0), "in", 100 << 20, true);
        folder.files = 1001;
        let shares = vec![share(None, "top", 100 << 20, true), folder, share(Some(1), "a.mkv", 60 << 20, false)];
        let space = Space::new(Some("top".into()), shares, true);
        let map = space.map(Rect::from_min_size(Pos2::ZERO, vec2(500.0, 300.0)));
        let found: Vec<_> = map.iter().map(|block| (block.at, block.is_rest)).collect();
        assert_eq!(found, [(1, false), (2, false), (1, true)]);
        assert!(!map[1].place.intersects(map[2].place));
        let part = map[2].place.area() / map[0].place.area();
        assert!((0.3..0.42).contains(&part), "{part}");
        assert_eq!((space.heat(1), space.heat(2), space.group(1)), (0, 2, Group::Video));
    }

    /// `cargo test --release -p ggb-app time_the_map -- --ignored --nocapture`
    #[test]
    #[ignore = "only measures"]
    fn time_the_map() {
        let mut shares = vec![share(None, "top", 100_000, true)];
        for folder in 0..100 {
            shares.push(share(Some(0), "in", 1000, true));
            let parent = shares.len() as u32 - 1;
            shares.extend((0..99).map(|_| share(Some(parent), &format!("{folder}.dds"), 10, false)));
        }
        let start = std::time::Instant::now();
        let space = Space::new(Some("top".into()), shares, true);
        println!("{} items sorted out in {:?}", space.shares.len(), start.elapsed());
        let start = std::time::Instant::now();
        let blocks = (0..100).map(|_| space.map(Rect::from_min_size(Pos2::ZERO, vec2(1900.0, 900.0))).len()).max();
        println!("{blocks:?} blocks in {:?}", start.elapsed() / 100);
    }

    #[test]
    fn groups_and_sizes() {
        for (name, group) in [
            ("a.mkv", Group::Video),
            ("a.DLL", Group::Programs),
            ("a.rs", Group::Code),
            ("a.pak", Group::Data),
            ("a.resS", Group::Data),
            ("a.vhdx", Group::Archives),
            ("a.xyz", Group::Other),
            ("data.012", Group::Data),
            ("a.", Group::Other),
            ("dll", Group::Other),
        ] {
            assert_eq!(Group::of_file(name), group, "{name}");
        }
        for (at, (_, ends)) in ENDS.iter().enumerate() {
            for end in ends.split_whitespace() {
                let others = ENDS.iter().enumerate().filter(|(other, _)| *other != at);
                assert!(others.clone().all(|(_, (_, ends))| ends.split(' ').all(|one| one != end)), "{end} twice");
                assert_eq!(icons::of_file(&format!("a.{end}")), Icon::File, "{end} has an icon already");
            }
        }
        let shares = vec![
            share(None, "top", 100, true),
            share(Some(0), "in", 70, true),
            share(Some(0), "empty", 5, true),
            share(Some(1), "a.mkv", 40, false),
            share(Some(1), "b.zip", 30, false),
            share(Some(0), "c.zip", 25, false),
        ];
        let space = Space::new(Some("top".into()), shares, true);
        let found = [0, 1, 2, 3].map(|at| space.group(at));
        assert_eq!(found, [Group::Archives, Group::Video, Group::Other, Group::Video]);
        assert_eq!([0, 1 << 20, (10 << 20) - 1, 10 << 30, u64::MAX].map(heat), [0, 1, 1, 5, 5]);
    }
}
