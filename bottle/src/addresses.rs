//! The addresses messages to a bottle's agent are from, which say who may write to whom, without a
//! table, and the command that hands one a message (send).
//!
//! An address is `<name>~<signature>` (names can't hold a `~`). It's issued to one bottle, the holder,
//! for reaching another, the target: its signature is an HMAC, under a key that never leaves the
//! controller (messages.key in bottle's home), of both their names. Deleting the key revokes every
//! address at once.
//!
//! An address can also be bottle's own, for answering what bottle asks: SNAPSHOT's. What bottles send
//! to one is serve/messages's to take.

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;

use sha2::{Digest, Sha256};

const MARK: char = '~';
const KEY_BYTES: usize = 32;
/// 26 base32 characters: 130 bits of the HMAC, well past guessing.
const SIGNATURE_CHARS: usize = 26;
const BOTTLE_EVENT: &str = "/usr/local/bin/bottle-event";
/// The address a bottle is asked to get ready for a snapshot from, and answers.
pub const SNAPSHOT: &str = "snapshot";
/// What send's command exits when no session took the message in time (EX_TEMPFAIL).
pub const NOT_TAKEN: i32 = 75;

/// The command that, run in a bottle, hands its agent's session the message on its stdin, as from the
/// address `from`: it waits until a session takes it, for `timeout` seconds at most.
pub fn send(from: &str, timeout: u64) -> Vec<String> {
    [BOTTLE_EVENT, "send", "-t", &timeout.to_string(), "-f", from]
        .map(String::from)
        .to_vec()
}

/// The key, made the first time it's needed; only its owner can read it.
fn key() -> std::io::Result<Vec<u8>> {
    key_at(&crate::home().join("messages.key"))
}

fn key_at(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    if let Ok(key) = fs::read(path) {
        return Ok(key);
    }
    fs::create_dir_all(path.parent().unwrap())?;
    let mut fresh = [0u8; KEY_BYTES];
    fs::File::open("/dev/urandom")?.read_exact(&mut fresh)?;
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(mut file) => file.write_all(&fresh)?,
        // Made by someone else since.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    fs::read(path)
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let pad = |byte: u8| block.map(|b| b ^ byte);
    let inner = Sha256::new()
        .chain_update(pad(0x36))
        .chain_update(message)
        .finalize();
    Sha256::new()
        .chain_update(pad(0x5c))
        .chain_update(inner)
        .finalize()
        .into()
}

/// RFC 4648 base32, lowercase, unpadded.
fn base32(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let (mut out, mut buffer, mut bits) = (String::new(), 0u32, 0);
    for &b in bytes {
        buffer = (buffer << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            out.push(ALPHABET[((buffer >> (bits - 5)) & 31) as usize] as char);
            bits -= 5;
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    out
}

fn signature(key: &[u8], target: &str, holder: &str) -> String {
    let digest = hmac_sha256(key, format!("{target}\0{holder}").as_bytes());
    base32(&digest)[..SIGNATURE_CHARS].to_string()
}

/// Whether `to` is an address, not a bottle's name.
pub fn is_one(to: &str) -> bool {
    to.contains(MARK)
}

/// The address by which `holder` reaches `target`.
pub fn address(target: &str, holder: &str) -> std::io::Result<String> {
    Ok(format!(
        "{target}{MARK}{}",
        signature(&key()?, target, holder)
    ))
}

/// The bottle `to` reaches, when `holder` sends to it; None if it isn't an address issued to
/// `holder`.
pub fn target(to: &str, holder: &str) -> Option<String> {
    target_by(&key().ok()?, to, holder)
}

fn target_by(key: &[u8], to: &str, holder: &str) -> Option<String> {
    let (name, given) = to.rsplit_once(MARK)?;
    let expected = signature(key, name, holder);
    // In constant time: a signature's prefix right says nothing.
    let same = given.len() == expected.len()
        && given
            .bytes()
            .zip(expected.bytes())
            .fold(0, |d, (a, b)| d | (a ^ b))
            == 0;
    (!name.is_empty() && same).then(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_and_base32_as_their_rfcs_have_them() {
        // RFC 4231's test case 2.
        let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        let hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert_eq!(base32(b"foobar"), "mzxw6ytboi");
    }

    #[test]
    fn an_address_reaches_its_target_from_its_holder_alone() {
        let key = b"k";
        let address = format!("broker{MARK}{}", signature(key, "broker", "foo"));
        assert_eq!(target_by(key, &address, "foo").as_deref(), Some("broker"));
        assert_eq!(target_by(key, &address, "bar"), None);
        assert_eq!(target_by(b"another key", &address, "foo"), None);
        let signature = address.rsplit_once(MARK).unwrap().1;
        assert_eq!(
            target_by(key, &format!("other{MARK}{signature}"), "foo"),
            None
        );
        assert_eq!(target_by(key, &format!("{MARK}{signature}"), "foo"), None);
        let mut changed = address.clone();
        let last = changed.pop().unwrap();
        changed.push(if last == 'a' { 'b' } else { 'a' });
        assert_eq!(target_by(key, &changed, "foo"), None);
        assert_eq!(target_by(key, "broker", "foo"), None);
    }

    #[test]
    fn the_key_is_made_once_and_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("msgkey-{}", std::process::id()));
        let path = dir.join("messages.key");
        let key = key_at(&path).unwrap();
        assert_eq!(key.len(), KEY_BYTES);
        assert_eq!(key_at(&path).unwrap(), key);
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        fs::remove_dir_all(dir).unwrap();
    }
}
