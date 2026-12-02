//! What a command was given: its flags, and the rest in order.

use crate::error::{Refused, Result};

/// A flag a command takes.
pub enum Flag {
    /// On or off.
    Switch(&'static str),
    /// Followed by a value. The text says what the value is, for when it's missing.
    Value(&'static str, &'static str),
}

impl Flag {
    fn name(&self) -> &'static str {
        match self {
            Flag::Switch(name) | Flag::Value(name, _) => name,
        }
    }
}

/// A command's arguments, parsed against the flags it takes.
#[derive(Default)]
pub struct Args {
    given: Vec<(&'static str, Option<String>)>,
    /// The arguments that aren't flags, in order.
    pub rest: Vec<String>,
}

impl Args {
    /// `args` as a command taking `flags` and up to `most` other arguments has them. Anything
    /// else is refused with `usage`.
    pub fn parse(args: &[String], flags: &[Flag], most: usize, usage: &str) -> Result<Args> {
        let mut parsed = Args::default();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match flags.iter().find(|flag| flag.name() == arg) {
                Some(Flag::Switch(name)) => parsed.given.push((name, None)),
                Some(Flag::Value(name, what)) => {
                    let value = args
                        .next()
                        .ok_or_else(|| Refused(format!("{name} needs {what}")))?;
                    parsed.given.push((name, Some(value.clone())));
                }
                None if arg.len() > 1 && arg.starts_with('-') || parsed.rest.len() == most => {
                    return Err(Refused(format!(
                        "unexpected argument: {arg}\nusage: curate {usage}"
                    )));
                }
                None => parsed.rest.push(arg.clone()),
            }
        }
        Ok(parsed)
    }

    /// Whether nothing at all was given.
    pub fn is_empty(&self) -> bool {
        self.given.is_empty() && self.rest.is_empty()
    }

    pub fn has(&self, flag: &str) -> bool {
        self.given.iter().any(|(name, _)| *name == flag)
    }

    /// The flag's value, the last one if it was given more than once.
    pub fn value(&self, flag: &str) -> Option<&str> {
        self.values(flag).pop()
    }

    /// Every value the flag was given, in order.
    pub fn values(&self, flag: &str) -> Vec<&str> {
        self.given
            .iter()
            .filter(|(name, _)| *name == flag)
            .filter_map(|(_, value)| value.as_deref())
            .collect()
    }

    /// The first argument that isn't a flag.
    pub fn first(&self) -> Option<&str> {
        self.rest.first().map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::{Args, Flag};

    const FLAGS: &[Flag] = &[
        Flag::Switch("--replay"),
        Flag::Value("--into", "the branch to ship to"),
    ];

    fn parse(args: &[&str]) -> Result<Args, String> {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        Args::parse(&args, FLAGS, 1, "thing [<x>]").map_err(|e| e.0)
    }

    #[test]
    fn flags_and_the_rest_in_any_order() {
        let args = parse(&["--into", "main", "x", "--replay"]).unwrap();
        assert!(args.has("--replay"));
        assert_eq!(args.value("--into"), Some("main"));
        assert_eq!(args.first(), Some("x"));
    }

    #[test]
    fn a_value_given_twice_is_both_and_the_last_wins() {
        let args = parse(&["--into", "a", "--into", "b"]).unwrap();
        assert_eq!(args.values("--into"), ["a", "b"]);
        assert_eq!(args.value("--into"), Some("b"));
    }

    #[test]
    fn a_missing_value_says_what_it_should_be() {
        assert_eq!(
            parse(&["--into"]).err().unwrap(),
            "--into needs the branch to ship to"
        );
    }

    #[test]
    fn an_unknown_flag_or_one_argument_too_many_is_refused_with_the_usage() {
        for args in [&["--nope"][..], &["x", "y"], &["-n"]] {
            let error = parse(args).err().unwrap();
            assert!(error.ends_with("usage: curate thing [<x>]"), "{error}");
        }
    }

    #[test]
    fn a_lone_dash_is_an_argument() {
        assert_eq!(parse(&["-"]).unwrap().first(), Some("-"));
    }
}
