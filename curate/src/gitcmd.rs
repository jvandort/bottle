//! Every call curate makes to git.
//!
//! Almost all of it is plumbing, whose output is a stable interface. The two porcelain commands
//! it relies on are the user's: `git add -p` and, in read mode, `git commit`.

use std::cell::RefCell;
use std::ffi::{OsStr, OsString};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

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

/// Which git curate starts, and where: what every git it runs has in common.
///
/// Made once, from how curate itself was started, and handed down to whatever runs git, so
/// nothing about where git runs is left to the process's own working directory.
#[derive(Clone, Debug)]
pub struct Runner {
    /// The git to start, past Apple's shim.
    git: PathBuf,
    /// Where it runs.
    dir: PathBuf,
    /// GIT_DIR made absolute, when it's set. Hooks are handed a relative one.
    git_dir: Option<PathBuf>,
}

impl Runner {
    /// As curate was started: in its working directory, with the GIT_DIR it was given.
    pub fn from_env() -> std::io::Result<Runner> {
        let dir = std::env::current_dir()?;
        let git_dir = std::env::var_os("GIT_DIR").map(|given| dir.join(given));
        Ok(Runner {
            git: which_git(
                std::env::var_os("PATH").as_deref(),
                std::env::var_os("DEVELOPER_DIR").as_deref(),
                cfg!(target_os = "macos"),
                Path::new(XCODE_SELECT_LINK),
            ),
            dir,
            git_dir,
        })
    }

    /// In `dir`, with the git on PATH and no GIT_DIR, for a test.
    #[cfg(test)]
    pub fn at(dir: &Path) -> Runner {
        Runner {
            git: "git".into(),
            dir: dir.to_path_buf(),
            git_dir: None,
        }
    }

    /// Where git runs, for a process curate starts other than git.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// GIT_DIR made absolute, if curate was given one, for a process it starts other than git.
    pub fn git_dir(&self) -> Option<&Path> {
        self.git_dir.as_deref()
    }

    /// One git, to be run.
    pub fn git<S: AsRef<OsStr>>(&self, args: impl IntoIterator<Item = S>) -> Git<'_> {
        Git {
            runner: self,
            args: args.into_iter().map(|a| a.as_ref().to_owned()).collect(),
            index: None,
            env: Vec::new(),
        }
    }

    /// git, ready to be given its arguments and run, for what `Git` doesn't do, such as handing
    /// it the terminal.
    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.git);
        self.environment(&mut command, None);
        command
    }

    /// The directory and environment every process curate starts gets. GIT_INDEX_FILE is
    /// curate's to set, never inherited.
    pub fn environment(&self, command: &mut Command, index: Option<&Path>) {
        command.current_dir(&self.dir);
        command.env_remove("GIT_INDEX_FILE");
        // The git curate runs mustn't re-enter curate's own hooks.
        command.env(HOOK_GUARD, "1");
        if let Some(dir) = &self.git_dir {
            command.env("GIT_DIR", dir);
        }
        if let Some(index) = index {
            command.env("GIT_INDEX_FILE", index);
        }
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

/// One git, to be run. [`Runner::git`] makes one.
pub struct Git<'a> {
    runner: &'a Runner,
    args: Vec<OsString>,
    index: Option<PathBuf>,
    env: Vec<(OsString, OsString)>,
}

impl Git<'_> {
    pub fn index(mut self, index: impl AsRef<Path>) -> Self {
        self.index = Some(index.as_ref().to_owned());
        self
    }

    pub fn env(mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        self.env
            .push((key.as_ref().to_owned(), value.as_ref().to_owned()));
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
        let mut command = Command::new(&self.runner.git);
        command.args(&self.args);
        self.runner.environment(&mut command, self.index.as_deref());
        command.envs(self.env.iter().map(|(k, v)| (k, v)));
        // Inherited, so a passphrase prompt has the terminal. `commit-tree -S` runs gpg, which
        // finds the terminal through its stdin when GPG_TTY isn't set. output() alone would give
        // it none.
        command.stdin(Stdio::inherit());
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let argv = std::iter::once("git".to_string()).chain(shown).collect();
        timing::timed(argv, || match command.output() {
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

/// The commits on `reference` that no other ref can reach, newest first.
///
/// What's lost by deleting `reference`, give or take a reflog. `ignoring` names refs that go with
/// it. Refs can't contain glob characters, so a full ref name is safe as an --exclude pattern.
pub fn only_on(runner: &Runner, reference: &str, ignoring: &[&str]) -> Result<Vec<String>> {
    let mut args = vec!["rev-list".to_string(), reference.into(), "--not".into()];
    args.extend(
        std::iter::once(reference)
            .chain(ignoring.iter().copied())
            .map(|r| format!("--exclude={r}")),
    );
    args.push("--all".into());
    Ok(runner
        .git(&args)
        .out()?
        .split_whitespace()
        .map(String::from)
        .collect())
}

/// What merge-tree hands back for a conflicted path: stage to (mode, oid), where stage 1 is the
/// merge base, 2 is ours, and 3 is theirs.
pub type Stages = std::collections::BTreeMap<u32, (String, String)>;
pub type Conflicts = std::collections::BTreeMap<String, Stages>;

pub fn parents_of(runner: &Runner, commit: &str) -> Result<Vec<String>> {
    Ok(runner
        .git(["rev-list", "--parents", "-n", "1", commit])
        .out()?
        .split_whitespace()
        .skip(1)
        .map(String::from)
        .collect())
}

/// Author identity and message of a commit, for rebuilding it faithfully.
///
/// Forgetting this silently rewrites authorship, which nobody notices for a month. The committer
/// is deliberately whoever ran the fixup.
pub fn metadata(runner: &Runner, commit: &str) -> Result<(Vec<(String, String)>, String)> {
    let out = runner
        .git(["log", "-1", "--format=%an%n%ae%n%aI%n%B", commit])
        .out()?;
    let mut parts = out.splitn(4, '\n').map(String::from);
    let mut next = || parts.next().unwrap_or_default();
    let (name, email, date, message) = (next(), next(), next(), next());
    let env = vec![
        ("GIT_AUTHOR_NAME".to_string(), name),
        ("GIT_AUTHOR_EMAIL".to_string(), email),
        ("GIT_AUTHOR_DATE".to_string(), date),
    ];
    Ok((env, message))
}

/// A three-way merge in the object database: the tree, and None on success, or the paths that
/// conflicted, with the tree that has ordinary conflict markers in it.
pub fn merge_tree(
    runner: &Runner,
    base: &str,
    ours: &str,
    theirs: &str,
) -> Result<(String, Option<Conflicts>)> {
    let ran = runner
        .git([
            "merge-tree",
            "--write-tree",
            &format!("--merge-base={base}"),
            ours,
            theirs,
        ])
        .run();
    let text = ran.text();
    let mut lines = text.lines();
    let tree = lines.next().unwrap_or("").to_string();
    if ran.code == 0 {
        return Ok((tree, None));
    }
    if ran.code != 1 {
        let why = if ran.stderr.trim().is_empty() {
            text.trim().to_string()
        } else {
            ran.stderr.trim().to_string()
        };
        return Err(Refused(format!("merge-tree failed: {why}")));
    }
    let mut conflicts = Conflicts::new();
    for line in lines {
        if line.trim().is_empty() {
            break;
        }
        let (info, path) = line.split_once('\t').unwrap_or((line, ""));
        let fields: Vec<&str> = info.split_whitespace().collect();
        if let [mode, oid, stage] = fields[..] {
            let stage: u32 = stage.parse().unwrap_or(0);
            conflicts
                .entry(path.to_string())
                .or_default()
                .insert(stage, (mode.to_string(), oid.to_string()));
        }
    }
    Ok((tree, Some(conflicts)))
}

/// The branches, remote branches, and tags as they stood, read with one git.
///
/// For working out what to do before anything is written, such as a command's questions and its
/// lists, where git would otherwise be asked about one name at a time. Never kept past a write,
/// since it's a snapshot and curate's own writes would make it wrong.
///
/// It answers only what it's sure of. A name that's ambiguous (a tag and a branch, say), or not a
/// branch, remote branch, or tag at all, goes to git as it always did. So an answer from here is
/// the one git would give.
pub struct Refs {
    runner: Runner,
    short: std::collections::HashMap<String, String>,
    upstream: std::collections::HashMap<String, String>,
    symref: std::collections::HashMap<String, String>,
}

impl Refs {
    const UPSTREAM: &str = "@{upstream}";

    pub fn new(runner: &Runner) -> Refs {
        let out = runner
            .git([
                "for-each-ref",
                "--format=%(refname)%1f%(refname:short)%1f%(upstream)%1f%(symref)",
                "refs/heads",
                "refs/remotes",
                "refs/tags",
            ])
            .run()
            .text();
        let mut refs = Refs {
            runner: runner.clone(),
            short: Default::default(),
            upstream: Default::default(),
            symref: Default::default(),
        };
        for line in out.lines() {
            let fields: Vec<&str> = line.split('\x1f').collect();
            let [reference, short, upstream, symref] = fields[..] else {
                continue;
            };
            refs.short.insert(reference.into(), short.into());
            refs.upstream.insert(reference.into(), upstream.into());
            if !symref.is_empty() {
                refs.symref.insert(reference.into(), symref.into());
            }
        }
        refs
    }

    /// What `git rev-parse --symbolic-full-name <name>` says, or "" if nothing.
    ///
    /// `name` may end in @{upstream}. A symbolic ref (origin/HEAD) is the ref it points at, as
    /// git has it.
    pub fn full(&self, name: &str) -> String {
        let (bare, upstream) = match name.strip_suffix(Self::UPSTREAM) {
            Some(bare) => (bare, true),
            None => (name, false),
        };
        let Some(reference) = self.reference(bare) else {
            return self
                .runner
                .git(["rev-parse", "--symbolic-full-name", name])
                .out_anyway();
        };
        if upstream {
            self.upstream.get(&reference).cloned().unwrap_or_default()
        } else {
            reference
        }
    }

    /// What `git rev-parse --abbrev-ref <name>` says, or "" if nothing.
    pub fn abbrev(&self, name: &str) -> String {
        let full = self.full(name);
        if let Some(short) = self.short.get(&full) {
            return short.clone();
        }
        if full.is_empty() {
            String::new()
        } else {
            self.runner
                .git(["rev-parse", "--abbrev-ref", name])
                .out_anyway()
        }
    }

    /// The ref `name` means, symbolic refs followed, or None when only git can say.
    fn reference(&self, name: &str) -> Option<String> {
        let found: Vec<String> = if name.starts_with("refs/") {
            self.short
                .contains_key(name)
                .then(|| name.to_string())
                .into_iter()
                .collect()
        } else {
            // git's order, from `git help revisions`. More than one is ambiguous.
            [
                format!("refs/{name}"),
                format!("refs/tags/{name}"),
                format!("refs/heads/{name}"),
                format!("refs/remotes/{name}"),
                format!("refs/remotes/{name}/HEAD"),
            ]
            .into_iter()
            .filter(|c| self.short.contains_key(c))
            .collect()
        };
        let [found] = &found[..] else { return None };
        Some(
            self.symref
                .get(found)
                .cloned()
                .unwrap_or_else(|| found.clone()),
        )
    }
}

/// Whether commits should be signed: `commit.gpgSign`, which `git commit` reads and `git
/// commit-tree` doesn't.
pub fn signing(runner: &Runner) -> bool {
    runner
        .git(["config", "--type=bool", "--get", "commit.gpgsign"])
        .out_anyway()
        == "true"
}

/// A commit, and nothing else moved.
///
/// `sign` is for commits people read, such as a rebuilt clean commit or an adopted one, which are
/// signed when `commit.gpgSign` says so, as `git commit` would have. Never for curate's own
/// bookkeeping: the approved set is recorded on every `git add`, and a passphrase prompt there
/// would be absurd.
pub fn commit_tree(
    runner: &Runner,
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
    if sign && signing(runner) {
        args.push("-S".into());
    }
    args.push("-m".into());
    args.push(message.into());
    let mut git = runner.git(&args);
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
    runner: Runner,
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
    pub fn new(runner: &Runner) -> Objects {
        Objects {
            runner: runner.clone(),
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
            let mut command = self.runner.command();
            command.args(["cat-file", "--batch-command"]);
            // A process group of its own, so a Ctrl-C at the terminal, meant for a git the person
            // is running through `curate git`, doesn't end it. If it did, every lookup after it
            // would find nothing, and the review couldn't come back.
            command.process_group(0);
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
    use super::{APPLE_SHIM, Refs, Runner, which_git};
    use std::ffi::OsStr;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    use std::process::Command;

    fn git_in(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        let git = dir.join("git");
        fs::write(&git, "").unwrap();
        fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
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

    /// A temporary directory of the test's own, removed when it's dropped.
    struct Tmp(PathBuf);

    impl Tmp {
        fn new(name: &str) -> Tmp {
            let dir = std::env::temp_dir().join(format!("curate-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Tmp(dir.canonicalize().unwrap())
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    // which_git: past Apple's /usr/bin/git shim to the git it would start, with no process.
    // They need a /usr/bin/git to stand in for the shim, and pass without checking anything where
    // there's none.

    /// A developer directory with a git in it, and the link xcode-select keeps to it.
    struct Selected {
        tmp: Tmp,
        real: PathBuf,
        link: PathBuf,
    }

    fn selected(name: &str) -> Option<Selected> {
        if !Path::new(APPLE_SHIM).exists() {
            return None;
        }
        let tmp = Tmp::new(name);
        let developer = tmp.0.join("Developer");
        git_in(&developer.join("usr/bin"));
        let link = tmp.0.join("xcode_select_link");
        symlink(&developer, &link).unwrap();
        Some(Selected {
            real: developer.join("usr/bin/git"),
            link,
            tmp,
        })
    }

    impl Selected {
        fn which(&self, path: &str, developer_dir: Option<&Path>, darwin: bool) -> PathBuf {
            which_git(
                Some(OsStr::new(path)),
                developer_dir.map(Path::as_os_str),
                darwin,
                &self.link,
            )
        }
    }

    #[test]
    fn behind_the_shim_the_selected_developer_directorys_git() {
        let Some(s) = selected("behind") else { return };
        assert_eq!(s.which("/usr/bin", None, true), s.real);
    }

    #[test]
    fn developer_dir_wins_as_it_does_for_xcrun() {
        let Some(s) = selected("developer-dir") else {
            return;
        };
        let other = s.tmp.0.join("Other");
        git_in(&other.join("usr/bin"));
        assert_eq!(
            s.which("/usr/bin", Some(&other), true),
            other.join("usr/bin/git")
        );
    }

    #[test]
    fn no_real_git_there_keeps_the_shim() {
        let Some(s) = selected("no-real") else { return };
        fs::remove_file(&s.real).unwrap();
        assert_eq!(s.which("/usr/bin", None, true), Path::new(APPLE_SHIM));
    }

    #[test]
    fn another_git_first_on_path_is_the_one() {
        let Some(s) = selected("another") else { return };
        let mine = s.tmp.0.join("bin");
        git_in(&mine);
        let path = format!("{}:/usr/bin", mine.display());
        assert_eq!(s.which(&path, None, true), mine.join("git"));
    }

    #[test]
    fn only_on_a_mac() {
        let Some(s) = selected("mac") else { return };
        assert_eq!(s.which("/usr/bin", None, false), Path::new(APPLE_SHIM));
    }

    #[test]
    fn no_git_at_all_is_plain_git() {
        let Some(s) = selected("none") else { return };
        let nowhere = s.tmp.0.join("nowhere");
        assert_eq!(
            s.which(nowhere.to_str().unwrap(), None, true),
            Path::new("git")
        );
    }

    // Refs: a snapshot of the refs that answers name questions as git would.

    /// A command for `program`, without the git config of whoever runs the tests, as the
    /// integration tests' harness has it.
    fn isolated(program: impl AsRef<OsStr>) -> Command {
        let mut command = Command::new(program);
        command
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
        command
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = isolated("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    #[test]
    fn every_answer_is_gits() {
        let tmp = Tmp::new("refs");
        let repo = tmp.0.join("r");
        fs::create_dir(&repo).unwrap();
        let g = |args: &[&str]| git(&repo, args);
        g(&["init", "-q", "-b", "wip", "."]);
        fs::write(repo.join("f.txt"), "x\n").unwrap();
        g(&["add", "-A"]);
        g(&[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "-m",
            "base",
        ]);
        g(&["branch", "main"]);
        g(&["branch", "both"]);
        g(&["tag", "both"]); // a branch and a tag: ambiguous
        g(&["tag", "v1"]);
        // A remote named inside a path.
        for remote in ["origin", "bottle/dm"] {
            let bare = tmp.0.join(remote.replace('/', "-"));
            let bare = bare.to_str().unwrap();
            g(&["init", "-q", "--bare", bare]);
            g(&["remote", "add", remote, bare]);
            g(&["push", "-q", remote, "wip", "main"]);
            g(&["fetch", "-q", remote]);
        }
        g(&["remote", "set-head", "origin", "main"]); // origin/HEAD, a symbolic ref
        g(&["branch", "-q", "--set-upstream-to", "bottle/dm/wip", "wip"]);
        g(&["branch", "-q", "--set-upstream-to", "origin/main", "main"]);

        let names = [
            "wip",
            "main",
            "both",
            "v1",
            "origin/main",
            "origin/HEAD",
            "bottle/dm/wip",
            "bottle/dm/main",
            "refs/heads/wip",
            "refs/remotes/origin/main",
            "wip@{upstream}",
            "main@{upstream}",
            "both@{upstream}",
            "v1@{upstream}",
            "nope",
            "nope@{upstream}",
            "HEAD",
            "origin",
        ];
        let refs = Refs::new(&Runner::at(&repo));
        for name in names {
            for (flag, mine) in [
                ("--symbolic-full-name", refs.full(name)),
                ("--abbrev-ref", refs.abbrev(name)),
            ] {
                let theirs = isolated("git")
                    .args(["rev-parse", flag, name])
                    .current_dir(&repo)
                    .output()
                    .unwrap();
                let theirs = String::from_utf8_lossy(&theirs.stdout);
                assert_eq!(theirs.trim(), mine, "{name} {flag}");
            }
        }
    }
}
