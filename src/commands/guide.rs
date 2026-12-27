//! One page of every command, generated from the CLI definition so it always
//! matches the installed version.

use std::fmt::Write as _;

use clap::{Arg, ArgAction, Command, CommandFactory};

use crate::cli::Cli;

const CONVENTIONS: &str = "\
Fractal works on SAP systems over ADT. One line per command below; `fractal <command> --help` has the detail.

- Profiles: `--profile NAME` or FRACTAL_PROFILE picks the system; `fractal system list` shows them.
- Output: JSON when not on a terminal, readable text on one; `--output json|readable` overrides.
  Every JSON answer has `ok`. A failure adds `code`, `hint`, and often `suggested_command`, the command to run next.
- Objects: name one by ADT path, by TYPE:NAME such as CLAS:ZCL_SAMPLE, or by name alone.
- Writes stay inactive until `fractal edit activate`, or `--activate` on the write; `edit check` tests them first. Many writes take `--dry-run`.
- `--raw` on source, XML, query and table reads prints just the content, ready for `> file`.
- `fractal journal` records what an activation or delete replaced, and `fractal undo` puts it back.
- `fractal guard install` makes an agent harness ask before writes and refuse deletes.
";

/// The page `fractal guide` prints.
pub fn guide() -> String {
    let mut page = String::from(CONVENTIONS);
    page.push('\n');
    let root = Cli::command();
    for command in root.get_subcommands() {
        leaves(command, "fractal", &mut page);
    }
    page
}

fn leaves(command: &Command, parent: &str, page: &mut String) {
    if command.is_hide_set() || command.get_name() == "help" {
        return;
    }
    let path = format!("{parent} {}", command.get_name());
    if command.has_subcommands() {
        for child in command.get_subcommands() {
            leaves(child, &path, page);
        }
        return;
    }
    let mut line = path;
    for arg in command.get_arguments() {
        if let Some(shape) = shape(arg) {
            line.push(' ');
            line.push_str(&shape);
        }
    }
    let about = command
        .get_about()
        .map(ToString::to_string)
        .unwrap_or_default();
    let _ = writeln!(page, "{line}");
    if !about.is_empty() {
        let _ = writeln!(page, "    {}", about.trim_end_matches('.'));
    }
}

/// How one argument reads in a usage line: `<NAME>`, `--flag <VALUE>`,
/// `[--flag]`, with `...` when it repeats. `None` for help, version and the
/// global options the conventions cover.
fn shape(arg: &Arg) -> Option<String> {
    if arg.is_hide_set()
        || arg.is_global_set()
        || matches!(
            arg.get_action(),
            ArgAction::Help | ArgAction::HelpShort | ArgAction::HelpLong | ArgAction::Version
        )
    {
        return None;
    }
    let repeats = matches!(arg.get_action(), ArgAction::Append | ArgAction::Count)
        || arg
            .get_num_args()
            .is_some_and(|range| range.max_values() > 1);
    let value = value_name(arg);
    let mut shape = match arg.get_long() {
        None => format!("<{value}>"),
        Some(long) if takes_value(arg) => format!("--{long} <{value}>"),
        Some(long) => format!("--{long}"),
    };
    if repeats {
        shape.push_str("...");
    }
    if arg.is_required_set() {
        Some(shape)
    } else {
        Some(format!("[{shape}]"))
    }
}

fn takes_value(arg: &Arg) -> bool {
    matches!(arg.get_action(), ArgAction::Set | ArgAction::Append)
}

/// The value's choices when there are a few, otherwise its name. clap names a
/// value after the field that holds it, so where that is all it has, the
/// flag's own name reads better: `--field <FIELD>`, not `<FIELDS>`.
fn value_name(arg: &Arg) -> String {
    let choices = arg
        .get_possible_values()
        .iter()
        .filter(|value| !value.is_hide_set())
        .map(|value| value.get_name().to_owned())
        .collect::<Vec<_>>();
    if !choices.is_empty() && choices.len() <= 4 {
        return choices.join("|");
    }
    let id = arg.get_id().as_str().to_ascii_uppercase();
    let declared = arg
        .get_value_names()
        .and_then(|names| names.first())
        .map(ToString::to_string)
        .filter(|name| *name != id);
    declared.unwrap_or_else(|| {
        arg.get_long()
            .map_or(id, |long| long.replace('-', "_").to_ascii_uppercase())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_visible_command_has_its_line() {
        let page = guide();
        for line in [
            "fractal object source <OBJECT>",
            "fractal transport find",
            "fractal role find --object <OBJECT>",
            "fractal dump show",
        ] {
            assert!(page.contains(line), "{line} missing from:\n{page}");
        }
        assert!(
            !page.contains("fractal internal"),
            "a hidden command is listed"
        );
        assert!(!page.contains("fractal help"));
        assert!(
            !page.contains("--profile <"),
            "global options belong in the conventions"
        );
    }

    #[test]
    fn optional_flags_are_bracketed_and_choices_spelled_out() {
        let page = guide();
        let line = page
            .lines()
            .find(|line| line.starts_with("fractal transport list "))
            .unwrap();
        assert!(line.contains("[--user <USER>]"), "{line}");
        assert!(
            line.contains("[--type <workbench|customizing|copies>]"),
            "{line}"
        );
        assert!(
            line.contains("[--status <modifiable|released|any>]"),
            "{line}"
        );
    }

    #[test]
    fn repeatable_flags_say_so() {
        let page = guide();
        let line = page
            .lines()
            .find(|line| line.starts_with("fractal role find "))
            .unwrap();
        assert!(line.contains("[--field <FIELD>...]"), "{line}");
    }

    #[test]
    fn a_version_flag_is_not_taken_for_the_global_one() {
        let page = guide();
        let line = page
            .lines()
            .find(|line| line.starts_with("fractal object source "))
            .unwrap();
        assert!(line.contains("[--version <active|inactive>]"), "{line}");
    }

    #[test]
    fn the_page_stays_short() {
        assert!(guide().len() < 20_000, "{} bytes", guide().len());
    }
}
