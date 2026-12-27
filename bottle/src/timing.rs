//! Where a command's time went, in bottle.log, when it was slow.
//!
//! Every process bottle runs through git.rs, the engine, or bottle-runner is timed. A command, or a
//! menu's view, that took longer than BOTTLE_SLOW seconds (default 0.2) is recorded under "timing"
//! with how long it took and how much of that was its processes, then each process, with when it
//! started and how long it took. Processes run at once each count, so theirs can add up to more
//! than the whole. Steps of bottle's own are listed too, in parentheses, each over the processes
//! it ran, and those of a script that ran in a bottle, as it timed them (inside). Time in neither is bottle's own, or a process run some other way. Time spent
//! waiting for you to answer isn't counted at all.
//!
//! Always on, like curate's, because the slow ones are the ones you didn't expect. A fast command
//! writes nothing.

use std::sync::Mutex;
use std::time::Instant;

struct Timing {
    /// Since when what's timed is reported: the process's start, then the last report.
    since: Instant,
    /// The command, as asked for.
    asked: String,
    /// What was timed, its times since `since`.
    calls: Vec<Call>,
    /// How long of it was spent waiting for you.
    waited: f64,
}

/// A process that ran, or a step of bottle's own.
struct Call {
    at: f64,
    took: f64,
    /// Its command line, or the step's name.
    what: String,
    /// Whether it's a step: over processes, so not one to count.
    step: bool,
}

static TIMING: Mutex<Option<Timing>> = Mutex::new(None);

/// Past this many, a command's processes aren't listed one by one, only counted.
const LISTED: usize = 2000;

/// `f` of what's being timed; nothing, if timing never started.
fn with<T>(f: impl FnOnce(&mut Timing) -> T) -> Option<T> {
    let mut timing = TIMING.lock().unwrap_or_else(|p| p.into_inner());
    timing.as_mut().map(f)
}

/// Time this command, `asked`, from now on. Not `serve`, or a runner's: they run for days, and a log of
/// every process they ran would only grow.
pub fn start(asked: &str) {
    *TIMING.lock().unwrap_or_else(|p| p.into_inner()) = Some(Timing {
        since: Instant::now(),
        asked: asked.into(),
        calls: Vec::new(),
        waited: 0.0,
    });
}

std::thread_local! {
    /// Whether this thread's processes go untimed.
    static UNTIMED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `f`, its processes not timed: work in the background, which nothing waits on.
pub fn untimed<T>(f: impl FnOnce() -> T) -> T {
    UNTIMED.with(|u| u.set(true));
    let result = f();
    UNTIMED.with(|u| u.set(false));
    result
}

/// `f`, a process `argv` names, timed.
pub fn timed<T>(argv: impl FnOnce() -> String, f: impl FnOnce() -> T) -> T {
    call(argv, false, f)
}

fn call<T>(what: impl FnOnce() -> String, step: bool, f: impl FnOnce() -> T) -> T {
    if UNTIMED.with(|u| u.get()) {
        return f();
    }
    let start = Instant::now();
    let result = f();
    let took = start.elapsed().as_secs_f64();
    let what = what();
    with(|t| {
        let at = start.saturating_duration_since(t.since).as_secs_f64();
        if t.calls.len() < LISTED {
            t.calls.push(Call {
                at,
                took,
                what,
                step,
            });
        }
    });
    result
}

/// `f`, waiting for you to answer: not counted.
pub fn waiting<T>(f: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = f();
    let took = start.elapsed().as_secs_f64();
    with(|t| t.waited += took);
    result
}

/// Past this many characters, a command line is cut short: a script given whole can be pages.
const LINE: usize = 300;

/// `f`, a step of bottle's own named `what`, timed: listed as `(what)` among the processes, so the
/// time between them has a name.
pub fn span<T>(what: &str, f: impl FnOnce() -> T) -> T {
    call(|| format!("({what})"), true, f)
}

/// A process's command line as the report shows it: bare words, and `{:?}` quoted otherwise, cut
/// short past LINE.
pub fn line<'a>(argv: impl IntoIterator<Item = &'a std::ffi::OsStr>) -> String {
    let line = argv
        .into_iter()
        .map(|a| {
            let a = a.to_string_lossy();
            if !a.is_empty() && a.chars().all(|c| c.is_ascii_graphic()) {
                a.into_owned()
            } else {
                format!("{a:?}")
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    match line.char_indices().nth(LINE) {
        Some((at, _)) => format!("{}...", &line[..at]),
        None => line,
    }
}

fn slow() -> f64 {
    std::env::var("BOTTLE_SLOW")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0.2)
}

/// A shell function for a script that runs in a bottle, to say when each of its steps started and
/// ended: `at STEP` as one ends, and `at` alone as the first starts, in each subshell that has steps
/// of its own, which may run at once. Its stdout is then for `inside`.
pub const AT: &str =
    "at() { at_now=$(date +%s%N); [ -z \"$1\" ] || echo \"$at_was $at_now $1\"; at_was=$at_now; }";

/// The steps of a script that just ran in a bottle, from what it `said` (AT), listed like bottle's
/// own, among them. When each started is by the process that ran it, as the bottle's clock isn't
/// this machine's.
pub fn inside(said: &str) {
    let mut steps: Vec<(u128, u128, &str)> = said
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, ' ');
            let mut time = || parts.next()?.parse().ok();
            Some((time()?, time()?, parts.next()?))
        })
        .collect();
    steps.sort();
    with(|t| {
        let Some(ran) = t.calls.iter().rfind(|c| !c.step).map(|c| c.at) else {
            return;
        };
        for &(from, to, step) in &steps {
            let seconds = |a: u128, b: u128| b.saturating_sub(a) as f64 / 1e9;
            if t.calls.len() < LISTED {
                t.calls.push(Call {
                    at: ran + seconds(steps[0].0, from),
                    took: seconds(from, to),
                    what: format!("(in the bottle: {step})"),
                    step: true,
                });
            }
        }
    });
}

/// Report `what`, everything since the last report, if it was slow, and start over.
pub fn report(what: &str) {
    let Some((took, calls)) = with(|t| {
        let took = t.since.elapsed().as_secs_f64() - t.waited;
        t.since = Instant::now();
        t.waited = 0.0;
        (took, std::mem::take(&mut t.calls))
    }) else {
        return;
    };
    if took < slow() {
        return;
    }
    let ran: Vec<f64> = calls.iter().filter(|c| !c.step).map(|c| c.took).collect();
    crate::log::write(
        "timing",
        &format!(
            "{what}: {took:.3}s, processes {:.3}s in {}",
            ran.iter().sum::<f64>(),
            ran.len()
        ),
    );
    for Call { at, took, what, .. } in calls {
        crate::log::write("timing", &format!("  +{at:.3}s {took:.3}s {what}"));
    }
}

/// Report the command, if it was slow, as this process becomes another, which it never returns from.
pub fn becoming() {
    if let Some(asked) = with(|t| t.asked.clone()) {
        report(&format!("{asked}, until it was attached"));
    }
}

/// `what`, which took `took` seconds in the background, recorded if that was slow.
pub fn took(what: &str, took: f64) {
    if took >= slow() {
        crate::log::write("timing", &format!("{what}: {took:.3}s"));
    }
}

/// Forget what's been timed: what follows was waiting on you, not bottle.
pub fn restart() {
    with(|t| {
        t.since = Instant::now();
        t.calls.clear();
        t.waited = 0.0;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_quotes_only_what_needs_it() {
        let args = ["git", "log", "--format=%ct %s", ""].map(std::ffi::OsStr::new);
        assert_eq!(line(args), r#"git log "--format=%ct %s" """#);
    }
}
