//! A repo's own feature: found at a commit, checked, merged with a spec's features, and built.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{DIR, ID, RepoFeature, find, merge};
use crate::features::TEST_DIR;
use crate::images;
use crate::tempdir::{Dir, Isolated, isolated};

/// Shipped features in a directory of their own, and a repo to commit a feature in.
struct Setup {
    _env: Isolated,
    _features: Dir,
    features: PathBuf,
    repo: Dir,
}

impl Setup {
    fn new() -> Setup {
        let env = isolated();
        let features = Dir::new();
        let root = features.path().to_path_buf();
        TEST_DIR.with(|d| *d.borrow_mut() = Some(root.clone()));
        let setup = Setup {
            _env: env,
            _features: features,
            features: root,
            repo: Dir::new(),
        };
        setup.shipped("cc", json!({}));
        setup.shipped(
            "rust",
            json!({"dependsOn": {"cc": {}}, "options": {
                "toolchain": {"type": "string", "default": "stable"},
                "targets": {"type": "string", "default": ""}}}),
        );
        setup.shipped(
            "tokens",
            json!({"customizations": {"bottle": {"credentials": {"token": {
            "description": "A token", "inject": {"hosts": ["api.example.com"],
            "value": "Bearer ${credential}"}}}}}}),
        );
        setup.shipped("needs-tokens", json!({"dependsOn": {"tokens": {}}}));
        setup.git(&["init", "-q", "-b", "main"]);
        setup.commit("README", "a repo\n");
        setup
    }

    fn shipped(&self, id: &str, spec: Value) {
        let dir = self.features.join(id);
        fs::create_dir_all(&dir).unwrap();
        let mut full = json!({"id": id, "version": "1.0.0"});
        for (k, v) in spec.as_object().unwrap() {
            full[k] = v.clone();
        }
        fs::write(dir.join("devcontainer-feature.json"), full.to_string()).unwrap();
        fs::write(dir.join("install.sh"), "#!/bin/sh\n").unwrap();
    }

    fn path(&self) -> &Path {
        self.repo.path()
    }

    fn git(&self, args: &[&str]) -> String {
        crate::git::git(args, Some(self.path())).unwrap()
    }

    /// `name` holding `text`, committed; the commit.
    fn commit(&self, name: &str, text: &str) -> String {
        let file = self.path().join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, text).unwrap();
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", name]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// The repo's feature, its definition `spec`, with an install.sh; the commit.
    fn feature(&self, spec: Value) -> String {
        let dir = self.path().join(DIR);
        fs::create_dir_all(&dir).unwrap();
        let script = dir.join("install.sh");
        fs::write(&script, "#!/bin/sh\necho repo\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        self.commit(
            &format!("{DIR}/devcontainer-feature.json"),
            &spec.to_string(),
        )
    }

    fn find(&self, commit: &str) -> Result<Option<RepoFeature>, String> {
        find("r-1234", self.path(), commit)
    }

    fn found(&self, commit: &str) -> RepoFeature {
        self.find(commit).unwrap().unwrap()
    }

    fn refused(&self, spec: Value) -> String {
        let commit = self.feature(spec);
        self.find(&commit).unwrap_err()
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        TEST_DIR.with(|d| *d.borrow_mut() = None);
    }
}

fn strings(specs: &[&str]) -> Vec<String> {
    specs.iter().map(|s| s.to_string()).collect()
}

#[test]
fn a_repo_without_one_has_none() {
    let s = Setup::new();
    let head = s.git(&["rev-parse", "HEAD"]);
    assert_eq!(s.find(&head), Ok(None));
}

#[test]
fn it_says_what_it_needs_and_installs() {
    let s = Setup::new();
    let commit = s.feature(json!({
        "description": "bottle's Linux distributions",
        "dependsOn": {"rust": {"targets": "x86_64-unknown-linux-musl"}},
        "customizations": {"bottle": {"apt": {
            "architectures": ["amd64"], "packages": ["musl-tools", "musl-dev:amd64"]}}}
    }));
    let found = s.found(&commit);
    assert_eq!(found.repo, "r-1234");
    assert_eq!(found.commit, commit);
    assert_eq!(
        found.tree,
        s.git(&["rev-parse", &format!("{commit}:{DIR}")])
    );
    assert_eq!(found.requires, ["rust:targets=x86_64-unknown-linux-musl"]);
}

#[test]
fn it_is_the_commits_not_whats_in_the_working_tree() {
    let s = Setup::new();
    let commit = s.feature(json!({}));
    let before = s.found(&commit).tree;
    fs::write(s.path().join(DIR).join("install.sh"), "#!/bin/sh\nedited\n").unwrap();
    assert_eq!(s.found(&commit).tree, before);
}

#[test]
fn its_tree_moves_with_it_and_not_with_the_rest_of_the_repo() {
    let s = Setup::new();
    let first = s.feature(json!({}));
    let tree = s.found(&first).tree;
    let later = s.commit("other.txt", "unrelated\n");
    assert_eq!(s.found(&later).tree, tree);
    let changed = s.commit(&format!("{DIR}/install.sh"), "#!/bin/sh\nchanged\n");
    assert_ne!(s.found(&changed).tree, tree);
}

#[test]
fn only_what_a_repo_feature_supports_is_taken() {
    let s = Setup::new();
    for (spec, said) in [
        (json!({"options": {}}), "unsupported: options"),
        (
            json!({"containerEnv": {"A": "1"}}),
            "unsupported: containerEnv",
        ),
        (json!({"id": "repo"}), "unsupported: id"),
        (
            json!({"customizations": {"bottle": {"context": "hi"}}}),
            "customizations.bottle: unsupported: context",
        ),
        (
            json!({"customizations": {"bottle": {"apt": {"repositories": []}}}}),
            "unsupported: repositories",
        ),
        (
            json!({"customizations": {"bottle": {"apt": {"packages": ["${x}"]}}}}),
            "names no option",
        ),
        (json!({"dependsOn": {"nope": {}}}), "no feature named"),
        (json!({"dependsOn": {"repo": {}}}), "isn't one to depend on"),
        (json!({"dependsOn": {"base": {}}}), "isn't one to depend on"),
        (
            json!({"dependsOn": {"rust": {"nope": "1"}}}),
            "has no option",
        ),
        (
            json!({"dependsOn": {"rust": {"targets": 1}}}),
            "a string or a boolean",
        ),
    ] {
        let error = s.refused(spec.clone());
        assert!(error.contains(said), "{spec}: {error}");
        assert!(error.contains(DIR), "{spec}: {error}");
    }
}

#[test]
fn it_needs_no_install_sh_when_apt_does_all_it_needs() {
    let s = Setup::new();
    s.feature(json!({"customizations": {"bottle": {"apt": {"packages": ["jq"]}}}}));
    s.git(&["rm", "-q", &format!("{DIR}/install.sh")]);
    s.git(&["commit", "-q", "-m", "no script"]);
    let head = s.git(&["rev-parse", "HEAD"]);
    let found = s.found(&head);
    let into = Dir::new();
    let feature = found.extract(into.path(), ID).unwrap();
    let repos = [(feature, &found)];
    let recipe = images::image_with("the-packages", &[], &repos).unwrap();
    // Nothing's run in its directory.
    assert_eq!(recipe.steps, []);
    let recipe = images::packages_with("the-base", &[], &repos).unwrap();
    let steps = serde_json::to_value(&recipe.steps).unwrap();
    assert!(
        steps[0]["run"][2].as_str().unwrap().contains(" jq"),
        "{steps}"
    );
}

#[test]
fn no_feature_bottle_ships_may_be_called_repo() {
    let s = Setup::new();
    // Not one to ask for.
    let error = crate::features::resolve(&strings(&[ID])).unwrap_err();
    assert!(error.contains("comes with the repo"), "{error}");
    // Nor one to ship.
    s.shipped(ID, json!({}));
    let error = crate::features::resolve(&strings(&[ID])).unwrap_err();
    assert!(
        error.contains("no feature bottle ships may have"),
        "{error}"
    );
    assert!(super::free(&s.features, ID).is_err());
}

#[test]
fn it_cant_ask_for_credentials_even_through_a_dependency() {
    let s = Setup::new();
    for id in ["tokens", "needs-tokens"] {
        let error = s.refused(json!({"dependsOn": {id: {}}}));
        assert!(error.contains("has credentials"), "{id}: {error}");
        assert!(
            error.contains("bottle configure --feature tokens"),
            "{id}: {error}"
        );
    }
}

#[test]
fn its_dependencies_join_the_specs_option_by_option() {
    let s = Setup::new();
    let wanted = strings(&["rust:targets=x86_64-unknown-linux-musl"]);
    // The spec has rust, with an option of its own: both apply.
    assert_eq!(
        merge(&strings(&["cc", "rust:toolchain=nightly"]), &wanted).unwrap(),
        [
            "cc",
            "rust:targets=x86_64-unknown-linux-musl,toolchain=nightly"
        ]
    );
    // The spec hasn't: it's added.
    assert_eq!(
        merge(&strings(&["cc"]), &wanted).unwrap(),
        ["cc", "rust:targets=x86_64-unknown-linux-musl"]
    );
    // The same value is no conflict.
    assert_eq!(
        merge(&wanted, &wanted).unwrap(),
        ["rust:targets=x86_64-unknown-linux-musl"]
    );
    let error = merge(&strings(&["rust:targets=wasm32-unknown-unknown"]), &wanted).unwrap_err();
    assert!(
        error.contains("targets=x86_64-unknown-linux-musl")
            && error.contains("targets=wasm32-unknown-unknown"),
        "{error}"
    );
    drop(s);
}

#[test]
fn its_files_come_from_the_commit_with_their_modes() {
    let s = Setup::new();
    let commit = s.feature(json!({"dependsOn": {"rust": {}}}));
    fs::write(s.path().join(DIR).join("install.sh"), "uncommitted").unwrap();
    let into = Dir::new();
    let feature = s.found(&commit).extract(into.path(), ID).unwrap();
    assert_eq!(feature.id, ID);
    assert_eq!(feature.path, into.path().join(ID));
    assert_eq!(feature.depends_on, ["rust"]);
    let script = into.path().join(ID).join("install.sh");
    assert_eq!(
        fs::read_to_string(&script).unwrap(),
        "#!/bin/sh\necho repo\n"
    );
    assert_ne!(
        fs::metadata(&script).unwrap().permissions().mode() & 0o111,
        0
    );
}

#[test]
fn its_image_is_the_repos_with_its_feature_installed_last() {
    let s = Setup::new();
    let commit = s.feature(json!({
        "dependsOn": {"rust": {}},
        "customizations": {"bottle": {"apt": {
            "architectures": ["amd64"], "packages": ["musl-dev:amd64"]}}}
    }));
    let found = s.found(&commit);
    let into = Dir::new();
    let feature = found.extract(into.path(), ID).unwrap();
    let features = crate::features::resolve(&found.requires).unwrap();
    assert_eq!(
        images::image_tag(&features, &["bottle-ab12"]),
        "localhost/bottle/base:with-cc.rust.repo-bottle-ab12"
    );
    // Without features of its own, the repo's alone still has its own image.
    assert_eq!(
        images::image_tag(&[], &["bottle-ab12"]),
        "localhost/bottle/base:with-repo-bottle-ab12"
    );
    let repos = [(feature, &found)];
    let recipe = images::image_with("the-packages", &features, &repos).unwrap();
    assert_eq!(recipe.labels[images::FEATURES_LABEL], "cc rust");
    assert_eq!(recipe.labels[images::REPO_LABEL], "r-1234");
    assert_eq!(recipe.labels[images::REPO_FEATURE_LABEL], found.tree);
    let packages = images::packages_with("the-base", &features, &repos).unwrap();
    assert_eq!(packages.labels, recipe.labels);
    let steps = serde_json::to_value(&packages.steps).unwrap();
    let script = steps[0]["run"][2].as_str().unwrap();
    assert!(script.contains("dpkg --add-architecture amd64"), "{script}");
    assert!(script.contains("musl-dev:amd64"), "{script}");
    let steps = serde_json::to_value(&recipe.steps).unwrap();
    // But for what no longer trusts the builds' CA.
    let last = steps.as_array().unwrap().iter().rev().nth(1).unwrap();
    assert_eq!(last["cwd"], format!("{}/{ID}", images::MOUNT));
}

#[test]
fn bottles_own_feature_is_one_bottle_takes() {
    // This checkout's, as it is on disk, against the features bottle ships. Not as HEAD has it:
    // in curate's read mode HEAD is the clean line, which may not have it yet.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let text = fs::read_to_string(root.join(DIR).join("devcontainer-feature.json")).unwrap();
    let (requires, apt) = super::parse(&text).unwrap();
    assert_eq!(
        requires,
        ["rust:targets=aarch64-unknown-linux-musl,x86_64-unknown-linux-musl"]
    );
    assert!(apt.architectures.contains(&"amd64".to_string()));
}
