//! Made-up but realistic file trees.
//!
//! The mix of name styles is a guess, not measured from real drives. It should be checked
//! against one.

use ggb_core::Entry;

use crate::rng::Rng;

const WORDS: &[&str] = &[
    "data",
    "test",
    "config",
    "system",
    "windows",
    "microsoft",
    "report",
    "image",
    "index",
    "main",
    "service",
    "update",
    "user",
    "client",
    "server",
    "network",
    "file",
    "driver",
    "manager",
    "core",
    "common",
    "resource",
    "setup",
    "language",
    "icon",
    "button",
    "module",
    "package",
    "source",
    "cache",
    "temp",
    "backup",
    "project",
    "document",
    "photo",
    "music",
    "video",
    "game",
    "level",
    "texture",
    "sound",
    "shader",
    "model",
    "script",
    "style",
    "theme",
    "font",
    "color",
    "layout",
    "template",
    "view",
    "controller",
    "helper",
    "util",
    "string",
    "number",
    "array",
    "object",
    "parser",
    "reader",
    "writer",
    "stream",
    "buffer",
    "memory",
    "thread",
    "process",
    "event",
    "handler",
    "listener",
    "message",
    "queue",
    "worker",
    "task",
    "job",
    "schedule",
    "calendar",
    "invoice",
    "budget",
    "tax",
    "receipt",
    "contract",
    "letter",
    "resume",
    "notes",
    "draft",
    "final",
    "summary",
    "analysis",
    "research",
    "chapter",
    "lecture",
    "homework",
    "recipe",
    "travel",
    "holiday",
    "birthday",
    "family",
    "summer",
    "winter",
    "camera",
    "phone",
    "printer",
    "display",
    "graphics",
    "audio",
    "input",
    "output",
    "keyboard",
    "mouse",
    "bluetooth",
    "wireless",
    "security",
    "policy",
    "certificate",
    "crypto",
    "password",
    "account",
    "profile",
    "session",
    "login",
    "register",
    "search",
    "filter",
    "sort",
    "query",
    "database",
    "table",
    "column",
    "record",
    "field",
    "export",
    "import",
    "download",
    "upload",
    "sync",
    "cloud",
    "storage",
    "archive",
    "compress",
    "install",
    "uninstall",
    "repair",
    "diagnostic",
    "monitor",
    "performance",
    "benchmark",
    "debug",
    "release",
    "build",
    "compile",
    "link",
    "library",
    "framework",
    "runtime",
    "kernel",
    "shell",
    "terminal",
    "console",
    "editor",
    "browser",
    "window",
    "dialog",
    "menu",
    "toolbar",
    "status",
    "progress",
    "notification",
    "alert",
    "error",
    "warning",
    "assembly",
    "component",
    "interface",
    "abstract",
    "factory",
    "builder",
    "adapter",
    "proxy",
    "provider",
    "context",
];
const COMMON_NAMES: &[&str] = &[
    "index.js",
    "package.json",
    "README.md",
    "LICENSE",
    "desktop.ini",
    "Thumbs.db",
    "__init__.py",
    "index.d.ts",
    ".gitignore",
    "tsconfig.json",
    "manifest.json",
    "CMakeLists.txt",
    "mod.rs",
    "main.py",
    "settings.json",
    "favicon.ico",
];
const FOLDERS: &[&str] = &[
    "src",
    "lib",
    "bin",
    "node_modules",
    "dist",
    "test",
    "docs",
    "assets",
    "images",
    "en-US",
    "x64",
    "Cache",
    "AppData",
    "Local",
    "Roaming",
    "Program Files",
    "resources",
    "include",
    ".git",
    "__pycache__",
];
const CODE: &[&str] = &["js", "ts", "py", "rs", "h", "cpp", "json", "map", "md", "css", "html", "xml", "java", "cs"];
const SYSTEM: &[&str] = &["dll", "exe", "sys", "mui", "cat", "manifest", "inf", "pdb"];
const DOCUMENTS: &[&str] = &["pdf", "docx", "xlsx", "txt", "pptx", "odt", "PDF", "csv"];
const BINARY: &[&str] = &["", "", ".bin", ".cache", ".dat", ".tmp", ".log"];
const OTHER_SCRIPTS: &[&str] = &[
    "отчёт",
    "Фотографии",
    "документ",
    "写真",
    "報告書",
    "新しいフォルダー",
    "文档",
    "새 폴더",
    "Übersicht",
    "Ärzte",
    "Résumé",
    "façade",
    "αρχείο",
    "ΣΊΣΥΦΟΣ",
    "ملف",
    "मेरी फ़ाइल",
    "🎉 party",
    "İstanbul",
    "Straße",
    "cafe\u{301}",
];
const INVALID: &[&[u8]] = &[b"\xED\xA0\x80", b"\xED\xBF\xBF", b"\xFF", b"\xC3", b"\xE2\x82", b"\x80\x80"];

/// Folders deep in one chain, and the share of files in one huge folder.
const DEEP_CHAIN: usize = 200;
const HUGE_FOLDER_SHARE: usize = 10;

pub struct Generator {
    rng: Rng,
    count: usize,
    /// ID and depth of each folder.
    folders: Vec<(u32, usize)>,
    current: (u32, usize),
    last_file: (u64, i64),
    name: Vec<u8>,
}

impl Generator {
    /// Entries come out of `next_entry` with IDs counting up from zero.
    pub fn new(count: usize, seed: u64) -> Self {
        Self { rng: Rng::new(seed), count, folders: Vec::new(), current: (0, 0), last_file: (0, 0), name: Vec::new() }
    }

    pub fn next_entry(&mut self, id: usize) -> Entry<'_> {
        self.name.clear();
        let modified = 1_262_304_000 + self.rng.below(16 * 365 * 86_400) as i64;
        if id == 0 {
            self.name.extend_from_slice(b"C:");
            self.folders.push((0, 0));
            return Entry { name: &self.name, parent: None, size: 0, used: 0, modified, is_dir: true };
        }

        let deep_from = self.count / 3;
        let deep = (deep_from..deep_from + DEEP_CHAIN.min(self.count / 20)).contains(&id);
        let huge_from = self.count / 2;
        let huge = (huge_from..huge_from + self.count / HUGE_FOLDER_SHARE).contains(&id);
        if huge {
            self.current = self.folders[self.folders.len() / 2];
        } else if !deep && self.rng.one_in(8) {
            self.current = *self.rng.pick(&self.folders);
        }
        let (folder, depth) = self.current;
        let parent = Some(folder);

        if deep || (!huge && self.rng.one_in(8)) {
            self.folder_name();
            let new = (id as u32, depth + 1);
            self.folders.push(new);
            // New folders are usually filled straight away, but going deeper gets less likely.
            if deep || self.rng.below(14) > depth {
                self.current = new;
            }
            return Entry { name: &self.name, parent, size: 0, used: 0, modified, is_dir: true };
        }
        self.file_name();
        // A hard link: another name for the previous file.
        if !self.rng.one_in(200) {
            let bits = self.rng.skewed(36) as u32;
            self.last_file = (self.rng.next_u64() & ((1 << bits) - 1), modified);
        }
        let (size, modified) = self.last_file;
        Entry { name: &self.name, parent, size, used: size, modified, is_dir: false }
    }

    /// Only a name, for changing a tree afterwards.
    pub fn next_name(&mut self, is_dir: bool) -> &[u8] {
        self.name.clear();
        if is_dir {
            self.folder_name()
        } else {
            self.file_name()
        }
        &self.name
    }

    fn add(&mut self, text: &str) {
        self.name.extend_from_slice(text.as_bytes());
    }

    fn word(&mut self) -> &'static str {
        WORDS[self.rng.skewed(WORDS.len())]
    }

    fn capitalised(&mut self) {
        let start = self.name.len();
        let word = self.word();
        self.add(word);
        self.name[start].make_ascii_uppercase();
    }

    fn hex(&mut self, digits: usize) {
        for _ in 0..digits {
            let digit = self.rng.below(16);
            self.name.push(b"0123456789abcdef"[digit]);
        }
    }

    fn extension(&mut self, choices: &[&str]) {
        let extension = choices[self.rng.skewed(choices.len())];
        self.name.push(b'.');
        self.add(extension);
    }

    fn folder_name(&mut self) {
        match self.rng.below(100) {
            0..40 => {
                let name = self.rng.pick(FOLDERS);
                self.add(name);
            }
            40..60 => {
                self.capitalised();
                self.add(" ");
                self.capitalised();
            }
            60..95 => {
                let (a, b) = (self.word(), self.word());
                self.add(&format!("{a}-{b}"));
            }
            _ => {
                let name = self.rng.pick(OTHER_SCRIPTS);
                self.add(name);
            }
        }
    }

    fn file_name(&mut self) {
        match self.rng.below(1000) {
            // Code
            0..250 => {
                let word = self.word();
                self.add(word);
                for _ in 0..self.rng.below(3) {
                    let word = self.word();
                    self.add(if word.len().is_multiple_of(2) { "_" } else { "-" });
                    self.add(word);
                }
                self.extension(CODE);
            }
            250..320 => {
                self.capitalised();
                self.capitalised();
                self.extension(CODE);
            }
            // System files
            320..450 => {
                let (a, b, n) = (self.word(), self.word(), self.rng.below(100));
                self.add(&format!("{}{b}{n}", &a[..a.len().min(4)]));
                self.extension(SYSTEM);
            }
            450..520 => {
                let (a, b) = (self.word(), self.word());
                let build = 20_000 + self.rng.below(7000);
                self.add(&format!("amd64_microsoft-windows-{a}-{b}_31bf3856ad364e35_10.0.{build}.1_none_"));
                self.hex(16);
                self.extension(SYSTEM);
            }
            // Caches
            520..680 => {
                let digits = *self.rng.pick(&[8, 16, 32, 40]);
                self.hex(digits);
                let end = self.rng.pick(BINARY);
                self.add(end);
            }
            // Photos
            680..760 => {
                let r = &mut self.rng;
                let name = format!(
                    "IMG_20{:02}{:02}{:02}_{:06}.jpg",
                    10 + r.below(16),
                    1 + r.below(12),
                    1 + r.below(28),
                    r.below(240_000),
                );
                self.add(&name);
            }
            // Documents
            760..850 => {
                self.capitalised();
                for _ in 0..self.rng.below(4) {
                    let word = self.word();
                    self.add(" ");
                    self.add(word);
                }
                if self.rng.one_in(4) {
                    let copy = self.rng.below(9) + 1;
                    self.add(&format!(" ({copy})"));
                }
                self.extension(DOCUMENTS);
            }
            850..968 => {
                let name = self.rng.pick(COMMON_NAMES);
                self.add(name);
            }
            968..998 => {
                let name = self.rng.pick(OTHER_SCRIPTS);
                self.add(name);
                let number = self.rng.below(1000);
                self.add(&format!(" {number}"));
                self.extension(DOCUMENTS);
            }
            // Invalid Unicode
            998 => {
                let bytes = *self.rng.pick(INVALID);
                self.capitalised();
                self.name.extend_from_slice(bytes);
                self.capitalised();
                self.extension(CODE);
            }
            // As long as Windows allows
            _ => {
                while self.name.len() < 251 {
                    let word = self.word();
                    self.add(word);
                    self.add(" ");
                }
                self.name.truncate(251);
                self.add(".txt");
            }
        }
    }
}
