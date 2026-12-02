//! Beginning a review: choosing the base, and naming the clean line.

use std::io::Read;

use crate::branches::{fetch, local_for, switch_to, to_review};
use crate::carry::{Carried, carry, choose_base, find, report};
use crate::error::{Refused, Result};
use crate::gitcmd::{Git, Objects, git};
use crate::hooks::install;
use crate::pick::choose;
use crate::state::{
    CLEAN_PREFIX, Repo, STATE_VERSION, Session, abbrev, encode, named, short, write,
};
use crate::ui::{ask_for_base, interactive, uninterrupted};

/// A branch that can't coexist with `name`, because refs are paths.
///
/// refs/heads/curate and refs/heads/curate/anything can't both exist, since one is a file where
/// the other needs a directory. So a branch called exactly `curate` rules out the whole namespace,
/// and it's worth saying that rather than relaying git's "cannot lock ref".
pub fn branch_conflict(name: &str, objects: &Objects) -> Option<String> {
    let parts: Vec<&str> = name.split('/').collect();
    for i in 1..parts.len() {
        let prefix = parts[..i].join("/");
        if objects.rev(&format!("refs/heads/{prefix}")).is_some() {
            return Some(prefix);
        }
    }
    let under = Git::new([
        "for-each-ref",
        "--count=1",
        "--format=%(refname:short)",
        &format!("refs/heads/{name}/"),
    ])
    .run()
    .trimmed();
    (!under.is_empty()).then_some(under)
}

pub fn start(repo: &Repo, args: &[String]) -> Result<i32> {
    if repo.session().is_some() && repo.mode() == "review" && repo.consistent() {
        return Err(Refused(
            "finish the current review first: `curate write`".into(),
        ));
    }
    if args.is_empty() && interactive() {
        return start_chosen(repo);
    }

    let (mut base_arg, mut clean_arg, mut copy_arg) = (None, None, None);
    let mut rest = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--from" => {
                i += 1;
                base_arg = args.get(i).cloned();
            }
            "--clean" => {
                i += 1;
                clean_arg = args.get(i).cloned();
            }
            "--copy" => {
                i += 1;
                copy_arg = args.get(i).cloned();
                if copy_arg.is_none() {
                    return Err(Refused(
                        "--copy needs the review to copy: its branch".into(),
                    ));
                }
            }
            other => rest.push(other.to_string()),
        }
        i += 1;
    }
    if let Some(extra) = rest.first() {
        return Err(Refused(format!("unexpected argument: {extra}")));
    }

    let head = repo.head();
    if head.is_empty() {
        return Err(Refused(
            "HEAD is detached. The working line has to be a branch.".into(),
        ));
    }
    let source = copy_arg.map(|name| find(repo, &name)).transpose()?;
    let beginning = prepare(
        repo,
        &head,
        base_arg.as_deref().filter(|b| !b.is_empty()),
        clean_arg.as_deref(),
        source,
    )?;
    begin(repo, beginning, false)?;
    Ok(0)
}

/// Ask which branch to review, out of everything there is, then begin.
///
/// The branch you're on is the one offered, but it isn't taken silently. `curate read` on a
/// branch that merely happens to be checked out is as likely to be a mistake as a decision.
/// Fetching first, because the branch worth reviewing is often the one somebody just pushed.
fn start_chosen(repo: &Repo) -> Result<i32> {
    fetch(None);
    let rows = to_review(repo);
    if rows.is_empty() {
        return Err(Refused("no branches to review".into()));
    }
    let head = repo.head();
    let cursor = rows
        .iter()
        .position(|r| r.value.as_deref() == Some(head.as_str()))
        .unwrap_or(0);
    let header = ["Review which branch?".to_string(), String::new()];
    let chosen = choose(
        &header,
        rows,
        cursor,
        None,
        "cancelled; nothing was created",
    )?;
    let (local, tip) = local_for(&chosen, &repo.objects, None)?;

    if local != head && repo.sessions().iter().any(|s| s.working == local) {
        // Nothing to start, but somewhere to go: this is how you get back to it.
        switch_to(&local, &chosen, &tip, &repo.objects)?;
        repo.recover()?;
        say!(
            "curate: {} has a review already; switched to it.",
            named(&local)
        );
        return Ok(0);
    }

    // Every question before anything moves, so cancelling the base leaves you where you were,
    // and so does anything prepare refuses.
    clean_line_for(repo, &local, None)?;
    let base = ask_for_base(&tip, &repo.objects, &repo.clean_lines())?;
    let beginning = prepare(repo, &local, Some(&base), None, None)?;
    uninterrupted(|| -> Result<()> {
        if local != head {
            switch_to(&local, &chosen, &tip, &repo.objects)?;
        }
        begin(repo, beginning, false)
    })?;
    Ok(0)
}

/// A review that can begin: every check passed, and nothing written but objects, so refusing here
/// or anywhere before leaves nothing behind.
pub struct Beginning {
    pub session: Session,
    /// refs/heads/<name>
    pub working: String,
    pub base: String,
    pub source: Option<Session>,
    pub carried: Carried,
}

impl Beginning {
    pub fn clean_name(&self) -> &str {
        short(&self.session.clean)
    }
}

/// The name a new review's clean line gets, refused if it can't. Checked before any question, so
/// nobody answers one for nothing.
pub fn clean_line_for(repo: &Repo, working: &str, clean_arg: Option<&str>) -> Result<String> {
    let working_name = short(working);
    if repo
        .objects
        .rev(&format!("refs/heads/{CLEAN_PREFIX}"))
        .is_some()
    {
        // Refs are paths, so this branch rules out the whole namespace. Curate could dodge it
        // with a different name, but then the rule people have to remember stops being one rule.
        return Err(Refused(format!(
            "there is a branch named `{CLEAN_PREFIX}`, and curate keeps every clean line under \
             `{CLEAN_PREFIX}/`. Refs are paths, so the two cannot coexist -- if you use curate, you \
             cannot have a branch with that name.\nRename it: `git branch -m {CLEAN_PREFIX} <something-else>`."
        )));
    }

    let clean_name = match clean_arg.filter(|c| !c.is_empty()) {
        Some(clean) => clean.to_string(),
        None => format!("{CLEAN_PREFIX}/{working_name}"),
    };
    if let Some(blocker) = branch_conflict(&clean_name, &repo.objects) {
        return Err(Refused(format!(
            "'{clean_name}' collides with the branch '{blocker}': refs are paths, so git cannot have both"
        )));
    }

    if Session::new(repo, &encode(&clean_name)).exists() {
        return Err(Refused(format!(
            "a review of '{clean_name}' already exists. `curate status`, or `curate drop {clean_name}`."
        )));
    }
    let clean = repo.objects.rev(&format!("refs/heads/{clean_name}"));
    if clean.is_some() && !clean_name.starts_with(&format!("{CLEAN_PREFIX}/")) {
        return Err(Refused(format!("branch {clean_name} already exists")));
    }
    if let Some(clean) = clean {
        // In curate's namespace, and no review has it, or the check above would have said so:
        // what's left of one whose record is gone.
        let what = match repo.objects.rev(working) {
            None => String::new(),
            Some(mine)
                if Git::new(["rev-list", "-n1", &clean, "--not", &mine])
                    .out_anyway()
                    .is_empty() =>
            {
                format!(", with nothing {} doesn't have", named(working))
            }
            Some(_) => format!(", with commits of its own: `git log {working_name}..{clean_name}`"),
        };
        return Err(Refused(format!(
            "branch {clean_name} already exists, but no review has it: it's left over from one whose \
             record is gone{what}. If you don't need it, `git branch -D {clean_name}`, and start again."
        )));
    }

    Ok(clean_name)
}

/// Everything `start` checks and works out, for a working line that needn't be checked out, nor
/// exist yet, when `transfer` is about to make it.
pub fn prepare(
    repo: &Repo,
    working: &str,
    base_arg: Option<&str>,
    clean_arg: Option<&str>,
    source: Option<Session>,
) -> Result<Beginning> {
    let clean_name = clean_line_for(repo, working, clean_arg)?;
    let mut session = Session::new(repo, &encode(&clean_name));

    if source.as_ref().is_some_and(|s| s.working == working) {
        return Err(Refused(format!(
            "that is the review of {}, the branch you are on",
            named(working)
        )));
    }

    let base = if let Some(base_arg) = base_arg {
        repo.objects
            .rev(base_arg)
            .ok_or_else(|| Refused(format!("cannot resolve {base_arg}")))?
    } else if let Some(source) = &source {
        choose_base(repo, source, working, None)?
    } else if interactive() {
        // Asking beats guessing: --from is the one argument that decides what the review
        // contains, so a person present gets to see and confirm it.
        ask_for_base(working, &repo.objects, &repo.clean_lines())?
    } else {
        // And with nobody to ask, the flag, as every command takes one. A guess nobody saw is a
        // review of the wrong commits.
        return Err(Refused(
            "where does the clean line start? `curate start --from <base>`".into(),
        ));
    };

    // Copying writes objects and no refs, so a copy that's refused part way leaves nothing
    // behind, exactly like a start that is.
    let carried = match &source {
        Some(source) => carry(repo, source, &base)?,
        None => Carried::new(
            base.clone(),
            git(["rev-parse", &format!("{base}^{{tree}}")])?,
        ),
    };
    session.clean = format!("refs/heads/{clean_name}");
    session.working = working.into();
    Ok(Beginning {
        session,
        working: working.into(),
        base,
        source,
        carried,
    })
}

/// A random version 4 UUID, as 32 hex digits: what Python's uuid4().hex gives.
fn new_id() -> Result<String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Write what `prepare` worked out: the clean line, and the review. `opening` means the caller
/// goes on to open it in read mode, so says so itself.
pub fn begin(repo: &Repo, b: Beginning, opening: bool) -> Result<()> {
    let Beginning {
        mut session,
        working,
        base,
        source,
        carried,
    } = b;
    let clean_name = short(&session.clean).to_string();
    uninterrupted(|| -> Result<()> {
        git(["branch", &clean_name, &carried.tip])?;
        // Before any other state exists.
        write(&repo.state.join("version"), &STATE_VERSION.to_string())?;
        session.id = new_id()?;
        write(&session.dir.join("id"), &session.id)?;
        write(&session.dir.join("clean"), &session.clean)?;
        write(&session.dir.join("working"), &working)?;
        write(&session.dir.join("base"), &base)?;
        if let Some(source) = &source {
            write(&session.dir.join("copied-from"), &source.id)?;
        }

        let index = session.index("review");
        repo.index_of(&carried.approved, &index)?;
        // Non-zero means work to review.
        Git::new(["update-index", "--refresh"]).index(&index).run();
        repo.set_state("write", &session)?;
        session.record(repo, "write")
    })?;
    install(repo, false)?;

    let working_name = short(&working);
    if let Some(source) = &source {
        report(source, &carried);
    }
    say!(
        "curate: clean line '{clean_name}' at {}, working line '{working_name}'.",
        abbrev(&carried.tip, 8)
    );
    if !opening {
        say!("        `curate read` to start reading; `curate write` to go back.");
    }
    match &source {
        Some(source) => {
            say!("        Wrong base? `curate drop {working_name}` undoes the copy.");
            say!(
                "        The review of {} is untouched, and ends when this one is integrated.",
                named(&source.working)
            );
        }
        None => say!(
            "        Wrong base? `curate drop {working_name}` undoes all of this, while nothing is approved."
        ),
    }
    Ok(())
}
