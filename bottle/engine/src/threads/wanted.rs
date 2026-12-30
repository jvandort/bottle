//! The images bottles made now would be on, which builds::sweep keeps: those of each thread that
//! isn't archived, and of its sidecar, and that of each repo's next thread, made with nothing of
//! its own. Not of a repo that's gone: none of its bottles can be made.

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::bottles::{MountRequest, Needed, features_with};
use crate::builds::Wanted;
use crate::features::repo::RepoFeature;
use crate::runners;
use crate::zones::{self, Which, Zone};

use super::checkouts::work_mounts;

/// What a bottle of the features and repos' mounts (each its repo, its checkout, and whether it must
/// have the repo's own feature) is made with: the features, and the repos' own. Each worked out
/// once, as many threads share them.
type Key = (Vec<String>, Vec<(PathBuf, Option<String>, bool)>);
type Made = Option<(Vec<String>, Vec<RepoFeature>)>;

#[derive(Default)]
struct Found {
    made: BTreeMap<Key, Made>,
    wanted: Vec<Wanted>,
}

impl Found {
    /// Wants the image a bottle of `features` with `mounts` would be on, on `runner` (None:
    /// bottle's default). One that can't be made wants nothing.
    fn want(&mut self, runner: Option<String>, features: Vec<String>, mounts: &[MountRequest]) {
        let key = (
            features,
            mounts
                .iter()
                .map(|m| {
                    (
                        m.repo.clone(),
                        m.checkout.clone(),
                        m.feature == Some(Needed::Must),
                    )
                })
                .collect(),
        );
        let made = self
            .made
            .entry(key)
            .or_insert_with_key(|(features, _)| features_with(features, mounts).ok());
        if let Some((features, repos)) = made {
            self.wanted.push(Wanted {
                runner: runner.unwrap_or_else(|| runners::LOCAL.into()),
                features: features.clone(),
                repos: repos.clone(),
            });
        }
    }
}

/// The images bottles made now would be on, each on the runner it'd be made on.
pub fn wanted() -> Result<Vec<Wanted>, String> {
    let mut found = Found::default();
    let broker = zones::owned_path(crate::broker::NAME);
    for zone in zones::known() {
        if !zone.path.exists() {
            continue;
        }
        for thread in super::all(&zone)? {
            if thread.broker {
                found.want(None, crate::broker::spec().features, &[]);
                continue;
            }
            let mounts = work_mounts(&zone, &thread);
            if let (Ok(spec), Ok(runner)) = (
                thread.settings.spec(&zone, Which::Own),
                thread.settings.runner(&zone, Which::Own),
            ) {
                found.want(runner, spec.features, &mounts);
            }
            // One without a runner can't be made.
            if let Some(sidecar) = &thread.sidecar
                && let (Ok(spec), Ok(Some(runner))) = (
                    sidecar.spec(&zone, Which::Sidecar),
                    sidecar.runner(&zone, Which::Sidecar),
                )
            {
                found.want(Some(runner), spec.features, &mounts);
            }
        }
        if zone.path != broker {
            next_threads(&mut found, &zone);
        }
    }
    Ok(found.wanted)
}

/// The zone's next thread's: its settings', and its repo's own feature at the repo's default start.
fn next_threads(found: &mut Found, zone: &Zone) {
    let (Ok(spec), Ok(runner)) = (zone.spec_for(Which::Own), zone.runner_for(Which::Own)) else {
        return;
    };
    let own = zone.repo().map(|own| MountRequest {
        path: String::new(),
        repo: own.path,
        checkout: None,
        remotes: Vec::new(),
        fetched: false,
        tracks: None,
        feature: Some(Needed::Must),
    });
    found.want(runner, spec.features, own.as_slice());
}
