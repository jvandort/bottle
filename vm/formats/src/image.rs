//! A build, as bottle-runner is asked for one (`build NAME ...`), which makes disk NAME.
//!
//! `build`'s stdin is a [`Build`], as a line of JSON, then the tar its steps are given, if there's
//! one ([`Build::write`] writes both). It's kept open: closed before the build is done, whoever
//! asked is gone, and the build ends. What its steps say is on its stderr, and the disk it made is
//! on its stdout, as `disk ls --json` has it.

use std::collections::BTreeMap;
use std::io::{self, BufRead, Read, Write};

use serde::{Deserialize, Serialize};

use crate::policy::Policy;

/// The label `oci pull` gives the disk it makes: its image's environment, a JSON object of each
/// variable's value by name.
pub const OCI_ENV_LABEL: &str = "oci.env";

/// What a build does: its steps, run in a machine on the disk it makes, given what's in its context.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Build {
    pub steps: Vec<Step>,
    /// What its steps are given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<Context>,
    #[serde(default)]
    pub network: Network,
}

/// A tar, sent after the build, whose content its steps have at `target`. One under /run is
/// in memory, and leaves nothing on the disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Context {
    pub target: String,
    pub bytes: u64,
}

/// A build's machine's network.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Network {
    /// Every connection decided by a policy.
    Policy(Policy),
    /// Every connection allowed.
    Direct,
    #[default]
    None,
}

/// One thing a build does: a command, as root, with `env` alone in its environment. It must exit 0.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Step {
    /// A label of the disk's: what the command says on its stdout, trimmed.
    Label {
        label: String,
        run: Vec<String>,
        env: BTreeMap<String, String>,
    },
    /// In `cwd` (`/` if None).
    Run {
        run: Vec<String>,
        env: BTreeMap<String, String>,
        cwd: Option<String>,
    },
}

impl Build {
    /// Writes it, with the tar its context is, as `build` reads them.
    pub fn write(&self, tar: &[u8], mut to: impl Write) -> io::Result<()> {
        debug_assert_eq!(
            tar.len() as u64,
            self.context.as_ref().map_or(0, |c| c.bytes)
        );
        serde_json::to_writer(&mut to, self)?;
        to.write_all(b"\n")?;
        to.write_all(tar)?;
        to.flush()
    }

    /// Reads one, and its tar, and nothing after.
    pub fn read(mut from: impl BufRead) -> io::Result<(Build, Vec<u8>)> {
        let mut line = Vec::new();
        from.read_until(b'\n', &mut line)?;
        let build: Build = serde_json::from_slice(&line)
            .map_err(|e| io::Error::other(format!("what to build: {e}")))?;
        let bytes = build.context.as_ref().map_or(0, |c| c.bytes);
        let mut tar = Vec::new();
        from.take(bytes).read_to_end(&mut tar)?;
        if (tar.len() as u64) < bytes {
            return Err(io::Error::other("what to build was cut short"));
        }
        Ok((build, tar))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_build_is_read_as_it_was_written_and_what_follows_is_left() {
        let words = |w: &[&str]| w.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        let vars = BTreeMap::from([("A".to_string(), "1".to_string())]);
        let build = Build {
            // Each told from the other by what it has.
            steps: vec![
                Step::Run {
                    run: words(&["true"]),
                    env: vars.clone(),
                    cwd: None,
                },
                Step::Label {
                    label: "l".into(),
                    run: words(&["date"]),
                    env: vars,
                },
            ],
            context: Some(Context {
                target: "/run/x".into(),
                bytes: 3,
            }),
            network: Network::Policy(Policy::default()),
        };
        let mut sent = Vec::new();
        build.write(b"a\nb", &mut sent).unwrap();
        sent.extend(b"more");
        let mut from = sent.as_slice();
        let (read, tar) = Build::read(&mut from).unwrap();
        assert_eq!((read, tar.as_slice()), (build, &b"a\nb"[..]));
        assert_eq!(from, b"more");
        assert!(Build::read(&sent[..sent.len() - 5]).is_err());
        assert!(Build::read(&b"{\"tags\": []}\n"[..]).is_err());
        let (read, _) =
            Build::read(&b"{\"steps\": [{\"label\": \"l\", \"run\": [], \"env\": {}}]}\n"[..])
                .unwrap();
        assert!(matches!(read.steps[0], Step::Label { .. }));
    }
}
