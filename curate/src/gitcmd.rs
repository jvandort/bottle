//! Every call curate makes to git.
//!
//! Almost all of it is plumbing, whose output is a stable interface. The two porcelain commands
//! it relies on are the user's: `git add -p` and, in read mode, `git commit`.

use std::cell::RefCell;
use std::ffi::{OsStr, OsString};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::OnceLock;

use crate::error::{Refused, Result};
use crate::timing;

/// Set for the git curate runs, so curate's hooks stand aside for it.
pub const HOOK_GUARD: &str = "CURATE_IN_HOOK";

// Apple's /usr/bin/git is a shim. It runs xcrun, which finds the developer tools and only then
// starts the real git, about 9 ms a call on a Mac where the real git's whole answer takes 6. So
// curate starts the real one itself, found the way xcrun finds it but without a process. That's
// $DEVELOPER_DIR, else the directory `xcode-select -s` chose (a symlink), else the Command Line
// Tools. Anything that doesn't resolve leaves plain `git`.
const APPLE_SHIM: &str = "/usr/bin/git";
const XCODE_SELECT_LINK: &str = "/var/db/xcode_select_link";
const COMMAND_LINE_TOOLS: &str = "/Library/Developer/CommandLineTools";

fn executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The git to start: the one on PATH, or behind Apple's shim, the one it would start.
pub fn which_git(
    path: Option<&OsStr>,
    developer_dir: Option<&OsStr>,
    darwin: bool,
    selected: &Path,
) -> PathBuf {
    let found = path
        .into_iter()
        .flat_map(std::env::split_paths)
        .map(|dir| dir.join("git"))
        .find(|candidate| executable(candidate));
    let Some(found) = found else {
        return "git".into();
    };
    if !darwin || std::fs::canonicalize(&found).ok().as_deref() != Some(Path::new(APPLE_SHIM)) {
        return found;
    }
    let developer = match developer_dir.filter(|d| !d.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => std::fs::read_link(selected).unwrap_or_else(|_| COMMAND_LINE_TOOLS.into()),
    };
    let real = developer.join("usr/bin/git");
    if executable(&real) { real } else { found }
}

fn git_path() -> &'static Path {
    static GIT: OnceLock<PathBuf> = OnceLock::new();
    GIT.get_or_init(|| {
        which_git(
            std::env::var_os("PATH").as_deref(),
            std::env::var_os("DEVELOPER_DIR").as_deref(),
            cfg!(target_os = "macos"),
            Path::new(XCODE_SELECT_LINK),
        )
    })
}

/// GIT_DIR made absolute, when it's set. Hooks are handed a relative one.
static GIT_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();

pub fn absolute_git_dir() {
    GIT_DIR.get_or_init(|| {
        std::env::var_os("GIT_DIR").map(|dir| std::path::absolute(&dir).unwrap_or(dir.into()))
    });
}

/// The environment every process curate starts gets. GIT_INDEX_FILE is curate's to set, never
/// inherited.
pub fn environment(command: &mut Command, index: Option<&Path>) {
    command.env_remove("GIT_INDEX_FILE");
    // The git curate runs mustn't re-enter curate's own hooks.
    command.env(HOOK_GUARD, "1");
    if let Some(Some(dir)) = GIT_DIR.get() {
        command.env("GIT_DIR", dir);
    }
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
}

/// What a git returned.
pub struct Ran {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

impl Ran {
    pub fn ok(&self) -> bool {
        self.code == 0
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    /// Stdout without the whitespace around it, which is right for an oid and wrong for a file.
    pub fn trimmed(&self) -> String {
        self.text().trim().to_string()
    }
}

/// One git, to be run.
pub struct Git {
    args: Vec<OsString>,
    index: Option<PathBuf>,
    env: Vec<(OsString, OsString)>,
    input: Option<Vec<u8>>,
}

impl Git {
    pub fn new<S: AsRef<OsStr>>(args: impl IntoIterator<Item = S>) -> Git {
        Git {
            args: args.into_iter().map(|a| a.as_ref().to_owned()).collect(),
            index: None,
            env: Vec::new(),
            input: None,
        }
    }

    pub fn index(mut self, index: impl AsRef<Path>) -> Git {
        self.index = Some(index.as_ref().to_owned());
        self
    }

    pub fn env(mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Git {
        self.env
            .push((key.as_ref().to_owned(), value.as_ref().to_owned()));
        self
    }

    pub fn input(mut self, input: impl Into<Vec<u8>>) -> Git {
        self.input = Some(input.into());
        self
    }

    fn shown(&self) -> Vec<String> {
        self.args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    /// Run it, whatever it returns.
    pub fn run(self) -> Ran {
        let shown = self.shown();
        let mut command = Command::new(git_path());
        command.args(&self.args);
        environment(&mut command, self.index.as_deref());
        command.envs(self.env.iter().map(|(k, v)| (k, v)));
        command.stdin(if self.input.is_some() {
            Stdio::piped()
        } else {
            Stdio::inherit()
        });
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let argv = std::iter::once("git".to_string()).chain(shown).collect();
        timing::timed(argv, || {
            let output = command.spawn().and_then(|mut child| {
                if let (Some(input), Some(mut stdin)) = (self.input, child.stdin.take()) {
                    // A thread, so a git that writes before it has read everything can't
                    // deadlock against this.
                    std::thread::spawn(move || {
                        let _ = stdin.write_all(&input);
                    });
                }
                child.wait_with_output()
            });
            match output {
                Ok(output) => Ran {
                    code: output.status.code().unwrap_or(-1),
                    stdout: output.stdout,
                    stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
                },
                Err(error) => Ran {
                    code: -1,
                    stdout: Vec::new(),
                    stderr: format!("couldn't run git: {error}"),
                },
            }
        })
    }

    /// Its stdout, trimmed, or refused if it failed.
    pub fn out(self) -> Result<String> {
        let shown = self.shown().join(" ");
        let ran = self.run();
        if !ran.ok() {
            return Err(Refused(format!(
                "git {shown} failed: {}",
                ran.stderr.trim()
            )));
        }
        Ok(ran.trimmed())
    }

    /// Its stdout, trimmed, whether it failed or not.
    pub fn out_anyway(self) -> String {
        self.run().trimmed()
    }

    pub fn ok(self) -> bool {
        self.run().ok()
    }
}

/// git's stdout, trimmed, or refused if it failed.
pub fn git<S: AsRef<OsStr>>(args: impl IntoIterator<Item = S>) -> Result<String> {
    Git::new(args).out()
}

/// The commits on `reference` that no other ref can reach, newest first.
///
/// What's lost by deleting `reference`, give or take a reflog. `ignoring` names refs that go with
/// it. Refs can't contain glob characters, so a full ref name is safe as an --exclude pattern.
pub fn only_on(reference: &str, ignoring: &[&str]) -> Result<Vec<String>> {
    let mut args = vec!["rev-list".to_string(), reference.into(), "--not".into()];
    args.extend(
        std::iter::once(reference)
            .chain(ignoring.iter().copied())
            .map(|r| format!("--exclude={r}")),
    );
    args.push("--all".into());
    Ok(git(&args)?.split_whitespace().map(String::from).collect())
}

/// Whether commits should be signed: `commit.gpgSign`, which `git commit` reads and `git
/// commit-tree` doesn't.
pub fn signing() -> bool {
    Git::new(["config", "--type=bool", "--get", "commit.gpgsign"]).out_anyway() == "true"
}

/// A commit, and nothing else moved.
///
/// `sign` is for commits people read, such as a rebuilt clean commit or an adopted one, which are
/// signed when `commit.gpgSign` says so, as `git commit` would have. Never for curate's own
/// bookkeeping: the approved set is recorded on every `git add`, and a passphrase prompt there
/// would be absurd.
pub fn commit_tree(
    tree: &str,
    parents: &[String],
    message: &str,
    env: &[(String, String)],
    sign: bool,
) -> Result<String> {
    let mut args = vec!["commit-tree".to_string(), tree.into()];
    for parent in parents {
        args.push("-p".into());
        args.push(parent.clone());
    }
    if sign && signing() {
        args.push("-S".into());
    }
    args.push("-m".into());
    args.push(message.into());
    let mut git = Git::new(&args);
    for (key, value) in env {
        git = git.env(key, value);
    }
    git.out()
}

/// What names resolve to, and what objects hold, from one `git cat-file --batch-command` kept
/// open.
///
/// Most of what curate asks git is a question like "where is this branch?" or "what does this
/// file say on that side?", and a git apiece costs tens of milliseconds on macOS. This asks them
/// all of one process instead, started by the first question, so a command that asks none starts
/// nothing. Each answer is read as git has it at that moment, so what curate's own git just wrote
/// is what the next question sees.
///
/// Some names git refuses with a fatal error rather than "missing", such as `wip@{upstream}` for
/// a branch with none, and the process exits. That name resolves to nothing, as it would have for
/// `rev-parse --verify -q`, and the next question starts another.
pub struct Objects {
    process: RefCell<Option<Batch>>,
}

struct Batch {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Drop for Batch {
    fn drop(&mut self) {
        // It only reads, so there's nothing to finish.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Objects {
    pub fn new() -> Objects {
        Objects {
            process: RefCell::new(None),
        }
    }

    /// The commit (or other object) `spec` names, tags peeled, or None if it names nothing.
    pub fn rev(&self, spec: &str) -> Option<String> {
        self.ask("info", &format!("{spec}^{{}}"))
            .map(|(oid, _)| oid)
    }

    /// The tree of the commit `spec` names, or None if it names nothing.
    pub fn tree(&self, spec: &str) -> Option<String> {
        self.ask("info", &format!("{spec}^{{tree}}"))
            .map(|(oid, _)| oid)
    }

    /// An object's exact bytes (a blob's are the file's), or None if it isn't there.
    pub fn contents(&self, spec: &str) -> Option<Vec<u8>> {
        self.ask("contents", spec).map(|(_, body)| body)
    }

    /// A commit's subject, as `git log --format=%s` gives it, or "" if there's no such commit.
    pub fn subject(&self, commit: &str) -> String {
        let Some(raw) = self.contents(&format!("{commit}^{{commit}}")) else {
            return String::new();
        };
        let raw = String::from_utf8_lossy(&raw);
        let message = raw.split_once("\n\n").map_or("", |(_, message)| message);
        let paragraph = message
            .trim_start_matches('\n')
            .split("\n\n")
            .next()
            .unwrap_or("");
        paragraph
            .split('\n')
            .collect::<Vec<_>>()
            .join(" ")
            .trim()
            .to_string()
    }

    fn ask(&self, command: &str, name: &str) -> Option<(String, Vec<u8>)> {
        if name.is_empty() || name.contains('\n') {
            return None;
        }
        let mut process = self.process.borrow_mut();
        if process.is_none() {
            *process = self.start();
        }
        let batch = process.as_mut()?;
        let shown = if command == "info" {
            name.to_string()
        } else {
            format!("{command} {name}")
        };
        let answer = timing::looked_up(shown, || -> Option<Option<(String, Vec<u8>)>> {
            // None: the process is gone. Some(None): the name names nothing.
            batch
                .stdin
                .write_all(format!("{command} {name}\n").as_bytes())
                .ok()?;
            batch.stdin.flush().ok()?;
            let mut header = Vec::new();
            batch.stdout.read_until(b'\n', &mut header).ok()?;
            if header.is_empty() {
                // git gave up on this name, and exited.
                return None;
            }
            // "<oid> <type> <size>", or "<name> missing" / "<name> ambiguous".
            let header = String::from_utf8_lossy(&header);
            let fields: Vec<&str> = header.split_whitespace().collect();
            if fields.len() != 3 {
                return Some(None);
            }
            let mut body = Vec::new();
            if command == "contents" {
                let size: usize = fields[2].parse().ok()?;
                body.resize(size, 0);
                batch.stdout.read_exact(&mut body).ok()?;
                // The newline after the contents.
                batch.stdout.read_exact(&mut [0]).ok()?;
            }
            Some(Some((fields[0].to_string(), body)))
        });
        match answer {
            Some(answer) => answer,
            None => {
                *process = None;
                None
            }
        }
    }

    fn start(&self) -> Option<Batch> {
        let argv = vec!["git".into(), "cat-file".into(), "--batch-command".into()];
        timing::timed(argv, || {
            let mut command = Command::new(git_path());
            command.args(["cat-file", "--batch-command"]);
            environment(&mut command, None);
            let mut child = command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .ok()?;
            let stdin = child.stdin.take()?;
            let stdout = BufReader::new(child.stdout.take()?);
            Some(Batch {
                child,
                stdin,
                stdout,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::which_git;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::Path;

    fn git_in(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        let git = dir.join("git");
        fs::write(&git, "").unwrap();
        fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn plain_git_when_there_is_none_on_path() {
        let dir = std::env::temp_dir().join(format!("curate-which-{}-none", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(
            which_git(
                Some(dir.as_os_str()),
                None,
                false,
                Path::new("/nonexistent")
            ),
            Path::new("git")
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_first_on_path_off_a_mac() {
        let dir = std::env::temp_dir().join(format!("curate-which-{}-path", std::process::id()));
        git_in(&dir.join("a"));
        git_in(&dir.join("b"));
        let path = std::env::join_paths([dir.join("a"), dir.join("b")]).unwrap();
        assert_eq!(
            which_git(Some(&path), None, false, Path::new("/nonexistent")),
            dir.join("a/git")
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_git_that_is_not_apples_shim_is_used_as_it_is_on_a_mac() {
        let dir = std::env::temp_dir().join(format!("curate-which-{}-brew", std::process::id()));
        git_in(&dir.join("bin"));
        let developer = dir.join("dev");
        git_in(&developer.join("usr/bin"));
        let link = dir.join("link");
        symlink(&developer, &link).unwrap();
        let path = dir.join("bin");
        assert_eq!(
            which_git(Some(path.as_os_str()), None, true, &link),
            dir.join("bin/git")
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
