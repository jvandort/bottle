//! A drone: a thread's bottle on a runner, its machine answered by bottle serve here, through the
//! forward bottle serve keeps to the runner (the stand-in ssh makes one a symlink there to the
//! socket here). The test is the runner's bottle-runner: it gives the socket the machine's routes name
//! a connection its guest opened, PROXY header and all. And a runner detached to be turned off, and
//! attached again.

mod harness;

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use harness::{Bottle, Runner};
use serde_json::json;

const FETCH: &[u8] = b"GET /workspace/project/origin/info/refs?service=git-upload-pack HTTP/1.1\r\nHost: git.bottle.internal\r\n\r\n";
const PUSH: &[u8] = b"GET /workspace/project/agent/info/refs?service=git-receive-pack HTTP/1.1\r\nHost: git.bottle.internal\r\n\r\n";

/// A thread `t` on runner box, its repo a clone of an upstream that gets commits the repo never
/// fetched (named as the repo is, so the repo's name, which is its origin's, stays the same).
struct Drone {
    f: Bottle,
    box_: Runner,
    upstream: PathBuf,
    machine: String,
}

impl Drone {
    fn new() -> Drone {
        let mut f = Bottle::new();
        let box_ = f.add_runner("box");
        let upstream = f.make_repo("upstream/project");
        let repo = f.repo.display().to_string();
        f.git(&[
            "-C",
            &repo,
            "remote",
            "add",
            "origin",
            &upstream.display().to_string(),
        ]);
        f.git(&["-C", &repo, "fetch", "-q", "origin"]);
        f.ok(&["new", "t", "--runner", "box"]);
        let machine = f.bottle_name("t");
        Drone {
            f,
            box_,
            upstream,
            machine,
        }
    }

    /// The socket the machine's routes name, there.
    fn there(&self) -> String {
        self.box_.machine("t")["network"]["routes"][0]["socket"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// A connection from the machine's guest to git.bottle.internal, as bottle-runner there gives it to the
    /// socket its routes name, from the machine its PROXY header says (its own, unless `said`);
    /// what came back. One closed unanswered may be reset, if it hadn't read all that was sent.
    fn guest_connects(&self, first: &[u8], said: Option<&str>) -> Vec<u8> {
        let there = self.there();
        let deadline = Instant::now() + Duration::from_secs(10);
        // Its runner's forward, made in the background as it was bound.
        loop {
            match UnixStream::connect(&there) {
                Ok(mut s) => {
                    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                    s.write_all(&harness::proxy_header(said.unwrap_or(&self.machine)))
                        .unwrap();
                    // Refused on the header, it may be closed before the rest is written.
                    let _ = s.write_all(first);
                    let mut answer = Vec::new();
                    let _ = s.read_to_end(&mut answer);
                    return answer;
                }
                Err(e) => {
                    assert!(Instant::now() < deadline, "nothing at {there}: {e}");
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }
}

fn has(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn its_fetch_reaches_the_hub_here_through_its_runners_forward() {
    let d = Drone::new();
    let new = d.f.commit(&d.upstream, "since the hub last fetched");
    let answer = d.guest_connects(FETCH, None);
    assert!(
        has(&answer, b"HTTP/1.1 200"),
        "{}",
        String::from_utf8_lossy(&answer)
    );
    // The hub fetched origin, and served it, through the runner's forward.
    assert!(has(&answer, format!("{new} refs/heads/main").as_bytes()));
}

#[test]
fn its_runners_forward_is_made_again_when_its_ssh_drops() {
    let d = Drone::new();
    assert!(has(&d.guest_connects(FETCH, None), b"HTTP/1.1 200"));
    // The ssh that holds the forward (bottle serve's, its remote command's `cat` by now), gone, as
    // when the runner's connection drops; and the forward with it.
    let there = d.there();
    let serve = format!("serve --control {}", d.f.home.join("serve.sock").display());
    let pid = std::process::Command::new("pgrep")
        .args(["-f", &serve])
        .output()
        .unwrap();
    let pid = String::from_utf8_lossy(&pid.stdout).trim().to_string();
    let killed = std::process::Command::new("pkill")
        .args(["-P", &pid, "-x", "cat"])
        .status()
        .unwrap();
    assert!(
        killed.success(),
        "no ssh of bottle serve {pid:?} holds {there}"
    );
    std::fs::remove_file(&there).unwrap();
    assert!(has(&d.guest_connects(FETCH, None), b"HTTP/1.1 200"));
}

#[test]
fn it_fetches_and_pushes_again_once_bottle_serve_is_back() {
    let d = Drone::new();
    assert!(has(&d.guest_connects(FETCH, None), b"HTTP/1.1 200"));
    d.f.ok(&["serve", "stop"]);
    harness::eventually("bottle serve gone", || {
        !d.f.home.join("serve.sock").exists()
    });
    // Its forward's gone with it.
    assert!(UnixStream::connect(d.there()).is_err());
    // Binding again the bottles whose machines run, wherever they are.
    d.f.ok(&["serve", "start"]);
    assert!(has(&d.guest_connects(FETCH, None), b"HTTP/1.1 200"));
    // A push, which needs the bottle's side here, finds it, though bottle serve is new.
    assert!(has(&d.guest_connects(PUSH, None), b"HTTP/1.1 200"));
}

#[test]
fn a_machine_no_bottle_is_gets_nothing() {
    let d = Drone::new();
    assert_eq!(d.guest_connects(FETCH, Some("stranger")), b"");
}

#[test]
fn its_machines_name_from_anywhere_but_its_runner_gets_nothing() {
    let d = Drone::new();
    assert!(has(&d.guest_connects(FETCH, None), b"HTTP/1.1 200"));
    // A machine of the same name here (one left behind elsewhere, say): bottle serve's own sockets
    // are this machine's, and the bottle's on box.
    let mut s = UnixStream::connect(d.f.home.join("services/git.sock")).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    s.write_all(&harness::proxy_header(&d.machine)).unwrap();
    // Refused on the header, it may be closed before the rest is written.
    let _ = s.write_all(FETCH);
    let mut answer = Vec::new();
    let _ = s.read_to_end(&mut answer);
    assert_eq!(answer, b"");
}

// --- detached to be turned off, and attached again ----------------------------------------

#[test]
fn with_its_bottles_running_and_no_one_to_ask_it_stops_nothing_and_stays_attached() {
    let d = Drone::new();
    let out = d.f.bottle(&["runner", "detach", "box"]);
    assert_ne!(out.code, 0);
    assert!(
        out.stderr.contains(&format!(
            "box is still attached, and {} still running",
            d.machine
        )),
        "{}",
        out.stderr
    );
    assert_eq!(d.box_.machine("t")["state"], "running");
    assert!(!d.f.ok(&["runner", "ls"]).contains("detached"));
}

#[test]
fn detaching_pauses_its_threads_so_they_resume_anywhere() {
    let d = Drone::new();
    std::fs::write(d.box_.workspace("t").join("draft.txt"), "draft\n").unwrap();
    let (code, out) = d.f.on_terminal(
        &["runner", "detach", "box"],
        &[(b"Pause and stop them now? [y/N] ", b"y\r")],
    );
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("Paused thread t"), "{out}");
    assert!(out.contains("safe to turn off"), "{out}");
    // Its bottle's gone from the runner; its snapshot is here.
    assert!(d.box_.machine("t").is_null());
    d.box_.power(false);
    assert_eq!(d.f.rows()["t"][0], "paused");
    // And it resumes here, the runner off.
    d.f.ok(&["configure", "t", "--runner", "local"]);
    d.f.ok(&["shell", "t"]);
    assert_eq!(
        std::fs::read_to_string(d.f.workspace("t").join("draft.txt")).unwrap(),
        "draft\n"
    );
}

#[test]
fn detaching_stops_what_no_thread_has_and_attaching_says_so() {
    let d = Drone::new();
    d.box_.set_machine("other", json!({"state": "running"}));
    let other = d.machine.strip_suffix('t').unwrap().to_string() + "other";
    let (code, out) = d.f.on_terminal(
        &["runner", "detach", "box"],
        &[(b"Pause and stop them now? [y/N] ", b"y\r")],
    );
    assert_eq!(code, 0, "{out}");
    let (paused, stopped) = (
        out.find("Paused thread t").unwrap(),
        out.find(&format!("Stopped {other}")).unwrap(),
    );
    assert!(paused < stopped, "{out}");
    assert_eq!(d.box_.machine("other")["state"], "stopped");
    let out = d.f.ok(&["runner", "attach", "box"]);
    assert!(
        out.contains(&format!("Running when it was detached: {other}.")),
        "{out}"
    );
}

#[test]
fn detached_its_bottles_are_detached_and_it_isnt_asked() {
    let d = Drone::new();
    d.box_.set_machine("t", json!({"state": "stopped"}));
    d.f.ok(&["runner", "detach", "box"]);
    d.box_.power(false);
    let rows = d.f.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows["t"][0], "detached");
}

#[test]
fn one_that_cant_be_reached_is_detached_only_offline() {
    let d = Drone::new();
    d.box_.power(false);
    assert!(
        d.f.bottle(&["runner", "detach", "box"])
            .stderr
            .contains("--offline")
    );
    assert!(!d.f.ok(&["runner", "ls"]).contains("detached"));
    d.f.ok(&["runner", "detach", "box", "--offline"]);
    assert!(d.f.ok(&["runner", "ls"]).contains("detached"));
}

#[test]
fn using_it_again_attaches_it_once_its_back() {
    let d = Drone::new();
    d.box_.power(false);
    d.f.ok(&["runner", "detach", "box", "--offline"]);
    let out = d.f.bottle(&["exec", "t", "--", "true"]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr
            .contains("box is detached, and doesn't answer yet"),
        "{}",
        out.stderr
    );
    assert!(out.stderr.contains("turn it on"), "{}", out.stderr);
    assert!(d.f.ok(&["runner", "ls"]).contains("detached"));
    d.box_.power(true);
    let out = d.f.bottle(&["exec", "t", "--", "true"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(!d.f.ok(&["runner", "ls"]).contains("detached"));
}

#[test]
fn a_paused_thread_it_cant_resume_on_is_told_it_can_resume_here() {
    let d = Drone::new();
    d.f.ok(&["pause", "t"]);
    d.box_.power(false);
    d.f.ok(&["runner", "detach", "box", "--offline"]);
    let out = d.f.bottle(&["claude", "t"]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr
            .contains("box is detached, and doesn't answer yet"),
        "{}",
        out.stderr
    );
    assert!(
        out.stderr.contains("`bottle claude t --runner local`"),
        "{}",
        out.stderr
    );
    assert!(d.f.ok(&["runner", "list"]).contains("detached"));
}

// --- taken over while it's off -------------------------------------------------------------

/// A drone with a snapshot (paused, and resumed on box), and work since that the snapshot hasn't.
fn snapshotted() -> Drone {
    let d = Drone::new();
    std::fs::write(d.box_.workspace("t").join("draft.txt"), "draft\n").unwrap();
    d.f.ok(&["pause", "t"]);
    d.f.ok(&["shell", "t"]);
    std::fs::write(d.box_.workspace("t").join("since.txt"), "since\n").unwrap();
    d
}

#[test]
fn a_thread_whose_runner_is_off_is_taken_over_from_its_snapshot_once_agreed() {
    let d = snapshotted();
    d.box_.power(false);
    assert_eq!(d.f.rows()["t"][0], "unreachable");
    // Never without a terminal to agree on, nor anything but its name typed.
    let out = d.f.bottle(&["claude", "t"]);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr
            .contains("`bottle claude t`, on a terminal, offers to"),
        "{}",
        out.stderr
    );
    let (code, out) =
        d.f.on_terminal(&["claude", "t"], &[(b"to take it over: ", b"yes\r")]);
    assert_eq!(code, 1, "{out}");
    assert!(
        out.contains("not taken over: thread t's bottle is on box, which is unreachable"),
        "{out}"
    );
    assert_eq!(d.f.rows()["t"][0], "unreachable");

    let (code, out) =
        d.f.on_terminal(&["claude", "t"], &[(b"to take it over: ", b"t\r")]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("on box, which is unreachable"), "{out}");
    assert!(
        out.contains("Took over thread t: it's on local now"),
        "{out}"
    );
    // Here, from its snapshot: what the bottle on box did since is lost.
    assert_eq!(d.f.rows()["t"][0], "running");
    assert!(d.f.workspace("t").join("draft.txt").exists());
    assert!(!d.f.workspace("t").join("since.txt").exists());
    // box is detached: its coming back is an attach, which deletes what's left there.
    let listed = d.f.ok(&["runner", "ls"]);
    assert!(
        listed.ends_with(&format!(
            "box     box  detached just now  -        {}\n",
            d.machine
        )),
        "{listed}"
    );
    assert!(!d.box_.machine("t").is_null());

    d.box_.power(true);
    let (code, out) =
        d.f.on_terminal(&["runner", "attach", "box"], &[(b"[y/N] ", b"y\r")]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains(&format!(
            "{}, left on box when thread t was taken over, just now, has:",
            d.machine
        )),
        "{out}"
    );
    assert!(out.contains("uncommitted changes in"), "{out}");
    assert!(out.contains(&format!("Deleted {}", d.machine)), "{out}");
    assert!(d.box_.machine("t").is_null());
    assert!(!d.f.ok(&["runner", "ls"]).contains("detached"));
    // Nothing's left to ask about the next time.
    assert!(!d.f.ok(&["runner", "attach", "box"]).contains("has:"));
    assert!(d.f.workspace("t").join("draft.txt").exists());
}

/// A drone whose thread t was taken over from box, which is back but not yet attached.
fn taken_over() -> Drone {
    let d = snapshotted();
    d.box_.power(false);
    let (code, out) =
        d.f.on_terminal(&["claude", "t"], &[(b"to take it over: ", b"t\r")]);
    assert_eq!(code, 0, "{out}");
    d.box_.power(true);
    d
}

#[test]
fn whats_left_is_kept_unless_agreed_and_asked_about_again() {
    let d = taken_over();
    // No terminal to ask on: kept, and box attached all the same.
    let out = d.f.ok(&["runner", "attach", "box"]);
    assert!(
        out.contains(&format!(
            "Kept {} on box: `bottle runner attach box` asks again",
            d.machine
        )),
        "{out}"
    );
    assert!(!d.f.ok(&["runner", "ls"]).contains("detached"));
    assert!(!d.box_.machine("t").is_null());
    // Said no to.
    let (code, out) =
        d.f.on_terminal(&["runner", "attach", "box"], &[(b"[y/N] ", b"n\r")]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("Kept"), "{out}");
    assert!(d.box_.workspace("t").join("since.txt").exists());
    // Kept, it's in the way of the thread's going back there.
    d.f.ok(&["pause", "t"]);
    let out = d.f.bottle(&["shell", "t", "--runner", "box"]);
    assert_ne!(out.code, 0);
    assert!(
        out.stderr.contains(&format!(
            "{} on runner box, left there when its thread was taken over, is in the way: \
             `bottle runner attach box` asks to delete it",
            d.machine
        )),
        "{}",
        out.stderr
    );
    let (code, out) =
        d.f.on_terminal(&["runner", "attach", "box"], &[(b"[y/N] ", b"y\r")]);
    assert_eq!(code, 0, "{out}");
    assert!(d.box_.machine("t").is_null());
    d.f.ok(&["shell", "t", "--runner", "box"]);
    assert!(d.box_.workspace("t").join("draft.txt").exists());
}

#[test]
fn whats_left_that_cant_be_deleted_leaves_it_detached() {
    let d = taken_over();
    let attach = ["runner", "attach", "box"];
    let (code, out) = d.f.on_terminal_in(
        None,
        &attach,
        &[(b"[y/N] ", b"y\r")],
        &[("FAKE_CLI_FAIL", "delete")],
    );
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("couldn't delete what's left on box"), "{out}");
    assert!(!out.contains("Runner box attached"), "{out}");
    assert!(d.f.ok(&["runner", "ls"]).contains("detached"));
    assert!(!d.box_.machine("t").is_null());
    // And it's asked about again.
    let (code, out) = d.f.on_terminal(&attach, &[(b"[y/N] ", b"y\r")]);
    assert_eq!(code, 0, "{out}");
    assert!(d.box_.machine("t").is_null());
}

#[test]
fn whats_left_is_kept_unasked_while_its_thread_has_nothing_newer() {
    let d = taken_over();
    d.f.ok(&["vm", "delete", &d.f.bottle_name("t"), "-f"]);
    let out = d.f.ok(&["runner", "attach", "box"]);
    assert!(
        out.contains(&format!(
            "Kept {} on box: thread t, taken over from it, has nothing newer",
            d.machine
        )),
        "{out}"
    );
    assert!(!out.contains("has:"), "{out}");
    assert!(d.box_.workspace("t").join("since.txt").exists());
}

#[test]
fn a_takeover_and_whats_left_say_what_another_repo_has_too() {
    let d = Drone::new();
    d.f.ok(&["pause", "t"]);
    d.f.give_another_repo("t");
    d.f.ok(&["shell", "t"]);
    let there = d.box_.workspace("t").with_file_name("tool");
    std::fs::write(there.join("draft.txt"), "draft\n").unwrap();
    d.f.ok(&["pause", "t"]);
    d.f.ok(&["shell", "t"]);
    d.box_.power(false);
    let (code, out) =
        d.f.on_terminal(&["claude", "t"], &[(b"to take it over: ", b"t\r")]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("  uncommitted changes in /workspace/tool, in the snapshot"),
        "{out}"
    );
    d.box_.power(true);
    let (code, out) =
        d.f.on_terminal(&["runner", "attach", "box"], &[(b"[y/N] ", b"n\r")]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains(&format!(
            "  uncommitted changes in /workspace/tool, in {}, left on box",
            d.machine
        )),
        "{out}"
    );
}

#[test]
fn one_whose_thread_isnt_found_is_asked_about_as_that() {
    let d = taken_over();
    d.f.ok(&["delete", "t", "--yes"]);
    let (code, out) =
        d.f.on_terminal(&["runner", "attach", "box"], &[(b"[y/N] ", b"n\r")]);
    assert_eq!(code, 0, "{out}");
    assert!(
        out.contains("what it has can't be told: there's no thread t in a repo at"),
        "{out}"
    );
    assert!(!d.box_.machine("t").is_null());
}

#[test]
fn without_a_snapshot_its_not_offered() {
    let d = Drone::new();
    d.box_.power(false);
    let (code, out) = d.f.on_terminal(&["claude", "t"], &[]);
    assert_eq!(code, 1, "{out}");
    assert!(!out.contains("take it over"), "{out}");
}

#[test]
fn coming_back_its_attached_before_its_used_again() {
    let d = snapshotted();
    d.box_.power(false);
    let (code, out) =
        d.f.on_terminal(&["claude", "t"], &[(b"to take it over: ", b"t\r")]);
    assert_eq!(code, 0, "{out}");
    d.box_.power(true);
    // The thread, here, goes on; box isn't used till what's left there is dealt with.
    let out = d.f.bottle(&["exec", "t", "--", "true"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let out = d.f.bottle(&["new", "u", "--runner", "box"]);
    assert_ne!(out.code, 0);
    assert!(
        out.stderr.contains(&format!(
            "box is back, with {} left on it when their threads were taken over: `bottle runner attach box`",
            d.machine
        )),
        "{}",
        out.stderr
    );
    d.f.ok(&["runner", "attach", "box"]);
    d.f.ok(&["new", "u", "--runner", "box"]);
}

#[test]
fn a_takeover_that_fails_leaves_the_thread_as_it_was() {
    let d = snapshotted();
    d.box_.power(false);
    let (code, out) = d.f.on_terminal_in(
        None,
        &["claude", "t"],
        &[(b"to take it over: ", b"t\r")],
        &[(
            "FAKE_CLI_FAIL_EXEC",
            "find . -mindepth 1 -maxdepth 1 -exec rm -rf",
        )],
    );
    assert_eq!(code, 1, "{out}");
    // Its bottle on box its own again, and nothing left there to delete.
    assert_eq!(d.f.rows()["t"][0], "detached");
    assert!(d.f.machine("t").is_null());
    d.box_.power(true);
    let out = d.f.ok(&["runner", "attach", "box"]);
    assert!(!out.contains("Deleting"), "{out}");
    assert!(d.box_.workspace("t").join("since.txt").exists());
    d.f.ok(&["exec", "t", "--", "true"]);
}

#[test]
fn its_other_bottles_still_running_are_answered_once_its_attached_again() {
    let d = Drone::new();
    // t is still running on box, which was only out of reach while it was detached, and bottle
    // serve started again meanwhile, binding nothing on box.
    d.box_.power(false);
    d.f.ok(&["runner", "detach", "box", "--offline"]);
    d.f.ok(&["serve", "stop"]);
    harness::eventually("bottle serve gone", || {
        !d.f.home.join("serve.sock").exists()
    });
    d.f.ok(&["serve", "start"]);
    d.box_.power(true);
    d.f.ok(&["runner", "attach", "box"]);
    d.f.ok(&["exec", "t", "--", "true"]);
    assert!(has(&d.guest_connects(FETCH, None), b"HTTP/1.1 200"));
}
