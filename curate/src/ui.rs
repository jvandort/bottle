//! Asking the person things, when there's a person to ask.

use std::collections::{BTreeMap, BTreeSet};
use std::io::IsTerminal;

use crate::error::Result;
use crate::pick::{Row, choose};
use crate::state::{Repo, abbrev, named, short};

/// Whether there's a person here to answer a question, on a terminal a list can be drawn on.
/// Anywhere else the answer is a flag.
pub fn interactive() -> bool {
    let term = std::env::var("TERM").unwrap_or_default();
    std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
        && !term.is_empty()
        && term != "dumb"
}

/// How far the base list goes below the best guess.
const PAST_THE_GUESS: usize = 10;
/// And how far it goes at most.
const LONGEST_LIST: usize = 500;

/// Run `f` with Ctrl-C ignored, by the git it runs as well.
///
/// For the stretch after every question is answered, where refs move one at a time. Stopped half
/// way, a command leaves a state that it refuses to pick up again. Nothing in such a block waits
/// on a person, so the wait is short.
pub fn uninterrupted<T>(f: impl FnOnce() -> T) -> T {
    // SAFETY: setting a signal's disposition to SIG_IGN and back installs no handler, so nothing
    // runs in a signal context. Ignored, SIGINT stays ignored in the git this runs, as intended.
    let previous = unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) };
    let result = f();
    // SAFETY: as above, putting back what was there.
    unsafe { libc::signal(libc::SIGINT, previous) };
    result
}

/// Where this branch left the line it came from, if that can be worked out: (base, the line, its
/// tip).
///
/// The merge base nearest the branch's tip wins, so a main that's ahead of origin/main, with the
/// branch on top of it, is the guess rather than the older origin/main. On a tie the earlier
/// candidate wins: the upstream, then origin's, then the local mainlines.
///
/// Only ever a suggestion, offered as the default answer and never taken silently, since where
/// the clean line starts decides what there is to review.
pub fn default_base(repo: &Repo, head: &str) -> Option<(String, String, String)> {
    let mine = repo.objects.rev(head);
    let upstream = format!("{}@{{upstream}}", short(head));
    let mut best: Option<(u64, String, &str, String)> = None;
    let mut seen = BTreeSet::new();
    for candidate in [
        upstream.as_str(),
        "origin/HEAD",
        "origin/main",
        "origin/master",
        "main",
        "master",
    ] {
        let Some(other) = repo.objects.rev(candidate) else {
            continue;
        };
        // Several names for one commit (origin/HEAD and origin/main, say) are one candidate.
        if Some(&other) == mine.as_ref() || !seen.insert(other.clone()) {
            continue;
        }
        let found = repo.git(["merge-base", head, candidate]).run();
        if !found.ok() {
            continue;
        }
        let base = found.trimmed();
        let distance: u64 = repo
            .git(["rev-list", "--count", &format!("{base}..{head}")])
            .out_anyway()
            .parse()
            .unwrap_or(u64::MAX);
        if best.as_ref().is_none_or(|(d, ..)| distance < *d) {
            best = Some((distance, base, candidate, other));
        }
    }
    let (_, base, candidate, other) = best?;
    // The name a person would recognise, which `wip@{upstream}` isn't.
    let name = repo
        .git(["rev-parse", "--abbrev-ref", candidate])
        .out_anyway();
    let name = if name.is_empty() {
        candidate.to_string()
    } else {
        name
    };
    Some((base, name, other))
}

/// The best guess in words.
pub fn suggestion(repo: &Repo, head: &str, base: &str, via: &str, tip: &str) -> String {
    if base == tip {
        // The branch itself, so name it, since that's what you want to recognise.
        return format!("Suggested: {} ({})", named(via), abbrev(base, 8));
    }
    let behind = repo
        .git(["rev-list", "--count", &format!("{base}..{tip}")])
        .out_anyway();
    let plural = if behind == "1" { "" } else { "s" };
    format!(
        "Suggested: {}, where {} left {} ({} has {behind} commit{plural} since)",
        abbrev(base, 8),
        named(head),
        named(via),
        named(via)
    )
}

pub fn ask_for_base(repo: &Repo, head: &str, hide: &[String]) -> Result<String> {
    let guess = default_base(repo, head);
    pick_base(repo, head, guess.as_ref(), &[], &BTreeMap::new(), hide)
}

/// %D without HEAD: what a person names.
pub fn decorations(refs: &str) -> String {
    refs.split(", ")
        .map(|name| name.strip_prefix("HEAD -> ").unwrap_or(name))
        .filter(|name| !name.is_empty() && *name != "HEAD")
        .collect::<Vec<_>>()
        .join(", ")
}

/// (oid, subject, refs) down the first-parent line from `tip`, as far as a little past the guess.
/// `hide` is refs not to name commits by.
fn history(
    repo: &Repo,
    tip: &str,
    guess: Option<&str>,
    hide: &[String],
) -> Result<Vec<(String, String, String)>> {
    let mut args = vec![
        "log".to_string(),
        "--first-parent".into(),
        format!("-n{LONGEST_LIST}"),
    ];
    let hide: BTreeSet<&String> = hide.iter().collect();
    args.extend(hide.iter().map(|r| format!("--decorate-refs-exclude={r}")));
    args.push("--format=%H%x1f%s%x1f%D".into());
    args.push(tip.into());
    let out = repo.git(&args).out()?;
    let mut found = Vec::new();
    let mut past: Option<usize> = None;
    for line in out.lines() {
        let mut fields = line.split('\x1f').map(String::from);
        let oid = fields.next().unwrap_or_default();
        let subject = fields.next().unwrap_or_default();
        let refs = decorations(&fields.next().unwrap_or_default());
        let here = Some(oid.as_str()) == guess;
        found.push((oid, subject, refs));
        if here {
            past = Some(0);
        } else if let Some(n) = past.as_mut() {
            *n += 1;
            if *n >= PAST_THE_GUESS {
                break;
            }
        }
    }
    if let Some(guess) = guess
        && past.is_none()
    {
        // Reached through a merge rather than down the first parent. Still the best guess, so
        // it goes in the list, at the end.
        found.push((
            guess.to_string(),
            repo.objects.subject(guess),
            String::new(),
        ));
    }
    Ok(found)
}

/// The base from a list. `guess` is (base, the line it's on, that line's tip). `marks` labels
/// commits besides the guess, and `hide` is refs it names none of them by: the clean lines.
///
/// Not the branch's own tip, which would leave nothing to review, when there's a better guess.
/// With none (a branch with nothing of its own yet, whose upstream is where it is) the tip is as
/// good a place as any to start. `/` still takes it, as it takes anything.
pub fn pick_base(
    repo: &Repo,
    head: &str,
    guess: Option<&(String, String, String)>,
    header: &[String],
    marks: &BTreeMap<String, String>,
    hide: &[String],
) -> Result<String> {
    let best = guess.map(|(base, _, _)| base.as_str());
    let mut found = history(repo, head, best, hide)?;
    if let Some(best) = best
        && found.first().is_some_and(|(oid, _, _)| oid != best)
    {
        found.remove(0);
    }
    let mut rows = Vec::new();
    let mut cursor = 0;
    for (oid, subject, refs) in found {
        if Some(oid.as_str()) == best {
            cursor = rows.len();
        }
        let named_here = if refs.is_empty() {
            subject
        } else {
            format!("({refs}) {subject}")
        };
        let mut tags = Vec::new();
        if Some(oid.as_str()) == best {
            tags.push("best guess".to_string());
        }
        if let Some(mark) = marks.get(&oid) {
            tags.push(mark.clone());
        }
        rows.push(
            Row::new(
                vec![abbrev(&oid, 8).to_string(), named_here],
                Some(oid.clone()),
            )
            .tag(tags.join(", ")),
        );
    }
    let mut lines = header.to_vec();
    if let Some((base, via, tip)) = guess
        && !via.is_empty()
        && !tip.is_empty()
    {
        lines.push(suggestion(repo, head, base, via, tip));
    }
    lines.push(format!("Clean line for {} starts at:", named(head)));
    lines.push(String::new());

    let typed = |text: &str| match repo.objects.rev(text) {
        Some(found) => (Some(found), String::new()),
        None => (None, format!("cannot resolve {text}")),
    };
    let base = choose(
        &lines,
        rows,
        cursor,
        Some(&typed),
        "cancelled; nothing was created",
    )?;
    say!(
        "Clean line starts at {} {}",
        abbrev(&base, 8),
        repo.git(["log", "-1", "--format=%s", &base]).out()?
    );
    Ok(base)
}

#[cfg(test)]
mod tests {
    //! Ctrl-C held off while refs move one at a time.

    use super::uninterrupted;
    use std::sync::Mutex;

    /// A signal's disposition is the whole process's, so these take turns. Otherwise one could
    /// put SIGINT back to its default just as the other sent it, and end the test run.
    static SIGINT: Mutex<()> = Mutex::new(());

    /// What SIGINT does now: SIG_DFL, SIG_IGN, or a handler.
    fn disposition() -> libc::sighandler_t {
        // SAFETY: sigaction with no new action only reads the current one into `old`.
        unsafe {
            let mut old: libc::sigaction = std::mem::zeroed();
            assert_eq!(libc::sigaction(libc::SIGINT, std::ptr::null(), &mut old), 0);
            old.sa_sigaction
        }
    }

    #[test]
    fn ctrl_c_inside_is_ignored() {
        let _turn = SIGINT.lock().unwrap();
        // SAFETY: raise only sends a signal, which is ignored here.
        uninterrupted(|| unsafe { libc::raise(libc::SIGINT) });
        // Reaching here is the test. An unignored SIGINT would have ended the test run.
    }

    /// Checked by the disposition SIGINT has afterwards, not by sending one, since the default
    /// would end the test run.
    #[test]
    fn and_afterwards_it_stops_things_again() {
        let _turn = SIGINT.lock().unwrap();
        let before = disposition();
        uninterrupted(|| {
            uninterrupted(|| {});
            assert_eq!(disposition(), libc::SIG_IGN);
        });
        assert_eq!(disposition(), before);
        assert_ne!(before, libc::SIG_IGN);
    }
}
