//! curl, as bottle asks apt repositories by it (updates.rs): what's at https://host/path is the
//! file host/path in $FAKE_APT, its ETag by its content, and 304 for one that has it. Without
//! $FAKE_APT, every suite is there and has nothing. Each URL asked for goes in $FAKE_APT's
//! `asked`, with what was answered.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

pub fn main(args: Vec<String>) -> ExitCode {
    let after = |option: &str| {
        let at = args.iter().position(|a| a == option)?;
        args.get(at + 1).cloned()
    };
    let url = args.last().unwrap();
    let path = url.split_once("://").unwrap().1;
    let repositories = std::env::var_os("FAKE_APT").map(PathBuf::from);
    let body = match &repositories {
        None => Some(vec![]),
        Some(dir) => fs::read(dir.join(path)).ok(),
    };
    let etag = body.as_ref().map(|b| {
        let sum = b.iter().fold(7u64, |sum, byte| {
            sum.wrapping_mul(31).wrapping_add(u64::from(*byte))
        });
        format!("\"{sum:x}\"")
    });
    let status = match &etag {
        None => 404,
        Some(e) if after("--header") == Some(format!("If-None-Match: {e}")) => 304,
        Some(_) => 200,
    };
    if let Some(dir) = &repositories {
        let mut asked = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("asked"))
            .unwrap();
        asked
            .write_all(format!("{status} {url}\n").as_bytes())
            .unwrap();
    }
    let etag = etag.map_or(String::new(), |e| format!("etag: {e}\r\n"));
    fs::write(
        after("--dump-header").unwrap(),
        format!("HTTP/2 {status} \r\n{etag}\r\n"),
    )
    .unwrap();
    match status {
        200 => std::io::stdout().write_all(&body.unwrap()).unwrap(),
        404 => {
            eprintln!("curl: (22) The requested URL returned error: 404");
            return ExitCode::from(22);
        }
        _ => {}
    }
    ExitCode::SUCCESS
}
