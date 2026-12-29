//! A command run in a machine from here: its terminal, if it gets one, and what's sent here passed on.
//!
//! Given a terminal, it gets one as big as this one. This terminal, if stdin is one, is raw while it
//! runs, and set back after, with what the command turned on in it (MODES_OFF). SIGINT, SIGTERM, and
//! SIGHUP sent here are passed on to the command.

use std::io::{self, IsTerminal, Write};
use std::process::ExitCode;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;

use bottle_agent_client::{Control, Start, WinSize};
use rustix::termios::{OptionalActions, Termios, tcgetattr, tcgetwinsize, tcsetattr};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM, SIGWINCH};
use signal_hook::iterator::Signals;

use crate::other;

/// The size of a terminal that can't be asked.
const DEFAULT_SIZE: WinSize = WinSize { rows: 24, cols: 80 };

/// The signals passed on to the command; SIGWINCH is this terminal's size changing.
const FORWARDED: [i32; 3] = [SIGINT, SIGTERM, SIGHUP];

/// Turns off what a program in the bottle can have turned on in this terminal and left so: it's cut
/// off from it, its session still running, when another terminal takes that over, and a VM that
/// stops says nothing more. The shell here would get keys it can't read, as `9;5u` for Ctrl-Tab.
///
/// First the alternate screen, by 1047 and not 1049, which would move the cursor to wherever it
/// was last saved, even for a program that had put everything back itself. Then kitty's keyboard
/// protocol, each level of it the program pushed, of the screen that's left, and xterm's
/// modifyOtherKeys; the mouse, focus, and bracketed paste; and the cursor shown, colors off.
const MODES_OFF: &str = "\x1b[?1047l\x1b[<99u\x1b[>4m\
                         \x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1004l\x1b[?2004l\
                         \x1b[?25h\x1b[m";

/// What a command line asks to be run.
pub struct Asked {
    pub start: Start,
    /// Whether it gets a terminal.
    pub tty: bool,
}

/// What `exec`'s options and command, `args`, say.
pub fn asked(args: &[String]) -> Result<Asked, String> {
    let mut args = args.iter().cloned();
    let mut start = Start::default();
    let mut tty = false;
    while let Some(arg) = args.next() {
        let mut value = |flag: &str| args.next().ok_or(format!("{flag} needs a value"));
        match arg.as_str() {
            "-t" => tty = true,
            "-u" => start.user = Some(value("-u")?),
            "-w" => start.cwd = Some(value("-w")?),
            "-e" => {
                let pair = value("-e")?;
                let (name, val) = pair
                    .split_once('=')
                    .ok_or(format!("-e {pair}: not NAME=VALUE"))?;
                start.env.push((name.into(), val.into()));
            }
            "--" => break,
            flag if flag.starts_with('-') => return Err(format!("unknown option {flag}")),
            _ => {
                start.argv.push(arg);
                break;
            }
        }
    }
    start.argv.extend(args);
    if start.argv.is_empty() {
        return Err("no COMMAND".into());
    }
    Ok(Asked { start, tty })
}

/// Runs `asked` by `run`, which is given what it's to pass on as it comes, with this process's stdin,
/// stdout, and stderr. Exits as it did.
pub fn exec(
    mut asked: Asked,
    run: impl FnOnce(Start, Receiver<Control>) -> io::Result<i32>,
) -> io::Result<ExitCode> {
    // Caught from here on (a handler that only wakes the thread below), and read there.
    let signals = Signals::new(FORWARDED.into_iter().chain([SIGWINCH]))
        .map_err(|e| other(format!("catching signals: {e}")))?;
    let (controls, received) = channel();
    let tty = asked.tty;
    if tty {
        asked.start.tty = Some(window_size().unwrap_or(DEFAULT_SIZE));
    }
    thread::spawn(move || pass_signals_on(signals, tty, &controls));

    let raw = if tty { RawMode::enter() } else { None };
    let status = run(asked.start, received);
    drop(raw);
    Ok(ExitCode::from(status? as u8))
}

fn pass_signals_on(mut signals: Signals, tty: bool, controls: &Sender<Control>) {
    for signal in signals.forever() {
        let control = match signal {
            SIGWINCH if tty => Control::Resize(window_size().unwrap_or(DEFAULT_SIZE)),
            SIGWINCH => continue,
            signal => Control::Signal(signal),
        };
        if controls.send(control).is_err() {
            return;
        }
    }
}

/// This terminal's size: stdout's, else stdin's.
fn window_size() -> Option<WinSize> {
    [tcgetwinsize(io::stdout()), tcgetwinsize(io::stdin())]
        .into_iter()
        .flatten()
        .find(|size| size.ws_row > 0)
        .map(|size| WinSize {
            rows: size.ws_row,
            cols: size.ws_col,
        })
}

/// Stdin's terminal made raw, everything typed going to the command's terminal as it is, until
/// dropped.
struct RawMode(Termios);

impl RawMode {
    /// None if stdin isn't a terminal.
    fn enter() -> Option<RawMode> {
        let saved = tcgetattr(io::stdin()).ok()?;
        let mut raw = saved.clone();
        raw.make_raw();
        tcsetattr(io::stdin(), OptionalActions::Now, &raw).ok()?;
        Some(RawMode(saved))
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let mut out = io::stdout();
        if out.is_terminal() {
            let _ = out.write_all(MODES_OFF.as_bytes());
            let _ = out.flush();
        }
        let _ = tcsetattr(io::stdin(), OptionalActions::Now, &self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Result<Asked, String> {
        let args: Vec<String> = line.split_whitespace().map(String::from).collect();
        asked(&args)
    }

    #[test]
    fn parses_options_then_the_command() {
        let a = args("-t -u genie -w /workspace -e A=b=c -e B= -- ls -l").unwrap();
        assert!(a.tty);
        assert_eq!(a.start.user.as_deref(), Some("genie"));
        assert_eq!(a.start.cwd.as_deref(), Some("/workspace"));
        assert_eq!(
            a.start.env,
            vec![("A".into(), "b=c".into()), ("B".into(), "".into())]
        );
        assert_eq!(a.start.argv, vec!["ls", "-l"]);
    }

    #[test]
    fn the_command_starts_at_the_first_word_that_isnt_an_option() {
        let a = args("echo -t -- x").unwrap();
        assert!(!a.tty);
        assert_eq!(a.start.argv, vec!["echo", "-t", "--", "x"]);
    }

    #[test]
    fn refuses_what_it_cant_run() {
        assert_eq!(args("").err().unwrap(), "no COMMAND");
        assert_eq!(args("-t --").err().unwrap(), "no COMMAND");
        assert_eq!(args("-x ls").err().unwrap(), "unknown option -x");
        assert_eq!(args("-u").err().unwrap(), "-u needs a value");
        assert_eq!(args("-e AB ls").err().unwrap(), "-e AB: not NAME=VALUE");
    }
}
