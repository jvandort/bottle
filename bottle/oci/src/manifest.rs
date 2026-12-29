//! What an OCI image is, as its manifest and config say, and its layers' tars, checked as they're
//! read.

use std::io::{self, BufReader, Read};

use flate2::read::MultiGzDecoder;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::other;

/// An image: its layer, and how it runs. One of more layers isn't read: each would say, in names of
/// its files, what of those below it deletes, which nothing here needs yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub layer: Layer,
    pub config: RunConfig,
}

/// What an image's config says of running it: the part that's kept.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct RunConfig {
    /// NAME=VALUE.
    #[serde(default)]
    pub env: Option<Vec<String>>,
    #[serde(default)]
    pub entrypoint: Option<Vec<String>>,
    #[serde(default)]
    pub cmd: Option<Vec<String>>,
    #[serde(default)]
    pub labels: Option<std::collections::BTreeMap<String, String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layer {
    /// The digest of the blob, as stored.
    pub digest: String,
    pub media_type: String,
    /// The digest of the layer's tar, uncompressed: what's checked as it's read.
    pub diff_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Descriptor {
    media_type: String,
    digest: String,
}

#[derive(Deserialize)]
struct Manifest {
    layers: Vec<Descriptor>,
}

#[derive(Deserialize)]
struct Config {
    rootfs: RootFs,
    #[serde(default)]
    config: Option<RunConfig>,
}

#[derive(Deserialize)]
struct RootFs {
    diff_ids: Vec<String>,
}

/// The image a manifest and its config say.
pub fn image_of(manifest: &[u8], config: &[u8]) -> io::Result<Image> {
    let manifest: Manifest = parse("the image's manifest", manifest)?;
    let config: Config = parse("the image's config", config)?;
    let run = config.config.unwrap_or_default();
    let (mut layers, mut diff_ids) = (manifest.layers, config.rootfs.diff_ids);
    let (Some(d), Some(diff_id), true) = (layers.pop(), diff_ids.pop(), layers.is_empty()) else {
        return Err(other(format!(
            "it's an image of {} layers, and only one of a single layer can be used",
            layers.len() + 1
        )));
    };
    Ok(Image {
        layer: Layer {
            digest: d.digest,
            media_type: d.media_type,
            diff_id,
        },
        config: run,
    })
}

/// `blob`, a layer as stored, as its tar, uncompressed: its end is an error if it isn't what the
/// layer's diff_id says.
pub fn decode<'a>(
    blob: impl Read + Send + 'a,
    layer: &Layer,
) -> io::Result<Box<dyn Read + Send + 'a>> {
    let blob = BufReader::with_capacity(1 << 20, blob);
    let tar: Box<dyn Read + Send> = match layer.media_type.as_str() {
        "application/vnd.oci.image.layer.v1.tar"
        | "application/vnd.docker.image.rootfs.diff.tar" => Box::new(blob),
        "application/vnd.oci.image.layer.v1.tar+gzip"
        | "application/vnd.docker.image.rootfs.diff.tar.gzip" => {
            Box::new(MultiGzDecoder::new(blob))
        }
        other_type => {
            return Err(other(format!(
                "layer {}: can't read a {other_type}",
                layer.digest
            )));
        }
    };
    Ok(Box::new(Checked {
        inner: tar,
        hash: Sha256::new(),
        want: layer.diff_id.clone(),
        checked: false,
    }))
}

fn parse<'a, T: Deserialize<'a>>(what: &str, json: &'a [u8]) -> io::Result<T> {
    serde_json::from_slice(json).map_err(|e| other(format!("{what}: {e}")))
}

pub fn sha256(data: &[u8]) -> String {
    hex_digest(Sha256::digest(data))
}

fn hex_digest(digest: impl AsRef<[u8]>) -> String {
    let hex: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

/// A layer's tar, hashed as it's read, and checked at its end.
struct Checked<R> {
    inner: R,
    hash: Sha256,
    want: String,
    checked: bool,
}

impl<R: Read> Read for Checked<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.hash.update(&buf[..n]);
        if n == 0 && !buf.is_empty() && !self.checked {
            let got = hex_digest(self.hash.clone().finalize());
            if got != self.want {
                return Err(other(format!(
                    "a layer's tar is {got}, not {} as the image says",
                    self.want
                )));
            }
            self.checked = true;
        }
        Ok(n)
    }
}
