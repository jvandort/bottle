//! Tests' temporary directories: made fresh, removed when dropped.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

pub struct Dir(PathBuf);

impl Dir {
    pub fn new() -> Dir {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "bottle-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        // As git reports it: /tmp may be a symlink (macOS's /var is).
        Dir(path.canonicalize().unwrap())
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The environment bottle's tests run in, for a test that reads it or bottle's home: held while the
/// test runs, so one test at a time has it (the environment is the process's, and tests run in
/// parallel). Git is configured by nothing but what a test sets, committing as Test; bottle's home
/// is a fresh one for each test.
pub struct Isolated {
    _held: std::sync::MutexGuard<'static, ()>,
    home: Dir,
}

impl Isolated {
    pub fn home(&self) -> &Path {
        self.home.path()
    }
}

pub fn isolated() -> Isolated {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let held = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let home = Dir::new();
    let vars = [
        ("BOTTLE_HOME", home.path().to_str().unwrap()),
        ("BOTTLE_VM_HOME", "/nonexistent/bottle-home"),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_AUTHOR_NAME", "Test"),
        ("GIT_AUTHOR_EMAIL", "test@example.com"),
        ("GIT_COMMITTER_NAME", "Test"),
        ("GIT_COMMITTER_EMAIL", "test@example.com"),
    ];
    for (key, value) in vars {
        // SAFETY: under the lock every test that reads the environment holds.
        unsafe { std::env::set_var(key, value) };
    }
    for key in [
        "BOTTLE_FEATURES",
        "FAKE_CLI_FAIL",
        "FAKE_CLI_MISSING",
        "BOTTLE_IDLE_SECONDS",
    ] {
        // SAFETY: as above.
        unsafe { std::env::remove_var(key) };
    }
    Isolated { _held: held, home }
}

/// Set `key` for the rest of an isolated test.
pub fn set(_: &Isolated, key: &str, value: &str) {
    // SAFETY: under the lock the Isolated holds.
    unsafe { std::env::set_var(key, value) };
}

/// A program `cargo xtask test` built for these tests, at the path it gave in `var`: the tests
/// that run one are bottle's `integration` feature's.
#[cfg(feature = "integration")]
fn given(var: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| {
        panic!(
            "${var} isn't set: these tests run with `cargo xtask test`, which builds what they run"
        )
    })
}

/// bottle, as `cargo xtask test` built it: what a test runs where bottle runs itself (a hook, say),
/// the test being another program.
#[cfg(feature = "integration")]
pub fn bottle() -> PathBuf {
    given("XTASK_BOTTLE")
}

/// bottle-standin, as `cargo xtask test` built it: the stand-ins for what bottle runs, each by the
/// name it's run as (a link to it named bottle-runner, ssh or security).
#[cfg(feature = "integration")]
pub fn standin() -> PathBuf {
    given("XTASK_BOTTLE_STANDIN")
}

/// git `args`, which must succeed; its stdout, trimmed. Never with the config of whoever runs
/// the tests, even in a test that isn't isolated: theirs could sign a commit, and ask their SSH
/// agent or gpg to.
pub fn git(args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A repo at `path`, on main, with a first commit.
pub fn repo(path: &Path) -> PathBuf {
    let p = path.to_str().unwrap();
    git(&["init", "-q", "-b", "main", p]);
    git(&["-C", p, "commit", "-q", "--allow-empty", "-m", "initial"]);
    path.to_path_buf()
}
