//! What a thread claims to work on: links to issues, pull requests, and the like, which its agent
//! claims, and which another's is told of (within). Two threads may claim the same
//! one. An agent's word goes to another's here, so it's a link and nothing else.
//!
//! They're the thread's own: `claims.json` in its directory, beside its record, so renaming the
//! thread moves them too. The thread's lock isn't taken, as a snapshot can hold it a while.

use std::sync::Mutex;

use fluent_uri::Uri;

use crate::zones::Zone;

use super::{Thread, directory, of_bottle};

const FILE: &str = "claims.json";

/// How long a link can be, and how many a thread can claim.
const LONGEST: usize = 512;
const MOST: usize = 64;

/// Held as claims change: only bottle serve changes them.
static CHANGING: Mutex<()> = Mutex::new(());

/// Why a claim wasn't changed.
#[derive(Debug)]
pub enum Refused {
    /// What's asked can't be done, and why.
    Asked(String),
    Failed(String),
}

/// What the thread claims, oldest first.
pub fn claims(zone: &Zone, thread: &Thread) -> Result<Vec<String>, String> {
    let path = directory(zone, &thread.name).join(FILE);
    match crate::store::read_json(&path)? {
        Some(claims) => {
            serde_json::from_value(claims).map_err(|e| format!("{}: {e}", path.display()))
        }
        None => Ok(Vec::new()),
    }
}

/// The thread whose bottle is `bottle` claims `link`, if it doesn't already: what it now claims.
pub fn claim(bottle: &str, link: &str) -> Result<Vec<String>, Refused> {
    check(link).map_err(Refused::Asked)?;
    change(bottle, |claims| {
        if claims.iter().any(|c| c == link) {
            return Ok(());
        }
        if claims.len() >= MOST {
            return Err(format!("a thread can claim {MOST} links at most"));
        }
        claims.push(link.into());
        Ok(())
    })
}

/// The thread whose bottle is `bottle` no longer claims `link`: what it still does.
pub fn unclaim(bottle: &str, link: &str) -> Result<Vec<String>, Refused> {
    change(bottle, |claims| {
        let had = claims.len();
        claims.retain(|c| c != link);
        if claims.len() == had {
            return Err(match claims.as_slice() {
                [] => "this thread claims nothing".into(),
                claims => format!(
                    "this thread doesn't claim that; it claims {}",
                    claims.join(" ")
                ),
            });
        }
        Ok(())
    })
}

fn change(
    bottle: &str,
    how: impl FnOnce(&mut Vec<String>) -> Result<(), String>,
) -> Result<Vec<String>, Refused> {
    let _held = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
    let (zone, thread) =
        of_bottle(bottle).ok_or_else(|| Refused::Asked("this bottle isn't a thread's".into()))?;
    let before = claims(&zone, &thread).map_err(Refused::Failed)?;
    let mut after = before.clone();
    how(&mut after).map_err(Refused::Asked)?;
    if after != before {
        crate::store::write_json(&directory(&zone, &thread.name).join(FILE), &after)
            .map_err(Refused::Failed)?;
    }
    Ok(after)
}

/// Why `link` can't be claimed, if it can't.
fn check(link: &str) -> Result<(), String> {
    if link.len() > LONGEST {
        return Err(format!("a link can be {LONGEST} characters at most"));
    }
    let uri = Uri::parse(link).map_err(|e| format!("that isn't a link: {e}"))?;
    if !["http", "https"].contains(&uri.scheme().as_str().to_ascii_lowercase().as_str()) {
        return Err("a link has to be http or https".into());
    }
    let Some(host) = uri.authority().filter(|a| !a.host().is_empty()) else {
        return Err("a link has to have a host".into());
    };
    if host.userinfo().is_some() {
        return Err("a link can't have a login in it".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_is_a_web_address_and_nothing_else() {
        for link in [
            "https://github.com/gradle/gradle/pull/1234",
            "https://github.com/gradle/gradle/pull/1234/files?w=1#diff-1a",
            "https://youtrack.jetbrains.com/issue/KT-89898",
            "https://bugzilla.mozilla.org/show_bug.cgi?id=1234",
            "http://tracker:8080/42",
            "http://[::1]/42",
        ] {
            assert_eq!(check(link), Ok(()), "{link}");
        }
        for link in [
            "",
            "KT-89898",
            "gradle/gradle#1234",
            "working on https://github.com/gradle/gradle/pull/1234",
            "https://github.com/gradle/gradle/pull/1234 nearly done",
            "https://github.com/gradle/gradle/pull/1234\n",
            "https://github.com/<b>",
            "https://github.com/%zz",
            "https://",
            "https:///pull/1234",
            "https:github.com",
            "ftp://github.com/a",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://me:secret@github.com/a",
            "https://github.com@evil.example/a",
        ] {
            assert!(check(link).is_err(), "{link}");
        }
        let long = |n: usize| format!("https://a/{}", "b".repeat(n - "https://a/".len()));
        assert_eq!(check(&long(LONGEST)), Ok(()));
        assert!(check(&long(LONGEST + 1)).is_err());
    }
}
