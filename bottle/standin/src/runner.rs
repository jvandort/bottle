//! bottle-runner, for tests that drive bottle: $BOTTLE_RUNNER is this, linked as `bottle-runner`.
//!
//! Its machines, disks and every call are in $FAKE_CLI_STATE, a JSON file. A machine is what it
//! was made with (its arguments, environment, mounts, labels and network policy), its state, and a
//! directory of its own beside the state file, which stands in for its disk: what runs in it runs
//! here, in that directory, with its home there ($HOME, and /home/genie), its repos there
//! (/workspace, /notes and the shared notes), and each mount's target its source here. Its repos'
//! remotes at git.bottle.internal are empty repos of its own: it has no network. But a repo whose
//! objects aren't mounted, but fetched, has its branches as bottle serve would serve them: its
//! remotes fetching heads are the repo itself, as the bottle's record in $BOTTLE_HOME says.
//!
//! An exec is recorded, with what it was given on stdin, and answered as a machine that meets the
//! bottle contract would: the checks pass (or name what $FAKE_CLI_MISSING says is missing), the
//! hosts and directories a bottle's set up with are taken as given, a key script says a key, and
//! shpool is pretended, its sessions kept in the state (a session in a machine's "exited" is one
//! whose program has, which shpool lists all the same), as is an event sent to its agent (event).
//! Anything else runs, its paths in the machine made its directory's.
//!
//! Nothing of an image's build runs: each is in the state's `builds`, with its tag, its
//! recipe, and its network. What dpkg-query says there is the state's `says`. With $FAKE_CLI_SWEPT,
//! every image is gone as the first build or create begins.
//!
//! $FAKE_CLI_FAIL makes steps fail (a comma-separated list), as bottle-runner would: create,
//! configure, resize (configure's memory), start, delete, build, or an exec's contract, hosts, mkdir or workspace (create and
//! delete for one machine alone as create:NAME, delete:NAME); failures
//! look like bottle-runner's, `bottle-vm: ...` on stderr, exit 1. $FAKE_CLI_SLOW makes them take
//! $FAKE_CLI_SLOW_SECONDS (default 30), to be interrupted. An exec whose command has
//! $FAKE_CLI_GARBLE in it writes "not a tarball" instead; one with $FAKE_CLI_FAIL_EXEC in it exits
//! 3. One with $FAKE_CLI_CHANGED in it fails as tar does on a file that changes as it reads it,
//! the first $FAKE_CLI_CHANGED_TIMES times (1 unless set), then runs.
//!
//! Its /proc/stat (`cat /proc/stat`) is pretended too, with two cores, so the host's load never
//! makes a test's bottle busy. Between reads, the first core is busy the percentages in
//! $FAKE_CLI_CPU (comma-separated) in turn, and the last one for every read after. It's at rest
//! when that isn't set. The second core is always at rest.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{BufReader, Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use bottle_formats::image::{Build, Image, Network, On, Step};
use bottle_formats::listing;
use bottle_formats::policy::Policy;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Where a thread's machine has its repos, and its user's home.
const GUEST_REPOS: [&str; 4] = ["/workspace", "/notes", "/repo-notes", "/global-notes"];
const GUEST_HOME: &str = "/home/genie";
/// Where a bottle's repos' objects are mounted: /mnt/objects/PATH for the repo at PATH.
const OBJECTS: &str = "/mnt/objects";
/// Where a bottle's remotes are, in it.
const REMOTES: &str = "http://git.bottle.internal/";
/// A pretended session's pid: above Linux's highest, so no process has it. One whose program has
/// exited has another, which kill -0 doesn't find either.
const NO_PID: u64 = 4194305;
const EXITED_PID: u64 = 4194306;

fn state_path() -> PathBuf {
    PathBuf::from(std::env::var_os("FAKE_CLI_STATE").expect("FAKE_CLI_STATE"))
}

/// The state, held for as long as this is: one call's changes are whole.
struct State {
    path: PathBuf,
    value: Value,
    _lock: fs::File,
}

impl State {
    fn open() -> State {
        let path = state_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let lock = fs::File::create(path.with_extension("lock")).unwrap();
        lock.lock().unwrap();
        let mut value: Value = fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_else(|| json!({}));
        for (key, empty) in [
            ("machines", json!({})),
            ("disks", json!([])),
            ("calls", json!([])),
            ("execs", json!([])),
            ("builds", json!([])),
        ] {
            if value.get(key).is_none() {
                value[key] = empty;
            }
        }
        State {
            path,
            value,
            _lock: lock,
        }
    }

    /// Written whole or not at all: a test reads it as it's written.
    fn save(&self) {
        let staging = self.path.with_file_name(format!(
            ".{}.{}",
            self.path.file_name().unwrap().to_string_lossy(),
            std::process::id()
        ));
        fs::write(&staging, serde_json::to_string_pretty(&self.value).unwrap()).unwrap();
        fs::rename(&staging, &self.path).unwrap();
    }

    fn machine(&mut self, name: &str) -> Option<&mut Value> {
        self.value["machines"].get_mut(name)
    }
}

/// `text`, from `path`, if it's what bottle-runner takes as a `T` (bottle-formats': refused as
/// bottle-runner would refuse it, a key it doesn't know too); kept as it was given.
fn taken<T: DeserializeOwned>(path: &str, text: &str) -> Result<Value, ExitCode> {
    match serde_json::from_str::<T>(text) {
        Ok(_) => Ok(serde_json::from_str(text).unwrap()),
        Err(e) => Err(fail(&format!("{path}: {e}"))),
    }
}

/// Its own failure, as bottle-vm in it says one.
fn fail(message: &str) -> ExitCode {
    eprintln!("bottle-vm: {message}");
    ExitCode::from(1)
}

fn listed(variable: &str, step: &str) -> bool {
    std::env::var(variable).is_ok_and(|v| v.split(',').any(|s| s == step))
}

fn failing(step: &str) -> bool {
    listed("FAKE_CLI_FAIL", step)
}

/// Whether `step` fails for machine `name`: as every machine's does, or as STEP:NAME says.
fn failing_for(step: &str, name: &str) -> bool {
    failing(step) || listed("FAKE_CLI_FAIL", &format!("{step}:{name}"))
}

/// A step $FAKE_CLI_SLOW names takes its time: long enough to be interrupted.
fn slow(step: &str) {
    if listed("FAKE_CLI_SLOW", step) {
        let seconds: f64 = std::env::var("FAKE_CLI_SLOW_SECONDS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(30.0);
        std::thread::sleep(std::time::Duration::from_secs_f64(seconds));
    }
}

/// Each option in `takes` (one that takes a value), its values in order; the rest, positional.
fn options(args: &[String], takes: &[&str]) -> (Vec<(String, String)>, Vec<String>) {
    let (mut given, mut rest) = (Vec::new(), Vec::new());
    let mut i = 0;
    while i < args.len() {
        if takes.contains(&args[i].as_str()) && i + 1 < args.len() {
            given.push((args[i].clone(), args[i + 1].clone()));
            i += 2;
        } else {
            rest.push(args[i].clone());
            i += 1;
        }
    }
    (given, rest)
}

fn values<'a>(given: &'a [(String, String)], option: &str) -> Vec<&'a str> {
    given
        .iter()
        .filter(|(o, _)| o == option)
        .map(|(_, v)| v.as_str())
        .collect()
}

fn stdin_text() -> String {
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text).unwrap();
    text
}

/// Which of a bottle's setup steps an exec is, by what it runs.
fn step_of(argv: &[String]) -> &'static str {
    let script = match argv {
        [sh, c, script] if sh == "sh" && c == "-c" => script.as_str(),
        _ => "",
    };
    if script.starts_with("# bottle contract") {
        "contract"
    } else if script.contains("/etc/hosts") {
        "hosts"
    } else if script.starts_with("install -d -o") {
        "mkdir"
    } else if script.contains("safe.directory") || script.contains("BOTTLE.md") {
        "workspace"
    } else {
        ""
    }
}

pub fn main(args: Vec<String>) -> ExitCode {
    // Not bottle-runner's: the agent answering, as event() starts it.
    if let [first, socket, machine, from, texts @ ..] = args.as_slice()
        && first == ANSWER
    {
        answer(socket, machine, from, texts);
        return ExitCode::SUCCESS;
    }
    {
        let mut state = State::open();
        state.value["calls"]
            .as_array_mut()
            .unwrap()
            .push(json!(args));
        state.save();
    }
    let strs: Vec<&str> = args.iter().map(String::as_str).collect();
    match strs.as_slice() {
        ["info", "--json"] => {
            let memory: u64 = std::env::var("FAKE_CLI_MEMORY")
                .ok()
                .and_then(|m| m.parse().ok())
                .unwrap_or(16384);
            let home = state_path().parent().unwrap().join("bottle-home");
            let info = listing::Info {
                memory_mib: memory,
                cpus: 8,
                arch: "aarch64".into(),
                home,
            };
            println!("{}", serde_json::to_string(&info).unwrap());
            ExitCode::SUCCESS
        }
        ["images", "--json"] => {
            println!(
                "{}",
                serde_json::to_string(&images(&State::open())).unwrap()
            );
            ExitCode::SUCCESS
        }
        ["image", "build"] => done(build()),
        ["image", "rm", ..] => done(remove(&args[2..])),
        ["create", name, ..] => done(create(name, &args[2..])),
        ["configure", name, "--network", "-"] => {
            if failing("configure") {
                return fail("configure failed");
            }
            let network = match taken::<Policy>("-", &stdin_text()) {
                Ok(network) => network,
                Err(code) => return code,
            };
            let mut state = State::open();
            let Some(machine) = state.machine(name) else {
                return fail(&format!("no machine {name}"));
            };
            machine["network"] = network;
            machine["configured"] = json!(machine["configured"].as_u64().unwrap_or(0) + 1);
            state.save();
            ExitCode::SUCCESS
        }
        [
            "configure",
            name,
            "--mem",
            mem,
            nested @ ("--nested" | "--no-nested"),
        ] => {
            if failing("resize") {
                return fail("resize failed");
            }
            let mut state = State::open();
            let Some(machine) = state.machine(name) else {
                return fail(&format!("no machine {name}"));
            };
            if machine["state"] == "running" {
                return fail(&format!("{name} is running: stop it first"));
            }
            machine["mem"] = json!(mem);
            machine["nested"] = json!(*nested == "--nested");
            state.save();
            ExitCode::SUCCESS
        }
        ["start", name] => {
            slow("start");
            if failing("start") {
                return fail("start failed");
            }
            let mut state = State::open();
            let Some(machine) = state.machine(name) else {
                return fail(&format!("no machine {name}"));
            };
            machine["state"] = "running".into();
            machine["started"] = json!(machine["started"].as_u64().unwrap_or(0) + 1);
            state.save();
            ExitCode::SUCCESS
        }
        ["stop", name] => {
            let mut state = State::open();
            let Some(machine) = state.machine(name) else {
                return fail(&format!("no machine {name}"));
            };
            machine["state"] = "stopped".into();
            machine["sessions"] = json!({});
            state.save();
            ExitCode::SUCCESS
        }
        ["delete", name, "-f"] => {
            slow("delete");
            if failing_for("delete", name) {
                return fail("machine busy");
            }
            let mut state = State::open();
            state.value["machines"]
                .as_object_mut()
                .unwrap()
                .remove(*name);
            state.save();
            let _ = fs::remove_dir_all(directory(name));
            ExitCode::SUCCESS
        }
        ["status", name, "--json"] => {
            let mut state = State::open();
            let Some(machine) = state.machine(name) else {
                return fail(&format!("no machine {name}"));
            };
            let status = listing::Status {
                name: name.to_string(),
                state: serde_json::from_value(machine["state"].clone()).unwrap(),
            };
            println!("{}", serde_json::to_string(&status).unwrap());
            ExitCode::SUCCESS
        }
        ["ls", "--json"] => {
            let state = State::open();
            let rows: Vec<listing::Machine> = state.value["machines"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(n, m)| listing::Machine {
                    name: n.clone(),
                    state: serde_json::from_value(m["state"].clone()).unwrap(),
                    made: None,
                })
                .collect();
            println!("{}", serde_json::to_string(&rows).unwrap());
            ExitCode::SUCCESS
        }
        ["exec", name, ..] => exec(name, &args[2..]),
        ["cp", src, dst] => copy(src, dst),
        _ => fail(&format!("the stand-in doesn't know {args:?}")),
    }
}

/// The images there are, as bottle-runner lists them: those whose disks are all there.
fn images(state: &State) -> Vec<Image> {
    let disks = state.value["disks"].as_array().unwrap();
    disks
        .iter()
        .filter_map(|disk| {
            let kept: Value =
                serde_json::from_str(disk["labels"]["bottle.image"].as_str()?).unwrap();
            let mut on = kept["lowers"].as_array().unwrap().clone();
            on.push(disk["name"].clone());
            if !on
                .iter()
                .all(|d| disks.iter().any(|there| there["name"] == *d))
            {
                return None;
            }
            let mut image = kept;
            image["name"] = disk["name"].clone();
            image["disks"] = json!(on);
            image["made"] = disk["made"].clone();
            Some(serde_json::from_value(image).unwrap())
        })
        .collect()
}

fn done(result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("bottle-runner: {e}");
            ExitCode::from(255)
        }
    }
}

/// With $FAKE_CLI_SWEPT, every image gone, once.
fn swept() {
    if std::env::var_os("FAKE_CLI_SWEPT").is_some() {
        let mut state = State::open();
        if state.value.get("swept").is_none() {
            state.value["swept"] = json!(true);
            state.value["disks"] = json!([]);
            state.save();
        }
    }
}

/// `image rm`: `stale` gone, but for what machines and images that stay are on.
fn remove(stale: &[String]) -> Result<(), String> {
    let mut state = State::open();
    let there = images(&state);
    let mut kept: Vec<Value> = there
        .iter()
        .filter(|i| !stale.contains(&i.name))
        .flat_map(|i| i.disks.iter().map(|d| json!(d)))
        .collect();
    for machine in state.value["machines"].as_object().unwrap().values() {
        kept.extend(machine["disks"].as_array().unwrap().iter().cloned());
    }
    for name in stale {
        if there.iter().any(|i| i.name == *name) && !kept.contains(&json!(name)) {
            let disks = state.value["disks"].as_array_mut().unwrap();
            disks.retain(|d| d["name"] != *name);
            println!("{name}");
        }
    }
    state.save();
    Ok(())
}

/// `image build`: the image, or the one there is of the same. Its recipe is recorded with what it's on
/// by what bottle calls that (`pull`, `from`, or `update`), and what runs in it. What dpkg-query would
/// say is the state's `says`.
fn build() -> Result<(), String> {
    let mut stdin = BufReader::new(std::io::stdin());
    let (asked, tar) = Build::read(&mut stdin).map_err(|e| e.to_string())?;
    swept();
    slow("build");
    let mut state = State::open();
    let there = images(&state);
    let named = |name: &String| {
        let found = there.iter().find(|i| i.name == *name);
        found.cloned().ok_or_else(|| format!("no image {name}"))
    };
    let recipe = &asked.recipe;
    let (on, base) = match &recipe.on {
        On::Pull(reference) => {
            let labels = BTreeMap::from([("bottle.pulled".to_string(), reference.clone())]);
            let name = hash(reference.as_bytes());
            let pulled = there.iter().find(|i| i.name == name).cloned();
            let pulled = pulled.unwrap_or_else(|| {
                let image = Image {
                    disks: vec![name.clone()],
                    name,
                    labels,
                    ..Image::default()
                };
                keep(&mut state, &image);
                image
            });
            (json!({"pull": reference}), pulled)
        }
        On::Image(name) => (json!({"from": named(name)?.tag}), named(name)?),
        On::Update(name) => (json!({"update": named(name)?.tag}), named(name)?),
        On::Nothing => return Err("it's on nothing".into()),
    };
    let inputs = json!([recipe, base.name, hash(&tar)]).to_string();
    let name = hash(inputs.as_bytes());
    let made = |image: &Image| println!("{}", serde_json::to_string(image).unwrap());
    if let Some(image) = there.iter().find(|i| i.name == name) {
        made(image);
        return Ok(());
    }
    let mut image = Image {
        name: name.clone(),
        tag: asked.tag.clone(),
        labels: match base.tag.as_str() {
            "" => BTreeMap::new(),
            _ => base.labels.clone(),
        },
        entrypoint: recipe.entrypoint.clone().unwrap_or(base.entrypoint),
        cmd: recipe.cmd.clone().unwrap_or(base.cmd),
        env: base.env,
        disks: base.disks,
        ..Image::default()
    };
    if matches!(recipe.on, On::Update(_)) {
        image.disks.pop();
    }
    image.disks.push(name);
    for step in &recipe.steps {
        let run = match step {
            Step::Env { env } => {
                image.env.extend(env.clone());
                continue;
            }
            Step::Run { run, .. } | Step::Label { run, .. } => run,
        };
        eprintln!("installing with {}", run[0]);
        if failing("build") {
            eprintln!("the image build failed");
            return Err(format!("{} failed (exit 1)", run.join(" ")));
        }
        if let Step::Label { label, .. } = step {
            let says = state.value["says"].as_str().unwrap_or_default();
            image.labels.insert(label.clone(), says.trim().to_string());
        }
    }
    image.labels.extend(recipe.labels.clone());
    let mut done = json!({
        "steps": recipe.steps, "given": asked.context, "labels": image.labels,
        "entrypoint": image.entrypoint, "cmd": image.cmd,
    });
    for (what, name) in on.as_object().unwrap() {
        done[what] = name.clone();
    }
    let network = match &asked.network {
        Network::Policy(policy) => json!(policy),
        _ => Value::Null,
    };
    let build = json!({"tag": asked.tag, "recipe": done, "network": network});
    state.value["builds"].as_array_mut().unwrap().push(build);
    keep(&mut state, &image);
    state.save();
    made(&image);
    Ok(())
}

/// `image`'s disk, labelled as bottle-runner labels one.
fn keep(state: &mut State, image: &Image) {
    let below = &image.disks[..image.disks.len() - 1];
    let kept = json!({
        "tag": image.tag, "lowers": below, "env": image.env, "entrypoint": image.entrypoint,
        "cmd": image.cmd, "labels": image.labels,
    });
    let labels = json!({"bottle.image": kept.to_string()});
    let disks = state.value["disks"].as_array_mut().unwrap();
    let last = disks.last().and_then(|d| d["made"].as_u64()).unwrap_or(0);
    disks.push(json!({"name": image.name, "made": last + 1, "labels": labels}));
}

fn hash(of: &[u8]) -> String {
    let digest = Sha256::digest(of);
    digest[..16].iter().map(|b| format!("{b:02x}")).collect()
}

/// A machine's directory: its disk, as far as what runs in it goes.
fn directory(name: &str) -> PathBuf {
    state_path().parent().unwrap().join("machines").join(name)
}

fn create(name: &str, options: &[String]) -> Result<(), String> {
    swept();
    if failing_for("create", name) {
        return Err("create failed".into());
    }
    let takes = [
        "--image",
        "--mem",
        "--storage",
        "--user",
        "--workdir",
        "--label",
        "-v",
        "-e",
        "--network",
    ];
    let (given, mut rest) = self::options(options, &takes);
    let nested = rest.iter().any(|o| o == "--nested");
    rest.retain(|o| o != "--nested");
    if !rest.is_empty() {
        return Err(format!("unknown options {rest:?}"));
    }
    let mounts = values(&given, "-v");
    // As bottle-vm's room_for says it, for a machine with room for $FAKE_CLI_ROOM mounts.
    let room = std::env::var("FAKE_CLI_ROOM").ok();
    if let Some(room) = room.and_then(|n| n.parse::<usize>().ok())
        && mounts.len() > room
    {
        return Err(format!(
            "{} mount(s) and 3 disk(s) make 20 devices, and a VM here has room for 19: {} \
             fewer mounts or disks",
            mounts.len(),
            mounts.len() - room
        ));
    }
    let network = if values(&given, "--network") == ["-"] {
        serde_json::from_str::<Policy>(&stdin_text()).map_err(|e| e.to_string())?
    } else {
        return Err("no --network -".into());
    };
    let one = |option: &str| values(&given, option).last().map(|v| v.to_string());
    let pairs = |option: &str| -> BTreeMap<String, String> {
        let given = values(&given, option).into_iter();
        let split = given.map(|v| v.split_once('=').expect("NAME=VALUE"));
        split.map(|(k, v)| (k.into(), v.into())).collect()
    };
    let mut state = State::open();
    let asked = one("--image").unwrap_or_default();
    let image = images(&state).into_iter().find(|i| i.name == asked);
    let image = image.ok_or_else(|| format!("no image {asked}"))?;
    if state.machine(name).is_some() {
        return Err(format!("there's a machine {name} already"));
    }
    let mut env = image.env.clone();
    env.extend(pairs("-e"));
    state.value["machines"][name] = json!({
        "state": "created", "disks": image.disks, "run": image.run(), "mem": one("--mem"),
        "storage": one("--storage"), "user": one("--user"), "workdir": one("--workdir"),
        "labels": pairs("--label"), "mounts": mounts, "env": env, "network": network, "started": 0,
        "sessions": {}, "exited": [], "nested": nested,
    });
    state.save();
    // Its home, as an image gives it.
    let home = directory(name).join("home");
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::write(
        home.join(".claude/settings.json"),
        r#"{"from": "the image"}"#,
    )
    .unwrap();
    Ok(())
}

/// How paths in a machine are this machine's: each mount's target its source, its repos and home
/// its directory's, its remotes at git.bottle.internal empty repos of its own.
struct Paths {
    name: String,
    here: PathBuf,
    /// Longest first: a path in a mount is that mount's, not one it's in.
    mounts: Vec<(String, String)>,
}

impl Paths {
    fn of(name: &str, machine: &Value) -> Paths {
        let here = directory(name);
        let mut mounts: Vec<(String, String)> = machine["mounts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter_map(|v| {
                let v = v.strip_suffix(":ro").unwrap_or(v);
                v.rsplit_once(':')
                    .map(|(source, target)| (target.to_string(), source.to_string()))
            })
            .collect();
        // Its repos: a thread's, and wherever else a mount's objects say one is (/mnt/objects/PATH
        // is the repo at PATH).
        let mut repos: Vec<String> = GUEST_REPOS.iter().map(|r| r.to_string()).collect();
        for (target, _) in &mounts {
            if let Some(path) = target.strip_prefix(OBJECTS)
                && path.starts_with('/')
                && !repos.iter().any(|r| r == path)
            {
                repos.push(path.to_string());
            }
        }
        // Another repo of the thread's, one that's fetched and so has no mount to say it.
        repos.extend(["/workspace2".into(), "/repo-notes2".into()]);
        for repo in repos {
            mounts.push((repo.clone(), format!("{}{repo}", here.display())));
        }
        mounts.push((GUEST_HOME.into(), here.join("home").display().to_string()));
        mounts.sort_by_key(|(from, _)| std::cmp::Reverse(from.len()));
        Paths {
            name: name.into(),
            here,
            mounts,
        }
    }

    /// Where a command runs: where it's told to, else the machine's own.
    fn workdir(&self, machine: &Value, given: &[(String, String)]) -> PathBuf {
        match values(given, "-w")
            .first()
            .map(|w| w.to_string())
            .or_else(|| machine["workdir"].as_str().map(String::from))
        {
            Some(w) if w != "/" => PathBuf::from(self.here(&w)),
            _ => self.here.clone(),
        }
    }

    /// `arg`, its paths in the machine made this machine's: each at the start of a word, or after
    /// one of =:'"( , and ending there or at a / or the end of a word.
    fn here(&self, arg: &str) -> String {
        let bytes = arg.as_bytes();
        let mut out = String::new();
        let mut i = 0;
        'scan: while i < arg.len() {
            let starts = i == 0
                || !matches!(bytes[i - 1], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'/' | b'.' | b'-');
            if starts {
                if arg[i..].starts_with(REMOTES) {
                    let end = arg[i..]
                        .find(|c: char| c.is_whitespace() || c == '\'' || c == '"')
                        .map_or(arg.len(), |n| i + n);
                    out.push_str(&self.remote(&arg[i + REMOTES.len()..end]));
                    i = end;
                    continue;
                }
                for (from, to) in &self.mounts {
                    if arg[i..].starts_with(from.as_str()) {
                        let next = bytes.get(i + from.len());
                        if next.is_none_or(|c| !matches!(c, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-' | b'.')) {
                            out.push_str(to);
                            i += from.len();
                            continue 'scan;
                        }
                    }
                }
            }
            let c = arg[i..].chars().next().unwrap();
            out.push(c);
            i += c.len_utf8();
        }
        out
    }

    /// A remote at git.bottle.internal: an empty repo of the machine's own, or a fetched repo's own
    /// branches.
    fn remote(&self, path: &str) -> String {
        if let Some(repo) = self.fetched(path) {
            return repo;
        }
        let repo = self.here.join("remotes").join(format!("{path}.git"));
        if !repo.exists() {
            let _ = Command::new("git")
                .arg("init")
                .arg("-q")
                .arg("--bare")
                .arg(&repo)
                .status();
        }
        repo.display().to_string()
    }

    /// The repo a remote at git.bottle.internal (`<path, less the />/<remote>`) fetches the heads
    /// of, if it's a mount of the machine's bottle whose objects are fetched, not mounted.
    fn fetched(&self, path: &str) -> Option<String> {
        let (at, remote) = path.rsplit_once('/')?;
        let home = PathBuf::from(env::var_os("BOTTLE_HOME")?);
        let record = fs::read_dir(&home)
            .ok()?
            .flatten()
            .flat_map(|repo| fs::read_dir(repo.path()).into_iter().flatten().flatten())
            .map(|thread| {
                thread
                    .path()
                    .join("bottles")
                    .join(format!("{}.json", self.name))
            })
            .find(|p| p.exists())?;
        let record: Value = serde_json::from_slice(&fs::read(record).ok()?).ok()?;
        let mount = record["mounts"]
            .as_array()?
            .iter()
            .find(|m| m["at"] == at && m.get("objects").is_none_or(Value::is_null))?;
        let fetches_heads = mount["remotes"]
            .as_array()?
            .iter()
            .any(|r| r["name"] == remote && r["fetch"] == "heads");
        fetches_heads.then(|| mount["repo"].as_str().map(String::from))?
    }

    /// A path here, as the machine has it.
    fn there(&self, path: &str) -> String {
        for (from, to) in &self.mounts {
            if let Some(rest) = path.strip_prefix(to.as_str())
                && (rest.is_empty() || rest.starts_with('/'))
            {
                return format!("{from}{rest}");
            }
        }
        path.to_string()
    }
}

/// A shell's words, as `sh` reads them: '...' and "..." quoting, and \ escaping.
fn words(line: &str) -> Vec<String> {
    let (mut words, mut word, mut quoted) = (Vec::new(), String::new(), false);
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                quoted = true;
                for c in chars.by_ref() {
                    if c == '\'' {
                        break;
                    }
                    word.push(c);
                }
            }
            '"' => {
                quoted = true;
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => word.extend(chars.next()),
                        c => word.push(c),
                    }
                }
            }
            '\\' => word.extend(chars.next()),
            c if c.is_whitespace() => {
                if !word.is_empty() || quoted {
                    words.push(std::mem::take(&mut word));
                }
                quoted = false;
            }
            c => word.push(c),
        }
    }
    if !word.is_empty() || quoted {
        words.push(word);
    }
    words
}

fn exec(name: &str, rest: &[String]) -> ExitCode {
    let (given, positional) = options(rest, &["-u", "-w", "-e"]);
    let Some(dash) = positional.iter().position(|a| a == "--") else {
        return fail("exec needs -- and a command");
    };
    let tty = positional[..dash].iter().any(|a| a == "-t");
    let command: Vec<String> = positional[dash + 1..].to_vec();
    let machine = {
        let mut state = State::open();
        let Some(machine) = state.machine(name) else {
            return fail(&format!("no machine {name}"));
        };
        if machine["state"] != "running" {
            return fail(&format!("{name} isn't running"));
        }
        machine.clone()
    };
    let stdin = if tty {
        Vec::new()
    } else {
        let mut bytes = Vec::new();
        std::io::stdin().read_to_end(&mut bytes).unwrap();
        bytes
    };
    let step = step_of(&command);
    {
        let mut state = State::open();
        state.value["execs"].as_array_mut().unwrap().push(json!({
            "machine": name, "user": values(&given, "-u").first(), "workdir": values(&given, "-w").first(),
            "tty": tty, "argv": command, "stdin": String::from_utf8_lossy(&stdin), "step": step,
        }));
        state.save();
    }
    if !step.is_empty() && failing(step) {
        return fail(&format!("{step} failed"));
    }
    let joined = command.join(" ");
    let has = |variable: &str| {
        std::env::var(variable).is_ok_and(|v| !v.is_empty() && joined.contains(&v))
    };
    if has("FAKE_CLI_GARBLE") {
        print!("not a tarball");
        return ExitCode::SUCCESS;
    }
    if has("FAKE_CLI_FAIL_EXEC") {
        return ExitCode::from(3);
    }
    if has("FAKE_CLI_CHANGED") {
        let times: u64 = env::var("FAKE_CLI_CHANGED_TIMES")
            .ok()
            .and_then(|t| t.parse().ok())
            .unwrap_or(1);
        let mut state = State::open();
        let changed = state.value["changed"].as_u64().unwrap_or(0);
        if changed < times {
            state.value["changed"] = json!(changed + 1);
            state.save();
            eprintln!("tar: ./projects/x.jsonl: file changed as we read it");
            return ExitCode::from(1);
        }
    }
    let paths = Paths::of(name, &machine);
    // As in a real one, whose agent can't start a command in a directory that isn't there, and says
    // so of the command. Its image has /workspace.
    fs::create_dir_all(paths.here("/workspace")).unwrap();
    if !paths.workdir(&machine, &given).is_dir() {
        return fail(&format!(
            "{}: No such file or directory (os error 2)",
            command[0]
        ));
    }
    match step {
        "contract" => {
            if let Ok(missing) = std::env::var("FAKE_CLI_MISSING")
                && !missing.is_empty()
            {
                println!("{missing}");
            }
            return ExitCode::SUCCESS;
        }
        "hosts" => return ExitCode::SUCCESS,
        // As root, it makes them genie's: here, they're made.
        "mkdir" => {
            for word in words(&command[2])
                .iter()
                .skip(1)
                .filter(|w| w.starts_with('/'))
            {
                fs::create_dir_all(paths.here(word)).unwrap();
            }
            return ExitCode::SUCCESS;
        }
        _ => {}
    }
    if let Some(code) = pretended(name, &command) {
        return code;
    }
    let script = match command.as_slice() {
        [sh, c, script] if sh == "sh" && c == "-c" => script.as_str(),
        _ => "",
    };
    if script.contains("ssh_host_ed25519_key") {
        println!("ssh-ed25519 HOSTKEY-OF-{name}");
        return ExitCode::SUCCESS;
    }
    if script.contains("id_ed25519") {
        println!("ssh-ed25519 KEY-OF-{name}");
        return ExitCode::SUCCESS;
    }
    if script.contains("authorized_keys") || script.contains("known_hosts") {
        return ExitCode::SUCCESS;
    }
    run(&paths, &machine, &given, &command, tty, &stdin)
}

/// shpool and its sessions, as a bottle's are kept: pretended. None if `command` isn't one.
fn pretended(name: &str, command: &[String]) -> Option<ExitCode> {
    let c: Vec<&str> = command.iter().map(String::as_str).collect();
    let mut state = State::open();
    let machine = state.machine(name)?;
    let code = match c.as_slice() {
        ["shpool", "list", "--json"] => {
            let exited: Vec<&str> = machine["exited"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let sessions: Vec<Value> = machine["sessions"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(n, _)| json!({"name": n, "shell_pid": if exited.contains(&n.as_str()) { EXITED_PID } else { NO_PID }}))
                .collect();
            println!("{}", json!({"sessions": sessions}));
            ExitCode::SUCCESS
        }
        [
            "env",
            _,
            "shpool",
            "attach",
            "--background",
            "--dir",
            _,
            "--cmd",
            what,
            session,
        ] => {
            let program = words(what).get(2).cloned().unwrap_or_default();
            machine["sessions"][*session] = json!(program);
            ExitCode::SUCCESS
        }
        ["kill", "-0", pid] => {
            return Some(if *pid == NO_PID.to_string() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            });
        }
        ["shpool", "kill", session] => {
            machine["sessions"]
                .as_object_mut()
                .map(|s| s.remove(*session));
            if let Some(exited) = machine["exited"].as_array_mut() {
                exited.retain(|n| n != session);
            }
            ExitCode::SUCCESS
        }
        // Attached: the call log is the evidence.
        ["sh", "-c", _, "attach", _, _, _] => return Some(ExitCode::SUCCESS),
        ["/usr/local/bin/bottle-event", "send", ..] => return Some(event(name, &c)),
        ["cat", "/proc/stat"] => {
            let reads = machine["stat_reads"].as_u64().unwrap_or(0);
            machine["stat_reads"] = json!(reads + 1);
            println!("{}", proc_stat(reads));
            ExitCode::SUCCESS
        }
        ["kill", "-HUP", ..] => {
            machine["sessions"] = json!({});
            ExitCode::SUCCESS
        }
        _ => return None,
    };
    state.save();
    Some(code)
}

/// /proc/stat as it is at a machine's read number `reads`, from 0 (see the module's doc).
fn proc_stat(reads: u64) -> String {
    let busy: Vec<u64> = env::var("FAKE_CLI_CPU")
        .unwrap_or_default()
        .split(',')
        .filter_map(|p| p.trim().parse().ok())
        .collect();
    let at = |n: u64| {
        busy.get(n as usize)
            .or(busy.last())
            .copied()
            .unwrap_or(0)
            .min(100)
    };
    let used: u64 = (0..reads).map(at).sum();
    let total = 100 * reads;
    format!(
        "cpu  {used} 0 0 {} 0 0 0 0 0 0\ncpu0 {used} 0 0 {} 0 0 0 0 0 0\ncpu1 0 0 0 {total} 0 0 0 0 0 0\nctxt 1",
        2 * total - used,
        total - used
    )
}

/// An event sent to the machine's agent (its text is the exec's stdin, in the log): no session takes
/// it (exit 75), but with $FAKE_CLI_EVENT: `taken`, one does and never answers; else its agent
/// answers the event's from with each of the |-separated texts in turn, half a second apart, as a
/// bottle's agent does (answer), by a process of its own that outlives this one.
// The answering process outlives this one, which exits at once: nothing here is left to wait.
#[allow(clippy::zombie_processes)]
fn event(machine: &str, command: &[&str]) -> ExitCode {
    let answers = std::env::var("FAKE_CLI_EVENT").unwrap_or_default();
    if answers.is_empty() {
        return ExitCode::from(75);
    }
    if answers != "taken" {
        let from = command
            .iter()
            .position(|a| *a == "-f")
            .and_then(|i| command.get(i + 1))
            .unwrap();
        let socket = format!(
            "{}/services/messages.sock",
            std::env::var("BOTTLE_HOME").unwrap()
        );
        let mut answering = Command::new(std::env::current_exe().unwrap());
        answering
            .arg0("bottle-runner")
            .args([ANSWER, &socket, machine, from])
            .args(answers.split('|'))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        answering.spawn().unwrap();
    }
    ExitCode::SUCCESS
}

/// What event() starts the agent's answers as.
const ANSWER: &str = "--standin-answer";

/// The agent in `machine` sends each of `texts` to `to`, half a second apart: a message to bottle
/// serve's messages service, at `socket`, as the machine's routes give it one (a PROXY header saying
/// whose it is first).
fn answer(socket: &str, machine: &str, to: &str, texts: &[String]) {
    for text in texts {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let Ok(mut stream) = std::os::unix::net::UnixStream::connect(socket) else {
            continue;
        };
        let body = json!({"to": to, "text": text}).to_string();
        let mut request = proxy_header(machine);
        request.extend(
            format!(
                "POST / HTTP/1.1\r\nHost: messages.bottle.internal\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        );
        let _ = stream.write_all(&request);
        let _ = stream.read_to_end(&mut Vec::new());
    }
}

/// A PROXY protocol v2 header, as bottle-runner's router writes one for a flow from `machine`'s guest
/// to messages.bottle.internal: its address and port, the name asked for, and the machine.
fn proxy_header(machine: &str) -> Vec<u8> {
    let mut fields = Vec::new();
    for (kind, value) in [
        (0x02u8, b"messages.bottle.internal".as_slice()),
        (0xE0, machine.as_bytes()),
    ] {
        fields.push(kind);
        fields.extend((value.len() as u16).to_be_bytes());
        fields.extend(value);
    }
    let mut body = vec![10, 0, 0, 2, 192, 0, 2, 1];
    body.extend(40000u16.to_be_bytes());
    body.extend(80u16.to_be_bytes());
    body.extend(fields);
    let mut out = b"\r\n\r\n\x00\r\nQUIT\n".to_vec();
    out.extend([0x21, 0x11]);
    out.extend((body.len() as u16).to_be_bytes());
    out.extend(body);
    out
}

/// `command` run here, as in the machine: in its working directory, with its environment and home,
/// its paths the machine's directory's.
fn run(
    paths: &Paths,
    machine: &Value,
    given: &[(String, String)],
    command: &[String],
    tty: bool,
    stdin: &[u8],
) -> ExitCode {
    let home = paths.here.join("home");
    fs::create_dir_all(&home).unwrap();
    let argv: Vec<String> = command.iter().map(|a| paths.here(a)).collect();
    let workdir = paths.workdir(machine, given);
    let mut child = Command::new(&argv[0]);
    child
        .args(&argv[1..])
        .current_dir(&workdir)
        .env("HOME", &home)
        // git's config, global to the machine: its home's, not what the test has given its own.
        .env("GIT_CONFIG_GLOBAL", home.join(".gitconfig"));
    for (key, value) in machine["env"].as_object().into_iter().flatten() {
        child.env(key, paths.here(value.as_str().unwrap_or_default()));
    }
    for pair in values(given, "-e") {
        if let Some((key, value)) = pair.split_once('=') {
            child.env(key, paths.here(value));
        }
    }
    if !tty {
        child.stdin(Stdio::piped());
    }
    let mut child = match child.spawn() {
        Ok(child) => child,
        Err(e) => {
            eprintln!("bottle-vm: {}: {e}", argv[0]);
            return ExitCode::from(127);
        }
    };
    if let Some(mut pipe) = child.stdin.take() {
        let stdin = stdin.to_vec();
        std::thread::spawn(move || {
            let _ = pipe.write_all(&stdin);
        });
    }
    let status = child.wait().unwrap();
    ExitCode::from(
        status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)) as u8,
    )
}

/// One side of a copy: in a machine (its directory's path for it, and its name), or here.
fn side(arg: &str) -> Result<(PathBuf, Option<(String, Paths)>), String> {
    if let Some((name, path)) = arg.split_once(':') {
        let mut state = State::open();
        if let Some(machine) = state.machine(name) {
            let machine = machine.clone();
            let paths = Paths::of(name, &machine);
            // Relative, from its workdir, as bottle-runner's exec runs there.
            let workdir = machine["workdir"]
                .as_str()
                .unwrap_or("/")
                .trim_end_matches('/');
            let path = match path.trim_start_matches("./") {
                "" | "." => workdir.to_string(),
                path if path.starts_with('/') => path.to_string(),
                path => format!("{workdir}/{path}"),
            };
            return Ok((
                PathBuf::from(paths.here(&path)),
                Some((name.to_string(), paths)),
            ));
        }
    }
    Ok((PathBuf::from(arg), None))
}

/// As bottle-runner's cp: into DST if it's a directory, else as DST; where it went said, NAME:PATH
/// (absolute) if it's in a machine.
fn copy(src: &str, dst: &str) -> ExitCode {
    let result = (|| -> Result<String, String> {
        let (from, from_machine) = side(src)?;
        let (to, to_machine) = side(dst)?;
        if from_machine.is_none() && to_machine.is_none() {
            return Err("cp copies into or out of a machine: name one, MACHINE:PATH".into());
        }
        let name = from
            .file_name()
            .ok_or_else(|| format!("couldn't copy {src}: it sent nothing"))?;
        let target = if to.is_dir() {
            to.join(name)
        } else {
            to.clone()
        };
        copy_tree(&from, &target).map_err(|e| format!("couldn't copy {src} to {dst}: {e}"))?;
        let went = target.display().to_string();
        Ok(match to_machine {
            Some((name, paths)) => format!("{name}:{}", paths.there(&went)),
            None => went,
        })
    })();
    match result {
        Ok(went) => {
            println!("{went}");
            ExitCode::SUCCESS
        }
        Err(e) => fail(&e),
    }
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    if from.is_dir() {
        fs::create_dir_all(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        fs::copy(from, to).map(|_| ())
    }
}
