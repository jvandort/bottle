//! What a thread is for, in a line, as its agent says it (its set_goal tool): shown to the user, and
//! to another thread's agent (within).
//!
//! It's one agent's words, before another and on the user's terminal, so it's short, and has nothing
//! in it that doesn't show as it is. It's `goal.json` in the thread's directory, as its claims are
//! claims.json.

use crate::zones::Zone;

use super::claims::Refused;
use super::{Thread, directory, of_bottle};

const FILE: &str = "goal.json";

/// How long it can be, in characters.
const LONGEST: usize = 150;

/// The thread's goal, if it's said.
pub fn goal(zone: &Zone, thread: &Thread) -> Result<Option<String>, String> {
    let path = directory(zone, &thread.name).join(FILE);
    crate::store::read_json(&path)?
        .map(|goal| serde_json::from_value(goal).map_err(|e| format!("{}: {e}", path.display())))
        .transpose()
        .map(|goal| goal.filter(|g: &String| !g.is_empty()))
}

/// The thread whose bottle is `bottle` has `goal`, in place of any it had; none, if it's empty.
/// The goal as it's kept.
pub fn set_goal(bottle: &str, goal: &str) -> Result<String, Refused> {
    let goal = goal.trim();
    check(goal).map_err(Refused::Asked)?;
    let (zone, thread) =
        of_bottle(bottle).ok_or_else(|| Refused::Asked("this bottle isn't a thread's".into()))?;
    crate::store::write_json(&directory(&zone, &thread.name).join(FILE), &goal)
        .map_err(Refused::Failed)?;
    Ok(goal.into())
}

/// Why `goal` can't be one, if it can't.
fn check(goal: &str) -> Result<(), String> {
    let long = goal.chars().count();
    if long > LONGEST {
        return Err(format!(
            "a goal can be {LONGEST} characters at most, and that's {long}"
        ));
    }
    if goal.chars().any(|c| c.is_control() || is_unseen(c)) {
        return Err("a goal is one line of plain text, with no control characters".into());
    }
    Ok(())
}

/// Whether `c` breaks a line, reorders what's around it, or doesn't show, without is_control saying so.
fn is_unseen(c: char) -> bool {
    matches!(c, '\u{ad}' | '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_goal_is_a_short_line_that_shows_as_it_is() {
        for goal in [
            "",
            "Fix KT-89898, and send it upstream",
            "Größe → 尺寸",
            &"é".repeat(150),
        ] {
            assert_eq!(check(goal), Ok(()), "{goal}");
        }
        for goal in [
            &"a".repeat(151),
            "one\ntwo",
            "one\ttwo",
            "\u{1b}[2Jgone",
            "one\u{2028}two",
            "\u{202e}desrever",
            "hidden\u{e0041}",
        ] {
            assert!(check(goal).is_err(), "{goal:?}");
        }
    }
}
