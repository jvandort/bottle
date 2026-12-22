//! Whether an image's packages are out of date, asked of its apt repositories by bottle itself,
//! before a bottle is made of it: the host has no apt (a Mac), and a VM would take longer than the
//! answer. https://wiki.debian.org/DebianRepository/Format is what they serve.
//!
//! A repository's suite has an InRelease, which lists its indexes by their hashes. It's asked for
//! each time, with the ETag of the one bottle has, so mostly the answer is that it's the same. An
//! index (Packages) is fetched when its hash isn't the one bottle has: its packages, each with its
//! newest version, are kept in $BOTTLE_HOME/apt.
//!
//! Its signature isn't checked here. Debian's repositories are asked over https, as the others
//! are by their own URIs, and nothing's installed from what's read: apt does that, in the build, and
//! checks it all. The worst a false answer does is a needless update, or one not made.
//!
//! All by curl, as bottle-vm fetches an image: the system's, with its trust and proxies.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::features::Repository;

type Result<T> = std::result::Result<T, String>;

/// How long an answer is good for in this process: a thread and its sidecar are one question.
const GOOD_FOR: Duration = Duration::from_secs(60);
/// More than any index is, unpacked: Debian's own is about 50 MB.
const INDEX_BYTES: u64 = 1 << 30;

/// A package the image has an older version of than its repositories.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Update {
    pub name: String,
    pub from: String,
    pub to: String,
}

impl Update {
    /// As an image's label says which it was updated for.
    pub fn tried(&self) -> String {
        format!("{}={}", self.name, self.to)
    }
}

/// What came of asking: the updates there are, and why any repository didn't say.
#[derive(Debug, Default)]
pub struct Found {
    pub updates: Vec<Update>,
    pub unanswered: Vec<String>,
}

/// A repository's InRelease, being asked for or got.
struct Asking {
    at: Instant,
    release: OnceLock<Result<String>>,
}

static ASKED: LazyLock<Mutex<BTreeMap<String, Arc<Asking>>>> = LazyLock::new(Mutex::default);

fn asking(url: &str) -> Arc<Asking> {
    let mut asked = ASKED.lock().unwrap();
    if let Some(asking) = asked.get(url).filter(|a| a.at.elapsed() < GOOD_FOR) {
        return asking.clone();
    }
    let asking = Arc::new(Asking {
        at: Instant::now(),
        release: OnceLock::new(),
    });
    asked.insert(url.to_string(), asking.clone());
    asking
}

/// Asks `repositories` what they have now, without waiting for the answers, which `found` will.
pub fn ask(repositories: &[Repository]) {
    for url in repositories.iter().map(suite_url).collect::<BTreeSet<_>>() {
        let asking = asking(&url);
        std::thread::spawn(move || {
            asking.release.get_or_init(|| release(&url));
        });
    }
}

/// Which packages of `installed` (as `dpkg-query` listed them: see images::record) `repositories`
/// have newer versions of, but for those in `tried`, which an update to didn't install: apt held them
/// back, and would again.
pub fn found(installed: &str, tried: &str, repositories: &[Repository]) -> Found {
    let installed = packages(installed);
    let tried: BTreeSet<&str> = tried.split_whitespace().collect();
    let architectures: BTreeSet<&str> = installed
        .iter()
        .map(|p| p.architecture)
        .filter(|a| *a != "all")
        .collect();
    let mut found = Found::default();
    let mut newest: BTreeMap<&str, Update> = BTreeMap::new();
    let answers: Vec<Result<Vec<String>>> = std::thread::scope(|scope| {
        let asked: Vec<_> = repositories
            .iter()
            .map(|r| scope.spawn(|| indexes(r, &architectures)))
            .collect();
        asked.into_iter().map(|a| a.join().unwrap()).collect()
    });
    let mut by_name: BTreeMap<&str, Vec<&Package>> = BTreeMap::new();
    for p in &installed {
        by_name.entry(p.name).or_default().push(p);
    }
    for (repository, answer) in repositories.iter().zip(&answers) {
        let indexes = match answer {
            Ok(indexes) => indexes,
            Err(e) => {
                found
                    .unanswered
                    .push(format!("{} {}: {e}", repository.uri, repository.suite));
                continue;
            }
        };
        for there in indexes.iter().flat_map(|i| packages(i)) {
            for here in by_name.get(there.name).into_iter().flatten() {
                let same = here.architecture == there.architecture
                    || here.architecture == "all"
                    || there.architecture == "all";
                let best = newest.get(here.name).map_or(here.version, |u| &u.to);
                if same && compare(there.version, best) == Ordering::Greater {
                    let update = Update {
                        name: here.name.into(),
                        from: here.version.into(),
                        to: there.version.into(),
                    };
                    newest.insert(here.name, update);
                }
            }
        }
    }
    found.updates = newest
        .into_values()
        .filter(|u| !tried.contains(u.tried().as_str()))
        .collect();
    found
}

struct Package<'a> {
    name: &'a str,
    architecture: &'a str,
    version: &'a str,
}

/// The packages of a list, "name architecture version" a line, each after its status ("ii") where
/// dpkg-query listed them: those installed.
fn packages(list: &str) -> Vec<Package<'_>> {
    list.lines()
        .filter_map(|line| {
            let words: Vec<&str> = line.split_whitespace().collect();
            match words[..] {
                ["ii", name, architecture, version] | [name, architecture, version] => {
                    Some(Package {
                        name,
                        architecture,
                        version,
                    })
                }
                _ => None,
            }
        })
        .collect()
}

// --- the repositories -------------------------------------------------------------

/// Where a repository's suite is. Debian's, which apt asks over http, over https: apt checks its
/// signature, and this doesn't.
fn suite_url(r: &Repository) -> String {
    let uri = r.uri.trim_end_matches('/');
    let uri = match uri.strip_prefix("http://deb.debian.org/") {
        Some(path) => format!("https://deb.debian.org/{path}"),
        None => uri.to_string(),
    };
    format!("{uri}/dists/{}", r.suite)
}

/// Where what's known of the suite at `url` is kept, `what` of it.
fn kept(url: &str, what: &str) -> PathBuf {
    let digest = hex(&Sha256::digest(url.as_bytes()));
    crate::home()
        .join("apt")
        .join(format!("{}.{what}", &digest[..16]))
}

/// The InRelease of the suite at `url`, as it is now.
fn release(url: &str) -> Result<String> {
    let (body, tag) = (kept(url, "release"), kept(url, "etag"));
    let have = fs::read_to_string(&body).ok();
    let etag = have.as_ref().and_then(|_| fs::read_to_string(&tag).ok());
    let got = fetch(&format!("{url}/InRelease"), etag.as_deref())?;
    match (got, have) {
        (None, Some(have)) => Ok(have),
        (None, None) => Err("said nothing had changed since nothing".into()),
        (Some(got), _) => {
            let text = String::from_utf8_lossy(&got.body).into_owned();
            // The ETag goes last, so it's never one for an older body.
            let _ = fs::remove_file(&tag);
            write(&body, text.as_bytes())?;
            if let Some(etag) = got.etag {
                write(&tag, etag.as_bytes())?;
            }
            Ok(text)
        }
    }
}

/// The packages of `repository`'s indexes for `architectures`, as `packages` reads them.
fn indexes(repository: &Repository, architectures: &BTreeSet<&str>) -> Result<Vec<String>> {
    let url = suite_url(repository);
    let asking = asking(&url);
    let release = asking.release.get_or_init(|| release(&url)).as_ref()?;
    let listed = Listed::read(release);
    let mut found = Vec::new();
    for component in &repository.components {
        for architecture in architectures {
            let directory = format!("{component}/binary-{architecture}");
            // Without one, it has nothing for that architecture.
            if let Some((file, hash)) = listed.index(&directory) {
                found.push(index(&url, &directory, file, hash, listed.by_hash)?);
            }
        }
    }
    Ok(found)
}

/// What an InRelease says of its indexes: each one's SHA-256 by its path.
struct Listed<'a> {
    hashes: BTreeMap<&'a str, &'a str>,
    by_hash: bool,
}

impl<'a> Listed<'a> {
    fn read(release: &'a str) -> Listed<'a> {
        let mut listed = Listed {
            hashes: BTreeMap::new(),
            by_hash: false,
        };
        let mut field = "";
        for line in release.lines() {
            if let Some(entry) = line.strip_prefix(' ') {
                let words: Vec<&str> = entry.split_whitespace().collect();
                if let ("SHA256", [hash, _, path]) = (field, &words[..]) {
                    listed.hashes.insert(path, hash);
                }
            } else if let Some((name, value)) = line.split_once(':') {
                field = name;
                listed.by_hash |= name == "Acquire-By-Hash" && value.trim() == "yes";
            }
        }
        listed
    }

    /// The index in `directory`, by its file's name, and its hash: xz's, which every one of Debian's
    /// has, before what others have.
    fn index(&self, directory: &str) -> Option<(&'static str, &'a str)> {
        ["Packages.xz", "Packages.gz", "Packages"]
            .into_iter()
            .find_map(|file| {
                let hash = self.hashes.get(format!("{directory}/{file}").as_str())?;
                Some((file, *hash))
            })
    }
}

/// The packages of the index `file` in `directory`, whose SHA-256 is `hash`: as kept, else fetched
/// and kept, under the hash, a line before them.
fn index(url: &str, directory: &str, file: &str, hash: &str, by_hash: bool) -> Result<String> {
    let path = kept(url, &directory.replace('/', "-"));
    if let Some((of, packages)) = fs::read_to_string(&path)
        .ok()
        .as_ref()
        .and_then(|t| t.split_once('\n'))
        && of == hash
    {
        return Ok(packages.to_string());
    }
    let at = if by_hash {
        format!("{url}/{directory}/by-hash/SHA256/{hash}")
    } else {
        format!("{url}/{directory}/{file}")
    };
    let got = fetch(&at, None)?.ok_or("said an index hadn't changed")?;
    if hex(&Sha256::digest(&got.body)) != hash {
        return Err(format!("{at} isn't what its InRelease says"));
    }
    let text = unpacked(file, &got.body).map_err(|e| format!("{at}: {e}"))?;
    let packages = newest(&text);
    write(&path, format!("{hash}\n{packages}").as_bytes())?;
    Ok(packages)
}

fn unpacked(file: &str, body: &[u8]) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    let mut read = |from: &mut dyn Read| from.take(INDEX_BYTES).read_to_end(&mut bytes);
    if file.ends_with(".xz") {
        read(&mut lzma_rust2::XzReader::new(body, true))?;
    } else if file.ends_with(".gz") {
        read(&mut flate2::read::MultiGzDecoder::new(body))?;
    } else {
        read(&mut &body[..])?;
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// The packages an index lists, "name architecture version" a line, each at its newest.
fn newest(index: &str) -> String {
    let mut newest: BTreeMap<(&str, &str), &str> = BTreeMap::new();
    let (mut name, mut architecture, mut version) = ("", "", "");
    for line in index.lines().chain([""]) {
        if line.is_empty() {
            if !(name.is_empty() || architecture.is_empty() || version.is_empty()) {
                let best = newest.entry((name, architecture)).or_insert(version);
                if compare(version, best) == Ordering::Greater {
                    *best = version;
                }
            }
            (name, architecture, version) = ("", "", "");
        } else if let Some(value) = line.strip_prefix("Package:") {
            name = value.trim();
        } else if let Some(value) = line.strip_prefix("Architecture:") {
            architecture = value.trim();
        } else if let Some(value) = line.strip_prefix("Version:") {
            version = value.trim();
        }
    }
    newest
        .iter()
        .map(|((name, architecture), version)| format!("{name} {architecture} {version}\n"))
        .collect()
}

struct Got {
    body: Vec<u8>,
    etag: Option<String>,
}

/// What's at `url`; None if it's still what `etag` was given for.
fn fetch(url: &str, etag: Option<&str>) -> Result<Option<Got>> {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let headers = crate::home().join("apt").join(format!(
        ".headers.{}.{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    fs::create_dir_all(headers.parent().unwrap()).map_err(|e| e.to_string())?;
    let mut curl = Command::new("curl");
    // Given up on when it can't be reached, or stalls: the bottle is waiting for it.
    curl.args(["-sSfL", "--proto", "=http,https"])
        .args(["--connect-timeout", "5"])
        .args(["--speed-limit", "1000", "--speed-time", "10"])
        .arg("--dump-header")
        .arg(&headers);
    if let Some(etag) = etag {
        curl.args(["--header", &format!("If-None-Match: {etag}")]);
    }
    curl.arg(url).stdin(Stdio::null());
    let said = crate::timing::timed(|| format!("curl {url}"), || curl.output());
    let received = fs::read_to_string(&headers).unwrap_or_default();
    let _ = fs::remove_file(&headers);
    let said = said.map_err(|e| format!("curl: {e}"))?;
    if !said.status.success() {
        let why = String::from_utf8_lossy(&said.stderr);
        return Err(why.lines().last().unwrap_or("curl failed").to_string());
    }
    let (status, etag) = answer(&received);
    Ok(match status {
        304 => None,
        _ => Some(Got {
            body: said.stdout,
            etag,
        }),
    })
}

/// The status and ETag of the last response in `headers`: those before it sent curl on.
fn answer(headers: &str) -> (u32, Option<String>) {
    let (mut status, mut etag) = (0, None);
    for line in headers.lines() {
        if line.starts_with("HTTP/") {
            let code = line.split(' ').nth(1).and_then(|s| s.parse().ok());
            (status, etag) = (code.unwrap_or(0), None);
        } else if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("etag")
        {
            etag = Some(value.trim().to_string());
        }
    }
    (status, etag)
}

/// `path` written whole or not at all: other bottles being made read and write it too.
fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let partial = path.with_extension(format!(
        "partial.{}.{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    fs::write(&partial, bytes)
        .and_then(|()| fs::rename(&partial, path))
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// --- versions ---------------------------------------------------------------------

/// Which of two versions is newer, as Debian has it (deb-version(7)): by epoch, then what's
/// upstream's, then Debian's revision.
fn compare(a: &str, b: &str) -> Ordering {
    fn split(version: &str) -> (u64, &str, &str) {
        let (epoch, rest) = version.split_once(':').unwrap_or(("0", version));
        let (upstream, revision) = rest.rsplit_once('-').unwrap_or((rest, ""));
        (epoch.parse().unwrap_or(0), upstream, revision)
    }
    let (a, b) = (split(a), split(b));
    a.0.cmp(&b.0)
        .then_with(|| compare_part(a.1, b.1))
        .then_with(|| compare_part(a.2, b.2))
}

/// Text and numbers by turns: text by its characters, `~` before the end, the end before letters,
/// letters before the rest; numbers by their value.
fn compare_part(a: &str, b: &str) -> Ordering {
    fn weight(c: Option<&u8>) -> i32 {
        match c {
            Some(b'~') => -1,
            None => 0,
            Some(c) if c.is_ascii_digit() => 0,
            Some(c) if c.is_ascii_alphabetic() => i32::from(*c),
            Some(c) => i32::from(*c) + 256,
        }
    }
    fn number(s: &[u8]) -> (&[u8], &[u8]) {
        let zeros = s.iter().take_while(|c| **c == b'0').count();
        let digits = s[zeros..].iter().take_while(|c| c.is_ascii_digit()).count();
        s[zeros..].split_at(digits)
    }
    let is_text = |s: &[u8]| s.first().is_some_and(|c| !c.is_ascii_digit());
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    while !a.is_empty() || !b.is_empty() {
        while is_text(a) || is_text(b) {
            let by_text = weight(a.first()).cmp(&weight(b.first()));
            if by_text != Ordering::Equal {
                return by_text;
            }
            // Equal, and one is text: both are.
            (a, b) = (&a[1..], &b[1..]);
        }
        let ((x, after_a), (y, after_b)) = (number(a), number(b));
        let by_value = x.len().cmp(&y.len()).then_with(|| x.cmp(y));
        if by_value != Ordering::Equal {
            return by_value;
        }
        (a, b) = (after_a, after_b);
    }
    Ordering::Equal
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_ordered_as_debian_orders_them() {
        // Each older than the next.
        for ordered in [
            &[
                "1.0~beta1~svn1245",
                "1.0~beta1",
                "1.0",
                "1.0-1",
                "1.0-1+b1",
                "1.0.1",
            ][..],
            &["9.9", "10.0", "1:0.1", "2:0.0.1"],
            &[
                "1.9.16p2-3+deb13u5",
                "1.9.16p2-3+deb13u8",
                "1.9.16p2-3+deb13u10",
            ],
            &["2.1.99-1", "2.1.354-1", "2.1.355-1"],
            &["1a", "1b", "1+", "1.1"],
            &["17.0.9.0.0+9-0", "17.0.21.1.0+2-0"],
        ] {
            for (i, a) in ordered.iter().enumerate() {
                for (j, b) in ordered.iter().enumerate() {
                    assert_eq!(compare(a, b), i.cmp(&j), "{a} and {b}");
                }
            }
        }
        for (a, b) in [
            ("1.0", "0:1.0"),
            ("1.01", "1.1"),
            ("1.0", "1.0-0"),
            ("1.", "1.0"),
        ] {
            assert_eq!(compare(a, b), Ordering::Equal, "{a} and {b}");
        }
    }

    #[test]
    fn an_index_is_its_packages_at_their_newest() {
        let index = "Package: b\nVersion: 2.9\nArchitecture: arm64\nDescription: x\n Version: 9\n\n\
                     Package: b\nArchitecture: arm64\nVersion: 2.10\n\n\
                     Package: a\nVersion: 1\nArchitecture: all\n";
        assert_eq!(newest(index), "a all 1\nb arm64 2.10\n");
    }

    #[test]
    fn a_release_says_each_indexs_hash() {
        let release = "-----BEGIN PGP SIGNED MESSAGE-----\nHash: SHA256\n\nAcquire-By-Hash: yes\n\
                       MD5Sum:\n m 1 main/binary-arm64/Packages.xz\n\
                       SHA256:\n p 9 main/binary-arm64/Packages\n x 1 main/binary-arm64/Packages.xz\n\
                       \x20g 1 main/binary-amd64/Packages.gz\n\
                       SHA512:\n s 1 main/binary-arm64/Packages.xz\n";
        let listed = Listed::read(release);
        assert!(listed.by_hash);
        assert_eq!(
            listed.index("main/binary-arm64"),
            Some(("Packages.xz", "x"))
        );
        assert_eq!(
            listed.index("main/binary-amd64"),
            Some(("Packages.gz", "g"))
        );
        assert_eq!(listed.index("main/binary-riscv64"), None);
    }

    #[test]
    fn the_last_response_is_the_answer() {
        let headers = "HTTP/1.1 302 Found\r\nETag: \"a\"\r\nLocation: x\r\n\r\n\
                       HTTP/2 200 \r\netag: \"b\"\r\n\r\n";
        assert_eq!(answer(headers), (200, Some("\"b\"".into())));
        assert_eq!(answer("HTTP/2 304 \r\n\r\n"), (304, None));
    }

    #[test]
    fn debians_suites_are_asked_over_https_and_others_as_theyre_named() {
        let at = |uri: &str| {
            suite_url(&Repository {
                uri: uri.into(),
                suite: "s".into(),
                components: vec![],
                key: String::new(),
            })
        };
        assert_eq!(
            at("http://deb.debian.org/debian"),
            "https://deb.debian.org/debian/dists/s"
        );
        assert_eq!(
            at("https://e.example/apt/"),
            "https://e.example/apt/dists/s"
        );
    }
}
