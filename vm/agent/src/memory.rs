//! The bottle's own processes kept responsive, whatever else runs out of memory. Work that takes
//! all of a guest's memory (a Gradle build's daemons, say) doesn't meet the kernel's OOM killer
//! soon: with no swap, the kernel first reclaims every page it can, the code of whatever's running
//! among them, so everything crawls, the agent answering the host and the coding agent the person
//! is talking to with it, while every allocation still, slowly, succeeds.
//!
//! So the guest's processes are split, in cgroups (v2, which init mounts): `core`, for what keeps
//! the bottle usable, this agent (PID 1), shpool, which holds the person's sessions, and what each
//! session is, a coding agent or a shell; and `work`, for everything else. core's memory.min has the kernel leave what core uses
//! (up to PROTECTED of the guest's memory) alone when it reclaims: work's pressure is reclaimed
//! from work, and when that's not enough the kernel's OOM killer picks among work's processes, as
//! it would have anyway, sooner. Nothing is held back: memory.min protects what core uses, not
//! what it might, and work has no limit but the guest's. core's cpu.weight has it ahead of work
//! when both want the CPUs.
//!
//! A process starts in its parent's cgroup, and what a session runs is work, so processes are
//! sorted every SORT, by name and by parent: a session is a child of shpool, whatever it's called,
//! and a command run in one is in core only until the next round. What it allocated by then stays core's, as a cgroup's charges don't
//! move with a process. core's are also the last the OOM killer picks (CORE_OOM_SCORE_ADJ).
//! A process inherits that from its parent too, so it's taken back from one moved to work.

use std::fs;
use std::io;
use std::thread;
use std::time::Duration;

const CGROUPS: &str = "/sys/fs/cgroup";

/// How often processes are sorted into core and work.
const SORT: Duration = Duration::from_millis(250);

/// What's core, by name, with its children, besides PID 1.
const SESSIONS: &str = "shpool";

/// core's oom_score_adj (-1000 to 1000): last, but not never, should the whole VM run out.
const CORE_OOM_SCORE_ADJ: &str = "-900";
/// What a process has unless it's given another.
const DEFAULT_OOM_SCORE_ADJ: &str = "0";

/// The most of the guest's memory core's use of is protected from reclaim: what's beyond it, if
/// a session grows that far, is reclaimed like work's.
const PROTECTED: u64 = 4;

/// core's cpu.weight, work's the default, 100: core is ahead when both want the CPUs.
const CORE_CPU_WEIGHT: &str = "1000";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Group {
    Core,
    Work,
}

impl Group {
    fn name(self) -> &'static str {
        match self {
            Group::Core => "core",
            Group::Work => "work",
        }
    }
}

/// Makes core and work, then sorts the guest's processes into them, on a thread of its own, for
/// as long as this process runs. A guest that can't (a kernel without the memory controller) is
/// left as it was, which the console says.
pub fn keep() {
    if let Err(e) = set_up() {
        crate::say!("bottle-agent: memory: {e}; the bottle's own processes aren't protected");
        return;
    }
    let _ = thread::Builder::new().name("memory".into()).spawn(|| {
        loop {
            sort();
            thread::sleep(SORT);
        }
    });
}

fn set_up() -> io::Result<()> {
    let meminfo = fs::read_to_string("/proc/meminfo")?;
    let total = total(&meminfo).ok_or_else(|| io::Error::other("no MemTotal in /proc/meminfo"))?;
    write(&format!("{CGROUPS}/cgroup.subtree_control"), "+memory")?;
    // Without the CPU controller, core is still protected in memory, which is what matters most.
    let cpu = write(&format!("{CGROUPS}/cgroup.subtree_control"), "+cpu");
    for group in [Group::Core, Group::Work] {
        match fs::create_dir(format!("{CGROUPS}/{}", group.name())) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
    }
    write(
        &format!("{CGROUPS}/core/memory.min"),
        &(total / PROTECTED).to_string(),
    )?;
    if cpu.is_ok() {
        let _ = write(&format!("{CGROUPS}/core/cpu.weight"), CORE_CPU_WEIGHT);
    }
    Ok(())
}

/// MemTotal, in bytes.
fn total(meminfo: &str) -> Option<u64> {
    let line = meminfo.lines().find(|l| l.starts_with("MemTotal:"))?;
    let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kib * 1024)
}

/// A process, as /proc/PID/stat has it.
#[derive(Debug, PartialEq)]
struct Process {
    pid: u32,
    comm: String,
    parent: u32,
}

impl Process {
    /// "PID (COMM) STATE PPID ...", whose COMM can have spaces and parentheses of its own.
    fn of(stat: &str) -> Option<Process> {
        let (pid, rest) = stat.split_once(" (")?;
        let (comm, rest) = rest.rsplit_once(") ")?;
        Some(Process {
            pid: pid.parse().ok()?,
            comm: comm.into(),
            parent: rest.split_whitespace().nth(1)?.parse().ok()?,
        })
    }
}

/// Where a process goes: PID 1, shpool, and the children of `all`'s shpools are core, the rest work.
fn group(process: &Process, all: &[Process]) -> Group {
    let is_shpool = |p: &Process| p.comm == SESSIONS;
    let in_session = || all.iter().any(|p| p.pid == process.parent && is_shpool(p));
    if process.pid == 1 || is_shpool(process) || in_session() {
        Group::Core
    } else {
        Group::Work
    }
}

/// Moves every process not in its group yet into it. Kernel threads, and processes that end while
/// this looks, are passed over.
fn sort() {
    let Ok(entries) = fs::read_dir("/proc") else {
        return;
    };
    let pids = entries
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok());
    let mut all = Vec::new();
    for pid in pids {
        // A kernel thread has no command line, nor has a zombie: neither can be moved.
        match fs::read(format!("/proc/{pid}/cmdline")) {
            Ok(cmdline) if !cmdline.is_empty() => {}
            _ => continue,
        }
        if let Ok(stat) = fs::read(format!("/proc/{pid}/stat")) {
            all.extend(Process::of(&String::from_utf8_lossy(&stat)));
        }
    }
    for process in &all {
        let pid = process.pid;
        let group = group(process, &all);
        let Ok(now) = fs::read_to_string(format!("/proc/{pid}/cgroup")) else {
            continue;
        };
        if in_group(&now, group) {
            continue;
        }
        // Before it's moved: what it starts meanwhile is in core with it, and so is seen to next time.
        let score = format!("/proc/{pid}/oom_score_adj");
        if group == Group::Work && fs::read_to_string(&score).is_ok_and(|s| is_cores(&s)) {
            let _ = write(&score, DEFAULT_OOM_SCORE_ADJ);
        }
        let moved = write(
            &format!("{CGROUPS}/{}/cgroup.procs", group.name()),
            &pid.to_string(),
        );
        if moved.is_ok() && group == Group::Core {
            let _ = write(&score, CORE_OOM_SCORE_ADJ);
        }
    }
}

/// Whether /proc/PID/oom_score_adj's `content` is what core's have, rather than one of its own.
fn is_cores(content: &str) -> bool {
    content.trim_end() == CORE_OOM_SCORE_ADJ
}

/// Whether /proc/PID/cgroup's `content` says the process is in `group` (cgroup v2's one line,
/// "0::/PATH").
fn in_group(content: &str, group: Group) -> bool {
    content
        .lines()
        .filter_map(|l| l.strip_prefix("0::"))
        .any(|path| path.trim_end() == format!("/{}", group.name()))
}

fn write(path: &str, value: &str) -> io::Result<()> {
    fs::write(path, value).map_err(|e| io::Error::new(e.kind(), format!("{path}: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_total_is_memtotal_in_bytes() {
        let meminfo = "MemTotal:       10184620 kB\nMemFree:          981272 kB\n";
        assert_eq!(total(meminfo), Some(10_184_620 * 1024));
        assert_eq!(total("MemFree: 1 kB\n"), None);
    }

    #[test]
    fn pid_1_shpool_and_its_sessions_are_core_and_the_rest_work() {
        let all: Vec<Process> = [
            "1 (init.krun) S 0 1 1",
            "1926 (shpool) S 1 1926 1926",
            "1942 (claude) S 1926 1942 1942",
            "1950 (bash) S 1926 1950 1950",
            "24061 (java) S 1942 1942 1942",
            "131 (sshd) S 1 131 131",
            "23497 (bash) S 131 23497 23497",
        ]
        .iter()
        .map(|stat| Process::of(stat).unwrap())
        .collect();
        let core: Vec<u32> = all
            .iter()
            .filter(|p| group(p, &all) == Group::Core)
            .map(|p| p.pid)
            .collect();
        assert_eq!(core, [1, 1926, 1942, 1950]);
    }

    #[test]
    fn a_process_is_read_whatever_its_name_has_in_it() {
        let process = Process::of("77 (a) S (b c) R 5 77 77 0").unwrap();
        assert_eq!((process.comm.as_str(), process.parent), ("a) S (b c", 5));
        assert_eq!(Process::of("77 (gone"), None);
    }

    #[test]
    fn only_cores_oom_score_is_taken_back() {
        assert!(is_cores("-900\n"));
        assert!(!is_cores("0\n"));
        assert!(!is_cores("500\n"));
    }

    #[test]
    fn a_process_is_in_a_group_by_its_v2_path() {
        assert!(in_group("0::/core\n", Group::Core));
        assert!(!in_group("0::/core\n", Group::Work));
        assert!(!in_group("0::/\n", Group::Work));
        assert!(!in_group("0::/work/inner\n", Group::Work));
    }
}
