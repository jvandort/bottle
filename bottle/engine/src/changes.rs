//! Changes to what bottles are made with, as `bottle configure` is asked for them: to a repo's spec
//! (Changes::to_spec), or to a thread's settings or its sidecar's (Changes::to_settings), and what it
//! takes for a bottle to have them (Takes).

use std::collections::{BTreeMap, BTreeSet};

use crate::repos::{DEFAULT_MEMORY, Settings, merge_features, name_of};
use crate::specs::{ROOT, Spec};

/// What's asked of one setting.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Set<T> {
    #[default]
    Kept,
    To(T),
    /// As it'd be without: the default for a repo, and the repo's for a thread.
    Unset,
}

impl<T: Clone> Set<T> {
    /// What it's set to, `now` being what it is; None if it's not said.
    fn over(&self, now: &Option<T>) -> Option<T> {
        match self {
            Set::Kept => now.clone(),
            Set::To(value) => Some(value.clone()),
            Set::Unset => None,
        }
    }
}

/// What's to be changed, no feature or disk both given and taken away.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Changes {
    /// Features to add, each with its options: one there already gets these.
    pub features: Vec<String>,
    /// Features to take away, by name.
    pub no_features: Vec<String>,
    /// Disks to add, their sizes by path: one there already gets this size.
    pub disks: BTreeMap<String, String>,
    /// Disks to take away, by path. The root is always there, so it's its size that is.
    pub no_disks: Vec<String>,
    /// Permissions to give.
    pub permissions: Vec<String>,
    /// Permissions to take away.
    pub no_permissions: Vec<String>,
    pub memory: Set<String>,
    pub nested: Set<bool>,
    pub runner: Set<String>,
}

impl Changes {
    /// Whether there's anything to change.
    pub fn any(&self) -> bool {
        *self != Changes::default()
    }

    /// Whether there's anything of a spec to change: anything but the runner.
    pub fn any_of_spec(&self) -> bool {
        let spec = Changes {
            runner: Set::Kept,
            ..self.clone()
        };
        spec.any()
    }

    /// `spec` with these. Refused if it hasn't what's to be taken away.
    pub fn to_spec(&self, spec: &Spec) -> Result<Spec, String> {
        let features = merge_features(&spec.features, &self.features);
        let features = self.without(&features, |name, had| {
            format!("there's no feature {name} to take away (features: {had})")
        })?;
        let disks = self.disks_over(&spec.disks, |path, had| {
            format!("there's no disk at {path} to take away (disks: {had})")
        })?;
        let permissions = self.permissions_over(&spec.permissions, |name, had| {
            format!("there's no permission {name} to take away (permissions: {had})")
        })?;
        Ok(Spec {
            features,
            disks,
            permissions,
            memory: (self.memory.over(&Some(spec.memory.clone())))
                .unwrap_or_else(|| DEFAULT_MEMORY.into()),
            nested: self.nested.over(&Some(spec.nested)).unwrap_or(false),
            ..spec.clone()
        })
    }

    /// `settings`, `whose` a refusal says ("thread fix-it"), with these. Only what's its own can be
    /// taken away: what the repo gives can't be.
    pub fn to_settings(&self, settings: &Settings, whose: &str) -> Result<Settings, String> {
        let kept = self.without(&settings.features, |name, own| {
            format!(
                "{whose} doesn't override feature {name} (overridden: {own}); one the repo gives can't be taken away"
            )
        })?;
        Ok(Settings {
            features: merge_features(&kept, &self.features),
            disks: self.disks_over(&settings.disks, |path, own| {
                format!(
                    "{whose} doesn't give a disk at {path} (its own: {own}); one the repo gives can't be taken away"
                )
            })?,
            memory: self.memory.over(&settings.memory),
            nested: self.nested.over(&settings.nested),
            runner: self.runner.over(&settings.runner),
            permissions: self.permissions_over(&settings.permissions, |name, own| {
                format!(
                    "{whose} isn't given permission {name} (its own: {own}); one the repo gives can't be taken away"
                )
            })?,
        })
    }

    /// `features` without those to be taken away. Refused, as `absent` says of its name and the names
    /// there are, if one isn't there.
    fn without(
        &self,
        features: &[String],
        absent: impl Fn(&str, &str) -> String,
    ) -> Result<Vec<String>, String> {
        let there: Vec<&str> = features.iter().map(|f| name_of(f)).collect();
        for name in &self.no_features {
            if !there.contains(&name.as_str()) {
                return Err(absent(name, &listed(&there)));
            }
        }
        Ok(features
            .iter()
            .filter(|f| !self.no_features.iter().any(|t| t == name_of(f)))
            .cloned()
            .collect())
    }

    /// `disks` without those to be taken away, and with those to be added. Refused, as `absent` says
    /// of its path and the paths there are, if one isn't there.
    fn disks_over(
        &self,
        disks: &BTreeMap<String, String>,
        absent: impl Fn(&str, &str) -> String,
    ) -> Result<BTreeMap<String, String>, String> {
        let mut changed = disks.clone();
        for path in &self.no_disks {
            if changed.remove(path).is_none() && path != ROOT {
                let there: Vec<&str> = disks.keys().map(String::as_str).collect();
                return Err(absent(path, &listed(&there)));
            }
        }
        changed.extend(self.disks.clone());
        Ok(changed)
    }

    /// `permissions` without those to be taken away, and with those to be given, each once. Refused,
    /// as `absent` says of its name and the names there are, if one isn't there.
    fn permissions_over(
        &self,
        permissions: &[String],
        absent: impl Fn(&str, &str) -> String,
    ) -> Result<Vec<String>, String> {
        for name in &self.no_permissions {
            if !permissions.contains(name) {
                let there: Vec<&str> = permissions.iter().map(String::as_str).collect();
                return Err(absent(name, &listed(&there)));
            }
        }
        let kept = permissions
            .iter()
            .filter(|p| !self.no_permissions.contains(p));
        let changed: BTreeSet<String> = kept.chain(&self.permissions).cloned().collect();
        Ok(changed.into_iter().collect())
    }
}

/// `names`, as a refusal lists them.
fn listed(names: &[&str]) -> String {
    match names {
        [] => "none".into(),
        _ => names.join(", "),
    }
}

/// What it takes for a bottle there is to have a change of its settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Takes {
    /// To be started again: its memory changed, or its nested virtualization.
    pub restart: bool,
    /// To be made again: its features, disks, permissions, runner, or repos changed, or that it's there.
    pub remake: bool,
}

impl Takes {
    pub const NOTHING: Takes = Takes {
        restart: false,
        remake: false,
    };
    pub const REMAKE: Takes = Takes {
        restart: false,
        remake: true,
    };

    pub fn of(before: &Settings, after: &Settings) -> Takes {
        let rest = |s: &Settings| Settings {
            memory: None,
            nested: None,
            ..s.clone()
        };
        Takes {
            restart: (&before.memory, before.nested) != (&after.memory, after.nested),
            remake: rest(before) != rest(after),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(of: &[&str]) -> Vec<String> {
        of.iter().map(|s| s.to_string()).collect()
    }

    fn disks(of: &[(&str, &str)]) -> BTreeMap<String, String> {
        of.iter()
            .map(|(p, s)| (p.to_string(), s.to_string()))
            .collect()
    }

    fn spec() -> Spec {
        Spec {
            features: strings(&["claude", "jvm:version=21"]),
            memory: "4G".into(),
            disks: disks(&[("/", "100G"), ("/data", "10G")]),
            nested: true,
            ..Spec::default()
        }
    }

    #[test]
    fn a_spec_gets_what_is_given_and_loses_what_is_taken_away() {
        let changes = Changes {
            features: strings(&["jvm:version=25", "tools"]),
            no_features: strings(&["claude"]),
            disks: disks(&[("/data", "20G"), ("/more", "5G")]),
            memory: Set::To("8G".into()),
            ..Changes::default()
        };
        let changed = changes.to_spec(&spec()).unwrap();
        assert_eq!(changed.features, ["jvm:version=25", "tools"]);
        assert_eq!(
            changed.disks,
            disks(&[("/", "100G"), ("/data", "20G"), ("/more", "5G")])
        );
        assert_eq!((changed.memory.as_str(), changed.nested), ("8G", true));
        assert_eq!(Changes::default().to_spec(&spec()).unwrap(), spec());
    }

    #[test]
    fn a_spec_without_is_the_default() {
        let changes = Changes {
            memory: Set::Unset,
            nested: Set::Unset,
            no_disks: strings(&["/", "/data"]),
            ..Changes::default()
        };
        let changed = changes.to_spec(&spec()).unwrap();
        assert_eq!(changed.memory, DEFAULT_MEMORY);
        assert!(!changed.nested && changed.disks.is_empty());
        // Its root's size is the default already, and a bottle always has one.
        assert_eq!(changes_of_disks(&["/"]).to_spec(&changed).unwrap(), changed);
    }

    fn changes_of_disks(no_disks: &[&str]) -> Changes {
        Changes {
            no_disks: strings(no_disks),
            ..Changes::default()
        }
    }

    #[test]
    fn what_isnt_there_cant_be_taken_away() {
        let feature = Changes {
            no_features: strings(&["tools"]),
            ..Changes::default()
        };
        assert_eq!(
            feature.to_spec(&spec()).unwrap_err(),
            "there's no feature tools to take away (features: claude, jvm)"
        );
        assert_eq!(
            changes_of_disks(&["/x"]).to_spec(&spec()).unwrap_err(),
            "there's no disk at /x to take away (disks: /, /data)"
        );
        // A thread's own is all it can lose.
        let none = Settings::default();
        assert_eq!(
            feature.to_settings(&none, "thread t").unwrap_err(),
            "thread t doesn't override feature tools (overridden: none); one the repo gives can't be taken away"
        );
        assert_eq!(
            changes_of_disks(&["/x"])
                .to_settings(&none, "thread t")
                .unwrap_err(),
            "thread t doesn't give a disk at /x (its own: none); one the repo gives can't be taken away"
        );
    }

    #[test]
    fn permissions_are_given_and_taken_away() {
        let given = Changes {
            permissions: strings(&["message-any", "list-bottles"]),
            ..Changes::default()
        };
        let both = strings(&["list-bottles", "message-any"]);
        let with = given.to_spec(&spec()).unwrap();
        assert_eq!(with.permissions, both);
        assert_eq!(given.to_spec(&with).unwrap(), with);
        let taken = Changes {
            no_permissions: strings(&["message-any"]),
            ..Changes::default()
        };
        assert_eq!(taken.to_spec(&with).unwrap().permissions, ["list-bottles"]);
        assert_eq!(
            taken.to_spec(&spec()).unwrap_err(),
            "there's no permission message-any to take away (permissions: none)"
        );
        // A thread has the repo's and its own, and can lose only its own.
        let own = given.to_settings(&Settings::default(), "thread t").unwrap();
        assert_eq!(own.over(&with).permissions, both);
        assert_eq!(own.over(&spec()).permissions, both);
        assert_eq!(
            taken
                .to_settings(&Settings::default(), "thread t")
                .unwrap_err(),
            "thread t isn't given permission message-any (its own: none); one the repo gives can't be taken away"
        );
        assert_eq!(Takes::of(&Settings::default(), &own), Takes::REMAKE);
    }

    #[test]
    fn a_threads_settings_are_kept_given_or_the_repos_again() {
        let own = Settings {
            features: strings(&["jvm:version=21"]),
            memory: Some("8G".into()),
            runner: Some("box".into()),
            nested: Some(true),
            disks: disks(&[("/", "100G")]),
            permissions: strings(&["message-any"]),
        };
        assert_eq!(Changes::default().to_settings(&own, "t").unwrap(), own);
        let without = Changes {
            no_features: strings(&["jvm"]),
            no_disks: strings(&["/"]),
            no_permissions: strings(&["message-any"]),
            memory: Set::Unset,
            nested: Set::Unset,
            runner: Set::Unset,
            ..Changes::default()
        };
        assert_eq!(without.to_settings(&own, "t").unwrap(), Settings::default());
        // Said not to have it is not the same as not said.
        let off = Changes {
            nested: Set::To(false),
            ..Changes::default()
        };
        assert_eq!(off.to_settings(&own, "t").unwrap().nested, Some(false));
    }

    #[test]
    fn a_runner_is_a_change_but_not_of_a_spec() {
        let runner = Changes {
            runner: Set::Unset,
            ..Changes::default()
        };
        assert!(runner.any() && !runner.any_of_spec());
        assert!(!Changes::default().any());
        assert!(changes_of_disks(&["/"]).any_of_spec());
    }

    #[test]
    fn memory_and_nesting_take_a_restart_and_the_rest_a_new_bottle() {
        let before = Settings::default();
        let of = |after: Settings| {
            let takes = Takes::of(&before, &after);
            (takes.restart, takes.remake)
        };
        assert_eq!(Takes::of(&before, &before), Takes::NOTHING);
        let memory = Settings {
            memory: Some("8G".into()),
            ..Settings::default()
        };
        assert_eq!(of(memory.clone()), (true, false));
        let runner = Some("box".to_string());
        assert_eq!(
            of(Settings {
                runner: runner.clone(),
                ..Settings::default()
            }),
            (false, true)
        );
        assert_eq!(of(Settings { runner, ..memory }), (true, true));
    }
}
