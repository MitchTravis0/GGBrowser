//! Runs the service on real files with random permissions, and has several limited users ask it. Each
//! must get exactly what Windows lets them find by browsing.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ggb_service::access::{Rule, User};
use ggb_service::client::{Client, RunBy};
use ggb_service::protocol::{DriveState, MOST_RESULTS, Reply, Request, Results};
use ggb_service::{Service, Settings};

use crate::follow::{index_path, scan_folder};
use crate::limited::{browse, make, me, random_rule, users};
use crate::rng::Rng;

type Outcome<T = ()> = Result<T, Box<dyn Error>>;

/// Time for the service to notice a change, look again a second later, and be sure of new permissions.
const SETTLED: Duration = Duration::from_millis(4500);

struct Test {
    root: PathBuf,
    data: PathBuf,
    pipe: String,
    log: Arc<Mutex<Vec<String>>>,
    me: String,
    rng: Rng,
    shown: usize,
    hidden: usize,
}

/// `folder` must not exist yet. It and one folder beside it are deleted at the end.
pub fn run(folder: &Path, rounds: usize, seed: u64) -> Outcome {
    fs::create_dir(folder).map_err(|e| format!("can't make a new folder there: {e}"))?;
    let root = fs::canonicalize(folder)?;
    let mut test = Test {
        data: root.with_extension("data"),
        pipe: format!(r"\\.\pipe\ggbrowser-test-{}", std::process::id()),
        root,
        log: Arc::default(),
        me: me(),
        rng: Rng::new(seed),
        shown: 0,
        hidden: 0,
    };
    let result = test.run(rounds);
    for made in [&test.root, &test.data] {
        if made.exists() {
            fs::remove_dir_all(made)?;
        }
    }
    if result.is_err() {
        test.log.lock().unwrap().iter().for_each(|line| println!("service: {line}"));
    }
    result
}

/// What takes space must add up to the same files that a search finds, and name no others.
fn check_space(client: &mut Client, root: &[u8], results: &Results) -> Outcome {
    let Reply::Space(shares) = client.ask(&Request::Space { place: root.to_vec(), limit: u32::MAX })? else {
        return Err("no answer about space".into());
    };
    let files = || results.items.iter().filter(|item| !item.is_dir);
    let expected = (files().map(|item| item.size).sum::<u64>(), files().count() as u64);
    let Some(top) = shares.first() else {
        return if results.items.is_empty() { Ok(()) } else { Err("nothing takes space".into()) };
    };
    if (top.size, top.files) != expected {
        return Err(format!("{:?} instead of {expected:?} bytes and files", (top.size, top.files)).into());
    }
    let mut paths = vec![top.name.clone()];
    for share in &shares[1..] {
        let parent = share.parent.ok_or("two folders at the top")? as usize;
        paths.push([&paths[parent][..], &share.name].join(&b'\\'));
    }
    let known: BTreeSet<_> = results.items.iter().map(|item| &item.path).collect();
    match paths[1..].iter().find(|path| !known.contains(path)) {
        Some(path) => Err(format!("{} is not for them", String::from_utf8_lossy(path)).into()),
        None if paths[0] != root => Err("another folder answered".into()),
        None => Ok(()),
    }
}

/// Files of equal size must be exactly those that a search finds.
fn check_twins(client: &mut Client, root: &[u8], results: &Results) -> Outcome {
    let Reply::Twins(twins) = client.ask(&Request::Twins { place: root.to_vec(), smallest: 0, largest: u64::MAX })?
    else {
        return Err("no answer about files of equal size".into());
    };
    let mut sizes = BTreeMap::<u64, BTreeSet<&[u8]>>::new();
    for item in results.items.iter().filter(|item| !item.is_dir && item.size > 0) {
        sizes.entry(item.size).or_default().insert(&item.path);
    }
    // This test makes no hard links, so each name is a file.
    let expected: BTreeSet<_> = sizes.into_values().filter(|paths| paths.len() > 1).flatten().collect();
    let got: BTreeSet<_> = twins.items.iter().map(|item| &item.path[..]).collect();
    if got != expected || twins.items.len() != got.len() {
        return Err(format!("{} files of equal size instead of {}", twins.items.len(), expected.len()).into());
    }
    Ok(())
}

impl Test {
    fn start(&self) -> Outcome<Service> {
        let drive = String::from_utf8(index_path(&self.root)[..2].to_vec())?;
        let root = self.root.clone();
        let log = self.log.clone();
        let started = Instant::now();
        let service = Service::start(Settings {
            pipe: self.pipe.clone(),
            data: self.data.clone(),
            drives: vec![(drive, Box::new(move || scan_folder(&root)))],
            make_journal: None,
            log: Box::new(move |line| log.lock().unwrap().push(line.to_owned())),
        })?;
        let mut client = Client::connect(&self.pipe, RunBy::AlsoThisAccount)?;
        loop {
            match client.ask(&Request::Status)? {
                Reply::Status(drives) if drives[0].state == DriveState::Ready => break,
                Reply::Status(drives) if drives[0].state == DriveState::Failed => return Err("indexing failed".into()),
                _ if started.elapsed() > Duration::from_secs(60) => return Err("not ready after a minute".into()),
                _ => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        println!("ready after {:.1} s: {}", started.elapsed().as_secs_f64(), self.log.lock().unwrap().join("; "));
        Ok(service)
    }

    fn run(&mut self, rounds: usize) -> Outcome {
        make(&self.root, 0, &mut self.rng, &self.me, &mut 1);
        // Otherwise the limited users see almost nothing.
        let mut all = BTreeSet::new();
        browse(&self.root, &mut all);
        self.open_up(&self.root)?;
        for folder in all.iter().filter(|path| path.is_dir()) {
            if !self.rng.one_in(6) {
                self.open_up(folder)?;
            }
        }
        // A data folder that others can open must be refused.
        fs::create_dir(&self.data)?;
        if self.start().is_ok() {
            return Err("an open data folder was accepted".into());
        }
        fs::remove_dir(&self.data)?;

        let users = users(&self.me)?;
        let mut service = self.start()?;
        if self.start().is_ok() {
            return Err("two services got the same name".into());
        }
        // They stay connected, so what they see must change under them.
        let mut clients = self.connect(&users);
        self.check(&users, &mut clients)?;
        for round in 1..=rounds {
            (0..40).try_for_each(|_| self.change())?;
            std::thread::sleep(SETTLED);
            self.check(&users, &mut clients)?;
            self.annoy()?;
            if round == rounds.div_ceil(2) {
                clients.clear();
                drop(service);
                (0..40).try_for_each(|_| self.change())?;
                service = self.start()?;
                if !self.log.lock().unwrap().last_chunk::<2>().is_some_and(|[from, _]| from.contains("continuing")) {
                    return Err("the service did not continue from its saved index".into());
                }
                clients = self.connect(&users);
                self.check(&users, &mut clients)?;
            }
        }
        self.new_closed_folders(&mut clients)?;
        self.close_a_folder(&mut clients)?;
        println!("{} names shown to limited users, {} hidden, all as Windows has it", self.shown, self.hidden);
        if self.shown < 100 || self.hidden < 500 {
            return Err("too few to prove anything".into());
        }
        Ok(())
    }

    /// `None` for users who may not connect at all.
    fn connect(&self, users: &[(String, User)]) -> Vec<Option<Client>> {
        let connect = |user: &User| {
            user.run(|| Client::connect(&self.pipe, RunBy::AlsoThisAccount)).and_then(|client| client).ok()
        };
        let clients: Vec<_> = users.iter().map(|(_, user)| connect(user)).collect();
        let refused = users.iter().zip(&clients).filter(|(_, client)| client.is_none());
        println!("may not connect: {:?}", refused.map(|((name, _), _)| name).collect::<Vec<_>>());
        assert!(clients.iter().flatten().count() >= 5, "most users can't connect, so nothing would be tested");
        clients
    }

    fn inside(&self) -> String {
        format!("under:{}", String::from_utf8_lossy(&index_path(&self.root)))
    }

    fn check(&mut self, users: &[(String, User)], clients: &mut [Option<Client>]) -> Outcome {
        let mut all = BTreeSet::new();
        browse(&self.root, &mut all);
        let mut slowest = Duration::ZERO;
        let mut connected = 0;
        for ((name, user), client) in users.iter().zip(clients) {
            let Some(client) = client else { continue };
            connected += 1;
            let actual = user.run(|| {
                let mut found = BTreeSet::new();
                // Someone who can't list a folder above can't browse to this one.
                if self.root.ancestors().skip(1).all(|above| fs::read_dir(above).is_ok()) {
                    browse(&self.root, &mut found);
                }
                found
            })?;
            let start = Instant::now();
            let results = search(client, &self.inside(), MOST_RESULTS)?;
            slowest = slowest.max(start.elapsed());
            let got: BTreeSet<_> = results
                .items
                .iter()
                .map(|item| format!(r"\\?\{}", String::from_utf8_lossy(&item.path)).into())
                .collect();
            if got != actual || results.total != actual.len() as u64 {
                let wrong: Vec<_> = got.symmetric_difference(&actual).take(5).collect();
                return Err(format!("{name} got {} of {}: {wrong:?}", results.total, actual.len()).into());
            }
            // The count must not tell what is hidden, whatever the limit.
            if search(client, &self.inside(), 0)?.total != results.total {
                return Err(format!("{name} got another count without results").into());
            }
            check_space(client, &index_path(&self.root), &results).map_err(|why| format!("{name}: {why}"))?;
            check_twins(client, &index_path(&self.root), &results).map_err(|why| format!("{name}: {why}"))?;
            // This account, the first, sees everything.
            self.shown += if connected == 1 { 0 } else { actual.len() };
            self.hidden += all.len() - actual.len();
        }
        println!(
            "{connected} users checked, {} names; slowest answer {:.1} ms",
            all.len(),
            slowest.as_secs_f64() * 1e3
        );
        Ok(())
    }

    fn change(&mut self) -> Outcome {
        let mut all = BTreeSet::new();
        browse(&self.root, &mut all);
        let folders: Vec<_> = all.iter().filter(|path| path.is_dir()).cloned().chain([self.root.clone()]).collect();
        let all: Vec<_> = all.into_iter().collect();
        let folder = self.rng.pick(&folders).clone();
        let item = self.rng.pick(&all).clone();
        let new = folder.join(format!("new{}", self.rng.below(1_000_000)));
        // Moving a folder into itself fails, and so on. That is fine.
        let _ = match self.rng.below(8) {
            0 | 1 => fs::write(new, "x"),
            2 => fs::create_dir(new),
            3 if item.is_file() => fs::remove_file(item),
            4 | 5 => fs::rename(item, new),
            6 => self.open_up(&folder),
            _ if folder != self.root => {
                let (text, label) = random_rule(&mut self.rng, &self.me);
                Rule::parse(&text)?.apply(&folder, label)
            }
            _ => Ok(()),
        };
        Ok(())
    }

    fn open_up(&self, folder: &Path) -> std::io::Result<()> {
        Rule::parse(&format!("D:P(A;OICI;FA;;;{})(A;OICI;FR;;;WD)", self.me))?.apply(folder, false)
    }

    /// Things that no proper client does. Afterwards everything must still work.
    fn annoy(&mut self) -> Outcome {
        // All ends can be busy for a moment, so try again like the real client does.
        let open = |quality: u32| {
            let start = Instant::now();
            loop {
                let opened = OpenOptions::new().read(true).write(true).security_qos_flags(quality).open(&self.pipe);
                if opened.is_ok() || start.elapsed() > Duration::from_secs(2) {
                    break opened;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let identify = windows_sys::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION;
        let messages: [&[u8]; 6] =
            [b"", b"\xFF\xFF\xFF\xFF", b"\x02\0\0\0\x01\x09", b"\x02\0\0\0\x07\x02", b"\x40\0\0\0\x01", &[0; 100]];
        for _ in 0..10 {
            for message in messages {
                // The service may hang up in the middle of it.
                let _ = open(identify)?.write_all(message);
            }
        }
        // Those connections need a moment to end. Until then the next one could be one too many.
        std::thread::sleep(Duration::from_millis(200));
        // Someone who hides who they are gets nothing.
        let mut hidden = open(windows_sys::Win32::Storage::FileSystem::SECURITY_ANONYMOUS)?;
        Request::Search { text: self.inside(), limit: 10, order: Default::default() }.send(&mut hidden)?;
        let mut answer = Vec::new();
        let _ = hidden.read_to_end(&mut answer);
        if !answer.is_empty() {
            return Err("someone without a name got an answer".into());
        }
        let mut client = Client::connect(&self.pipe, RunBy::AlsoThisAccount)?;
        match client.ask(&Request::Search { text: "size:huge?".into(), limit: 1, order: Default::default() })? {
            Reply::Refused(_) => {}
            other => return Err(format!("a wrong query got {other:?}").into()),
        }
        // The test itself runs the service, without administrator rights. An app must not trust that.
        if Client::connect(&self.pipe, RunBy::Administrator).is_ok() {
            return Err("a service that no administrator runs was trusted".into());
        }
        self.take_all(&mut client)?;
        self.flood(&mut client)
    }

    /// Takes every connection that one user can get. Those that have one must not notice.
    fn take_all(&self, client: &mut Client) -> Outcome {
        let mut taken = Vec::new();
        let mut slowest = Duration::ZERO;
        let refusal = loop {
            let start = Instant::now();
            let mut next = Client::connect(&self.pipe, RunBy::AlsoThisAccount)?;
            let reply = next.ask(&Request::Status)?;
            slowest = slowest.max(start.elapsed());
            match reply {
                Reply::Refused(why) => break why,
                _ => taken.push(next),
            }
            if taken.len() > 100 {
                return Err("one user got more than 100 connections".into());
            }
        };
        if !refusal.contains("too many") {
            return Err(format!("refused for another reason: {refusal}").into());
        }
        // Being refused must be reliable, and free nothing.
        for _ in 0..50 {
            let mut next = Client::connect(&self.pipe, RunBy::AlsoThisAccount)?;
            if !matches!(next.ask(&Request::Status)?, Reply::Refused(_)) {
                return Err("one more connection was accepted".into());
            }
        }
        search(client, &self.inside(), 1)?;
        println!("{} more connections, then refused; slowest {:.1} ms", taken.len(), slowest.as_secs_f64() * 1e3);
        drop(taken);
        // The service needs a moment to notice.
        let start = Instant::now();
        while !matches!(Client::connect(&self.pipe, RunBy::AlsoThisAccount)?.ask(&Request::Status)?, Reply::Status(_)) {
            if start.elapsed() > Duration::from_secs(2) {
                return Err("connections were not freed".into());
            }
        }
        Ok(())
    }

    /// Connects and hangs up as fast as possible, while others want to connect and search.
    fn flood(&self, client: &mut Client) -> Outcome {
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let flood = || {
                let mut count = 0;
                while !stop.load(Ordering::Relaxed) {
                    count += usize::from(OpenOptions::new().read(true).write(true).open(&self.pipe).is_ok());
                }
                count
            };
            let floods = [scope.spawn(flood), scope.spawn(flood)];
            let (mut connecting, mut searching, mut tries) = (Duration::ZERO, Duration::ZERO, 0);
            let result = (|| -> Outcome {
                let begin = Instant::now();
                while begin.elapsed() < Duration::from_millis(700) {
                    let start = Instant::now();
                    // Whether there is a place for it doesn't matter here.
                    Client::connect(&self.pipe, RunBy::AlsoThisAccount)?.ask(&Request::Status)?;
                    connecting = connecting.max(start.elapsed());
                    let start = Instant::now();
                    search(client, &self.inside(), 1)?;
                    searching = searching.max(start.elapsed());
                    tries += 1;
                }
                Ok(())
            })();
            stop.store(true, Ordering::Relaxed);
            let count: usize = floods.into_iter().map(|flood| flood.join().unwrap()).sum();
            println!(
                "during {count} connections in 0.7 s: {tries} others, slowest {:.1} ms to connect, {:.1} ms to search",
                connecting.as_secs_f64() * 1e3,
                searching.as_secs_f64() * 1e3
            );
            result
        })
    }

    /// Files in folders that were closed before the files came must never show up, not even while the
    /// service still finds out what the folder's new permissions mean.
    fn new_closed_folders(&mut self, clients: &mut [Option<Client>]) -> Outcome {
        const COUNT: u64 = 12;
        let text = format!("freshsecret {}", self.inside());
        for i in 0..COUNT {
            let folder = self.root.join(format!("fresh{i}"));
            fs::create_dir(&folder)?;
            // The strange rights for the system make these permissions unlike any other on the drive.
            let odd = 0x120080 | self.rng.below(0x80);
            Rule::parse(&format!("D:P(A;OICI;FA;;;{})(A;;{odd:#x};;;SY)(A;;0x{:x};;;BG)", self.me, 0x100080 + i))?
                .apply(&folder, false)?;
            fs::write(folder.join("freshsecret.txt"), "")?;
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(330) {
                for client in clients.iter_mut().skip(1).flatten() {
                    if search(client, &text, 1)?.total != 0 {
                        return Err("a file in a closed folder was shown before its permissions were known".into());
                    }
                }
            }
        }
        std::thread::sleep(SETTLED);
        let seen = search(clients[0].as_mut().ok_or("this account can't connect")?, &text, 1)?.total;
        if seen != COUNT { Err(format!("only {seen} of {COUNT} new folders became visible").into()) } else { Ok(()) }
    }

    /// How long a folder's names can still be found after it was closed.
    fn close_a_folder(&mut self, clients: &mut [Option<Client>]) -> Outcome {
        let folder = self.root.join("closing");
        fs::create_dir(&folder)?;
        let all = format!("D:P(A;OICI;FA;;;{})(A;OICI;FA;;;WD)", self.me);
        Rule::parse(&all)?.apply(&self.root, false)?;
        Rule::parse(&all)?.apply(&folder, false)?;
        fs::write(folder.join("closingsecret.txt"), "")?;
        std::thread::sleep(SETTLED);
        let client = clients[1].as_mut().ok_or("the first limited user can't connect")?;
        let text = format!("closingsecret {}", self.inside());
        if search(client, &text, 1)?.total != 1 {
            println!("the limited user can't browse here, so closing a folder was not timed");
            return Ok(());
        }
        Rule::parse(&format!("D:P(A;OICI;FA;;;{})", self.me))?.apply(&folder, false)?;
        let closed = Instant::now();
        while search(client, &text, 1)?.total != 0 {
            if closed.elapsed() > Duration::from_secs(10) {
                return Err("a closed folder stayed visible".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        println!("a closed folder was hidden after {:.1} s", closed.elapsed().as_secs_f64());
        Ok(())
    }
}

fn search(client: &mut Client, text: &str, limit: u32) -> Outcome<Results> {
    match client.ask(&Request::Search { text: text.into(), limit, order: Default::default() })? {
        Reply::Results(results) if results.missing_drives == 0 => Ok(results),
        other => Err(format!("instead of results: {other:?}").into()),
    }
}
