//! bottle-runner's images: imported, built, updated, and removed, and machines made on them, out of a VM:
//! its $BOTTLE_BOOT is bottle-vm's tests' stand-in, the agent in namespaces of its own on loop
//! devices. The image "host" stands for this machine's own root, so a build has something to run on.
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

use bottle_formats::image::{Build, Context, Image, Network, On, Recipe, Step};
use bottle_formats::pack::pack;
use flate2::Compression;
use flate2::write::GzEncoder;
use sha2::{Digest, Sha256};

fn skipped() -> bool {
    let skipped = !rustix::process::geteuid().is_root();
    if skipped {
        eprintln!("skipped: needs root (see the top of bottle/runner/tests/images.rs)");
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
/// of lowerdir), which has the image "host". Its machines are gone, and it, when it's dropped.
struct Runner {
    dir: PathBuf,
}

/// What a build came to: the image, or why there's none, and all it said.
struct Built {
    image: Option<Image>,
    said: String,
}

impl Runner {
    fn new() -> Runner {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(format!("/tmp/bi{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("stages")).unwrap();
        fs::write(dir.join("stages/host.ext4"), "").unwrap();
        let host = serde_json::json!({"tag": "host", "lowers": [], "env": {"FROM": "host"}});
        let labels = serde_json::json!({"bottle.image": host.to_string()});
        let note = serde_json::json!({"made": 1, "labels": labels});
        fs::write(dir.join("stages/host.json"), note.to_string()).unwrap();
        let boot = include_str!("../../../vm/cli/tests/stand_in_boot.py");
        fs::write(dir.join("boot"), boot).unwrap();
        fs::set_permissions(dir.join("boot"), fs::Permissions::from_mode(0o755)).unwrap();
        Runner { dir }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bottle-runner"));
        let path = std::env::var("PATH").unwrap_or_default();
        command
            .args(args)
            .env("PATH", format!("{}:{path}", self.dir.join("bin").display()))
            .env("BOTTLE_VM_HOME", &self.dir)
            .env("BOTTLE_BOOT", self.dir.join("boot"))
            // Static, as a VM's is: a machine on nothing has no loader to run anything else.
            .env("BOTTLE_TEST_AGENT", given("XTASK_BOTTLE_GUEST_AGENT"))
            .env("BOTTLE_MKE2FS", given("XTASK_MKE2FS"));
        command
    }

    /// `image build`, sent `build`, its stdin still open.
    fn asked(&self, build: &Build, tar: &[u8]) -> Child {
        let mut child = self
            .command(&["image", "build"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        build.write(tar, child.stdin.as_mut().unwrap()).unwrap();
        child
    }

    fn try_build(&self, build: &Build, tar: &[u8]) -> Built {
        let mut child = self.asked(build, tar);
        let mut said = String::new();
        let mut stderr = child.stderr.take().unwrap();
        stderr.read_to_string(&mut said).unwrap();
        let mut image = String::new();
        let mut stdout = child.stdout.take().unwrap();
        stdout.read_to_string(&mut image).unwrap();
        let ok = child.wait().unwrap().success();
        assert_eq!(ok, !image.is_empty(), "{said}");
        Built {
            image: ok.then(|| serde_json::from_str(&image).unwrap()),
            said,
        }
    }

    /// `recipe` built.
    fn build(&self, recipe: &Recipe) -> Image {
        let built = self.try_build(&building(recipe), &[]);
        built.image.unwrap_or_else(|| panic!("{}", built.said))
    }

    /// The images that `image rm` of `images` deletes.
    fn remove(&self, images: &[&Image]) -> Vec<String> {
        let mut args = vec!["image", "rm"];
        args.extend(images.iter().map(|i| i.name.as_str()));
        self.ok(&args).lines().map(String::from).collect()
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

    /// What `script` says in a machine on `image`, over this machine's root, so there's a shell for
    /// an image that has none.
    fn look(&self, image: &Image, script: &str) -> String {
        let mut args = vec!["create", "look", "--storage", "1"];
        if image.disks[0] != "host" {
            args.extend(["--disk", "host"]);
        }
        for disk in &image.disks {
            args.extend(["--disk", disk]);
        }
        self.ok(&args);
        self.ok(&["start", "look", "--net-direct"]);
        let said = self.ok(&["exec", "look", "--", "sh", "-c", script]);
        self.ok(&["delete", "look", "-f"]);
        said
    }

    fn machines(&self) -> Vec<String> {
        let listed: serde_json::Value = serde_json::from_str(&self.ok(&["ls", "--json"])).unwrap();
        let names = listed.as_array().unwrap().iter();
        names.map(|m| m["name"].as_str().unwrap().into()).collect()
    }

    fn images(&self) -> Vec<Image> {
        serde_json::from_str(&self.ok(&["images", "--json"])).unwrap()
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

/// `recipe`, to be built as `t`.
fn building(recipe: &Recipe) -> Build {
    Build {
        tag: "t".into(),
        recipe: recipe.clone(),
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

fn pull(tag: &str) -> Recipe {
    Recipe {
        on: On::Pull(format!("registry.test/an/image:{tag}")),
        ..Recipe::default()
    }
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
    }
}

#[test]
fn an_image_is_imported_on_nothing_and_built_on() {
    if skipped() {
        return;
    }
    let runner = Runner::new();
    let tar = layer(&[("t/", ""), ("t/a", "a\n"), ("t/d/", ""), ("t/d/x", "x\n")]);
    registry(&runner, "one", std::slice::from_ref(&tar), &[sha256(&tar)]);
    let built = runner.build(&pull("one"));
    // Its own disk, on the imported one.
    let images = runner.images();
    let imported = images.iter().find(|i| i.tag.is_empty()).unwrap();
    assert_eq!(built.disks, [&imported.name, &built.name].map(String::from));
    assert_eq!(built.env["LANG"], "C.UTF-8");
    assert_eq!(built.run(), ["sh"]);
    assert_eq!(
        imported.labels["bottle.pulled"],
        "registry.test/an/image:one"
    );
    assert!(!built.labels.contains_key("bottle.pulled"));
    assert_eq!(
        runner.look(&built, "cd /t; find . -type f | sort; cat a"),
        "./a\n./d/x\na\n"
    );
    // Built again, its layer isn't asked for.
    let asked = || {
        let asked = fs::read_to_string(runner.dir.join("blobs/asked")).unwrap();
        asked.matches("/blobs/").count()
    };
    let before = asked();
    assert_eq!(runner.build(&pull("one")), built);
    assert_eq!(asked(), before);

    // A layer that isn't what it should be, and an image of more than one: said, and nothing's kept.
    registry(
        &runner,
        "bad",
        std::slice::from_ref(&tar),
        &[sha256(b"another")],
    );
    let failed = runner.try_build(&building(&pull("bad")), &[]);
    assert!(failed.said.contains("a layer's tar is sha256:"));
    let two = [tar.clone(), layer(&[("t/.wh.a", "")])];
    registry(&runner, "two", &two, &two.each_ref().map(|t| sha256(t)));
    let failed = runner.try_build(&building(&pull("two")), &[]);
    assert_eq!(
        failed.said,
        "bottle-runner: registry.test/an/image:two: it's an image of 2 layers, and only one of a \
         single layer can be used\n"
    );
    assert_eq!(runner.images().len(), 3);
    assert_eq!(runner.machines(), [""; 0]);
}

#[test]
fn images_are_built_on_each_other_and_a_machine_made_on_one() {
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
    let first = Recipe {
        on: On::Image("host".into()),
        steps: vec![
            Step::Run {
                run: vec!["./install.sh".into()],
                env: BTreeMap::new(),
                cwd: Some("/run/features/thing".into()),
            },
            Step::Env {
                env: [("GREETING".into(), "hello".into())].into(),
            },
        ],
        ..Recipe::default()
    };
    let greet = "echo $FROM $GREETING $EXTRA > /greeting; id -u >> /greeting; pwd >> /greeting";
    let tar = pack(&features).unwrap();
    let given = |recipe: &Recipe, tar: &[u8]| Build {
        context: Some(Context {
            target: "/run/features".into(),
            bytes: tar.len() as u64,
        }),
        ..building(recipe)
    };
    let built = runner.try_build(&given(&first, &tar), &tar);
    assert!(built.said.contains("installed\n"), "{}", built.said);
    let one = &built.image.unwrap();
    let second = Recipe {
        on: On::Image(one.name.clone()),
        steps: vec![Step::Run {
            run: vec!["sh".into(), "-c".into(), greet.into()],
            env: [("EXTRA".into(), "there".into())].into(),
            cwd: None,
        }],
        cmd: Some(vec![
            "sh".into(),
            "-c".into(),
            "echo $GREETING > /ran".into(),
        ]),
        labels: [("a".into(), "1".into())].into(),
        ..Recipe::default()
    };
    let two = &runner.build(&second);
    assert_eq!(two.tag, "t");
    assert_eq!(two.disks, ["host", &one.name, &two.name]);
    assert_eq!(two.env["GREETING"], "hello");
    assert!(
        !two.env.contains_key("EXTRA"),
        "a step's own env isn't the image's"
    );
    assert_eq!(two.labels["a"], "1");
    // The machine is on it, stopped, with its environment and the machine's over it.
    let mut create = vec!["create", "m", "--storage", "1", "--image", &two.name];
    create.extend(["-e", "GREETING=its own"]);
    runner.ok(&create);
    assert_eq!(runner.ok(&["status", "m"]), "created\n");
    runner.ok(&["start", "m", "--net-direct"]);
    let deadline = Instant::now() + Duration::from_secs(10);
    let ran = ["exec", "m", "--", "sh", "-c", "cat /ran /greeting 2>&1"];
    while !runner
        .ok(&ran)
        .starts_with("its own\nhost hello there\n0\n/\n")
    {
        assert!(Instant::now() < deadline, "{}", runner.ok(&ran));
        std::thread::sleep(Duration::from_millis(50));
    }
    // What the build was given isn't in it, nor its machine's name.
    let hosts = fs::read_to_string("/etc/hosts").unwrap();
    assert_eq!(
        runner.look(
            two,
            "cat /payload; ls /run/features 2>&1 | wc -l; grep -v look /etc/hosts"
        ),
        format!("from beside install.sh\n1\n{hosts}")
    );

    // Built again, they're the ones there. With something else beside the script, it isn't.
    let began = Instant::now();
    let again = runner.try_build(&given(&first, &tar), &tar);
    assert_eq!(again.image.as_ref(), Some(one));
    assert_eq!(runner.build(&second), *two);
    assert!(began.elapsed().as_secs() < 2);
    fs::write(features.join("thing/payload"), "another one, here now\n").unwrap();
    let tar = pack(&features).unwrap();
    let another = runner.try_build(&given(&first, &tar), &tar);
    assert_ne!(another.image.unwrap().name, one.name);

    // One that isn't there is said, for whoever thought it was.
    let gone = runner.command(&["create", "n", "--image", "gone"]).output();
    let said = String::from_utf8(gone.unwrap().stderr).unwrap();
    assert_eq!(said, "bottle-runner: no image gone\n");
    let on_gone = Recipe {
        on: On::Image("gone".into()),
        ..Recipe::default()
    };
    let failed = runner.try_build(&building(&on_gone), &[]);
    assert_eq!(failed.said, "bottle-runner: no image gone\n");
    assert_eq!(runner.machines(), ["m"]);
}

#[test]
fn an_image_is_updated_in_a_copy_on_the_same_disks() {
    if skipped() {
        return;
    }
    let runner = Runner::new();
    let first = Recipe {
        on: On::Image("host".into()),
        steps: vec![
            Step::Env {
                env: [("GREETING".into(), "hello".into())].into(),
            },
            sh("echo 1 > /version && echo old > /dropped && echo kept > /kept"),
            label("said", "echo; echo $GREETING $(cat /version)"),
        ],
        cmd: Some(vec!["true".into()]),
        labels: [("a".into(), "1".into()), ("b".into(), "1".into())].into(),
        ..Recipe::default()
    };
    // A disk of an image's from before they had labels, which goes when any do.
    let before = runner
        .dir
        .join("stages/0123456789abcdef0123456789abcdef.ext4");
    fs::write(&before, "").unwrap();
    fs::write(before.with_extension("json"), "{}").unwrap();
    let old = runner.build(&first);
    assert_eq!(old.labels["said"], "hello 1");
    assert_eq!(runner.remove(&[]), [""; 0]);
    assert!(!before.exists());
    let update = Recipe {
        on: On::Update(old.name.clone()),
        steps: vec![
            sh("echo 2 > /version && rm /dropped"),
            label("said", "echo $GREETING $(cat /version)"),
        ],
        labels: [("b".into(), "2".into())].into(),
        ..Recipe::default()
    };
    let new = runner.build(&update);
    assert_ne!(new.name, old.name);
    // On what the old one is on, not on it. Its config is the old one's.
    assert_eq!(new.below(), ["host"]);
    assert_eq!(new.run(), ["true"]);
    assert_eq!(new.env["GREETING"], "hello");
    let label = |name: &str| new.labels[name].as_str();
    assert_eq!(
        (label("a"), label("b"), label("said")),
        ("1", "2", "hello 2")
    );
    let read = "cat /version /kept; cat /dropped 2>/dev/null || echo gone";
    assert_eq!(runner.look(&new, read), "2\nkept\ngone\n");
    assert_eq!(runner.look(&old, read), "1\nkept\nold\n");

    // One on the old one, which deletes what's on that: it's gone in the new image alone.
    let deletes = Recipe {
        on: On::Image(old.name.clone()),
        steps: vec![sh("rm /dropped")],
        ..Recipe::default()
    };
    let on = runner.build(&deletes);
    assert_eq!(runner.look(&on, read), "1\nkept\ngone\n");

    // One that fails says what did, makes nothing, and leaves no machine.
    let fails = Recipe {
        steps: vec![sh("echo it broke >&2; exit 3")],
        ..update
    };
    let failed = runner.try_build(&building(&fails), &[]);
    assert!(failed.image.is_none());
    for said in ["it broke\n", "exit 3 failed (exit 3)"] {
        assert!(failed.said.contains(said), "{}", failed.said);
    }
    assert_eq!(runner.images().len(), 4);
    assert_eq!(runner.machines(), [""; 0]);

    // The old one stays while another is on it, then goes, and what the new one is on doesn't.
    assert_eq!(runner.remove(&[&old]), [""; 0]);
    let mut gone = runner.remove(&[&old, &on]);
    gone.sort();
    let mut both = [old.name, on.name];
    both.sort();
    assert_eq!(gone, both);
    let left: Vec<String> = runner.images().into_iter().map(|i| i.name).collect();
    assert_eq!(left, ["host", new.name.as_str()]);
}

#[test]
fn a_build_ends_with_whoever_asked_and_a_killed_ones_machine_with_the_next() {
    if skipped() {
        return;
    }
    let runner = Runner::new();
    let slow = Recipe {
        on: On::Image("host".into()),
        steps: vec![sh("echo begun; sleep 1000")],
        ..Recipe::default()
    };
    let begun = || {
        let mut child = runner.asked(&building(&slow), &[]);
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
    let mut asked = begun();
    assert_eq!(runner.machines().len(), 1);
    drop(asked.0.stdin.take());
    ended(asked);
    assert_eq!(runner.machines(), [""; 0]);
    // Ctrl-C.
    let asked = begun();
    let pid = rustix::process::Pid::from_child(&asked.0);
    rustix::process::kill_process(pid, rustix::process::Signal::INT).unwrap();
    ended(asked);
    assert_eq!(runner.machines(), [""; 0]);

    // Killed, it can't: the next to make anything does, and leaves one that's still building.
    let mut killed = begun();
    let left = runner.machines();
    killed.0.kill().unwrap();
    ended(killed);
    assert_eq!(runner.machines(), left);
    let mut asked = begun();
    let now = runner.machines();
    assert!(now.len() == 1 && now != left, "{left:?} {now:?}");
    runner.build(&Recipe {
        steps: vec![sh("true")],
        ..slow.clone()
    });
    assert_eq!(runner.machines(), now);
    // Nor is anything deleted from under it.
    let images = runner.images();
    assert_eq!(runner.remove(&images.iter().collect::<Vec<_>>()), [""; 0]);
    assert_eq!(runner.images(), images);
    drop(asked.0.stdin.take());
    ended(asked);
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
    let recipe = Recipe {
        on: On::Pull("debian:trixie-slim".into()),
        steps: vec![label(
            "version",
            "cat /etc/debian_version; test -x /usr/bin/apt-get",
        )],
        ..Recipe::default()
    };
    let built = runner.build(&recipe);
    let version = &built.labels["version"];
    assert!(version.starts_with("13"), "{version}");
    assert!(built.env.contains_key("PATH"), "{:?}", built.env);
    assert_eq!(built.disks.len(), 2);
}
