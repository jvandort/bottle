//! No module of the workspace's crates depends, through others, on itself, but for KNOWN.
//!
//! Each file is a module of its own, like a Java package (`threads/pause.rs` is `threads::pause`,
//! `threads/mod.rs` is `threads`). A module depends on another when its code names something
//! there, in a `use` or anywhere else, outside tests (an item under `#[cfg(test)]`), by a path from
//! `crate::`, `super::` or `self::`. What a path names is where it's defined: a module's `use`s are
//! followed, so `crate::threads::wanted`, which threads/mod.rs re-exports, is threads::wanted's. A
//! parent naming its own children (`mod x;`, `x::f()`) is how it's put together from them, and
//! isn't counted.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use syn::visit::{self, Visit};

/// The cycles there are, by crate. They aren't necessarily wanted, but they aren't worth
/// untangling for now: each is a few modules of one part of bottle, or its front end, that work
/// together. Any other cycle fails, and so does one of these that grows, shrinks or goes, so this
/// list only changes on purpose.
const KNOWN: &[(&str, &[&str])] = &[
    ("bottle", &["log", "progress", "timing"]),
    ("bottle", &["cli::thread_commands", "notes_menu"]),
    (
        "bottle",
        &["features::load", "features::repo", "features::resolve"],
    ),
    ("bottle", &["hook", "lanes", "notes", "review"]),
    ("bottle", &["runner::commands", "runner::ssh"]),
    (
        "bottle",
        &["threads::lifecycle", "threads::pause", "threads::sessions"],
    ),
];

/// The workspace's members, as its Cargo.toml lists them.
fn members(root: &Path) -> Vec<String> {
    let manifest = fs::read_to_string(root.join("Cargo.toml")).unwrap();
    let list = manifest
        .lines()
        .find_map(|l| l.trim().strip_prefix("members = ["))
        .expect("the workspace's members, on one line");
    list.trim_end_matches(']')
        .split(',')
        .map(|m| m.trim().trim_matches('"').to_string())
        .filter(|m| !m.is_empty())
        .collect()
}

/// Every module in `src`, by its path in the crate ("" for the crate's root), with its file.
fn modules(src: &Path) -> BTreeMap<String, PathBuf> {
    let mut found = BTreeMap::new();
    let mut dirs = vec![src.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
                continue;
            }
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let relative = path.strip_prefix(src).unwrap().with_extension("");
            let mut parts: Vec<String> = relative
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            if parts.last().is_some_and(|p| p == "mod") {
                parts.pop();
            }
            if parts == ["main"] || parts == ["lib"] {
                parts.clear();
            }
            found.insert(parts.join("::"), path);
        }
    }
    found
}

/// Whether an item's attributes put it under `#[cfg(test)]`.
fn for_tests(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("cfg")
            && a.parse_args::<syn::Meta>()
                .is_ok_and(|m| m.path().is_ident("test"))
    })
}

/// What one file names: paths into the crate (from `crate::`, `super::`, `self::`, or a module of
/// its own, `mod x;`), and what its `use`s bring in, by the name they give it.
#[derive(Default)]
struct Names {
    children: BTreeSet<String>,
    paths: Vec<Vec<String>>,
    uses: BTreeMap<String, Vec<String>>,
}

impl Names {
    /// `segments`, if it's into the crate.
    fn ours(&self, segments: Vec<String>) -> Option<Vec<String>> {
        let first = segments.first()?;
        let ours =
            matches!(first.as_str(), "crate" | "super" | "self") || self.children.contains(first);
        ours.then_some(segments)
    }

    /// A path that's a dependency: not one from a module of its own, which is how a parent is put
    /// together from its children, not something it depends on.
    fn add(&mut self, segments: Vec<String>) {
        if let Some(path) = self.ours(segments)
            && !self.children.contains(&path[0])
        {
            self.paths.push(path);
        }
    }

    fn uses(&mut self, prefix: &mut Vec<String>, tree: &syn::UseTree) {
        let brought = |names: &mut Names, name: String, path: Vec<String>| {
            if let Some(path) = names.ours(path) {
                names.add(path.clone());
                names.uses.insert(name, path);
            }
        };
        match tree {
            syn::UseTree::Path(p) => {
                prefix.push(p.ident.to_string());
                self.uses(prefix, &p.tree);
                prefix.pop();
            }
            syn::UseTree::Name(n) => {
                let mut path = prefix.clone();
                let name = if n.ident == "self" {
                    prefix.last().cloned().unwrap_or_default()
                } else {
                    path.push(n.ident.to_string());
                    n.ident.to_string()
                };
                brought(self, name, path);
            }
            syn::UseTree::Rename(r) => {
                let mut path = prefix.clone();
                if r.ident != "self" {
                    path.push(r.ident.to_string());
                }
                brought(self, r.rename.to_string(), path);
            }
            syn::UseTree::Glob(_) => self.add(prefix.clone()),
            syn::UseTree::Group(g) => {
                for tree in &g.items {
                    self.uses(prefix, tree);
                }
            }
        }
    }
}

impl<'a> Visit<'a> for Names {
    fn visit_item(&mut self, item: &'a syn::Item) {
        let attrs = match item {
            syn::Item::Const(i) => &i.attrs,
            syn::Item::Enum(i) => &i.attrs,
            syn::Item::Fn(i) => &i.attrs,
            syn::Item::Impl(i) => &i.attrs,
            syn::Item::Mod(i) => &i.attrs,
            syn::Item::Static(i) => &i.attrs,
            syn::Item::Struct(i) => &i.attrs,
            syn::Item::Trait(i) => &i.attrs,
            syn::Item::Type(i) => &i.attrs,
            syn::Item::Use(i) => &i.attrs,
            _ => return visit::visit_item(self, item),
        };
        if !for_tests(attrs) {
            visit::visit_item(self, item);
        }
    }

    /// `pub(super)` names no dependency.
    fn visit_visibility(&mut self, _: &'a syn::Visibility) {}

    fn visit_item_use(&mut self, item: &'a syn::ItemUse) {
        self.uses(&mut Vec::new(), &item.tree);
    }

    fn visit_path(&mut self, path: &'a syn::Path) {
        self.add(path.segments.iter().map(|s| s.ident.to_string()).collect());
        visit::visit_path(self, path);
    }

    fn visit_macro(&mut self, mac: &'a syn::Macro) {
        // A macro's arguments aren't parsed as code, so a path in them is found as tokens.
        let tokens: Vec<String> = mac
            .tokens
            .clone()
            .into_iter()
            .map(|t| t.to_string())
            .collect();
        for (i, token) in tokens.iter().enumerate() {
            if i > 0 && tokens[i - 1] == ":" {
                continue;
            }
            let mut path = vec![token.clone()];
            let mut j = i + 1;
            while tokens.get(j).is_some_and(|t| t == ":")
                && tokens.get(j + 1).is_some_and(|t| t == ":")
            {
                let Some(next) = tokens.get(j + 2) else { break };
                path.push(next.clone());
                j += 3;
            }
            if path.len() > 1 {
                self.add(path);
            }
        }
        visit::visit_macro(self, mac);
    }
}

/// The names in each module's file, with the modules its own `mod x;`s declare.
fn names(all: &BTreeMap<String, PathBuf>) -> BTreeMap<String, Names> {
    all.iter()
        .map(|(module, file)| {
            let text = fs::read_to_string(file).unwrap();
            let parsed =
                syn::parse_file(&text).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
            let mut names = Names::default();
            for item in &parsed.items {
                if let syn::Item::Mod(m) = item
                    && m.content.is_none()
                    && !for_tests(&m.attrs)
                {
                    names.children.insert(m.ident.to_string());
                }
            }
            names.visit_file(&parsed);
            (module.clone(), names)
        })
        .collect()
}

/// `path`, named in `module`, from the crate's root.
fn absolute(module: &str, path: &[String]) -> Vec<String> {
    let mut at: Vec<String> = if module.is_empty() {
        Vec::new()
    } else {
        module.split("::").map(String::from).collect()
    };
    let mut rest = path;
    match rest.first().map(String::as_str) {
        Some("crate") => {
            at.clear();
            rest = &rest[1..];
        }
        Some("self") => rest = &rest[1..],
        _ => {}
    }
    while rest.first().is_some_and(|s| s == "super") {
        at.pop();
        rest = &rest[1..];
    }
    at.extend(rest.iter().cloned());
    at
}

/// The module that defines what `path` (from the crate's root) names: the longest module it starts
/// with, followed through what that module's `use`s bring in under the name after it.
fn defining(path: &[String], names: &BTreeMap<String, Names>) -> Option<String> {
    let mut path = path.to_vec();
    for _ in 0..16 {
        let n = (0..=path.len())
            .rev()
            .find(|&n| names.contains_key(&path[..n].join("::")))?;
        let module = path[..n].join("::");
        let Some(brought) = path.get(n).and_then(|name| names[&module].uses.get(name)) else {
            return Some(module);
        };
        let mut next = absolute(&module, brought);
        next.extend(path[n + 1..].iter().cloned());
        if next == path {
            return Some(module);
        }
        path = next;
    }
    None
}

/// What each module of the crate in `src` depends on.
fn graph(src: &Path) -> BTreeMap<String, BTreeSet<String>> {
    let names = names(&modules(src));
    names
        .iter()
        .map(|(module, file)| {
            let on: BTreeSet<String> = file
                .paths
                .iter()
                .filter_map(|p| defining(&absolute(module, p), &names))
                .filter(|m| m != module)
                .collect();
            (module.clone(), on)
        })
        .collect()
}

/// The cycles in `graph`: its strongly connected components of more than one module (Tarjan's).
fn cycles(graph: &BTreeMap<String, BTreeSet<String>>) -> Vec<BTreeSet<String>> {
    struct Walk<'a> {
        graph: &'a BTreeMap<String, BTreeSet<String>>,
        index: BTreeMap<&'a str, usize>,
        low: BTreeMap<&'a str, usize>,
        stack: Vec<&'a str>,
        found: Vec<BTreeSet<String>>,
    }
    impl<'a> Walk<'a> {
        fn visit(&mut self, v: &'a str) {
            let i = self.index.len();
            self.index.insert(v, i);
            self.low.insert(v, i);
            self.stack.push(v);
            for w in &self.graph[v] {
                if !self.index.contains_key(w.as_str()) {
                    self.visit(w);
                    let low = self.low[v].min(self.low[w.as_str()]);
                    self.low.insert(v, low);
                } else if self.stack.contains(&w.as_str()) {
                    let low = self.low[v].min(self.index[w.as_str()]);
                    self.low.insert(v, low);
                }
            }
            if self.low[v] == self.index[v] {
                let mut component = BTreeSet::new();
                while let Some(w) = self.stack.pop() {
                    component.insert(w.to_string());
                    if w == v {
                        break;
                    }
                }
                if component.len() > 1 {
                    self.found.push(component);
                }
            }
        }
    }
    let mut walk = Walk {
        graph,
        index: BTreeMap::new(),
        low: BTreeMap::new(),
        stack: Vec::new(),
        found: Vec::new(),
    };
    for v in graph.keys() {
        if !walk.index.contains_key(v.as_str()) {
            walk.visit(v);
        }
    }
    walk.found
}

#[test]
fn no_module_depends_on_itself_but_the_known() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut unknown = Vec::new();
    let mut seen = BTreeSet::new();
    for member in members(&root) {
        let graph = graph(&root.join(&member).join("src"));
        for cycle in cycles(&graph) {
            let names: Vec<&str> = cycle.iter().map(String::as_str).collect();
            if KNOWN
                .iter()
                .any(|(c, known)| *c == member && *known == names)
            {
                seen.insert((member.clone(), names.join(" ")));
                continue;
            }
            let edges: Vec<String> = cycle
                .iter()
                .flat_map(|a| {
                    graph[a]
                        .iter()
                        .filter(|b| cycle.contains(*b))
                        .map(move |b| format!("    {a} -> {b}"))
                })
                .collect();
            unknown.push(format!(
                "{member}: {}\n{}",
                names.join(", "),
                edges.join("\n")
            ));
        }
    }
    assert!(
        unknown.is_empty(),
        "modules that depend on themselves, through these:\n{}",
        unknown.join("\n")
    );
    // One that's gone is gone from KNOWN too.
    for (member, known) in KNOWN {
        assert!(
            seen.contains(&(member.to_string(), known.join(" "))),
            "{member}: {} is no cycle now, so it isn't KNOWN",
            known.join(", ")
        );
    }
}
