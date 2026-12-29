//! A file or a directory copied into, out of, or between machines, as cp -r would: into where it's
//! going if that's a directory, else as it. One side at least is in a machine, or a stream, and a
//! machine must be running, as this starts none. It's a tar, packed by tar on one side and unpacked by
//! it on the other, by way of this machine.
//!
//! In a machine, it's its tar's, as the machine's user there. Here, it's unpacked by this machine's
//! tar, which keeps it to where it's unpacked. Either way it's unpacked beside where it's going
//! first, so nothing is there until all of it is: a copy that fails leaves that as it was.

use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::channel;
use std::thread::{self, JoinHandle};

use crate::machine;

/// In a machine, whatever $1 names, as a tar of it alone: its last name, and what's under it.
const PACK: &str = r#"p=$(realpath -e -- "$1") && exec tar -C "$(dirname -- "$p")" -cf - -- "$(basename -- "$p")""#;

/// In a machine, the tar on stdin, of one thing, as cp -r would put it: into $1 if it's a
/// directory, else as $1; unpacked beside it first. Says where it went, absolute. A signal (the agent's
/// SIGHUP, when a copy is interrupted here) exits, so what's unpacked beside it is removed: sh alone
/// would end without its EXIT trap.
const UNPACK: &str = r#"umask 022
trap 'exit 1' HUP INT TERM
d=$1
if [ -d "$d" ]; then into=$d; else into=$(dirname -- "$d"); fi
s=$(mktemp -d -- "$into/.bottle-cp-XXXXXX") || exit 1
trap 'rm -rf -- "$s"' EXIT
tar -xf - -C "$s" --no-same-owner || exit 1
n=$(ls -A -- "$s")
if [ -z "$n" ] || [ "$(printf '%s\n' "$n" | wc -l)" -ne 1 ]; then echo "it sent nothing" >&2; exit 1; fi
if [ -d "$d" ]; then t=${d%/}/$n; else t=$d; fi
if [ -d "$t" ] && [ ! -L "$t" ]; then echo "$t is a directory already: copy into it, or somewhere new" >&2; exit 1; fi
if [ -d "$s/$n" ] && [ ! -L "$s/$n" ] && { [ -e "$t" ] || [ -L "$t" ]; }; then
  echo "$t exists, and what's copied is a directory" >&2; exit 1
fi
mv -fT -- "$s/$n" "$t" || exit 1
case $t in /*) ;; *) t=$PWD/${t#./} ;; esac
printf '%s\n' "$t"
"#;

/// One side of a copy.
#[derive(Debug, PartialEq)]
pub enum Side {
    /// A path here.
    Here(PathBuf),
    /// A path in a machine, by its name. A relative one is from its workdir.
    In(String, String),
    /// A tar, as another machine's copy makes or takes it.
    Stream,
}

/// As `cp` is given it.
impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Side::Here(path) => write!(f, "{}", path.display()),
            Side::In(machine, path) => write!(f, "{machine}:{path}"),
            Side::Stream => write!(f, "-"),
        }
    }
}

fn other(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

/// What packing or unpacking in a machine came to: whether it did it, and what it said.
struct Ran {
    done: bool,
    said: String,
}

/// What packs the tar a copy is: this machine's tar, or a machine's, run on a thread that writes it
/// to a pipe; or whoever sends the stream.
enum Packing {
    Here(Child),
    In(JoinHandle<Ran>),
    Stream,
}

impl Packing {
    /// Whether it packed what it was asked, and what it said: for a stream, that's for whoever sends it.
    fn finish(self) -> io::Result<(bool, String)> {
        match self {
            Packing::Here(tar) => {
                let out = tar.wait_with_output()?;
                let said = String::from_utf8_lossy(&out.stderr).trim().to_string();
                Ok((out.status.success(), said))
            }
            Packing::In(packing) => {
                let ran = packing.join().unwrap();
                Ok((ran.done, ran.said))
            }
            Packing::Stream => Ok((true, String::new())),
        }
    }
}

/// Copies `src` to `dst`: where it went, as `cp` is given it, or "" for a stream. A stream is read from
/// `input`, or written to `output`.
pub fn copy(
    src: &Side,
    dst: &Side,
    input: impl Read + Send + 'static,
    output: &mut impl Write,
) -> io::Result<String> {
    match (src, dst) {
        (Side::Here(_), Side::Here(_)) => {
            return Err(other(
                "cp copies into or out of a machine: name one, MACHINE:PATH",
            ));
        }
        (Side::Stream, Side::Stream) => return Err(other("cp copies one tar, not to another")),
        (Side::In(_, path), _) if path.trim_end_matches('/').is_empty() => {
            return Err(other("cp copies a file or a directory, not /"));
        }
        _ => {}
    }
    // Before anything's packed.
    for side in [src, dst] {
        if let Side::In(name, _) = side
            && !machine::is_running(name)
        {
            return Err(other(format!("{name} isn't running")));
        }
    }
    let (mut reader, packing): (Box<dyn Read + Send>, Packing) = match src {
        Side::Here(from) => {
            let mut tar = pack_here(from)?;
            (Box::new(tar.stdout.take().unwrap()), Packing::Here(tar))
        }
        Side::In(machine, from) => {
            let (reader, mut writer) = io::pipe()?;
            let (machine, from) = (machine.clone(), from.clone());
            // The pipe's end is dropped as this ends, which is the tar's end.
            let packing =
                thread::spawn(move || in_machine(&machine, PACK, &from, io::empty(), &mut writer));
            (Box::new(reader), Packing::In(packing))
        }
        Side::Stream => (Box::new(input), Packing::Stream),
    };
    match dst {
        Side::In(machine, to) => {
            let mut out = Vec::new();
            let unpacked = in_machine(machine, UNPACK, to, reader, &mut out);
            let (sent, sent_said) = packing.finish()?;
            // What sent it says why first, but for this machine's tar, which ends when what it
            // sends to does.
            let first = matches!(src, Side::Here(_));
            if !sent && !first {
                return Err(other(format!(
                    "couldn't copy {src}: {}",
                    or(&sent_said, "it sent nothing")
                )));
            }
            if !unpacked.done {
                return Err(other(format!(
                    "couldn't copy {src} to {dst}: {}",
                    or(&unpacked.said, "it failed")
                )));
            }
            if !sent {
                return Err(other(format!(
                    "couldn't copy {src}: {}",
                    or(&sent_said, "tar failed")
                )));
            }
            Ok(format!(
                "{machine}:{}",
                String::from_utf8_lossy(&out).trim()
            ))
        }
        Side::Here(to) => {
            let unpacked = unpack_here(&mut reader, to, src);
            drop(reader);
            let (sent, said) = packing.finish()?;
            match unpacked {
                Ok(target) if sent => Ok(target),
                Err(e) if sent => Err(e),
                _ => Err(other(format!(
                    "couldn't copy {src}: {}",
                    or(&said, "it sent nothing")
                ))),
            }
        }
        Side::Stream => {
            io::copy(&mut reader, output)?;
            drop(reader);
            let (sent, said) = packing.finish()?;
            if !sent {
                return Err(other(format!(
                    "couldn't copy {src}: {}",
                    or(&said, "it sent nothing")
                )));
            }
            Ok(String::new())
        }
    }
}

/// This machine's tar of `from`, a file or a directory here: its last name, and what's under it.
fn pack_here(from: &Path) -> io::Result<Child> {
    if fs::symlink_metadata(from).is_err() {
        return Err(other(format!(
            "couldn't copy {}: there's no such file or directory",
            from.display()
        )));
    }
    // Its last name, and where it is: what `..` or `.` name, if it's that.
    let (parent, base) = match from.file_name() {
        Some(name) => (
            from.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map_or_else(|| PathBuf::from("."), Path::to_path_buf),
            PathBuf::from(name),
        ),
        None => {
            let resolved = fs::canonicalize(from)?;
            match (resolved.parent(), resolved.file_name()) {
                (Some(parent), Some(name)) => (parent.to_path_buf(), PathBuf::from(name)),
                _ => return Err(other("cp copies a file or a directory, not /")),
            }
        }
    };
    crate::packing_tar()
        .arg("-C")
        .arg(&parent)
        .args(["-cf", "-", "--"])
        .arg(&base)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
}

/// The tar `reader` reads, of one thing, unpacked here as cp -r would put it: into `to` if it's a
/// directory, else as `to`; beside it first. Where it went.
fn unpack_here(reader: &mut dyn Read, to: &Path, src: &Side) -> io::Result<String> {
    let into = to.is_dir();
    let beside = if into {
        to.to_path_buf()
    } else {
        to.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| ".".into())
    };
    let scratch = Scratch::new(&beside)?;
    let mut unpack = Command::new("tar")
        .arg("-xf")
        .arg("-")
        .arg("-C")
        .arg(&scratch.0)
        .arg("--no-same-owner")
        .stdin(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    match io::copy(reader, unpack.stdin.as_mut().unwrap()) {
        // tar here ends at the archive's end, before its padding: what's left is drained.
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {
            io::copy(reader, &mut io::sink())?;
        }
        result => {
            result?;
        }
    }
    drop(unpack.stdin.take());
    let unpacked = unpack.wait()?.success();
    let names: Vec<_> = fs::read_dir(&scratch.0)?.collect::<Result<_, _>>()?;
    if !unpacked || names.len() != 1 {
        return Err(other(format!("couldn't copy {src}: it sent nothing")));
    }
    let copied = names[0].path();
    let target = if into {
        to.join(names[0].file_name())
    } else {
        to.to_path_buf()
    };
    let is_dir = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    if is_dir(&target) {
        return Err(other(format!(
            "{} is a directory already: copy into it, or somewhere new",
            target.display()
        )));
    }
    if is_dir(&copied) && fs::symlink_metadata(&target).is_ok() {
        return Err(other(format!(
            "{} exists, and {src} is a directory",
            target.display()
        )));
    }
    fs::rename(&copied, &target)?;
    Ok(target.display().to_string())
}

/// `script` run in machine `name`, as its user and in its workdir, with `path` as its $1, `stdin`,
/// and its stdout to `stdout`.
fn in_machine(
    name: &str,
    script: &str,
    path: &str,
    stdin: impl Read + Send + 'static,
    stdout: &mut impl Write,
) -> Ran {
    let argv = ["sh", "-c", script, "sh", path].map(String::from).into();
    let (mut said, (_, controls)) = (Vec::new(), channel());
    let ran = machine::as_its_user(name, argv)
        .and_then(|start| machine::run(name, start, stdin, stdout, &mut said, controls));
    let mut said = String::from_utf8_lossy(&said).trim().to_string();
    if let Err(e) = &ran {
        said = format!("{said}\n{e}").trim().to_string();
    }
    Ran {
        done: matches!(ran, Ok(0)),
        said,
    }
}

fn or<'a>(said: &'a str, otherwise: &'a str) -> &'a str {
    if said.is_empty() { otherwise } else { said }
}

/// A directory of its own beside where a copy's going, removed with what's left in it.
struct Scratch(PathBuf);

impl Scratch {
    fn new(beside: &Path) -> io::Result<Scratch> {
        let mut bytes = [0u8; 6];
        fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        let tag: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let dir = beside.join(format!(".bottle-cp-{tag}"));
        fs::create_dir(&dir).map_err(|e| other(format!("{}: {e}", dir.display())))?;
        Ok(Scratch(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
