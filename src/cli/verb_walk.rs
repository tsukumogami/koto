//! Walks every verb of the CLI for the tests that hold a per-verb rule to
//! the live clap tree (`workspace_read`, `store_guard`).

use crate::cli::App;
use clap::Parser;

/// Every runnable verb of `cmd`, as the words that name it: each leaf,
/// and each group whose subcommand is optional (`koto workflows`).
pub(crate) fn verbs(cmd: &clap::Command, path: &[String], out: &mut Vec<Vec<String>>) {
    for sub in cmd.get_subcommands() {
        if sub.get_name() == "help" {
            continue;
        }
        let mut words = path.to_vec();
        words.push(sub.get_name().to_string());
        if sub.has_subcommands() {
            if !sub.is_subcommand_required_set() {
                out.push(words.clone());
            }
            verbs(sub, &words, out);
        } else {
            out.push(words);
        }
    }
}

/// The `clap::Command` the words name.
pub(crate) fn find<'a>(root: &'a clap::Command, words: &[String]) -> &'a clap::Command {
    words.iter().fold(root, |cmd, word| {
        cmd.find_subcommand(word)
            .unwrap_or_else(|| panic!("no subcommand {word:?}"))
    })
}

/// A value clap accepts for `arg`: its first possible value, else a
/// word that parses as a name, a path or a number alike.
pub(crate) fn value_for(arg: &clap::Arg) -> String {
    // A release argument (`koto session floor raise`) parses only as one.
    if arg
        .get_value_names()
        .is_some_and(|names| names.iter().any(|n| n == "X.Y.Z"))
    {
        return "1.0.0".to_string();
    }
    arg.get_possible_values()
        .first()
        .map(|v| v.get_name().to_string())
        .unwrap_or_else(|| "1".to_string())
}

/// The arguments `cmd` can't run without: each required argument, and
/// one argument of each required group.
pub(crate) fn required_args(cmd: &clap::Command) -> Vec<String> {
    let mut required: Vec<&clap::Arg> = cmd
        .get_arguments()
        .filter(|a| a.is_required_set() && !a.is_global_set())
        .collect();
    for group in cmd.get_groups().filter(|g| g.is_required_set()) {
        let first = group
            .get_args()
            .next()
            .expect("a required group has an arg");
        if let Some(arg) = cmd.get_arguments().find(|a| a.get_id() == first) {
            if !required.iter().any(|r| r.get_id() == arg.get_id()) {
                required.push(arg);
            }
        }
    }
    let mut positional = Vec::new();
    let mut named = Vec::new();
    for arg in required {
        let takes_value = arg.get_action().takes_values();
        if arg.is_positional() {
            positional.push((arg.get_index().unwrap_or(0), value_for(arg)));
        } else if let Some(long) = arg.get_long() {
            named.push(format!("--{long}"));
            if takes_value {
                named.push(value_for(arg));
            }
        }
    }
    positional.sort();
    positional
        .into_iter()
        .map(|(_, v)| v)
        .chain(named)
        .collect()
}

/// Parse `argv`, adding each option clap still says is missing (one
/// required only in the absence of another, say) until it parses.
pub(crate) fn parse_filling_in(cmd: &clap::Command, mut argv: Vec<String>) -> App {
    use clap::error::{ContextKind, ContextValue, ErrorKind};
    for _ in 0..8 {
        let err = match App::try_parse_from(&argv) {
            Ok(app) => return app,
            Err(err) => err,
        };
        let missing = match (err.kind(), err.get(ContextKind::InvalidArg)) {
            (ErrorKind::MissingRequiredArgument, Some(ContextValue::Strings(missing))) => {
                missing.clone()
            }
            _ => panic!("`{}` doesn't parse: {err}", argv.join(" ")),
        };
        for usage in missing {
            let long = usage
                .split_whitespace()
                .next()
                .and_then(|flag| flag.strip_prefix("--"))
                .unwrap_or_else(|| panic!("`{}` lacks {usage}", argv.join(" ")));
            let arg = cmd
                .get_arguments()
                .find(|a| a.get_long() == Some(long))
                .unwrap_or_else(|| panic!("no --{long} on `{}`", cmd.get_name()));
            argv.push(format!("--{long}"));
            if arg.get_action().takes_values() {
                argv.push(value_for(arg));
            }
        }
    }
    panic!("`{}` still doesn't parse", argv.join(" "));
}
