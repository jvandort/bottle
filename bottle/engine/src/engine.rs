//! The sandbox engine: everything bottle's threads ask of bottles.
//!
//! What they need is small -- validate a spec, create a bottle, read its state, start and delete
//! it, run commands in it with pipes or a terminal. A command runs as bottle-runner's exec, on the
//! machine the bottle is; the rest is bottles.rs's.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{ChildStderr, Command, Stdio};

use crate::bottles::{self, Known, Status};
use crate::machines::{Cli, LOCAL};
use crate::specs::Spec;
use crate::task::Task;

pub use crate::bottles::{MountRequest as Mount, Needed, Order};

/// What a command run with pipes said, and how it ended.
#[derive(Debug)]
pub struct Ran {
    pub code: i32,
    pub stdout: String,
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}

// --- what threads ask -------------------------------------------------------------

/// `task` told what a program says on its `stderr`, if that's piped, as it comes: until it's closed.
fn telling(task: &Task, stderr: Option<ChildStderr>) -> std::thread::JoinHandle<()> {
    let task = task.clone();
    std::thread::spawn(move || {
        let Some(mut stderr) = stderr else { return };
        let mut chunk = [0u8; 8192];
        loop {
            match stderr.read(&mut chunk) {
                Ok(0) => return,
                Ok(n) => task.output(&chunk[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return,
            }
        }
    })
}

/// `sender`'s stdout passed to `receiver`'s stdin, what either says on stderr told: `receiver`'s exit
/// status, `sender`'s, and what `receiver` printed.
fn passed(
    task: &Task,
    sender: &mut Command,
    receiver: &mut Command,
) -> Result<(i32, i32, String), String> {
    let name = |c: &Command| c.get_program().to_string_lossy().into_owned();
    task.guard(sender)?;
    let mut sending = sender
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", name(sender)))?;
    let pipe = sending.stdout.take().unwrap();
    let sender_said = telling(task, sending.stderr.take());
    task.guard(receiver)?;
    let mut receiving = receiver
        .stdin(pipe)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", name(receiver)))?;
    // This process's end of the pipe closed, or the sender would wait on a receiver that's gone.
    receiver.stdin(Stdio::null());
    let receiver_said = telling(task, receiving.stderr.take());
    let received = receiving.wait_with_output().map_err(|e| e.to_string())?;
    let sent = sending.wait().map_err(|e| e.to_string())?;
    let _ = sender_said.join();
    let _ = receiver_said.join();
    Ok((
        received.status.code().unwrap_or(-1),
        sent.code().unwrap_or(-1),
        String::from_utf8_lossy(&received.stdout).into_owned(),
    ))
}

/// `command`, its stdout read, `input` its stdin (else nothing); its stderr told, or dropped
/// without `check`.
fn piped(
    task: &Task,
    command: &mut Command,
    input: Option<&str>,
    check: bool,
) -> Result<Ran, String> {
    task.guard(command)?;
    let mut child = command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(if check { Stdio::piped() } else { Stdio::null() })
        .spawn()
        .map_err(|e| format!("{}: {e}", command.get_program().to_string_lossy()))?;
    if let Some(input) = input {
        let mut stdin = child.stdin.take().unwrap();
        let input = input.to_string();
        std::thread::spawn(move || {
            let _ = stdin.write_all(input.as_bytes());
        });
    }
    let telling = telling(task, child.stderr.take());
    let line =
        crate::timing::line(std::iter::once(command.get_program()).chain(command.get_args()));
    let output =
        crate::timing::timed(|| line, || child.wait_with_output()).map_err(|e| e.to_string())?;
    let _ = telling.join();
    if !output.status.success() {
        task.check()?;
    }
    Ok(Ran {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
    })
}

/// `command`, run to its end: its status. Its stderr's told. Refused if `task` was
/// cancelled, and interrupted if that's why it failed.
fn status_of(task: &Task, command: &mut Command) -> Result<std::process::ExitStatus, String> {
    task.guard(command)?;
    let program = command.get_program().to_string_lossy().into_owned();
    let line =
        crate::timing::line(std::iter::once(command.get_program()).chain(command.get_args()));
    let failed = |e: std::io::Error| format!("{program}: {e}");
    let mut child = command.stderr(Stdio::piped()).spawn().map_err(failed)?;
    let telling = telling(task, child.stderr.take());
    let status = crate::timing::timed(|| line, || child.wait()).map_err(failed)?;
    let _ = telling.join();
    if !status.success() {
        task.check()?;
    }
    Ok(status)
}

/// The spec in canonical form, or the reason it isn't one.
pub fn validate_spec(spec: &Spec) -> Result<Spec, String> {
    spec.canonical(None, "this machine")
}

/// What threads ask of bottles, for one command: what it learns of them (bottles::Known) kept
/// while it runs, so a bottle is asked about once a command, not once a step. Made by each command.
pub struct Engine {
    known: Known,
}

impl Engine {
    /// For `task`: whoever watches it is told what's done, and it stops once that's cancelled.
    pub fn new(task: Task) -> Engine {
        Engine {
            known: Known::new(task),
        }
    }

    /// The same, for what undoes what it did, which runs to the end, cancelled or not.
    pub fn undoing(&self) -> Engine {
        Engine {
            known: self.known.undoing(),
        }
    }

    pub fn task(&self) -> &Task {
        self.known.task()
    }

    /// Make the bottle `order` asks for. On this terminal: an image build shows, and a login can
    /// ask.
    pub fn create(&self, order: &Order) -> Result<(), String> {
        self.known.forget(order.name);
        crate::task::say!(self.task(), "bottles", "Creating bottle {}...", order.name);
        bottles::create(&self.known, order)?;
        Ok(())
    }

    /// Each named bottle's status (bottles::status); Missing if there's no such bottle. Asked once a
    /// command: then known.
    pub fn status(&self, names: &[String]) -> Result<BTreeMap<String, Status>, String> {
        let unknown: Vec<String> = names
            .iter()
            .filter(|n| self.known.status(n).is_none())
            .cloned()
            .collect();
        if !unknown.is_empty() {
            for row in bottles::status(self.task(), &unknown)? {
                self.known.learn(row);
            }
        }
        Ok(names
            .iter()
            .filter_map(|n| self.known.status(n).map(|row| (n.clone(), row)))
            .collect())
    }

    /// Each named bottle's status is out of date: something else may have changed it.
    pub fn forget(&self, names: &[String]) {
        for name in names {
            self.known.forget(name);
        }
    }

    /// Give a stopped bottle the memory and nested virtualization `spec` has (bottles::refit).
    pub fn refit(&self, name: &str, spec: &Spec) -> Result<(), String> {
        self.known.forget(name);
        bottles::refit(&self.known, name, spec)
    }

    /// Let a running bottle ssh to `sidecar`, made since it was (bottles::join).
    pub fn join(&self, name: &str, sidecar: &str, context: &str) -> Result<(), String> {
        bottles::join(&self.known, name, sidecar, context)?;
        self.known.forget(name);
        Ok(())
    }

    /// Give a running bottle more repos (bottles::add_mounts).
    pub fn add_mounts(
        &self,
        name: &str,
        mounts: &[Mount],
        blobless: impl Fn(&str) -> bool,
        context: &str,
    ) -> Result<(), String> {
        self.known.forget(name);
        bottles::add_mounts(&self.known, name, mounts, blobless, context)
    }

    /// Start a stopped bottle. On this terminal, as `new` is: starting can need a login.
    pub fn start(&self, name: &str) -> Result<(), String> {
        self.known.forget(name);
        bottles::start(&self.known, name).map(|_| ())
    }

    /// Stop a bottle, its disk kept (bottles::stop).
    pub fn stop(&self, name: &str) -> Result<(), String> {
        bottles::stop(&self.known, name)
    }

    pub fn delete(&self, name: &str) -> Result<(), String> {
        bottles::delete(&self.known, name)
    }

    /// Leave the bottle where it is, as bottle's no longer (bottles::abandon): its record.
    pub fn abandon(&self, name: &str) -> Result<bottles::Bottle, String> {
        bottles::abandon(&self.known, name)
    }

    /// A bottle abandoned, bottle's again, its record in thread directory `owner`.
    pub fn readopt(&self, bottle: &bottles::Bottle, owner: &Path) -> Result<(), String> {
        bottles::readopt(&self.known, bottle, owner)
    }

    /// What the bottle says to the snapshot address, until the Listening is dropped.
    pub fn listen(&self, name: &str) -> Result<crate::daemon::Listening, String> {
        self.known.serve.listen(name)
    }

    /// Record that the bottle is being used now.
    pub fn touch(&self, name: &str) -> Result<(), String> {
        bottles::touch(name)
    }

    /// What runs `argv` in the bottle (which starts it, if it's stopped), with a terminal there if
    /// `tty`, for whoever asks to run as they like.
    pub fn command(&self, name: &str, argv: &[String], tty: bool) -> Result<Command, String> {
        let command = bottles::exec_command(&self.known, name, argv, tty)?;
        self.known.started(name);
        Ok(command)
    }

    /// Run a command in the bottle, with pipes. Without `check`, a failure is the caller's to expect,
    /// so its stderr is dropped rather than shown as if something went wrong.
    pub fn run(
        &self,
        name: &str,
        argv: &[String],
        input: Option<&str>,
        check: bool,
    ) -> Result<Ran, String> {
        let mut command = self.command(name, argv, false)?;
        let ran = piped(self.task(), &mut command, input, check)?;
        if check && ran.code != 0 {
            return Err(failed(name, argv, ran.code));
        }
        Ok(ran)
    }

    /// Run a command in the bottle with its stdout, bytes and all, going to `path`. Its stderr is
    /// kept until it ends: a failure says the last of it, and a success shows it as it was said.
    pub fn run_to_file(&self, name: &str, argv: &[String], path: &Path) -> Result<(), Failed> {
        let mut command = self.command(name, argv, false)?;
        let line = crate::machines::argv(&command);
        let out = File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
        command
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(Stdio::piped());
        self.task().guard(&mut command)?;
        let output = crate::timing::timed(
            || crate::timing::line(line.iter().map(std::ffi::OsStr::new)),
            || command.output(),
        )
        .map_err(|e| format!("{}: {e}", line[0]))?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !output.status.success() {
            self.task().check()?;
            let code = output.status.code().unwrap_or(-1);
            return Err(Failed {
                code: Some(code),
                message: saying(failed(name, argv, code), &stderr),
            });
        }
        self.task().output(&output.stderr);
        Ok(())
    }

    /// Run a command in the bottle with `path` as its stdin.
    pub fn run_from_file(&self, name: &str, argv: &[String], path: &Path) -> Result<(), String> {
        let mut command = self.command(name, argv, false)?;
        let input = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let status = status_of(self.task(), command.stdin(input).stdout(Stdio::null()))?;
        if !status.success() {
            return Err(failed(name, argv, status.code().unwrap_or(-1)));
        }
        Ok(())
    }

    /// Copy a file or a directory, as `cp -r` would, between here and bottles: each side (a bottle's
    /// name, a path in it; or None, a path here). Where it went: a path here, or in `dst`'s bottle.
    pub fn copy(
        &self,
        src: (Option<&str>, &str),
        dst: (Option<&str>, &str),
    ) -> Result<String, String> {
        let sides = [self.cp_side(src)?, self.cp_side(dst)?];
        let plan = copy_commands(&sides[0], &sides[1]);
        let mut commands = Vec::new();
        for (cli, args) in &plan {
            commands.push(cli.command(args)?);
        }
        let (code, sent, stdout) = if let [only] = &mut commands[..] {
            let ran = piped(self.task(), only, None, true)?;
            (ran.code, 0, ran.stdout)
        } else {
            let [sender, receiver] = &mut commands[..] else {
                unreachable!("a copy is one command, or two");
            };
            passed(self.task(), sender, receiver)?
        };
        if code != 0 || sent != 0 {
            self.task().check()?;
            return Err("copying failed".into()); // bottle-runner has said why
        }
        let went = stdout.trim();
        Ok(match dst.0 {
            Some(_) => went
                .split_once(':')
                .map_or(went, |(_, path)| path)
                .to_string(),
            None => went.to_string(),
        })
    }

    /// A side of a copy, as bottle-runner's cp takes it, with the bottle-runner it's that one's: a bottle's
    /// (started, if it's stopped) MACHINE:PATH, on its runner's; else a path here, on this machine's.
    fn cp_side(&self, (name, path): (Option<&str>, &str)) -> Result<(Cli, String), String> {
        let Some(name) = name else {
            return Ok((Cli::on(LOCAL, self.task()), local_side(path)));
        };
        let bottle = bottles::ensure_running(&self.known, name)?;
        let runner = bottles::runner_of(self.task(), &bottle)?;
        Ok((
            runner.cli,
            format!(
                "{}:{}",
                bottle.machine(),
                if path.is_empty() { "." } else { path }
            ),
        ))
    }
}

/// That a command in a bottle failed; what it said, it said on stderr.
fn failed(name: &str, argv: &[String], code: i32) -> String {
    format!("`{}` in {name} failed (exit {code})", argv[0])
}

/// `message`, and the last lines `stderr` said, if it said any, on the same line.
fn saying(message: String, stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return message;
    }
    format!(
        "{message}: {}",
        lines[lines.len().saturating_sub(3)..].join(" / ")
    )
}

/// A command in a bottle that didn't succeed: its exit code, if it ran to one, and what to say.
#[derive(Debug)]
pub struct Failed {
    pub code: Option<i32>,
    message: String,
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// It never ran to an exit: it couldn't start, or bottle was interrupted.
impl From<String> for Failed {
    fn from(message: String) -> Self {
        Failed {
            code: None,
            message,
        }
    }
}

impl From<Failed> for String {
    fn from(failed: Failed) -> Self {
        failed.message
    }
}

/// A path here, as bottle-runner's cp takes it: a colon in a relative path would name a machine.
fn local_side(path: &str) -> String {
    if path.starts_with('/') || !path.contains(':') {
        path.to_string()
    } else {
        format!("./{path}")
    }
}

/// What copies `src` to `dst`, each a side as bottle-runner's cp takes it with the bottle-runner
/// it's that one's: one cp, if they're one bottle-runner's; else two, the first's tar on stdout
/// piped to the second. Each is the bottle-runner it runs on, and its arguments.
pub fn copy_commands(src: &(Cli, String), dst: &(Cli, String)) -> Vec<(Cli, Vec<String>)> {
    let ((src_cli, src_spec), (dst_cli, dst_spec)) = (src, dst);
    if src_cli.is(dst_cli) {
        return vec![(src_cli.clone(), strings(&["vm", "cp", src_spec, dst_spec]))];
    }
    vec![
        (src_cli.clone(), strings(&["vm", "cp", src_spec, "-"])),
        (dst_cli.clone(), strings(&["vm", "cp", "-", dst_spec])),
    ]
}

#[cfg(test)]
mod copy_tests {
    use super::*;

    #[test]
    fn what_both_ends_of_a_copy_say_is_told() {
        let heard = std::sync::Arc::new(crate::task::tests::Heard::default());
        let task = Task::new(heard.clone(), Default::default());
        let sh = |script: &str| {
            let mut command = Command::new("sh");
            command.args(["-c", script]);
            command
        };
        let mut sender = sh("printf sent; echo from >&2; exit 3");
        let mut receiver = sh("cat; echo to >&2; exit 4");
        let went = passed(&task, &mut sender, &mut receiver).unwrap();
        assert_eq!(went, (4, 3, "sent".to_string()));
        let mut said = heard.0.lock().unwrap().clone();
        said.sort();
        assert_eq!(said, ["from\n", "to\n"]);
    }

    #[test]
    fn a_copy_whose_receiver_gives_up_doesnt_wait_for_the_rest() {
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut sender = Command::new("head");
            sender.args(["-c", "10000000", "/dev/zero"]);
            let mut receiver = Command::new("sh");
            receiver.args(["-c", "exit 4"]);
            let task = crate::task::tests::unwatched();
            let _ = done.send(passed(&task, &mut sender, &mut receiver));
        });
        let went = finished.recv_timeout(std::time::Duration::from_secs(10));
        assert_eq!(went.expect("it's still waiting").unwrap().0, 4);
    }

    #[test]
    fn one_cp_on_one_runner_else_a_pipe_of_two() {
        let task = crate::task::tests::unwatched();
        let side = |on: &str, path: &str| (Cli::on(on, &task), path.to_string());
        let (here, boxed, other) = ("local", "box", "other");
        let plan = |on: &str, args: &[&str]| (on.to_string(), strings(args));
        let copy_commands =
            |src: &(Cli, String), dst: &(Cli, String)| -> Vec<(String, Vec<String>)> {
                let named = |cli: Cli| {
                    let on = ["local", "box", "other"];
                    on.into_iter()
                        .find(|on| Cli::on(on, &task).is(&cli))
                        .unwrap()
                        .to_string()
                };
                let all = super::copy_commands(src, dst).into_iter();
                all.map(|(cli, args)| (named(cli), args)).collect()
            };
        assert_eq!(
            copy_commands(&side(here, "./a"), &side(here, "m:b")),
            [plan(here, &["vm", "cp", "./a", "m:b"])]
        );
        assert_eq!(
            copy_commands(&side(boxed, "m:a"), &side(boxed, "n:b")),
            [plan(boxed, &["vm", "cp", "m:a", "n:b"])]
        );
        assert_eq!(
            copy_commands(&side(boxed, "m:a"), &side(here, "b")),
            [
                plan(boxed, &["vm", "cp", "m:a", "-"]),
                plan(here, &["vm", "cp", "-", "b"])
            ]
        );
        assert_eq!(
            copy_commands(&side(boxed, "m:a"), &side(other, "n:b"))[1],
            plan(other, &["vm", "cp", "-", "n:b"])
        );
        assert_eq!(local_side("a:b"), "./a:b");
        assert_eq!(local_side("/a:b"), "/a:b");
    }
}
