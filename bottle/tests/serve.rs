//! `bottle serve`, end to end: started as bottle starts it, on sockets of its own, driven as
//! bottle-runner drives it (a PROXY header, then the bottle's bytes) and as bottle does (JSON lines on its
//! control socket). bottle-runner itself is a stand-in, for ssh and messages. Credentials are
//! tests/credentials.rs'.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::{Value, json};

mod harness;
use harness::{Serve, record};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        // Never with the config of whoever runs the tests: theirs could sign a commit, and ask
        // their SSH agent or gpg to.
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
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

/// A hub: a repo cloned from an upstream, so it has refs/remotes/origin.
fn hub(dir: &Path) -> (PathBuf, String) {
    let upstream = dir.join("upstream");
    fs::create_dir_all(&upstream).unwrap();
    git(&upstream, &["init", "-q", "-b", "main"]);
    git(&upstream, &["commit", "-q", "--allow-empty", "-m", "first"]);
    let hub = dir.join("hub");
    git(
        dir,
        &[
            "clone",
            "-q",
            upstream.to_str().unwrap(),
            hub.to_str().unwrap(),
        ],
    );
    let head = git(&hub, &["rev-parse", "HEAD"]);
    (hub.join(".git"), head)
}

#[test]
fn its_services_answer_a_bottle_each_on_its_socket_and_it_stops_with_its_last() {
    let dir = PathBuf::from(format!("/tmp/fsrepo{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let (git_dir, head) = hub(&dir);
    let repos = json!([{"git_dir": git_dir, "at": "workspace",
                        "remotes": ["origin:fetch=upstream", "agent:fetch=ns/t-out,push=ns/t-out"]}]);
    // Restored: bound before it answers anything.
    let serve = Serve::start("h", &[], json!([record("b", json!({"repos": repos}))]));
    let code = serve.control(json!({"op": "ping"})).unwrap()["code"].clone();
    assert!(code.as_str().is_some_and(|c| c.len() == 16), "{code}");

    let fetch = b"GET /workspace/origin/info/refs?service=git-upload-pack HTTP/1.1\r\nHost: git.bottle.internal\r\n\r\n";
    let answer = String::from_utf8_lossy(&serve.flow(
        "git",
        [192, 0, 2, 1],
        80,
        Some("git.bottle.internal"),
        false,
        "b",
        fetch,
    ))
    .into_owned();
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(
        answer.contains(&format!("{head} refs/heads/main")),
        "the upstream, as branches: {answer}"
    );
    // A push to a read-only remote is refused, saying where to push.
    let push = b"GET /workspace/origin/info/refs?service=git-receive-pack HTTP/1.1\r\n\r\n";
    let answer =
        String::from_utf8_lossy(&serve.flow("git", [192, 0, 2, 1], 80, None, false, "b", push))
            .into_owned();
    assert!(
        answer.starts_with("HTTP/1.1 403") && answer.contains("read-only; push to agent instead"),
        "{answer}"
    );
    // Nor is it served one by another spelling, which git reads as the same.
    let push = b"GET /workspace/origin/info/refs?service=git%2Dreceive-pack HTTP/1.1\r\n\r\n";
    let answer =
        String::from_utf8_lossy(&serve.flow("git", [192, 0, 2, 1], 80, None, false, "b", push))
            .into_owned();
    assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
    let push = b"GET /workspace/agent/info/refs?service=git-receive-pack HTTP/1.1\r\n\r\n";
    let answer =
        String::from_utf8_lossy(&serve.flow("git", [192, 0, 2, 1], 80, None, false, "b", push))
            .into_owned();
    assert!(
        answer.starts_with("HTTP/1.1 200") && answer.contains("git-receive-pack"),
        "{answer}"
    );

    // A machine no bottle is gets nothing.
    assert!(
        serve
            .flow("git", [192, 0, 2, 1], 80, None, false, "stranger", fetch)
            .is_empty()
    );

    // A request for no remote of its own is answered so.
    let answer = String::from_utf8_lossy(&serve.flow(
        "git",
        [192, 0, 2, 1],
        80,
        None,
        false,
        "b",
        b"GET /nowhere/origin/info/refs HTTP/1.1\r\n\r\n",
    ))
    .into_owned();
    assert!(answer.starts_with("HTTP/1.1 404"), "{answer}");

    // Messages: a bare name is for bottles that may message any.
    let message = |to: &str| {
        let body = json!({"to": to, "text": "hi"}).to_string();
        format!(
            "POST / HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    };
    let answer = String::from_utf8_lossy(&serve.flow(
        "messages",
        [192, 0, 2, 1],
        80,
        None,
        false,
        "b",
        message("b2").as_bytes(),
    ))
    .into_owned();
    assert!(answer.starts_with("HTTP/1.1 404"), "{answer}");
    let answer = String::from_utf8_lossy(&serve.flow(
        "messages",
        [192, 0, 2, 1],
        80,
        None,
        false,
        "b",
        b"POST / HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}",
    ))
    .into_owned();
    assert!(
        answer.starts_with("HTTP/1.1 400") && answer.contains("needs to"),
        "{answer}"
    );

    // The threads: with message-zone, those it reaches.
    serve.bind(record(
        "b2",
        json!({"permissions": ["message-zone"], "path": "/", "labels": {"thread": "t"}}),
    ));
    let list = b"GET / HTTP/1.1\r\n\r\n";
    let answer =
        String::from_utf8_lossy(&serve.flow("bottles", [192, 0, 2, 1], 80, None, false, "b", list))
            .into_owned();
    assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
    let answer = String::from_utf8_lossy(&serve.flow(
        "bottles",
        [192, 0, 2, 1],
        80,
        None,
        false,
        "b2",
        list,
    ))
    .into_owned();
    assert!(
        answer.starts_with("HTTP/1.1 500") && answer.ends_with("bottle knows no zone at /\n"),
        "{answer}"
    );

    // Their records gone, all of them: it stops, and is gone.
    serve.release("b2");
    assert!(serve.control(json!({"op": "ping"})).is_some());
    serve.release("b");
    serve.eventually("it's gone", || !serve.dir.join("serve.sock").exists());
    assert!(serve.log().contains("no bottle left to answer: stopping"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn it_answers_what_the_records_say_as_each_sync_finds_them() {
    // One being made is answered, as its machine is about to start.
    let serve = Serve::start(
        "y",
        &[],
        json!([
            record("obs", json!({"permissions": ["message-zone"], "path": "/"})),
            record("b", json!({"status": "creating"}))
        ]),
    );
    let listed = || -> Value {
        let answer = String::from_utf8_lossy(&serve.flow(
            "bottles",
            [192, 0, 2, 1],
            80,
            None,
            false,
            "obs",
            b"GET / HTTP/1.1\r\n\r\n",
        ))
        .into_owned();
        let zone: Value = serde_json::from_str(answer.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        json!([
            zone["threads"][0]["bottle"],
            zone["threads"][0]["permissions"]
        ])
    };
    let home = serve.dir.join("home");
    harness::write_zone(&home, "all", "/", &[("obs", "obs"), ("t", "b")]);
    assert_eq!(listed(), json!(["b", null]));

    // Changed: answered as it is now.
    let messaging = json!({"permissions": ["message-zone"]});
    harness::write_record(&home, &record("b", messaging));
    serve.ok(json!({"op": "sync"}));
    assert_eq!(listed(), json!(["b", ["message-zone"]]));

    // Broken, as a delete marks it first, or stopped: let go of, and a sync for it says why.
    harness::write_record(&home, &record("b", json!({"status": "broken"})));
    serve.ok(json!({"op": "sync"}));
    assert_eq!(listed()[0], Value::Null);
    let mut stopped = record("b", json!({}));
    stopped["stopped"] = json!(true);
    harness::write_record(&home, &stopped);
    let refused = serve.control(json!({"op": "sync", "bottle": "b"})).unwrap();
    assert!(
        refused["error"]
            .as_str()
            .is_some_and(|e| e.contains("b isn't to be answered")),
        "{refused}"
    );
    assert_eq!(listed()[0], Value::Null);

    // On a runner it can't forward to: a sync for it says why.
    harness::write_record(&home, &record("far", json!({"runner": "far"})));
    let refused = serve
        .control(json!({"op": "sync", "bottle": "far"}))
        .unwrap();
    assert!(
        refused["error"]
            .as_str()
            .is_some_and(|e| e.contains("no runner named \"far\"")),
        "{refused}"
    );
    serve.ok(json!({"op": "shutdown"}));
}

#[test]
fn ssh_reaches_the_bottle_granted_at_an_address_and_nothing_else() {
    let dir = PathBuf::from(format!("/tmp/fsssh{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    // bottle-runner's exec: whatever it's asked to run, cat.
    let fake = dir.join("bottle-runner");
    fs::write(&fake, "#!/bin/sh\nexec cat\n").unwrap();
    Command::new("chmod").arg("+x").arg(&fake).status().unwrap();
    let serve = Serve::start(
        "s",
        &[("BOTTLE_RUNNER", fake.display().to_string())],
        json!([]),
    );
    serve.bind(record("sidecar", json!({"id": "7"})));
    serve.bind(record("b", json!({"ssh": [{"name": "sidecar", "bottle": "sidecar", "id": "7", "address": "192.0.2.2"}]})));
    let echoed = serve.flow(
        "ssh",
        [192, 0, 2, 2],
        22,
        None,
        false,
        "b",
        b"SSH-2.0-hello\n",
    );
    assert_eq!(echoed, b"SSH-2.0-hello\n", "{}", serve.log());
    // An address granted nothing, and a bottle made again since its grant.
    assert!(
        serve
            .flow("ssh", [192, 0, 2, 3], 22, None, false, "b", b"x")
            .is_empty()
    );
    serve.bind(record("sidecar", json!({"id": "8"})));
    assert!(
        serve
            .flow("ssh", [192, 0, 2, 2], 22, None, false, "b", b"x")
            .is_empty()
    );
    serve.ok(json!({"op": "shutdown"}));
    serve.eventually("it's gone", || !serve.dir.join("serve.sock").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn its_control_socket_says_its_code_syncs_to_the_records_and_shuts_it_down() {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;

    // Read as it starts: one whose features are gone is left out, and the rest are answered.
    let serve = Serve::start(
        "ctl",
        &[],
        json!([
            record("bad", json!({"features": ["gone"]})),
            record("good", json!({}))
        ]),
    );
    let program = fs::read(env!("CARGO_BIN_EXE_bottle")).unwrap();
    let code: String = Sha256::digest(&program)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(
        serve.control(json!({"op": "ping"})).unwrap(),
        json!({"ok": true, "code": code[..16]})
    );
    assert!(
        serve.log().contains("bad: not answered: "),
        "{}",
        serve.log()
    );
    let list = b"GET / HTTP/1.1\r\n\r\n";
    let answer = |machine| {
        String::from_utf8_lossy(&serve.flow(
            "bottles",
            [192, 0, 2, 1],
            80,
            None,
            false,
            machine,
            list,
        ))
        .into_owned()
    };
    assert!(answer("good").starts_with("HTTP/1.1 403"));
    assert!(answer("bad").is_empty());

    // Its sockets are its owner's alone.
    for socket in [
        "serve.sock",
        "s/git.sock",
        "s/messages.sock",
        "s/bottles.sock",
        "s/ssh.sock",
        "s/credentials.sock",
    ] {
        let mode = fs::metadata(serve.dir.join(socket))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{socket}");
    }
    let unknown = serve.control(json!({"op": "nope"})).unwrap();
    assert_eq!(unknown["ok"], false);
    assert!(
        unknown["error"]
            .as_str()
            .unwrap()
            .contains("unknown variant `nope`"),
        "{unknown}"
    );
    // A record whose remote its spec wouldn't make isn't answered, and a sync for it says why.
    harness::write_record(
        &serve.dir.join("home"),
        &record(
            "b",
            json!({"repos": [{"git_dir": "/x", "at": "w", "remotes": ["origin:fetch=nowhere"]}]}),
        ),
    );
    let refused = serve.control(json!({"op": "sync", "bottle": "b"})).unwrap();
    assert_eq!(refused["ok"], false, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("invalid remote"),
        "{refused}"
    );

    // Another, on the same control socket, leaves it be.
    let second = Command::new(env!("CARGO_BIN_EXE_bottle"))
        .args(["serve", "--control"])
        .arg(serve.dir.join("serve.sock"))
        .env("BOTTLE_HOME", serve.dir.join("home"))
        .output()
        .unwrap();
    assert!(second.status.success());
    assert!(
        String::from_utf8_lossy(&second.stderr).contains("another bottle serve is already running")
    );
    assert!(serve.control(json!({"op": "ping"})).is_some());

    // Shut down, with a bottle bound: its sockets go, and so does it.
    serve.ok(json!({"op": "shutdown"}));
    serve.eventually("it's gone", || !serve.dir.join("serve.sock").exists());
    assert!(!serve.dir.join("s/git.sock").exists());
}

#[test]
fn one_started_while_another_holds_its_lock_touches_no_socket_and_leaves() {
    // Short: unix socket paths are.
    let dir = PathBuf::from(format!("/tmp/fsl{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("home")).unwrap();
    // As one that's running, but for its control socket: one that's just started, say.
    let lock = fs::File::create(dir.join("serve.lock")).unwrap();
    lock.lock().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_bottle"));
    command
        .args(["serve", "--control"])
        .arg(dir.join("serve.sock"))
        .env("BOTTLE_HOME", dir.join("home"));
    for s in ["git", "messages", "bottles", "ssh", "credentials"] {
        command
            .arg("--service")
            .arg(format!("{s}={}", dir.join(format!("s/{s}.sock")).display()));
    }
    let out = command.output().unwrap();
    assert!(out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("another bottle serve is already running"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!dir.join("serve.sock").exists());
    assert!(!dir.join("s").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn it_exits_once_its_control_socket_is_gone_or_anothers() {
    // Gone, as when its home is deleted: a test's, once the test that started it is done.
    let mut gone = Serve::start("g", &[], json!([]));
    fs::remove_file(gone.dir.join("serve.sock")).unwrap();
    assert!(gone.exits(), "its log:\n{}", gone.log());
    assert!(
        gone.log().contains("is gone or another's; exiting"),
        "{}",
        gone.log()
    );
    // Another's: its services' sockets are left to that one.
    let mut replaced = Serve::start("r", &[], json!([]));
    let control = replaced.dir.join("serve.sock");
    fs::remove_file(&control).unwrap();
    let _other = std::os::unix::net::UnixListener::bind(&control).unwrap();
    assert!(replaced.exits(), "its log:\n{}", replaced.log());
    assert!(replaced.dir.join("s/git.sock").exists());
}

#[test]
fn a_message_goes_to_the_bottle_its_address_names_as_an_event_from_the_sender() {
    let dir = PathBuf::from(format!("/tmp/fsmsg{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    // bottle-runner's exec: what it was asked to run and given, and it exits as $FAKE_DIR/exit says,
    // saying $FAKE_DIR/err.
    let fake = dir.join("bottle-runner");
    fs::write(
        &fake,
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$FAKE_DIR/argv\"\ncat > \"$FAKE_DIR/stdin\"\n\
         cat \"$FAKE_DIR/err\" >&2 2>/dev/null\nexit \"$(cat \"$FAKE_DIR/exit\" 2>/dev/null || echo 0)\"\n",
    )
    .unwrap();
    Command::new("chmod").arg("+x").arg(&fake).status().unwrap();
    let serve = Serve::start(
        "m",
        &[
            ("BOTTLE_RUNNER", fake.display().to_string()),
            ("FAKE_DIR", dir.display().to_string()),
        ],
        json!([]),
    );
    serve.bind(record(
        "broker",
        json!({"permissions": ["message-zone"], "repo": "memories", "zone": "/", "features": ["claude"]}),
    ));
    for thread in ["foo", "bar"] {
        serve.bind(record(
            &format!("app-{thread}"),
            json!({"path": "/src/app", "labels": {"thread": thread}, "features": ["claude"]}),
        ));
    }
    let send = |from: &str, to: &str, text: &str| -> String {
        let _ = fs::remove_file(dir.join("argv"));
        let body = json!({"to": to, "text": text}).to_string();
        let request = format!(
            "POST / HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        String::from_utf8_lossy(&serve.flow(
            "messages",
            [192, 0, 2, 1],
            80,
            None,
            false,
            from,
            request.as_bytes(),
        ))
        .into_owned()
    };
    // What bottle-runner was asked to run, in which machine, and from whom it said it was.
    let ran = || -> Option<(String, Vec<String>, String)> {
        let argv: Vec<String> = fs::read_to_string(dir.join("argv"))
            .ok()?
            .lines()
            .map(String::from)
            .collect();
        let after = argv.iter().position(|a| a == "--").unwrap() + 1;
        let stdin = fs::read_to_string(dir.join("stdin")).unwrap();
        // bottle-runner vm exec MACHINE ...
        Some((argv[2].clone(), argv[after..].to_vec(), stdin))
    };

    // A bottle that may message any sends by name, as an address the recipient can answer.
    let answer = send("broker", "app-foo", "status?\nall of it");
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    let (machine, argv, stdin) = ran().unwrap();
    assert_eq!(
        (machine.as_str(), stdin.as_str()),
        ("app-foo", "status?\nall of it")
    );
    assert_eq!(
        (argv[0].as_str(), argv[1].as_str()),
        ("sh", "-c"),
        "{argv:?}"
    );
    // The agent's own script, which is its lines here.
    let args = &argv[argv.len() - 3..];
    assert_eq!((args[0].as_str(), args[2].as_str()), ("message", "10"));
    let broker_for_foo = args[1].clone();
    assert!(broker_for_foo.starts_with("broker~"), "{broker_for_foo}");

    // The recipient answers by it; the sender gets an address of the recipient's, its own.
    let answer = send("app-foo", &broker_for_foo, "done");
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    let (machine, argv, _) = ran().unwrap();
    assert_eq!(machine, "broker");
    assert!(argv[argv.len() - 2].starts_with("app-foo~"), "{argv:?}");

    // An address works for the bottle it was issued to alone; a bottle without message-zone can't
    // send by name; and a forged address is refused as a missing bottle is.
    for (from, to) in [
        ("app-bar", broker_for_foo.as_str()),
        ("app-foo", "broker"),
        ("app-foo", &format!("broker~{}", "a".repeat(26))),
        ("broker", "nobody"),
    ] {
        let answer = send(from, to, "hi");
        assert!(
            answer.starts_with("HTTP/1.1 404")
                && answer.ends_with(&format!("no running bottle you can reach as {to}\n")),
            "{from} to {to}: {answer}"
        );
        assert!(ran().is_none(), "{from} to {to}");
    }
    let answer = send("broker", "broker", "hi");
    assert!(answer.starts_with("HTTP/1.1 400"), "{answer}");

    // No session taking it in time; and any other failure, saying what went wrong.
    fs::write(dir.join("exit"), "75").unwrap();
    let answer = send("broker", "app-foo", "hi");
    assert!(
        answer.starts_with("HTTP/1.1 504") && answer.contains("no session"),
        "{answer}"
    );
    fs::write(dir.join("exit"), "127").unwrap();
    fs::write(dir.join("err"), "bottle-event: not found").unwrap();
    let answer = send("broker", "app-foo", "hi");
    assert!(
        answer.starts_with("HTTP/1.1 502") && answer.contains("bottle-event: not found"),
        "{answer}"
    );

    // One whose bottle has no agent that takes messages is refused at once, without asking there.
    serve.bind(record(
        "app-bare",
        json!({"path": "/src/app", "labels": {"thread": "bare"}, "features": ["tools"]}),
    ));
    let answer = send("broker", "app-bare", "hi");
    assert!(
        answer.starts_with("HTTP/1.1 409")
            && answer.contains("app-bare has no agent that takes messages"),
        "{answer}"
    );
    assert!(ran().is_none());

    // The threads it reaches, in their zones as those nest, without a host's paths: a message goes to
    // the bottle of a running one. A zone with nothing in it isn't there, its directory being gone.
    let home = serve.dir.join("home");
    harness::write_zone(&home, "all", "/", &[("broker", "broker")]);
    harness::write_zone(&home, "src", "/src", &[("desk", "src")]);
    let app = [
        ("foo", "app-foo"),
        ("bar", "app-bar"),
        ("old", "app-old"),
        ("bare", "app-bare"),
    ];
    harness::write_zone(&home, "app", "/src/app", &app);
    harness::write_zone(&home, "nothing", "/src/nothing", &[]);
    harness::write_zone(&home, "far", "/other/app", &[("far", "far")]);
    // When an agent last worked, running or not. One that never has comes last.
    fs::create_dir_all(home.join("activity")).unwrap();
    for (bottle, seconds) in [("src", 0), ("app-foo", 60), ("app-old", 120)] {
        fs::File::create(home.join("activity").join(bottle))
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(seconds))
            .unwrap();
    }
    serve.bind(record(
        "src",
        // Its zone is what counts, not its first mount, which is its notes if that's no repo.
        json!({"permissions": ["message-zone"], "path": "/kept/notes", "zone": "/src", "features": ["claude"]}),
    ));
    serve.bind(record(
        "far",
        json!({"path": "/other/app", "features": ["claude"]}),
    ));
    let listed = |to: &str| -> Value {
        let list = String::from_utf8_lossy(&serve.flow(
            "bottles",
            [192, 0, 2, 1],
            80,
            None,
            false,
            to,
            b"GET / HTTP/1.1\r\n\r\n",
        ))
        .into_owned();
        serde_json::from_str(list.split("\r\n\r\n").nth(1).unwrap()).unwrap()
    };
    let src = |you: bool| {
        let mut desk = json!({"thread": "desk", "active": "1970-01-01T00:00Z", "bottle": "src",
                              "permissions": ["message-zone"]});
        if you {
            desk["you"] = json!(true);
        }
        json!({"zone": "src", "threads": [desk], "zones": [{"zone": "app", "threads": [
            {"thread": "old", "active": "1970-01-01T00:02Z"},
            {"thread": "foo", "active": "1970-01-01T00:01Z", "bottle": "app-foo"},
            {"thread": "bare", "bottle": "app-bare", "takes_no_messages": true},
            {"thread": "bar", "bottle": "app-bar"},
        ]}]})
    };
    assert_eq!(listed("src"), src(true));
    let all = listed("broker");
    assert_eq!(all["threads"][0]["you"], json!(true));
    let far = json!({"zone": "far", "threads": [{"thread": "far", "bottle": "far"}]});
    assert_eq!(all["zones"], json!([far, src(false)]));
    let answer = send("src", "far", "hi");
    assert!(answer.starts_with("HTTP/1.1 404"), "{answer}");

    // A thread claims links, which it's listed with, whatever its permissions.
    let claims = |bottle: &str, method: &str, body: &str| -> String {
        let request = format!(
            "{method} /claims HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        String::from_utf8_lossy(&serve.flow(
            "bottles",
            [192, 0, 2, 1],
            80,
            None,
            false,
            bottle,
            request.as_bytes(),
        ))
        .into_owned()
    };
    let (one, two) = ("https://example.com/issue/1", "http://example.com/?id=2#c3");
    let link = |link: &str| json!({ "link": link }).to_string();
    for (method, asked, now) in [
        ("POST", one, json!([one])),
        ("POST", two, json!([one, two])),
        ("POST", one, json!([one, two])),
        ("DELETE", one, json!([two])),
    ] {
        let answer = claims("app-foo", method, &link(asked));
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        let said: Value = serde_json::from_str(answer.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(said, json!({ "claims": now }));
    }
    assert!(claims("src", "POST", &link(two)).starts_with("HTTP/1.1 200"));
    let threads = listed("src");
    assert_eq!(threads["threads"][0]["claims"], json!([two]));
    let foo = &threads["zones"][0]["threads"][1];
    assert_eq!(
        (&foo["thread"], &foo["claims"]),
        (&json!("foo"), &json!([two]))
    );
    for (bottle, method, body, why) in [
        ("app-foo", "POST", link("fixing it"), "isn't a link"),
        ("app-foo", "DELETE", link(one), "doesn't claim that"),
        ("app-foo", "POST", "one".into(), "it takes"),
        ("src-sidecar", "POST", link(one), "isn't a thread's"),
    ] {
        if bottle == "src-sidecar" {
            serve.bind(record(bottle, json!({"path": "/src"})));
        }
        let answer = claims(bottle, method, &body);
        assert!(
            answer.starts_with("HTTP/1.1 400") && answer.contains(why),
            "{answer}"
        );
    }

    // A thread's agent says what it's for, in place of what it said before.
    let goal = |goal: &str| -> String {
        let body = json!({ "goal": goal }).to_string();
        let request = format!(
            "PUT /goal HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        String::from_utf8_lossy(&serve.flow(
            "bottles",
            [192, 0, 2, 1],
            80,
            None,
            false,
            "app-foo",
            request.as_bytes(),
        ))
        .into_owned()
    };
    for (said, now) in [
        ("Fix it", json!("Fix it")),
        (" Fix that\n", json!("Fix that")),
        ("", Value::Null),
    ] {
        let answer = goal(said);
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert_eq!(listed("src")["zones"][0]["threads"][1]["goal"], now);
    }
    // It's told of itself as others are of it, whatever its permissions.
    goal("Fix it");
    let own = |bottle: &str| {
        String::from_utf8_lossy(&serve.flow(
            "bottles",
            [192, 0, 2, 1],
            80,
            None,
            false,
            bottle,
            b"GET /thread HTTP/1.1\r\n\r\n",
        ))
        .into_owned()
    };
    let answer = own("app-foo");
    let mut told: Value = serde_json::from_str(answer.split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(told["goal"], json!("Fix it"));
    assert_eq!(
        told.as_object_mut().unwrap().remove("you"),
        Some(json!(true))
    );
    assert_eq!(told, listed("src")["zones"][0]["threads"][1]);
    let answer = own("src-sidecar");
    assert!(
        answer.starts_with("HTTP/1.1 500") && answer.contains("isn't a thread's"),
        "{answer}"
    );
    let answer = goal(&"a".repeat(151));
    assert!(
        answer.starts_with("HTTP/1.1 400") && answer.contains("150 characters at most"),
        "{answer}"
    );

    // Any bottle's agent says it's at work, whatever it sends: the time of it, kept.
    let said = String::from_utf8_lossy(&serve.flow(
        "bottles",
        [192, 0, 2, 1],
        80,
        None,
        false,
        "app-foo",
        b"POST /activity HTTP/1.1\r\nContent-Length: 9\r\n\r\nanything!",
    ))
    .into_owned();
    assert!(said.starts_with("HTTP/1.1 204"), "{said}");
    let worked = fs::metadata(serve.dir.join("home/activity/app-foo")).unwrap();
    assert!(worked.modified().unwrap().elapsed().unwrap() < Duration::from_secs(60));
    assert!(!serve.dir.join("home/activity/app-bar").exists());

    // Someone typing: answered alike, but counted only while a snapshot is due. app-bar's agent
    // never said it was at work, so nothing is; app-foo's has, and no snapshot was ever taken.
    let typing = |bottle: &str| {
        String::from_utf8_lossy(&serve.flow(
            "bottles",
            [192, 0, 2, 1],
            80,
            None,
            false,
            bottle,
            b"POST /typing HTTP/1.1\r\nContent-Length: 0\r\n\r\n",
        ))
        .into_owned()
    };
    let said = typing("app-bar");
    assert!(said.starts_with("HTTP/1.1 204"), "{said}");
    assert!(!serve.dir.join("home/activity/app-bar").exists());
    let at = |b: &str| {
        fs::metadata(serve.dir.join("home/activity").join(b))
            .unwrap()
            .modified()
            .unwrap()
    };
    let before = at("app-foo");
    std::thread::sleep(std::time::Duration::from_millis(20));
    let said = typing("app-foo");
    assert!(said.starts_with("HTTP/1.1 204"), "{said}");
    assert!(at("app-foo") > before);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn an_ssh_connection_outlives_the_bottle_serve_that_took_it() {
    use std::io::{Read, Write};
    let dir = PathBuf::from(format!("/tmp/fsout{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let fake = dir.join("bottle-runner");
    fs::write(&fake, "#!/bin/sh\nexec cat\n").unwrap();
    Command::new("chmod").arg("+x").arg(&fake).status().unwrap();
    let mut serve = Serve::start(
        "o",
        &[("BOTTLE_RUNNER", fake.display().to_string())],
        json!([]),
    );
    serve.bind(record("sidecar", json!({"id": "7"})));
    serve.bind(record("b", json!({"ssh": [{"name": "sidecar", "bottle": "sidecar", "id": "7", "address": "192.0.2.2"}]})));
    let mut flow = serve.connect("ssh", [192, 0, 2, 2], 22, None, false, "b");
    let mut said = |text: &[u8]| {
        flow.write_all(text)?;
        let mut back = vec![0; text.len()];
        flow.read_exact(&mut back).map(|()| back)
    };
    assert_eq!(said(b"before").unwrap(), b"before");
    serve.ok(json!({"op": "shutdown"}));
    assert!(serve.exits());
    assert_eq!(said(b"after").unwrap(), b"after");
    let _ = fs::remove_dir_all(&dir);
}
