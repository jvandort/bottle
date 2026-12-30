//! bottle's commands, from outside: this program as a user runs it, in a home of its own.

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BOTTLE: &str = env!("CARGO_BIN_EXE_bottle");

/// A home for bottle, short (its sockets are in it), gone with the test.
struct Home(PathBuf);

impl Home {
    fn new(tag: &str) -> Home {
        let path = PathBuf::from(format!("/tmp/fc{tag}{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Home(path)
    }

    fn run(&self, program: &Path, args: &[&str]) -> Output {
        Command::new(program)
            .args(args)
            .env("BOTTLE_HOME", &self.0)
            .env_remove("BOTTLE_CLI")
            .output()
            .unwrap()
    }

    fn bottle(&self, args: &[&str]) -> Output {
        self.run(Path::new(BOTTLE), args)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = Command::new(BOTTLE)
            .args(["serve", "stop"])
            .env("BOTTLE_HOME", &self.0)
            .output();
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn said(output: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn bottle_serve_in_the_foreground_is_the_commands_until_its_stopped() {
    let home = Home::new("f");
    let mut serving = Command::new(BOTTLE)
        .args(["serve", "start", "--foreground"])
        .env("BOTTLE_HOME", &home.0)
        .env_remove("BOTTLE_CLI")
        .spawn()
        .unwrap();
    let socket = home.0.join("serve.sock");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !socket.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let again = said(&home.bottle(&["serve", "start"])).0;
    let running = serving.try_wait().unwrap().is_none();
    home.bottle(&["serve", "stop"]);
    let status = serving.wait().unwrap();
    assert_eq!(again, "bottle serve is already running\n");
    assert!(running && status.success(), "{running} {status}");
}

#[test]
fn bottle_serve_starts_and_stops_and_says_when_it_was_already() {
    let home = Home::new("s");
    assert_eq!(
        said(&home.bottle(&["serve", "stop"])).0,
        "bottle serve isn't running\n"
    );
    assert_eq!(
        said(&home.bottle(&["serve", "start"])),
        ("Started bottle serve\n".into(), String::new())
    );
    assert_eq!(
        said(&home.bottle(&["serve", "start"])).0,
        "bottle serve is already running\n"
    );
    assert!(home.0.join("serve.sock").exists());
    assert!(home.0.join("logs/serve.log").exists());
    assert_eq!(
        said(&home.bottle(&["serve", "stop"])),
        ("Stopped bottle serve\n".into(), String::new())
    );
    assert_eq!(
        said(&home.bottle(&["serve", "stop"])).0,
        "bottle serve isn't running\n"
    );
}

#[test]
fn bottle_serve_restarts_and_only_if_running_when_asked() {
    let home = Home::new("t");
    // What a build that changed bottle runs: nothing to do, so nothing said and nothing started.
    assert_eq!(
        said(&home.bottle(&["serve", "restart", "--if-running"])),
        (String::new(), String::new())
    );
    assert!(!home.0.join("serve.sock").exists());
    assert_eq!(
        said(&home.bottle(&["serve", "restart"])),
        ("Started bottle serve\n".into(), String::new())
    );
    assert_eq!(
        said(&home.bottle(&["serve", "restart", "--if-running"])),
        ("Restarted bottle serve\n".into(), String::new())
    );
    assert_eq!(
        said(&home.bottle(&["serve", "start"])).0,
        "bottle serve is already running\n"
    );
    home.bottle(&["serve", "stop"]);
}

#[test]
fn one_running_other_code_is_restarted_first() {
    let home = Home::new("r");
    // This program, but for a byte at its end: other code, by its hash.
    let other = home.0.join("bottle-other");
    // Written by another process: a child another test forks meanwhile would hold a file open here for
    // writing, and it couldn't be run.
    let copied = Command::new("sh")
        .args(["-c", "cat \"$0\" > \"$1\" && printf x >> \"$1\"", BOTTLE])
        .arg(&other)
        .status()
        .unwrap();
    assert!(copied.success());
    fs::set_permissions(&other, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        said(&home.run(&other, &["serve", "start"])).0,
        "Started bottle serve\n"
    );
    let (out, err) = said(&home.bottle(&["serve", "start"]));
    assert_eq!(
        err,
        "bottle: bottle serve was running other code; restarting it\n"
    );
    assert_eq!(out, "Started bottle serve\n");
    let (out, err) = said(&home.bottle(&["serve", "start"]));
    assert_eq!(
        (out.as_str(), err.as_str()),
        ("bottle serve is already running\n", "")
    );
}

/// A bottle serve that isn't this one, on `home`'s control socket: answering a ping with `code`
/// (None: one from before it said) while it runs, and once it's told to shut down (or from the
/// start, if `winding_up`), taking `closing` more connections and closing them unanswered (what
/// one winding up does) before it's gone. What it was asked, in order ("closed" for each it closed).
fn pretend(
    home: &Path,
    code: Option<&str>,
    closing: usize,
    winding_up: bool,
) -> std::sync::Arc<std::sync::Mutex<Vec<String>>> {
    use std::io::{BufRead, BufReader};
    let socket = home.join("serve.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let (seen, code) = (calls.clone(), code.map(String::from));
    std::thread::spawn(move || {
        let (mut stopping, mut closing) = (winding_up, closing);
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            if stopping {
                seen.lock().unwrap().push("closed".to_string());
                closing = closing.saturating_sub(1);
                drop(stream);
                if closing == 0 {
                    let _ = fs::remove_file(&socket);
                    return;
                }
                continue;
            }
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            let message: serde_json::Value = serde_json::from_str(&line).unwrap();
            let op = message["op"].as_str().unwrap().to_string();
            seen.lock().unwrap().push(op.clone());
            let reply = match (op.as_str(), &code) {
                ("ping", None) => serde_json::json!({"ok": true}),
                ("ping", Some(code)) => serde_json::json!({"ok": true, "code": code}),
                _ => serde_json::json!({"ok": true}),
            };
            writeln!(stream, "{reply}").unwrap();
            if op == "shutdown" {
                stopping = true;
                if closing == 0 {
                    let _ = fs::remove_file(&socket);
                    return;
                }
            }
        }
    });
    calls
}

fn asked(calls: &std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> Vec<String> {
    calls.lock().unwrap().clone()
}

#[test]
fn one_that_closes_connections_as_it_stops_is_waited_out() {
    let home = Home::new("w");
    let calls = pretend(&home.0, Some("old"), 2, false);
    let (out, err) = said(&home.bottle(&["serve", "start"]));
    assert_eq!(
        err,
        "bottle: bottle serve was running other code; restarting it\n"
    );
    assert_eq!(out, "Started bottle serve\n");
    // Asked once, with the lock on changing it held, whether it runs, and its code.
    assert_eq!(asked(&calls), ["ping", "shutdown", "closed", "closed"]);
    assert_eq!(
        said(&home.bottle(&["serve", "start"])).0,
        "bottle serve is already running\n"
    );
}

#[test]
fn one_from_before_it_said_its_code_is_restarted() {
    let home = Home::new("b");
    let calls = pretend(&home.0, None, 0, false);
    assert_eq!(
        said(&home.bottle(&["serve", "start"])),
        (
            "Started bottle serve\n".into(),
            "bottle: bottle serve was running other code; restarting it\n".into()
        )
    );
    assert_eq!(asked(&calls), ["ping", "shutdown"]);
}

#[test]
fn starting_one_on_its_way_out_waits_it_out_and_starts_this() {
    let home = Home::new("o");
    let calls = pretend(&home.0, Some("old"), 2, true);
    assert_eq!(
        said(&home.bottle(&["serve", "start"])),
        ("Started bottle serve\n".into(), String::new())
    );
    assert_eq!(asked(&calls), ["closed", "closed"]);
}

#[test]
fn stopping_one_waits_till_its_gone() {
    let home = Home::new("g");
    let calls = pretend(&home.0, Some("old"), 2, false);
    assert_eq!(
        said(&home.bottle(&["serve", "stop"])),
        ("Stopped bottle serve\n".into(), String::new())
    );
    assert_eq!(asked(&calls), ["shutdown", "closed", "closed"]);
    assert!(!home.0.join("serve.sock").exists());
}

#[test]
fn bottle_vm_is_bottle_runner_with_its_arguments_and_exit_status() {
    let home = Home::new("v");
    let vm = home.0.join("vm");
    fs::write(&vm, "#!/bin/sh\necho \"$@\"\necho to stderr >&2\nexit 3\n").unwrap();
    fs::set_permissions(&vm, fs::Permissions::from_mode(0o755)).unwrap();
    let out = Command::new(BOTTLE)
        .args(["vm", "exec", "m", "-t", "--", "ls", "--help"])
        .env("BOTTLE_HOME", &home.0)
        .env("BOTTLE_RUNNER", &vm)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(
        said(&out),
        ("vm exec m -t -- ls --help\n".into(), "to stderr\n".into())
    );
}
