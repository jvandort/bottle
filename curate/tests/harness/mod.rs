//! What curate's tests share: a throwaway repository, and curate run in it as a person runs it.
//!
//! The terminal helpers are bottle's (bottle/tests/harness/mod.rs).
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// The curate under test, the one cargo built for these tests. Never PATH, since a test that
/// runs whatever curate you happen to have installed proves nothing about the one you changed.
pub const CURATE: &str = env!("CARGO_BIN_EXE_curate");

/// How long any one git or curate a test runs may take. Without it a curate that loops never
/// returns. The suite hangs, and a loop that writes objects goes on filling the disk long after
/// anyone stopped watching.
pub const TIMEOUT: Duration = Duration::from_secs(60);

/// For git run only to look. curate's hooks stand aside, as they do for the git curate itself
/// runs. `write-tree` and `status` write the index's caches back, which fires
/// post-index-change, which records the approved set. So a test that looked before it asserted
/// would make the recording it meant to check.
pub const LOOKING: &[(&str, &str)] = &[("CURATE_IN_HOOK", "1")];

/// Stands in for gpg, with what git needs back to call a commit signed.
const FAKE_GPG: &str = r#"#!/bin/sh
cat >/dev/null
echo "[GNUPG:] SIG_CREATED " >&2
printf -- '-----BEGIN PGP SIGNATURE-----\nfake\n-----END PGP SIGNATURE-----\n'
"#;

/// What a program run to the end did.
#[derive(Debug)]
pub struct Ran {
    /// Its exit code, or minus the signal that killed it.
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// A command for `program`, apart from the person running the tests.
///
/// Git's global and system config are left out, so a `commit.gpgSign` or a hook path of yours
/// can't change what a test sees, and so is anything a git or a curate around the test run set,
/// such as GIT_DIR when the tests run from a hook.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    for inherited in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_CEILING_DIRECTORIES",
        "CURATE_EXECUTABLE",
        "CURATE_IN_HOOK",
        "CURATE_SLOW",
    ] {
        command.env_remove(inherited);
    }
    command
}

impl Ran {
    /// This, having checked it succeeded, with what it said on stderr if it didn't.
    #[track_caller]
    pub fn ok(self) -> Ran {
        assert_eq!(self.code, 0, "{}", self.stderr);
        self
    }
}

/// `v`, sorted.
pub fn sorted<T: Ord>(mut v: Vec<T>) -> Vec<T> {
    v.sort();
    v
}

/// Every file under `dir`, at any depth.
pub fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                dirs.push(entry.path());
            } else {
                found.push(entry.path());
            }
        }
    }
    found.sort();
    found
}

/// The files under `dir` whose names `wanted` takes.
pub fn files_named(dir: &Path, wanted: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    files_under(dir)
        .into_iter()
        .filter(|path| wanted(&path.file_name().unwrap().to_string_lossy()))
        .collect()
}

/// `command` run to the end, with `input` on its stdin, or panicking after [`TIMEOUT`].
pub fn run(command: &mut Command, input: Option<&[u8]>) -> Ran {
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .unwrap_or_else(|e| panic!("running {command:?}: {e}"));
    if let Some(input) = input {
        let mut stdin = child.stdin.take().unwrap();
        let input = input.to_vec();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }
    let drain = |mut from: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut all = Vec::new();
            let _ = from.read_to_end(&mut all);
            all
        })
    };
    let stdout = drain(Box::new(child.stdout.take().unwrap()));
    let stderr = drain(Box::new(child.stderr.take().unwrap()));
    let deadline = Instant::now() + TIMEOUT;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{command:?} took longer than {TIMEOUT:?}");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
    Ran {
        code: status
            .code()
            .unwrap_or_else(|| -status.signal().unwrap_or(0)),
        stdout: text(stdout.join().unwrap()),
        stderr: text(stderr.join().unwrap()),
    }
}

/// `git args...` in `dir`, with `env` added.
pub fn git_in(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Ran {
    run(
        command("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .envs(env.iter().copied()),
        None,
    )
}

/// A throwaway git repository, driven with plumbing rather than checkouts.
///
/// Histories are built with commit-tree and update-index so the tests say exactly what they
/// mean and never depend on what happens to be checked out.
pub struct Repo {
    pub path: PathBuf,
}

impl Repo {
    pub fn new(path: &Path) -> Repo {
        let repo = Repo {
            path: path.to_path_buf(),
        };
        repo.git(&["init", "-q", "-b", "wip", "."]);
        repo.git(&["config", "user.name", "Test"]);
        repo.git(&["config", "user.email", "test@example.com"]);
        repo
    }

    /// git's output, trimmed, panicking if it failed.
    pub fn git(&self, args: &[&str]) -> String {
        self.git_env(args, &[])
    }

    pub fn git_env(&self, args: &[&str], env: &[(&str, &str)]) -> String {
        let ran = git_in(&self.path, args, env);
        assert_eq!(
            ran.code,
            0,
            "git {} failed:\n{}",
            args.join(" "),
            ran.stderr
        );
        ran.stdout.trim().to_string()
    }

    /// git run to the end, however it ended.
    pub fn git_ran(&self, args: &[&str]) -> Ran {
        git_in(&self.path, args, &[])
    }

    /// git output verbatim, for patches and other things a trim would corrupt.
    pub fn git_raw(&self, args: &[&str]) -> String {
        self.git_raw_env(args, &[])
    }

    pub fn git_raw_env(&self, args: &[&str], env: &[(&str, &str)]) -> String {
        let ran = git_in(&self.path, args, env);
        assert_eq!(
            ran.code,
            0,
            "git {} failed:\n{}",
            args.join(" "),
            ran.stderr
        );
        ran.stdout
    }

    /// curate, run here.
    pub fn curate(&self, args: &[&str]) -> Ran {
        self.curate_env(args, &[])
    }

    pub fn curate_env(&self, args: &[&str], env: &[(&str, &str)]) -> Ran {
        run(self.curate_command(args).envs(env.iter().copied()), None)
    }

    /// curate, ready to run here.
    pub fn curate_command(&self, args: &[&str]) -> Command {
        let mut curate = command(CURATE);
        curate.args(args).current_dir(&self.path);
        curate
    }

    /// The layout version this curate writes, from curate rather than from a constant here, so
    /// that a bump doesn't need the tests edited to agree.
    pub fn state_version(&self) -> String {
        let out = self.curate(&["--version"]).stdout;
        let at = out
            .find("state version ")
            .unwrap_or_else(|| panic!("{out}"));
        out[at + "state version ".len()..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect()
    }

    pub fn status_fields(&self) -> BTreeMap<String, String> {
        let out = self.curate(&["status", "--porcelain"]);
        assert_eq!(out.code, 0, "{}", out.stderr);
        fields(&out.stdout)
    }

    // Building content.

    pub fn write(&self, name: &str, text: &str) {
        fs::write(self.path.join(name), text).unwrap();
    }

    pub fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path.join(name)).unwrap()
    }

    pub fn blob(&self, text: &str) -> String {
        let ran = run(
            command("git")
                .arg("-C")
                .arg(&self.path)
                .args(["hash-object", "-w", "--stdin"]),
            Some(text.as_bytes()),
        );
        ran.stdout.trim().to_string()
    }

    pub fn commit_all(&self, message: &str) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Approve part of a file, as `git apply --cached` does for one hunk.
    pub fn stage_hunk(&self, path: &str, new: &str) {
        // --add because approving a file the working line added means adding it to the review
        // index. It isn't there yet. Harmless when it is.
        let info = format!("100644,{},{path}", self.blob(new));
        self.git(&["update-index", "--add", "--cacheinfo", &info]);
    }

    // Resolving a fixup conflict.

    /// Configure a merge tool, since `curate resolve` runs the real one.
    ///
    /// The default takes our side wholesale, which is what a person clicking through a two-line
    /// conflict would do, and is enough to make the resolution real rather than pretended.
    pub fn use_merge_tool(&self, cmd: Option<&str>) {
        self.git(&["config", "merge.tool", "fake"]);
        self.git(&[
            "config",
            "mergetool.fake.cmd",
            cmd.unwrap_or(r#"cp "$LOCAL" "$MERGED""#),
        ]);
    }

    /// Where `resolve` puts the marked-up file you resolve in.
    pub fn stage_file(&self, path: &str) -> PathBuf {
        let clean = fields(&self.curate(&["status", "--porcelain"]).stdout)["clean"].clone();
        let slug = clean["refs/heads/".len()..]
            .replace('%', "%25")
            .replace('/', "%2F");
        self.path
            .join(".git/curate/sessions")
            .join(slug)
            .join("fixup/stages")
            .join(path)
    }

    /// A remote `name` at `url`, configured as `git remote add` configures one. Newer gits'
    /// `remote add` refuses a name inside another remote's (`up/x` beside `up`), which a repo can
    /// still have, and curate has to tell apart.
    pub fn add_remote(&self, name: &str, url: &str) {
        self.git(&["config", &format!("remote.{name}.url"), url]);
        self.git(&[
            "config",
            &format!("remote.{name}.fetch"),
            &format!("+refs/heads/*:refs/remotes/{name}/*"),
        ]);
    }

    /// Signing that works without a key, for curate to be asked to do. The stand-in for gpg
    /// goes beside the repository.
    pub fn fake_gpg(&self) {
        let gpg = self.path.parent().unwrap().join("fake-gpg");
        fs::write(&gpg, FAKE_GPG).unwrap();
        fs::set_permissions(&gpg, fs::Permissions::from_mode(0o755)).unwrap();
        self.git(&["config", "gpg.program", gpg.to_str().unwrap()]);
        self.git(&["config", "user.signingkey", "test"]);
    }

    /// Whether the commit `rev` is signed.
    pub fn signed(&self, rev: &str) -> bool {
        self.git(&["cat-file", "commit", rev]).contains("gpgsig ")
    }

    // Inspecting.

    pub fn tree_of(&self, rev: &str) -> String {
        self.git(&["rev-parse", &format!("{rev}^{{tree}}")])
    }

    pub fn index_tree(&self, index: Option<&str>) -> String {
        let mut env = LOOKING.to_vec();
        if let Some(index) = index {
            env.push(("GIT_INDEX_FILE", index));
        }
        self.git_env(&["write-tree"], &env)
    }

    pub fn log(&self, rev: &str) -> Vec<String> {
        lines(&self.git(&["log", "--format=%s", rev]))
    }

    pub fn short_status(&self) -> Vec<String> {
        // git_raw, not git. The first column is a space when something is unstaged, and trim
        // eats it off the first line.
        lines(&self.git_raw_env(&["status", "--short"], LOOKING))
    }

    pub fn file_at(&self, rev: &str, path: &str) -> String {
        self.git_raw(&["cat-file", "blob", &format!("{rev}:{path}")])
    }

    /// Each file outside .git, and when it was last modified.
    pub fn mtimes(&self) -> BTreeMap<String, std::time::SystemTime> {
        let mut found = BTreeMap::new();
        let mut dirs = vec![self.path.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let entry = entry.unwrap();
                let (path, kind) = (entry.path(), entry.file_type().unwrap());
                if entry.file_name() == ".git" {
                    continue;
                }
                if kind.is_dir() {
                    dirs.push(path);
                } else if kind.is_file() {
                    let name = path.strip_prefix(&self.path).unwrap();
                    found.insert(
                        name.display().to_string(),
                        entry.metadata().unwrap().modified().unwrap(),
                    );
                }
            }
        }
        found
    }
}

/// `key=value` lines, as `status --porcelain` prints them.
pub fn fields(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// `text`'s lines, none for no text.
pub fn lines(text: &str) -> Vec<String> {
    text.lines().map(str::to_string).collect()
}

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A repository with a working line ahead of a base, ready to review, in a directory removed
/// when it's dropped.
pub struct Case {
    tmp: PathBuf,
    pub repo: Repo,
}

impl Case {
    pub fn new() -> Case {
        let made = std::env::temp_dir().join(format!(
            "curate-test{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&made);
        fs::create_dir_all(&made).unwrap();
        let tmp = made.canonicalize().unwrap();
        let root = tmp.join("r");
        fs::create_dir_all(&root).unwrap();
        Case {
            repo: Repo::new(&root),
            tmp,
        }
    }

    /// The directory the repository is in, for a test's other files.
    pub fn tmp(&self) -> &Path {
        &self.tmp
    }

    pub fn make_base(&self) -> String {
        self.repo.write("f.txt", "one\ntwo\nthree\n");
        self.repo.commit_all("base")
    }

    pub fn start(&self, base: &str) {
        let ran = self.repo.curate(&["start", "--from", base]);
        assert_eq!(ran.code, 0, "{}", ran.stderr);
    }

    /// curate run on a real terminal with `keys` typed into it, and everything it printed.
    ///
    /// A pipe is not enough, since the whole behaviour under test is gated on isatty. Each key
    /// is typed once a list is waiting for it (see [`When::Picking`]).
    pub fn on_a_terminal(&self, args: &[&str], keys: &[&str]) -> String {
        self.on_a_terminal_with(args, keys, "xterm-256color", &[])
    }

    pub fn on_a_terminal_with(
        &self,
        args: &[&str],
        keys: &[&str],
        term: &str,
        env: &[(&str, &str)],
    ) -> String {
        self.on_a_terminal_ran(args, keys, When::Picking, term, env)
            .1
    }

    /// [`Case::on_a_terminal_with`], typing each key `when` says, and how curate exited, if it
    /// had by the time the terminal closed.
    pub fn on_a_terminal_ran(
        &self,
        args: &[&str],
        keys: &[&str],
        when: When,
        term: &str,
        env: &[(&str, &str)],
    ) -> (Option<i32>, String) {
        let (master, slave) = terminal(24, 80);
        let mut command = self.repo.curate_command(args);
        command
            .env("TERM", term)
            .envs(env.iter().copied())
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave.try_clone().unwrap()));
        in_terminal(&mut command);
        let mut child = command.spawn().unwrap();
        drop(command);
        drop(slave);
        let mut terminal = fs::File::from(master);
        let mut output = Vec::new();
        let mut keys = keys.iter();
        let mut key = keys.next();
        let mut heard = Instant::now();
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if readable(&terminal, 10) {
                let mut chunk = [0u8; 4096];
                match terminal.read(&mut chunk) {
                    Ok(0) | Err(_) => break, // EIO, the child closed the terminal
                    Ok(n) => output.extend_from_slice(&chunk[..n]),
                }
                heard = Instant::now();
                continue;
            }
            if let Some(typed) = key
                && when.ready(&terminal, heard.elapsed(), &output)
            {
                terminal.write_all(typed.as_bytes()).unwrap();
                key = keys.next();
                heard = Instant::now();
            }
        }
        drop(terminal);
        // A moment to exit after closing the terminal, then killed. Its code only if it exited.
        let grace = Instant::now() + Duration::from_secs(2);
        while Instant::now() < grace && child.try_wait().unwrap().is_none() {
            std::thread::sleep(Duration::from_millis(10));
        }
        let exited = child.try_wait().unwrap();
        let _ = child.kill();
        let _ = child.wait();
        let code = exited.map(|status| {
            status
                .code()
                .unwrap_or_else(|| -status.signal().unwrap_or(0))
        });
        (code, String::from_utf8_lossy(&output).into_owned())
    }
}

/// When a terminal test types its next key.
#[derive(Clone, Copy)]
pub enum When {
    /// When a list is waiting for one. curate reads keys only in its lists, in raw mode, so
    /// this is the terminal in raw mode with nothing drawn on it for a moment. Anything typed
    /// sooner could reach the terminal in line mode, which turns a typed Enter into a newline.
    Picking,
    /// As [`When::Picking`], after a pause as long as a person's, for what has to tell a
    /// person's wait from curate's own.
    Pausing(Duration),
    /// When the terminal shows this, for a key meant for something other than a list, such as a
    /// Ctrl-C at a git that said it's waiting.
    Said(&'static str),
}

impl When {
    fn ready(self, master: &fs::File, quiet: Duration, shown: &[u8]) -> bool {
        match self {
            When::Picking => quiet >= Duration::from_millis(50) && raw(master),
            When::Pausing(pause) => quiet >= pause && raw(master),
            When::Said(text) => shown.windows(text.len()).any(|w| w == text.as_bytes()),
        }
    }
}

/// Whether the terminal whose master side this is reads keys as they're typed, not by line.
fn raw(master: &fs::File) -> bool {
    let modes = rustix::termios::tcgetattr(master).unwrap();
    !modes
        .local_modes
        .contains(rustix::termios::LocalModes::ICANON)
}

impl Drop for Case {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.tmp);
    }
}

/// A new terminal `rows` by `cols`, its master side and its slave side.
pub fn terminal(rows: u16, cols: u16) -> (OwnedFd, OwnedFd) {
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
    // Close-on-exec, so another test's child, started meanwhile on another thread, doesn't hold
    // it open. Set apart, since only Linux's openpt takes it as a flag.
    rustix::io::fcntl_setfd(&master, rustix::io::FdFlags::CLOEXEC).unwrap();
    grantpt(&master).unwrap();
    unlockpt(&master).unwrap();
    let name = ptsname(&master, Vec::new()).unwrap();
    let slave = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY)
        .open(std::ffi::OsStr::from_bytes(name.as_bytes()))
        .unwrap();
    let size = rustix::termios::Winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    rustix::termios::tcsetwinsize(&master, size).unwrap();
    (master, slave.into())
}

/// `command` run in a session of its own, with its stdin as its controlling terminal.
pub fn in_terminal(command: &mut Command) {
    // SAFETY: setsid and TIOCSCTTY between fork and exec, system calls with no allocation.
    unsafe {
        command.pre_exec(|| {
            rustix::process::setsid()?;
            rustix::process::ioctl_tiocsctty(rustix::stdio::stdin())?;
            Ok(())
        });
    }
}

/// Whether `fd` has something to read (or has ended) within `ms` milliseconds.
pub fn readable(fd: impl AsFd, ms: u32) -> bool {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let timeout = Timespec {
        tv_sec: i64::from(ms / 1000),
        tv_nsec: i64::from(ms % 1000) * 1_000_000,
    };
    poll(&mut [PollFd::new(&fd, PollFlags::IN)], Some(&timeout)).is_ok_and(|n| n > 0)
}
