//! Images, as bottle-runner is asked for one (`image build`) and says which there are (`images`).
//!
//! `image build`'s stdin is a [`Build`], as a line of JSON, then the tar its steps are given, if
//! there's one ([`Build::write`] writes both). It's kept open: closed before the build is done, whoever
//! asked is gone, and the build ends. What its steps say is on its stderr, and the [`Image`] it made,
//! or found made, is on its stdout.

use std::collections::BTreeMap;
use std::io::{self, BufRead, Read, Write};

use serde::{Deserialize, Serialize};

use crate::policy::Policy;

/// An image to build. One that's there already, made of the same, isn't built again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Build {
    /// Its maker's name for what it's for. There can be several of one, and which of them counts is
    /// its maker's to say.
    pub tag: String,
    pub recipe: Recipe,
    /// What its steps are given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<Context>,
    #[serde(default)]
    pub network: Network,
}

/// A tar, sent after the build, whose content its steps have at `target`. One under /run is
/// in memory, and leaves nothing on the image's disk.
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

/// What a build does, on what.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recipe {
    pub on: On,
    pub steps: Vec<Step>,
    /// What runs as a machine of it starts: what it's on's, if it's None.
    #[serde(default)]
    pub entrypoint: Option<Vec<String>>,
    #[serde(default)]
    pub cmd: Option<Vec<String>>,
    /// Added to those of the image it's on.
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

/// What a build starts from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum On {
    /// A registry's image (`debian:trixie-slim`, `name@sha256:...`), imported first.
    Pull(String),
    /// An image, by its name: the new one is a disk on it.
    Image(String),
    /// An image, by its name, to update: the steps run on a copy of its last disk, which the
    /// new image has instead, on the same disks below. The old one stays as it was, for what uses
    /// it.
    Update(String),
    #[default]
    Nothing,
}

/// One thing a build does.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Step {
    /// A command, as root, in `cwd` (`/` if None), with the image's environment so far and `env`.
    /// It must exit 0.
    Run {
        run: Vec<String>,
        env: BTreeMap<String, String>,
        cwd: Option<String>,
    },
    /// Variables set in the image, for the steps after and for what runs in it.
    Env { env: BTreeMap<String, String> },
    /// A label of the image's: what a command, run as Run's are, says on its stdout, trimmed.
    Label { label: String, run: Vec<String> },
}

/// An image there is: a row of `bottle-runner images --json` (oldest first), and what a build says it made.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Image {
    /// Its own, and its last disk's: a hash of what it was made from.
    pub name: String,
    /// What it's for. An imported one has none.
    pub tag: String,
    /// Its disks, bottom first, it last.
    pub disks: Vec<String>,
    /// What everything in a machine of it has in its environment.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub entrypoint: Vec<String>,
    #[serde(default)]
    pub cmd: Vec<String>,
    /// Its maker's.
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    /// In milliseconds since 1970.
    #[serde(default)]
    pub made: u64,
}

impl Image {
    /// The disks it's on.
    pub fn below(&self) -> &[String] {
        &self.disks[..self.disks.len() - 1]
    }

    /// What a machine of it runs as it starts.
    pub fn run(&self) -> Vec<String> {
        self.entrypoint.iter().chain(&self.cmd).cloned().collect()
    }
}

impl Build {
    /// Writes it, with the tar its context is, as `image build` reads them.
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
            tag: "t".into(),
            recipe: Recipe {
                on: On::Image("below".into()),
                // Each told from the others by what it has.
                steps: vec![
                    Step::Run {
                        run: words(&["true"]),
                        env: BTreeMap::new(),
                        cwd: None,
                    },
                    Step::Env { env: vars },
                    Step::Label {
                        label: "l".into(),
                        run: words(&["date"]),
                    },
                ],
                cmd: Some(vec![]),
                ..Recipe::default()
            },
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
    }
}
