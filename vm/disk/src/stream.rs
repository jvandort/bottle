//! A disk as a stream, to make it again elsewhere: what has data in it alone, its holes and what's
//! all zeroes left out, and checked whole as it's received. bottle moves a thread's disk from runner to
//! runner this way, through the machine it runs on.
//!
//! The stream is MAGIC, the disk's size (8 bytes, big-endian), then records, each a header (its
//! offset and length, 8 bytes each, big-endian) and that many bytes, at most CHUNK. A record with
//! no data ends it, its offset the disk's size, and the SHA-256 of every record before it follows.

use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::FileExt;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::copy::extents;
use crate::other;

const MAGIC: &[u8] = b"bottle-disk 1\n";
const CHUNK: usize = 1 << 20;

fn record(offset: u64, length: u64) -> [u8; 16] {
    let mut header = [0; 16];
    header[..8].copy_from_slice(&offset.to_be_bytes());
    header[8..].copy_from_slice(&length.to_be_bytes());
    header
}

/// Writes the disk `file` to `out` as a stream.
pub fn send(file: &mut File, out: &mut impl Write) -> io::Result<()> {
    let size = file.metadata()?.len();
    out.write_all(MAGIC)?;
    out.write_all(&size.to_be_bytes())?;
    let mut digest = Sha256::new();
    let mut chunk = vec![0; CHUNK];
    for (start, end) in extents(file, size)? {
        let mut at = start;
        file.seek(SeekFrom::Start(at))?;
        while at < end {
            let n = ((end - at) as usize).min(CHUNK);
            file.read_exact(&mut chunk[..n])?;
            if chunk[..n].iter().any(|&b| b != 0) {
                let header = record(at, n as u64);
                digest.update(header);
                digest.update(&chunk[..n]);
                out.write_all(&header)?;
                out.write_all(&chunk[..n])?;
            }
            at += n as u64;
        }
    }
    out.write_all(&record(size, 0))?;
    out.write_all(&digest.finalize())?;
    out.flush()
}

/// Makes the disk `path`, which isn't there yet, from `input`, a stream `send` wrote: checked whole,
/// and deleted if it isn't. It's half made until this returns: the caller stages it.
pub fn receive(path: &Path, input: impl Read) -> io::Result<()> {
    let received = (|| {
        let file = File::create_new(path)?;
        let mut input = BufReader::with_capacity(CHUNK, input);
        let mut magic = vec![0; MAGIC.len()];
        input.read_exact(&mut magic)?;
        if magic != MAGIC {
            return Err(other("not a disk's stream"));
        }
        let mut size = [0; 8];
        input.read_exact(&mut size)?;
        let size = u64::from_be_bytes(size);
        file.set_len(size)?;
        let mut digest = Sha256::new();
        let mut chunk = vec![0; CHUNK];
        loop {
            let mut header = [0; 16];
            input.read_exact(&mut header)?;
            let offset = u64::from_be_bytes(header[..8].try_into().unwrap());
            let length = u64::from_be_bytes(header[8..].try_into().unwrap());
            if length == 0 {
                if offset != size {
                    return Err(other("the stream is damaged: it ends at the wrong place"));
                }
                break;
            }
            if length > CHUNK as u64 || offset.checked_add(length).is_none_or(|end| end > size) {
                return Err(other("the stream is damaged"));
            }
            let data = &mut chunk[..length as usize];
            input.read_exact(data)?;
            digest.update(header);
            digest.update(&*data);
            file.write_all_at(data, offset)?;
        }
        let mut sent = [0; 32];
        input.read_exact(&mut sent)?;
        if sent[..] != digest.finalize()[..] {
            return Err(other("the stream is damaged: its checksum doesn't match"));
        }
        file.sync_all()
    })();
    if received.is_err() {
        let _ = fs::remove_file(path);
    }
    received.map_err(|e| match e.kind() {
        io::ErrorKind::UnexpectedEof => other("the stream was cut short"),
        _ => e,
    })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::MetadataExt;

    use super::*;

    #[test]
    fn a_stream_has_what_has_data_and_is_checked_whole() {
        let dir = std::env::temp_dir().join(format!("bottle-stream-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("v");
        let file = File::create(&path).unwrap();
        file.set_len(64 << 20).unwrap();
        file.write_all_at(b"start", 0).unwrap();
        file.write_all_at(&vec![7; 3 << 20], 10 << 20).unwrap();
        file.write_all_at(b"end", (64 << 20) - 3).unwrap();
        let extents = extents(&file, 64 << 20).unwrap();
        assert!(
            extents.iter().map(|(s, e)| e - s).sum::<u64>() < 16 << 20,
            "{extents:?}"
        );
        drop(file);
        let mut stream = Vec::new();
        send(&mut File::open(&path).unwrap(), &mut stream).unwrap();
        assert!(stream.len() < 8 << 20);
        let copy = dir.join("copy");
        receive(&copy, &stream[..]).unwrap();
        assert_eq!(fs::read(&copy).unwrap(), fs::read(&path).unwrap());
        let sparse = fs::metadata(&copy).unwrap().blocks() * 512;
        assert!(sparse < 16 << 20, "{sparse}");
        let mut damaged = stream.clone();
        let at = damaged.len() - 100;
        damaged[at] ^= 1;
        let e = receive(&dir.join("other"), &damaged[..]).unwrap_err();
        assert!(e.to_string().contains("damaged"), "{e}");
        let e = receive(&dir.join("other"), &stream[..stream.len() - 10]).unwrap_err();
        assert!(e.to_string().contains("cut short"), "{e}");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2); // nothing left of either
        fs::remove_dir_all(&dir).unwrap();
    }
}
