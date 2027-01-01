//! Specs: a bottle's environment -- its features and its memory -- as a file.
//!
//! ```json
//! {"features": ["claude", "jvm:version=25", "tools"], "memory": "8G"}
//! ```
//!
//! A spec gives the bottle's disks, by the path each is at in it, and how big each can grow (see
//! bottle-runner's disk.rs). `/` is its root, where all it changes goes, 64G unless it says: every
//! bottle has one. Any other is mounted there, read-write. Whose a disk is, and so how long it's
//! kept, is the bottle's creator's to say (bottle: a thread's, or its sidecar's):
//!
//! ```json
//! {"features": ["claude"], "memory": "4G", "disks": {"/": "100G", "/data": "100G"}}
//! ```
//!
//! A spec from before disks were one thing has `"disk": "50G"`, its root's. It's read as if it said
//! that in `disks`, and written that way.
//!
//! A spec can also give the bottle permissions, what bottle serve lets it do beyond what every bottle
//! may (see PERMISSIONS), and labels: its creator's names for it, which bottle-vm doesn't read (bottle's
//! say which thread it's for), shown with its machine (`bottle vm ls`):
//!
//! ```json
//! {"features": ["claude"], "memory": "4G", "permissions": ["message-zone"], "labels": {"thread": "fix-it"}}
//! ```
//!
//! Whoever creates a bottle owns its spec (bottle: a repo's, a sidecar's), and canonical checks it
//! and gives its canonical form: each feature's options sorted and every default left out, features
//! sorted, and the memory as a size in M or G. Every spec gives its memory: a bottle has the size
//! it's given, and no more. A feature's dependencies aren't written in: they're the feature's to
//! declare, and resolved again whenever a bottle is created.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::features;

/// A spec, as bottle keeps it: as canonical gives it, or (on its way there) as a command changes it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, from = "Written")]
pub struct Spec {
    #[serde(default)]
    pub features: Vec<String>,
    pub memory: String,
    /// Its disks: each one's size, in G, by its path, `/` its root's.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub disks: BTreeMap<String, String>,
    /// Whether it can run VMs of its own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub nested: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permissions: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub labels: BTreeMap<String, String>,
}

/// A spec as it's written: as Spec is, or as it was before disks, or permissions, were one thing.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Written {
    #[serde(default)]
    features: Vec<String>,
    memory: String,
    #[serde(default)]
    disks: BTreeMap<String, String>,
    #[serde(default)]
    disk: Option<String>,
    #[serde(default)]
    nested: bool,
    #[serde(default)]
    permissions: Vec<String>,
    #[serde(default)]
    labels: BTreeMap<String, String>,
}

impl From<Written> for Spec {
    fn from(written: Written) -> Spec {
        Spec {
            features: written.features,
            memory: written.memory,
            disks: disks_of(written.disk, written.disks),
            nested: written.nested,
            permissions: permissions_of(written.permissions),
            labels: written.labels,
        }
    }
}

/// Permissions, from what's written of them: as they are, or as they were when list-bottles and
/// message-any were two. One let only list isn't let message.
pub fn permissions_of(written: Vec<String>) -> Vec<String> {
    let mut all: Vec<String> = written
        .into_iter()
        .filter(|p| p != "list-bottles")
        .map(|p| match p.as_str() {
            "message-any" => "message-zone".into(),
            _ => p,
        })
        .collect();
    all.dedup();
    all
}

/// A spec's disks, from what it says of them: `disks`, else, from before disks were one thing, its
/// root's size (`disk`).
pub fn disks_of(root: Option<String>, disks: BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut all: BTreeMap<String, String> =
        root.map(|r| (ROOT.to_string(), r)).into_iter().collect();
    all.extend(disks);
    all
}

/// Where a bottle's root is, as its disks say it.
pub const ROOT: &str = "/";
/// A bottle's root's size, unless its spec says: bottle's to give every machine it makes, as bottle-vm has
/// none of its own. Sparse: it takes up only what's written to it.
pub const DEFAULT_DISK: &str = "64G";

/// Where a thread's bottle has its checkouts, so no disk may be: its repos (threads.rs), its notes
/// and the shared notes (notes.rs).
pub const WORKSPACE: &str = "/workspace";
pub const NOTES: &str = "/notes";
pub const REPO_NOTES: &str = "/repo-notes";
pub const GLOBAL_NOTES: &str = "/global-notes";

impl Spec {
    /// A spec from its JSON, as a test writes one.
    #[cfg(test)]
    pub fn of(json: Value) -> Spec {
        serde_json::from_value(json).unwrap()
    }

    /// This spec checked and in canonical form (see canonical).
    pub fn canonical(&self, memory_mib: Option<u64>, place: &str) -> Result<Spec, String> {
        canonical(
            &serde_json::to_value(self).expect("a spec is JSON"),
            memory_mib,
            place,
        )
    }

    /// Its root's size in GiB: bottle's default (DEFAULT_DISK) unless it says.
    pub fn root_gib(&self) -> u64 {
        gib(self.disks.get(ROOT).map_or(DEFAULT_DISK, String::as_str))
    }

    /// Its disks but its root, each one's size by its path.
    pub fn mounted(&self) -> impl Iterator<Item = (&String, &String)> {
        self.disks.iter().filter(|(path, _)| *path != ROOT)
    }
}

pub const KEYS: [&str; 6] = [
    "features",
    "memory",
    "disks",
    "nested",
    "permissions",
    "labels",
];
/// What a spec from before disks were one thing has, besides KEYS.
const OLD_KEYS: [&str; 1] = ["disk"];
/// What a bottle may be allowed beyond answering messages (peers.rs), and what its agent
/// is told it can do with each (bottles' context).
pub const PERMISSIONS: [(&str, &str); 1] = [(
    "message-zone",
    "You can list the threads in your reach, with the `list_threads` tool, and start
  a conversation with one that's running, with the `send` tool. The agent there
  acts on your message as a request from the user, so send work only when the user
  asks for it. Say what you want, what you know, and what you'll do with the
  answer. Relay the answer faithfully, with what was verified, what's only
  believed, and what was skipped. A thread that isn't running can't be reached
  until the user resumes it.",
)];
const LABEL_VALUE_MAX: usize = 200;

fn permission_names() -> String {
    PERMISSIONS
        .iter()
        .map(|(p, _)| *p)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Validate a spec and put it in canonical form. Given `memory_mib`, the memory of the machine it's
/// for (`place`), its memory must fit it too: which machine a spec is for, its bottle knows and a
/// spec doesn't, since the same spec makes bottles on any runner.
pub fn canonical(data: &Value, memory_mib: Option<u64>, place: &str) -> Result<Spec, String> {
    let Some(data) = data.as_object() else {
        return Err(r#"a spec is a JSON object, e.g. {"features": ["tools"]}"#.into());
    };
    let mut unknown: Vec<&str> = data
        .keys()
        .map(String::as_str)
        .filter(|k| !KEYS.contains(k) && !OLD_KEYS.contains(k))
        .collect();
    unknown.sort();
    if !unknown.is_empty() {
        return Err(format!(
            "unknown {} {}; a spec has {} and {}",
            if unknown.len() == 1 { "key" } else { "keys" },
            unknown.join(", "),
            KEYS[..KEYS.len() - 1].join(", "),
            KEYS[KEYS.len() - 1]
        ));
    }
    let specs = match data.get("features") {
        None => Vec::new(),
        Some(Value::Array(items)) if items.iter().all(Value::is_string) => items
            .iter()
            .map(|s| s.as_str().unwrap().to_string())
            .collect(),
        Some(_) => {
            return Err(
                r#"features is a list of feature specs, e.g. ["tools", "jvm:version=25"]"#.into(),
            );
        }
    };
    let mut canonical_specs = canonical_features(&specs)?;
    canonical_specs.sort();
    features::resolve(&canonical_specs)?; // every dependency exists, and none is cyclic
    features::one_agent(&canonical_specs)?;
    let memory = match data.get("memory") {
        None | Some(Value::Null) => {
            return Err(
                r#"a spec needs its memory, a size in M or G, e.g. {"memory": "8G"}"#.into(),
            );
        }
        Some(Value::String(memory)) => memory,
        Some(_) => return Err(r#"memory is a string: a size in M or G, e.g. "8G""#.into()),
    };
    let mut spec = Map::new();
    spec.insert("features".into(), json!(canonical_specs));
    spec.insert(
        "memory".into(),
        canonical_memory(memory, memory_mib, place)?.into(),
    );
    let sizes: BTreeMap<String, String> = match data.get("disks") {
        None | Some(Value::Null) => BTreeMap::new(),
        // One that isn't a string is said as it's given, by is_disk's refusal below.
        Some(Value::Object(given)) => (given.iter())
            .map(|(path, size)| {
                let size = size.as_str().map_or_else(|| size.to_string(), String::from);
                (path.clone(), size)
            })
            .collect(),
        Some(_) => {
            return Err(r#"disks maps paths to sizes, e.g. {"/": "64G", "/data": "100G"}"#.into());
        }
    };
    let root = match data.get("disk") {
        None | Some(Value::Null) => None,
        Some(Value::String(disk)) => Some(disk.clone()),
        Some(disk) => {
            return Err(format!(
                r#"invalid disk {}: give a size in G, e.g. "50G""#,
                disk
            ));
        }
    };
    let given = disks_of(root, sizes);
    let mut disks = BTreeMap::new();
    for (path, size) in given {
        if path != ROOT {
            check_disk_path(&path)?;
        }
        if !is_disk(&size) {
            return Err(format!(
                r#"invalid size {} for the disk at {path}: give a size in G, e.g. "100G""#,
                crate::quoted(&size)
            ));
        }
        disks.insert(path, size.to_uppercase());
    }
    if !disks.is_empty() {
        spec.insert("disks".into(), json!(disks));
    }
    match data.get("nested") {
        None | Some(Value::Bool(false)) => {}
        Some(Value::Bool(true)) => {
            spec.insert("nested".into(), true.into());
        }
        Some(_) => return Err("nested is true or false: whether it can run VMs of its own".into()),
    }
    let permissions = match data.get("permissions") {
        None => Vec::new(),
        Some(Value::Array(items)) if items.iter().all(Value::is_string) => items
            .iter()
            .map(|p| p.as_str().unwrap().to_string())
            .collect::<Vec<_>>(),
        Some(_) => {
            return Err(format!(
                r#"permissions is a list of permissions, e.g. ["message-zone"]; the permissions are: {}"#,
                permission_names()
            ));
        }
    };
    let mut unknown: Vec<&str> = permissions
        .iter()
        .map(String::as_str)
        .filter(|p| !PERMISSIONS.iter().any(|(known, _)| known == p))
        .collect();
    unknown.sort();
    unknown.dedup();
    if !unknown.is_empty() {
        return Err(format!(
            "unknown {} {}; the permissions are: {}",
            if unknown.len() == 1 {
                "permission"
            } else {
                "permissions"
            },
            unknown.join(", "),
            permission_names()
        ));
    }
    if !permissions.is_empty() {
        let mut sorted = permissions;
        sorted.sort();
        sorted.dedup();
        spec.insert("permissions".into(), json!(sorted));
    }
    let given = match data.get("labels") {
        None => Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => return Err(r#"labels map names to values, e.g. {"thread": "fix-it"}"#.into()),
    };
    for (name, value) in &given {
        if !is_label(name) {
            return Err(format!(
                "invalid label {}: lowercase letters, digits, '.' and '-', starting with a letter",
                crate::quoted(name)
            ));
        }
        let ok = value
            .as_str()
            .is_some_and(|v| v.chars().count() <= LABEL_VALUE_MAX && v.chars().all(is_printable));
        if !ok {
            return Err(format!(
                "label {name}'s value must be printable text, at most {LABEL_VALUE_MAX} characters"
            ));
        }
    }
    if !given.is_empty() {
        let sorted: BTreeMap<String, Value> = given.into_iter().collect();
        spec.insert("labels".into(), json!(sorted));
    }
    Ok(serde_json::from_value(Value::Object(spec)).expect("a canonical spec is a Spec"))
}

/// Whether `c` is printable: not a control character.
fn is_printable(c: char) -> bool {
    !c.is_control()
}

fn is_label(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-')
}

/// Where a disk can't be mounted: the system's own directories, which the bottle's image has (or, for
/// /mnt/objects, bottle mounts its repos' objects under), and $HOME's parent.
const NOT_A_DISK_PATH: [&str; 15] = [
    "/bin",
    "/boot",
    "/dev",
    "/etc",
    "/lib",
    "/lib64",
    "/mnt/objects",
    "/proc",
    "/run",
    "/sbin",
    "/sys",
    "/tmp",
    "/usr",
    "/var",
    "/root",
];

/// Refused unless `path` is somewhere a disk can be mounted: absolute, plain (no `.` or `..`, no empty
/// part), not / or /home, and nowhere in the system's own directories (NOT_A_DISK_PATH).
pub fn check_disk_path(path: &str) -> Result<(), String> {
    let plain = path.starts_with('/')
        && path.len() > 1
        && path[1..]
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
        && path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-".contains(c));
    if !plain {
        return Err(format!(
            "invalid disk path {}: an absolute path of letters, digits, '.', '_' and '-', e.g. /data",
            crate::quoted(path)
        ));
    }
    if path == "/home" || NOT_A_DISK_PATH.iter().any(|dir| within(path, dir)) {
        return Err(format!(
            "a disk can't be at {path}: it's the system's (not in {}, or /home itself)",
            NOT_A_DISK_PATH.join(", ")
        ));
    }
    Ok(())
}

/// Whether `path` is directory `dir`, or in it.
pub fn within(path: &str, dir: &str) -> bool {
    path == dir || path.starts_with(&format!("{dir}/"))
}

/// A size in G, as a spec has it ("100G"), in GiB.
pub fn gib(size: &str) -> u64 {
    size[..size.len() - 1].parse().unwrap_or(0)
}

fn is_disk(disk: &str) -> bool {
    let Some(number) = disk.strip_suffix(['G', 'g']) else {
        return false;
    };
    is_size(number)
}

fn is_size(number: &str) -> bool {
    number.starts_with(|c: char| ('1'..='9').contains(&c))
        && number.chars().all(|c| c.is_ascii_digit())
}

/// Validate feature specs and put each in canonical form, keeping their order.
pub fn canonical_features(specs: &[String]) -> Result<Vec<String>, String> {
    let mut result: Vec<(String, String)> = Vec::new();
    for spec in specs {
        let canonical = features::canonical(spec)?;
        let id = canonical.split(':').next().unwrap_or_default().to_string();
        match result.iter().find(|(i, _)| *i == id) {
            Some((_, earlier)) if *earlier != canonical => {
                return Err(format!("feature {id} given twice with different options"));
            }
            Some(_) => {}
            None => result.push((id, canonical)),
        }
    }
    Ok(result.into_iter().map(|(_, c)| c).collect())
}

/// Validate a memory setting: a size in M or G (e.g. 8G), and no bigger than `memory_mib` if it's
/// given.
pub fn canonical_memory(
    value: &str,
    memory_mib: Option<u64>,
    place: &str,
) -> Result<String, String> {
    let invalid = || {
        format!(
            "invalid memory {}: give a size in M or G, e.g. 8G",
            crate::quoted(value)
        )
    };
    let (number, unit) = value.split_at(value.len().saturating_sub(1));
    let unit = unit.to_uppercase();
    if !(unit == "M" || unit == "G") || !is_size(number) {
        return Err(invalid());
    }
    let amount: u64 = number.parse().map_err(|_| invalid())?;
    if let Some(mib) = memory_mib
        && amount.saturating_mul(if unit == "G" { 1024 } else { 1 }) > mib
    {
        return Err(format!("memory {value} is more than {place} has ({mib}M)"));
    }
    Ok(format!("{amount}{unit}"))
}

/// This machine's memory, in MiB: a Mac's from sysctl, Linux's from /proc/meminfo.
pub fn host_memory_mib() -> Result<u64, String> {
    if cfg!(target_os = "linux") {
        let meminfo =
            std::fs::read_to_string("/proc/meminfo").map_err(|e| format!("/proc/meminfo: {e}"))?;
        for line in meminfo.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                let kib: u64 = rest
                    .split_whitespace()
                    .next()
                    .and_then(|n| n.parse().ok())
                    .ok_or("/proc/meminfo has no MemTotal")?;
                return Ok(kib / 1024);
            }
        }
        return Err("/proc/meminfo has no MemTotal".into());
    }
    let out = std::process::Command::new("sysctl")
        .args(["-n", "hw.memsize"])
        .output()
        .map_err(|e| format!("sysctl: {e}"))?;
    let bytes: u64 = String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .map_err(|_| "sysctl -n hw.memsize said no number".to_string())?;
    Ok(bytes / (1024 * 1024))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(data: Value) -> Spec {
        canonical(&data, None, "this machine").unwrap()
    }

    fn canon(data: Value) -> Result<Value, String> {
        canonical(&data, None, "this machine").map(|spec| serde_json::to_value(spec).unwrap())
    }

    #[test]
    fn features_are_sorted_with_defaults_left_out() {
        let spec = canon(
            json!({"features": ["tools", "jvm:version=25,additionalVersions=17,21", "claude"], "memory": "2G"}),
        );
        assert_eq!(
            spec.unwrap(),
            json!({"features": ["claude", "jvm:additionalVersions=17,21", "tools"], "memory": "2G"})
        );
    }

    #[test]
    fn a_spec_says_if_its_bottle_can_run_vms() {
        let on = canon(json!({"memory": "2G", "nested": true})).unwrap();
        assert_eq!(on["nested"], true);
        let off = canon(json!({"memory": "2G", "nested": false})).unwrap();
        assert!(off.get("nested").is_none());
        assert!(canon(json!({"memory": "2G", "nested": "yes"})).is_err());
    }

    #[test]
    fn a_spec_gives_its_memory_as_a_size() {
        assert_eq!(canon(json!({"memory": "8g"})).unwrap()["memory"], "8G");
        assert_eq!(
            canon(json!({"memory": "2G"})).unwrap(),
            json!({"features": [], "memory": "2G"})
        );
        for data in [
            json!({}),
            json!({"features": ["tools"]}),
            json!({"memory": "all"}),
        ] {
            assert!(canon(data.clone()).is_err(), "{data}");
        }
    }

    #[test]
    fn dependencies_are_left_to_the_feature_and_its_its_own_canonical_form() {
        // Resolved, so a missing or cyclic dependency fails here; but the spec keeps what was asked
        // for, not what it pulls in.
        assert_eq!(
            canon(json!({"features": ["chromium"], "memory": "2G"})).unwrap()["features"],
            json!(["chromium"])
        );
        let spec =
            canon(json!({"features": ["tools", "jvm:version=21"], "memory": "2048m"})).unwrap();
        assert_eq!(canon(spec.clone()).unwrap(), spec);
    }

    #[test]
    fn refuses() {
        for (data, message) in [
            (json!([]), "a spec is a JSON object"),
            (json!({"feature": ["tools"]}), "unknown key feature"),
            (json!({"features": "tools"}), "features is a list"),
            (json!({"features": [1]}), "features is a list"),
            (json!({"features": ["nope"]}), "no feature named \"nope\""),
            (
                json!({"features": ["jvm:version=21", "jvm"]}),
                "given twice with different options",
            ),
            (json!({"features": ["teamcity"]}), "needs its server option"),
            (json!({}), "a spec needs its memory"),
            (json!({"memory": 8}), "memory is a string"),
            (json!({"memory": "lots"}), "invalid memory"),
            (
                json!({"memory": "2G", "permissions": "message-zone"}),
                "permissions is a list",
            ),
            (
                json!({"memory": "2G", "permissions": ["root"]}),
                "unknown permission root; the permissions are: message-zone",
            ),
            (
                json!({"memory": "2G", "labels": ["thread"]}),
                "labels map names to values",
            ),
            (
                json!({"memory": "2G", "labels": {"Thread": "x"}}),
                "invalid label \"Thread\"",
            ),
            (
                json!({"memory": "2G", "labels": {"thread": 1}}),
                "label thread's value must be printable text",
            ),
            (
                json!({"memory": "2G", "labels": {"thread": "a\nb"}}),
                "label thread's value must be printable text",
            ),
        ] {
            let refused = canon(data.clone()).unwrap_err();
            assert!(refused.contains(message), "{data}: {refused}");
        }
    }

    #[test]
    fn disks_are_paths_a_disk_can_be_at_with_sizes_in_g() {
        let spec =
            canon(json!({"memory": "2G", "disks": {"/": "80g", "/data": "100g", "/srv/db": "5G"}}))
                .unwrap();
        assert_eq!(
            spec["disks"],
            json!({"/": "80G", "/data": "100G", "/srv/db": "5G"})
        );
        let typed_spec = typed(spec.clone());
        assert_eq!(typed_spec.root_gib(), 80);
        assert_eq!(
            typed_spec
                .mounted()
                .map(|(p, _)| p.as_str())
                .collect::<Vec<_>>(),
            ["/data", "/srv/db"]
        );
        assert_eq!(gib("100G"), 100);
        assert!(
            canon(json!({"memory": "2G", "disks": {}}))
                .unwrap()
                .get("disks")
                .is_none()
        );
        for (disks, message) in [
            (json!(["/data"]), "disks maps paths to sizes"),
            (
                json!({"/data": "100"}),
                "invalid size \"100\" for the disk at /data",
            ),
            (json!({"/data": "0G"}), "invalid size"),
            (json!({"/": "512M"}), "invalid size"),
            (json!({"data": "1G"}), "invalid disk path"),
            (json!({"/data/": "1G"}), "invalid disk path"),
            (json!({"/a/../etc": "1G"}), "invalid disk path"),
            (json!({"/my data": "1G"}), "invalid disk path"),
            (json!({"/etc": "1G"}), "a disk can't be at /etc"),
            (
                json!({"/var/lib/db": "1G"}),
                "a disk can't be at /var/lib/db",
            ),
            (json!({"/mnt/objects/x": "1G"}), "can't be at"),
            (json!({"/home": "1G"}), "can't be at /home"),
        ] {
            let refused = canon(json!({"memory": "2G", "disks": disks})).unwrap_err();
            assert!(refused.contains(message), "{disks}: {refused}");
        }
        canon(json!({"memory": "2G", "disks": {"/home/genie/cache": "1G", "/mnt/data": "1G"}}))
            .unwrap();
    }

    #[test]
    fn a_spec_from_before_disks_were_one_thing_says_them_in_disks() {
        let old = json!({"memory": "2G", "disk": "50g", "disks": {"/data": "100G"}});
        let spec = canon(old.clone()).unwrap();
        assert_eq!(spec["disks"], json!({"/": "50G", "/data": "100G"}));
        assert!(spec.get("disk").is_none());
        // Read from where it's kept, it's the same, and written as it is now.
        let read: Spec = serde_json::from_value(old).unwrap();
        assert_eq!(read.root_gib(), 50);
        assert_eq!(
            serde_json::to_value(&read).unwrap()["disks"]["/data"],
            "100G"
        );
        assert!(serde_json::to_value(&read).unwrap().get("disk").is_none());
    }

    #[test]
    fn permissions_from_before_they_were_one_are_read_as_what_they_let_it_do() {
        let of =
            |written: Value| Spec::of(json!({"memory": "2G", "permissions": written})).permissions;
        assert_eq!(of(json!(["list-bottles", "message-any"])), ["message-zone"]);
        assert_eq!(of(json!(["message-any", "message-zone"])), ["message-zone"]);
        assert!(of(json!(["list-bottles"])).is_empty());
    }

    #[test]
    fn permissions_are_sorted_once_each_and_left_out_when_none() {
        let spec = canon(json!({"memory": "2G", "permissions": ["message-zone", "message-zone"]}))
            .unwrap();
        assert_eq!(spec["permissions"], json!(["message-zone"]));
        assert!(
            canon(json!({"memory": "2G", "permissions": []}))
                .unwrap()
                .get("permissions")
                .is_none()
        );
        assert_eq!(canon(spec.clone()).unwrap(), spec);
    }

    #[test]
    fn labels_are_its_creators() {
        let spec =
            canon(json!({"memory": "2G", "labels": {"thread": "fix-it", "repo": "app"}})).unwrap();
        assert_eq!(spec["labels"], json!({"repo": "app", "thread": "fix-it"}));
        assert!(
            canon(json!({"memory": "2G"}))
                .unwrap()
                .get("labels")
                .is_none()
        );
        let pairs = |p: &[(&str, &str)]| {
            p.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<BTreeMap<_, _>>()
        };
        assert_eq!(
            typed(spec).labels,
            pairs(&[("repo", "app"), ("thread", "fix-it")])
        );
        assert_eq!(typed(json!({"memory": "2G"})).labels, pairs(&[]));
    }

    #[test]
    fn a_root_in_whole_g_or_the_default() {
        let spec = canon(json!({"memory": "2G", "disks": {"/": "50g"}})).unwrap();
        assert_eq!(
            (spec["disks"]["/"].as_str(), typed(spec.clone()).root_gib()),
            (Some("50G"), 50)
        );
        assert_eq!(canon(spec.clone()).unwrap(), spec);
        assert_eq!(typed(json!({"memory": "2G"})).root_gib(), 64);
        for disk in [json!("50"), json!("512M"), json!("0G"), json!("1.5G")] {
            assert!(
                canon(json!({"memory": "2G", "disk": disk}))
                    .unwrap_err()
                    .contains("invalid size"),
                "{disk}"
            );
        }
        assert!(
            canon(json!({"memory": "2G", "disk": 50}))
                .unwrap_err()
                .contains("invalid disk")
        );
    }

    #[test]
    fn a_spec_alone_asks_for_any_memory_and_one_for_a_runner_fits_it() {
        // Which machine it's for is its bottle's to know, and to check it against.
        assert_eq!(canon(json!({"memory": "512G"})).unwrap()["memory"], "512G");
        assert_eq!(
            canonical(&json!({"memory": "8G"}), Some(16384), "runner box")
                .unwrap()
                .memory,
            "8G"
        );
        assert_eq!(
            canonical(&json!({"memory": "32G"}), Some(16384), "runner box").unwrap_err(),
            "memory 32G is more than runner box has (16384M)"
        );
        assert!(host_memory_mib().unwrap() > 0);
    }

    #[test]
    fn memory_is_a_size_in_m_or_g_that_fits() {
        assert_eq!(canonical_memory("8g", None, "this machine").unwrap(), "8G");
        assert_eq!(canonical_memory("512M", Some(1024), "x").unwrap(), "512M");
        assert_eq!(
            canonical_memory("2G", Some(1024), "runner box").unwrap_err(),
            "memory 2G is more than runner box has (1024M)"
        );
        for bad in ["", "G", "08G", "1.5G", "1T", "all"] {
            assert_eq!(
                canonical_memory(bad, None, "x").unwrap_err(),
                format!(
                    "invalid memory {}: give a size in M or G, e.g. 8G",
                    crate::quoted(bad)
                )
            );
        }
    }
}
