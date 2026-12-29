//! bottle-runner's builds: disks pulled from a registry, built on each other, and updated in
//! copies, and machines made on them, out of a VM: its $BOTTLE_BOOT is bottle-vm's tests' stand-in,
//! the agent in namespaces of its own on loop devices. The disk "host" is empty, and a machine on
//! it has this machine's own root under it, so a build has something to run on.
//!
//! Needs root, loop devices, mke2fs, and python3, so it's skipped otherwise. To run it, as root but
//! built as you, with the static agent it runs: `cargo xtask test --root`.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Lines, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, ChildStderr, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use bottle_formats::image::{Build, Context, Network, Step};
use bottle_formats::listing::Disk;
use bottle_formats::pack::pack;
use flate2::Compression;
use flate2::write::GzEncoder;
use sha2::{Digest, Sha256};

fn skipped() -> bool {
    let skipped = !rustix::process::geteuid().is_root();
    if skipped {
        eprintln!("skipped: needs root (see the top of bottle/runner/tests/builds.rs)");
    }
    skipped
}

/// A program `cargo xtask test` built for these tests, at the path it gave in `var`.
fn given(var: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| {
        panic!(
            "${var} isn't set: these tests run with `cargo xtask test`, which builds what they run"
        )
    })
}

/// bottle-runner, with a home of its own, in a short path (overlayfs takes only so many characters
/// of lowerdir), which has the disk "host". Its machines are gone, and it, when it's dropped.
struct Runner {
    dir: PathBuf,
}

/// What a build came to: the disk, or why there's none, and all it said.
struct Built {
    disk: Option<Disk>,
    said: String,
}

impl Runner {
    fn new() -> Runner {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(format!("/tmp/bi{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("disks")).unwrap();
        let boot = include_str!("../../../vm/cli/tests/stand_in_boot.py");
        fs::write(dir.join("boot"), boot).unwrap();
        fs::set_permissions(dir.join("boot"), fs::Permissions::from_mode(0o755)).unwrap();
        let runner = Runner { dir };
        runner.ok(&["disk", "create", "host", "--size", "1"]);
        runner
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bottle-runner"));
        let path = std::env::var("PATH").unwrap_or_default();
        // A machine's command is `vm`'s.
        let machine = !matches!(args.first(), Some(&("disk" | "build" | "oci")));
        command
            .args(machine.then_some("vm"))
            .args(args)
            .env("PATH", format!("{}:{path}", self.dir.join("bin").display()))
            .env("BOTTLE_VM_HOME", &self.dir)
            .env("BOTTLE_BOOT", self.dir.join("boot"))
            // Static, as a VM's is: a machine on nothing has no loader to run anything else.
            .env("BOTTLE_TEST_AGENT", given("XTASK_BOTTLE_GUEST_AGENT"))
            .env("BOTTLE_MKE2FS", given("XTASK_MKE2FS"));
        command
    }

    /// `build NAME OPTION...`, sent `build`, its stdin still open.
    fn asked(&self, name: &str, options: &[&str], build: &Build, tar: &[u8]) -> Child {
        let mut args = vec!["build", name];
        args.extend(options);
        let mut child = self
            .command(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // One it refuses before reading this is gone already, and says why.
        let _ = build.write(tar, child.stdin.as_mut().unwrap());
        child
    }

    fn try_build(&self, name: &str, options: &[&str], build: &Build, tar: &[u8]) -> Built {
        Built::of(self.asked(name, options, build, tar))
    }

    /// Disk `name` built with `steps`, on `options`.
    fn build(&self, name: &str, options: &[&str], steps: Vec<Step>) -> Disk {
        let built = self.try_build(name, options, &building(steps), &[]);
        built.disk.unwrap_or_else(|| panic!("{}", built.said))
    }

    fn try_pull(&self, reference: &str, name: &str, options: &[&str]) -> Built {
        let mut args = vec!["oci", "pull", reference, name];
        args.extend(options);
        let child = (self.command(&args))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        Built::of(child)
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.command(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn said(&self, args: &[&str]) -> String {
        let out = self.command(args).output().unwrap();
        assert!(!out.status.success(), "{args:?} didn't fail");
        String::from_utf8(out.stderr).unwrap()
    }

    /// What `script` says in a machine on `disk`, over this machine's root, so there's a shell on a
    /// disk that has none.
    fn look(&self, disk: &str, script: &str) -> String {
        self.ok(&["disk", "create", "look", "--size", "1", "--parent", disk]);
        self.ok(&["create", "look", "--disk", "look:/"]);
        let start = self
            .command(&["start", "look", "--net-direct"])
            .env("BOTTLE_TEST_HOST_UNDER", "1")
            .output()
            .unwrap();
        assert!(
            start.status.success(),
            "{}",
            String::from_utf8_lossy(&start.stderr)
        );
        let said = self.ok(&["exec", "look", "--", "sh", "-c", script]);
        self.ok(&["delete", "look", "-f"]);
        self.ok(&["disk", "rm", "look"]);
        said
    }

    fn disks(&self) -> Vec<Disk> {
        serde_json::from_str(&self.ok(&["disk", "ls", "--json"])).unwrap()
    }

    fn names(&self) -> Vec<String> {
        self.disks().into_iter().map(|d| d.name).collect()
    }

    fn machines(&self) -> Vec<String> {
        let listed: serde_json::Value = serde_json::from_str(&self.ok(&["ls", "--json"])).unwrap();
        let names = listed.as_array().unwrap().iter();
        names.map(|m| m["name"].as_str().unwrap().into()).collect()
    }

    /// Nothing's left of a build that's done: its machine, or its disk.
    fn none_left(&self) {
        assert_eq!(self.machines(), [""; 0]);
        let names = self.names();
        assert!(!names.iter().any(|d| d.starts_with("build-")), "{names:?}");
    }
}

impl Built {
    fn of(mut child: Child) -> Built {
        let mut said = String::new();
        let mut stderr = child.stderr.take().unwrap();
        stderr.read_to_string(&mut said).unwrap();
        let mut disk = String::new();
        let mut stdout = child.stdout.take().unwrap();
        stdout.read_to_string(&mut disk).unwrap();
        let ok = child.wait().unwrap().success();
        assert_eq!(ok, !disk.is_empty(), "{said}");
        Built {
            disk: ok.then(|| serde_json::from_str(&disk).unwrap()),
            said,
        }
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        for machine in self.machines() {
            self.ok(&["delete", &machine, "-f"]);
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// `steps`, with nothing given, its network direct.
fn building(steps: Vec<Step>) -> Build {
    Build {
        steps,
        network: Network::Direct,
        ..Build::default()
    }
}

fn sha256(data: &[u8]) -> String {
    let hex: String = Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("sha256:{hex}")
}

/// A layer of `files` (path, content). A path ending in / is a directory.
fn layer(files: &[(&str, &str)]) -> Vec<u8> {
    let mut b = tar::Builder::new(Vec::new());
    for (path, content) in files {
        let mut h = tar::Header::new_gnu();
        h.set_mtime(1_700_000_000);
        h.set_uid(0);
        h.set_gid(0);
        if let Some(dir) = path.strip_suffix('/') {
            h.set_entry_type(tar::EntryType::Directory);
            h.set_mode(0o755);
            h.set_size(0);
            b.append_data(&mut h, dir, &[][..]).unwrap();
        } else {
            h.set_mode(0o644);
            h.set_size(content.len() as u64);
            b.append_data(&mut h, path, content.as_bytes()).unwrap();
        }
    }
    b.into_inner().unwrap()
}

/// A registry, by a `curl` of the runner's own, which has `layers` (tars) as the image
/// registry.test/an/image:`tag`. What the last says of itself needn't be so.
fn registry(runner: &Runner, tag: &str, layers: &[Vec<u8>], diff_ids: &[String]) {
    let blobs = runner.dir.join("blobs");
    fs::create_dir_all(&blobs).unwrap();
    let keep = |blob: &[u8]| {
        let digest = sha256(blob);
        fs::write(blobs.join(&digest), blob).unwrap();
        digest
    };
    let mut descriptors = Vec::new();
    for tar in layers {
        let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
        gz.write_all(tar).unwrap();
        descriptors.push(serde_json::json!({
            "mediaType": "application/vnd.oci.image.layer.v1.tar+gzip",
            "digest": keep(&gz.finish().unwrap())}));
    }
    let config = serde_json::json!({
        "rootfs": {"type": "layers", "diff_ids": diff_ids},
        "config": {"Env": ["PATH=/usr/bin:/bin", "LANG=C.UTF-8"], "Cmd": ["sh"]}});
    let manifest = serde_json::json!({
        "schemaVersion": 2, "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": {"digest": keep(config.to_string().as_bytes())}, "layers": descriptors});
    fs::write(blobs.join(tag), manifest.to_string()).unwrap();
    let bin = runner.dir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    // Its headers (-D), its body (-o, else stdout), and its status (-w) are where curl's are.
    let curl = format!(
        r#"#!/bin/sh
cat > /dev/null
for a do
  case $last in -D) : > "$a" ;; -o) body=$a ;; esac
  last=$a
done
cd {}
echo "$last" >> asked
[ -n "$body" ] || exec cat "${{last##*/}}"
cat "${{last##*/}}" > "$body" && printf 200
"#,
        blobs.display()
    );
    fs::write(bin.join("curl"), curl).unwrap();
    fs::set_permissions(bin.join("curl"), fs::Permissions::from_mode(0o755)).unwrap();
}

fn sh(script: &str) -> Step {
    Step::Run {
        run: vec!["sh".into(), "-c".into(), script.into()],
        env: BTreeMap::new(),
        cwd: None,
    }
}

fn label(label: &str, script: &str) -> Step {
    Step::Label {
        label: label.into(),
        run: vec!["sh".into(), "-c".into(), script.into()],
        env: BTreeMap::new(),
    }
}

fn labels(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    (pairs.iter())
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn a_registrys_layer_is_pulled_onto_a_disk_on_nothing_and_built_on() {
    if skipped() {
        return;
    }
    let runner = Runner::new();
    let tar = layer(&[("t/", ""), ("t/a", "a\n"), ("t/d/", ""), ("t/d/x", "x\n")]);
    registry(&runner, "one", std::slice::from_ref(&tar), &[sha256(&tar)]);
    let one = "registry.test/an/image:one";
    let pulled = runner.try_pull(one, "one", &["--size", "1", "--label", "k=v"]);
    let pulled = pulled.disk.unwrap_or_else(|| panic!("{}", pulled.said));
    assert_eq!((pulled.name.as_str(), pulled.parent), ("one", None));
    let env = r#"{"LANG":"C.UTF-8","PATH":"/usr/bin:/bin"}"#;
    assert_eq!(pulled.labels, labels(&[("k", "v"), ("oci.env", env)]));
    let built = runner.build("built", &["--parent", "one", "--size", "1"], vec![]);
    assert_eq!(built.parent.as_deref(), Some("one"));
    assert_eq!(built.labels, BTreeMap::new());
    assert_eq!(
        runner.look("built", "cd /t; find . -type f | sort; cat a"),
        "./a\n./d/x\na\n"
    );

    // A name that's taken, a layer that isn't what it should be, and an image of more than one:
    // said, and nothing's kept.
    let again = runner.try_pull(one, "one", &["--size", "1"]);
    assert!(
        again.said.contains("there's a disk one already"),
        "{}",
        again.said
    );
    registry(
        &runner,
        "bad",
        std::slice::from_ref(&tar),
        &[sha256(b"another")],
    );
    let failed = runner.try_pull("registry.test/an/image:bad", "bad", &["--size", "1"]);
    assert!(
        failed.said.contains("a layer's tar is sha256:"),
        "{}",
        failed.said
    );
    let two = [tar.clone(), layer(&[("t/.wh.a", "")])];
    registry(&runner, "two", &two, &two.each_ref().map(|t| sha256(t)));
    let failed = runner.try_pull("registry.test/an/image:two", "two", &["--size", "1"]);
    assert_eq!(
        failed.said,
        "bottle-runner: registry.test/an/image:two: it's an image of 2 layers, and only one of a \
         single layer can be used\n"
    );
    assert_eq!(runner.names(), ["built", "host", "one"]);
    runner.none_left();
    // And a size is asked for.
    let said = runner.said(&["oci", "pull", one, "sized"]);
    assert!(said.contains("--size GIB is needed"), "{said}");
}

#[test]
fn disks_are_built_on_each_other_and_a_machine_made_on_one() {
    if skipped() {
        return;
    }
    let runner = Runner::new();
    // A features directory, as bottle has one: each feature's install.sh, and what's beside it.
    let features = runner.dir.join("features");
    fs::create_dir_all(features.join("thing")).unwrap();
    fs::write(features.join("thing/payload"), "from beside install.sh\n").unwrap();
    let install = features.join("thing/install.sh");
    let script = "#!/bin/sh\nset -e\ncp ./payload /payload\necho installed\n";
    fs::write(&install, script).unwrap();
    fs::set_permissions(&install, fs::Permissions::from_mode(0o755)).unwrap();
    let first = vec![Step::Run {
        run: vec!["./install.sh".into()],
        env: BTreeMap::new(),
        cwd: Some("/run/features/thing".into()),
    }];
    let tar = pack(&features).unwrap();
    let given = |steps: Vec<Step>, tar: &[u8]| Build {
        context: Some(Context {
            target: "/run/features".into(),
            bytes: tar.len() as u64,
        }),
        ..building(steps)
    };
    let on_host = ["--parent", "host", "--size", "1"];
    let built = runner.try_build("one", &on_host, &given(first.clone(), &tar), &tar);
    assert!(built.said.contains("installed\n"), "{}", built.said);
    let one = built.disk.unwrap();
    assert_eq!(one.parent.as_deref(), Some("host"));

    // A step has the environment it's given, and nothing else of the step before's.
    let greet = "echo $GREETING $EXTRA > /greeting; id -u >> /greeting; pwd >> /greeting";
    let step = Step::Run {
        run: vec!["sh".into(), "-c".into(), greet.into()],
        env: labels(&[("GREETING", "hello"), ("EXTRA", "there")]),
        cwd: None,
    };
    let options = ["--parent", "one", "--size", "1", "--label", "a=1"];
    let two = runner.build("two", &options, vec![step]);
    assert_eq!(two.parent.as_deref(), Some("one"));
    assert_eq!(two.labels, labels(&[("a", "1")]));

    // A machine on it, with what bottle gives it: an environment, and what it runs.
    runner.ok(&["disk", "create", "m", "--size", "1", "--parent", "two"]);
    let run = "echo $GREETING > /ran";
    let create = ["create", "m", "--disk", "m:/", "-e", "GREETING=its own"];
    runner.ok(&[&create[..], &["--", "sh", "-c", run]].concat());
    assert_eq!(runner.ok(&["status", "m"]), "created\n");
    runner.ok(&["start", "m", "--net-direct"]);
    let deadline = Instant::now() + Duration::from_secs(10);
    let ran = ["exec", "m", "--", "sh", "-c", "cat /ran /greeting 2>&1"];
    while !runner.ok(&ran).starts_with("its own\nhello there\n0\n/\n") {
        assert!(Instant::now() < deadline, "{}", runner.ok(&ran));
        std::thread::sleep(Duration::from_millis(50));
    }
    // What the build was given isn't in it, nor its machine's name.
    let hosts = fs::read_to_string("/etc/hosts").unwrap();
    assert_eq!(
        runner.look(
            "two",
            "cat /payload; ls /run/features 2>&1 | wc -l; grep -v look /etc/hosts"
        ),
        format!("from beside install.sh\n1\n{hosts}")
    );

    // A name that's taken, a disk that isn't there, and no size are said, and leave nothing.
    let taken = runner.try_build("two", &on_host, &building(vec![]), &[]);
    assert!(
        taken.said.contains("there's a disk two already"),
        "{}",
        taken.said
    );
    let options = ["--parent", "gone", "--size", "1"];
    let gone = runner.try_build("n", &options, &building(vec![]), &[]);
    assert!(gone.said.contains("gone"), "{}", gone.said);
    let no_size = runner.try_build("n", &["--parent", "host"], &building(vec![]), &[]);
    assert!(
        no_size.said.contains("--size GIB is needed"),
        "{}",
        no_size.said
    );
    let nothing = runner.try_build("n", &["--size", "1"], &building(vec![]), &[]);
    assert!(
        nothing.said.contains("--parent DISK or --copy DISK"),
        "{}",
        nothing.said
    );
    assert_eq!(runner.machines(), ["m"]);
    assert!(
        !runner
            .names()
            .iter()
            .any(|d| d.starts_with("build-") || d == "n")
    );
}

#[test]
fn a_disk_is_updated_in_a_copy_on_the_same_parent() {
    if skipped() {
        return;
    }
    let runner = Runner::new();
    let first = vec![
        sh("echo 1 > /version && echo old > /dropped && echo kept > /kept"),
        label("said", "echo; echo $(cat /version)"),
    ];
    let options = [
        "--parent", "host", "--size", "1", "--label", "a=1", "--label", "b=1",
    ];
    let old = runner.build("old", &options, first);
    assert_eq!(old.labels, labels(&[("a", "1"), ("b", "1"), ("said", "1")]));
    let update = vec![
        sh("echo 2 > /version && rm /dropped"),
        label("said", "echo $(cat /version)"),
    ];
    let new = runner.build("new", &["--copy", "old", "--label", "b=2"], update.clone());
    // On what the old one is on, not on it, with its labels alone, not the old one's.
    assert_eq!(new.parent.as_deref(), Some("host"));
    assert_eq!(new.labels, labels(&[("b", "2"), ("said", "2")]));
    let read = "cat /version /kept; cat /dropped 2>/dev/null || echo gone";
    assert_eq!(runner.look("new", read), "2\nkept\ngone\n");
    assert_eq!(runner.look("old", read), "1\nkept\nold\n");

    // One on the old one, which deletes what's on that: it's gone on the new disk alone.
    runner.build(
        "on",
        &["--parent", "old", "--size", "1"],
        vec![sh("rm /dropped")],
    );
    assert_eq!(runner.look("on", read), "1\nkept\ngone\n");

    // One that fails says what did, makes nothing, and leaves no machine.
    let fails = [update, vec![sh("echo it broke >&2; exit 3")]].concat();
    let failed = runner.try_build("broken", &["--copy", "old"], &building(fails), &[]);
    assert!(failed.disk.is_none());
    for said in ["it broke\n", "exit 3 failed (exit 3)"] {
        assert!(failed.said.contains(said), "{}", failed.said);
    }
    assert_eq!(runner.names(), ["host", "new", "old", "on"]);
    runner.none_left();
}

#[test]
fn a_build_ends_with_whoever_asked_and_a_killed_ones_machine_with_the_next() {
    if skipped() {
        return;
    }
    let runner = Runner::new();
    let slow = building(vec![sh("echo begun; sleep 1000")]);
    let on_host = ["--parent", "host", "--size", "1"];
    let begun = |name: &str| {
        let mut child = runner.asked(name, &on_host, &slow, &[]);
        let mut said = BufReader::new(child.stderr.take().unwrap()).lines();
        assert!(said.any(|l| l.unwrap().contains("begun")));
        (child, said)
    };
    let ended = |(mut child, _): (Child, Lines<BufReader<ChildStderr>>)| {
        let since = Instant::now();
        assert!(!child.wait().unwrap().success());
        assert!(since.elapsed() < Duration::from_secs(10));
    };
    // Its stdin closed, as when ssh drops, or the program that asked is killed.
    let mut asked = begun("a");
    assert_eq!(runner.machines().len(), 1);
    drop(asked.0.stdin.take());
    ended(asked);
    runner.none_left();
    // Ctrl-C.
    let asked = begun("b");
    let pid = rustix::process::Pid::from_child(&asked.0);
    rustix::process::kill_process(pid, rustix::process::Signal::INT).unwrap();
    ended(asked);
    runner.none_left();

    // Killed, it can't: the next to make anything does, and leaves one that's still building.
    let mut killed = begun("c");
    let left = runner.machines();
    killed.0.kill().unwrap();
    ended(killed);
    assert_eq!(runner.machines(), left);
    let mut asked = begun("d");
    let now = runner.machines();
    assert!(now.len() == 1 && now != left, "{left:?} {now:?}");
    runner.build("e", &on_host, vec![sh("true")]);
    assert_eq!(runner.machines(), now);
    // The killed one's disk with it.
    assert!(!runner.names().contains(&left[0]), "{left:?}");
    assert!(runner.names().contains(&now[0]), "{now:?}");
    drop(asked.0.stdin.take());
    ended(asked);
    assert_eq!(runner.names(), ["e", "host"]);
}

#[test]
fn a_registrys_image_is_built_on() {
    if skipped() {
        return;
    }
    if std::env::var_os("BOTTLE_TEST_NETWORK").is_none() {
        eprintln!("skipped: needs BOTTLE_TEST_NETWORK=1 (it pulls debian from Docker Hub)");
        return;
    }
    let runner = Runner::new();
    let pulled = runner.try_pull("debian:trixie-slim", "debian", &["--size", "4"]);
    let pulled = pulled.disk.unwrap_or_else(|| panic!("{}", pulled.said));
    assert!(
        pulled.labels["oci.env"].contains("PATH"),
        "{:?}",
        pulled.labels
    );
    let version = label(
        "version",
        "cat /etc/debian_version; test -x /usr/bin/apt-get",
    );
    let options = ["--parent", "debian", "--size", "4"];
    let built = runner.build("built", &options, vec![version]);
    let version = &built.labels["version"];
    assert!(version.starts_with("13"), "{version}");
}
