//! Fractal as a `PreToolUse` hook: decides whether a shell command it is
//! shown should be allowed.
//!
//! Codex has no declarative allow/deny list — its permission layer is a hook
//! program that is handed the tool call and answers. Rather than generating a
//! script and leaving it to drift, Fractal *is* that program, so the rule list
//! has exactly one home and `guard install` only has to write a pointer to it.
//!
//! The decision is made on a command string the harness supplies, which means
//! it recognises the ordinary spellings of an invocation and not deliberate
//! obfuscation. That is the right level: this catches an agent doing the wrong
//! thing, not an agent hiding what it is doing. Nothing here is a security
//! boundary.

use std::path::Path;

use serde::Serialize;
use serde_json::Value;

use super::guard::{ASKED, DENIED, NO_JOURNAL_FLAG};
use crate::cli::GuardHookArgs;

/// What the harness is told. `ask` is omitted entirely when the harness cannot
/// act on it, rather than being downgraded to a silent `allow` that looks like
/// a decision and is not one.
#[derive(Debug, PartialEq, Eq)]
pub enum HookDecision {
    Deny(String),
    Ask(String),
    NoOpinion,
}

#[derive(Debug, Serialize)]
struct HookSpecificOutput {
    #[serde(rename = "hookEventName")]
    hook_event_name: &'static str,
    #[serde(rename = "permissionDecision")]
    permission_decision: &'static str,
    #[serde(rename = "permissionDecisionReason")]
    permission_decision_reason: String,
}

#[derive(Debug, Serialize)]
struct HookOutput {
    #[serde(rename = "hookSpecificOutput")]
    hook_specific_output: HookSpecificOutput,
}

/// Reads one hook payload from stdin and prints the decision.
///
/// Always exits successfully: a hook that fails noisily on an unexpected
/// payload would break every tool call in the session, which is a far worse
/// outcome than failing to guard one command. Silence means "no opinion".
pub fn guard_hook(args: &GuardHookArgs) {
    let mut payload = String::new();
    if std::io::Read::read_to_string(&mut std::io::stdin(), &mut payload).is_err() {
        return;
    }

    let command = command_from_payload(&payload);
    let cwd = serde_json::from_str::<Value>(&payload)
        .ok()
        .and_then(|value| value.get("cwd").and_then(Value::as_str).map(str::to_owned));
    let decision = command.map_or(HookDecision::NoOpinion, |command| {
        decide(&command, args.no_ask, cwd.as_deref().map(Path::new))
    });

    if let Some(rendered) = render_decision(&decision) {
        outln!("{rendered}");
    }
}

/// Extracts the shell command from a `PreToolUse` payload.
///
/// Only Bash tool calls carry one. Anything else — a file edit, an MCP call —
/// is not this guard's business and yields `None`.
fn command_from_payload(payload: &str) -> Option<String> {
    let value: Value = serde_json::from_str(payload).ok()?;
    let tool_name = value.get("tool_name")?.as_str()?;
    if !tool_name.eq_ignore_ascii_case("bash") {
        return None;
    }
    Some(
        value
            .get("tool_input")?
            .get("command")?
            .as_str()?
            .to_owned(),
    )
}

/// Matches a command string against the rules. `cwd` is where a relative
/// `fractal run --file` is read from.
///
/// `no_ask` is for harnesses that parse the `ask` decision but cannot act on
/// it: those rules become no opinion, because a decision the harness will
/// silently drop is worse than an honest gap.
#[must_use]
pub fn decide(command: &str, no_ask: bool, cwd: Option<&Path>) -> HookDecision {
    for segment in shell_segments(command) {
        let Some(invocation) = fractal_invocation(segment) else {
            continue;
        };
        if let Some(rule) = matching_rule(&invocation, DENIED) {
            return HookDecision::Deny(format!(
                "`{rule}` is refused by this project's Fractal guard. It deletes a repository object, which cannot be undone.{} A person can run it directly if it is genuinely wanted.",
                unjournalled_note(&invocation)
            ));
        }
        if !no_ask && let Some(rule) = matching_rule(&invocation, ASKED) {
            let code = match rule {
                "fractal run" => run_code(&invocation, cwd),
                "fractal binding call" => call_target(&invocation),
                _ => String::new(),
            };
            return HookDecision::Ask(format!(
                "`{rule}` {}.{} This project's Fractal guard asks before it runs.{code}",
                what_it_changes(rule),
                unjournalled_note(&invocation)
            ));
        }
    }
    HookDecision::NoOpinion
}

/// What the person approving is actually agreeing to.
///
/// Not every rule on the ask list touches SAP, and saying so of all of them
/// would be false for two — which is worse than vague, because the reason is
/// the only thing a person reads before deciding.
fn what_it_changes(rule: &str) -> &'static str {
    match rule {
        "fractal journal clear" => {
            "deletes the local record of what Fractal changed, which is the only way back from an operation SAP will not reverse"
        }
        "fractal auth" => "changes stored SAP credentials",
        "fractal self update" => {
            "downloads a Fractal release's installer from GitHub and runs it over this copy of Fractal"
        }
        "fractal table set" | "fractal table insert" | "fractal table remove" => {
            "changes rows of a SAP table, committed with --execute and rolled back with --dry-run"
        }
        "fractal test" => "runs ABAP Unit tests in SAP, and dangerous tests may change data",
        "fractal internal class-run" => {
            "runs a class's ABAP code in SAP, which can change any data the user may"
        }
        "fractal run" => {
            "runs ABAP in SAP that can change any data the user may, and Fractal cannot check or undo what it changes"
        }
        "fractal binding call" => {
            "writes business data through an OData service, which Fractal cannot check, journal or undo"
        }
        _ => "changes a SAP system",
    }
}

/// What to add to a decision's reason when the caller has turned the journal
/// off.
///
/// This does not change the verdict — every command that accepts the flag is
/// already denied or asked about — but it changes what the person approving is
/// agreeing to, which is the whole point of asking them. A declarative rule
/// cannot see a flag at all; the hook is handed the command string, so this is
/// the only place the distinction can be made.
fn unjournalled_note(invocation: &[String]) -> &'static str {
    if invocation.iter().any(|word| word == NO_JOURNAL_FLAG) {
        " It also passes `--no-journal`, so nothing is recorded and there is no way back."
    } else {
        ""
    }
}

/// The most of a run's code shown to the person approving it.
const RUN_LINES_SHOWN: usize = 40;

/// Which request a `fractal binding call` sends, and as whom.
fn call_target(invocation: &[String]) -> String {
    const CALL_VALUE_FLAGS: &[&str] = &[
        "--body",
        "--body-file",
        "--content-type",
        "--if-match",
        "--as",
        "--service-version",
        "--profile",
        "--output",
    ];
    let after_call = invocation
        .iter()
        .skip_while(|word| *word != "call")
        .skip(1)
        .map(String::as_str);
    let mut positional = Vec::new();
    let mut as_profile = None;
    let mut words = after_call;
    while let Some(word) = words.next() {
        if let Some(value) = word.strip_prefix("--as=") {
            as_profile = Some(value);
        } else if word == "--as" {
            as_profile = words.next();
        } else if CALL_VALUE_FLAGS.contains(&word) {
            words.next();
        } else if !word.starts_with('-') {
            positional.push(word);
        }
    }
    let [name, method, path, ..] = positional[..] else {
        return String::new();
    };
    let user = as_profile.map_or_else(String::new, |profile| {
        format!(", as the user of profile {profile}")
    });
    format!(
        " It sends {} {path} to {name}{user}.",
        method.to_ascii_uppercase()
    )
}

/// How a `fractal run` ends, and its code, for the person approving it: they
/// approve the code, not a file name.
fn run_code(invocation: &[String], cwd: Option<&Path>) -> String {
    let settle = if invocation.iter().any(|word| word == "--commit") {
        " It ends with --commit: what the code changes stays changed."
    } else {
        " It ends with --rollback: database changes are rolled back, but update tasks, calls and mail still happen."
    };
    let file = invocation
        .iter()
        .position(|word| word == "--file")
        .and_then(|at| invocation.get(at + 1))
        .map(String::as_str)
        .or_else(|| {
            invocation
                .iter()
                .find_map(|word| word.strip_prefix("--file="))
        })
        .map(|file| file.trim_matches(['"', '\'']));
    let shown = match file {
        None => String::new(),
        Some("-") => " The code comes from stdin, so it cannot be shown here.".to_owned(),
        Some(file) => {
            let path = cwd.map_or_else(|| Path::new(file).to_path_buf(), |cwd| cwd.join(file));
            std::fs::read_to_string(&path).map_or_else(
                |_| format!(" Its code, {file}, could not be read here."),
                |code| {
                    let lines = code.lines().collect::<Vec<_>>();
                    let more = lines.len().saturating_sub(RUN_LINES_SHOWN);
                    let shown = lines[..lines.len().min(RUN_LINES_SHOWN)].join("\n");
                    let rest = if more > 0 {
                        format!("\n... {more} more line(s)")
                    } else {
                        String::new()
                    };
                    format!(" The code, from {file}:\n\n{shown}{rest}")
                },
            )
        }
    };
    format!("{settle}{shown}")
}

/// Splits a shell command on the separators that start a new command, so that
/// `cd /x && fractal delete ...` is seen.
fn shell_segments(command: &str) -> impl Iterator<Item = &str> {
    command
        .split(['\n', ';', '|', '&'])
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
}

/// Words that can come before a command in a loop or a condition.
const SHELL_KEYWORDS: &[&str] = &["do", "then", "else", "if", "elif", "while", "until", "time"];

/// The argument words of a Fractal invocation, if this segment is one.
///
/// Leading shell keywords and `VAR=value` assignments are skipped, and the program is matched on
/// its file name so that `./target/debug/fractal` and an absolute path both
/// count.
fn fractal_invocation(segment: &str) -> Option<Vec<String>> {
    let mut words = segment
        .trim_start_matches(['(', '{', '!', ' '])
        .split_whitespace()
        .skip_while(|word| {
            SHELL_KEYWORDS.contains(word) || (word.contains('=') && !word.starts_with('-'))
        });
    let program = words.next()?;
    let program = program
        .trim_matches(['"', '\''])
        .rsplit(['/', '\\'])
        .next()?;
    if program != "fractal" && program != "fractal.exe" {
        return None;
    }
    Some(words.map(str::to_owned).collect())
}

/// Global flags that take a separate value word, which has to be skipped along
/// with the flag or it would be mistaken for the subcommand.
const VALUE_FLAGS: &[&str] = &["--profile", "--output"];

/// Whether the invocation's leading words are one of the listed commands.
///
/// Compares whole words, so `fractal delete` does not match a rule for
/// `fractal deletex`, and global flags before the subcommand are skipped —
/// including their values, so `fractal --profile qas delete` still reads as a
/// delete.
fn matching_rule<'a>(invocation: &[String], rules: &[&'a str]) -> Option<&'a str> {
    let mut words: Vec<&str> = Vec::new();
    let mut remaining = invocation.iter().map(String::as_str).peekable();
    while let Some(word) = remaining.peek() {
        if !word.starts_with('-') {
            break;
        }
        let flag = remaining.next().unwrap_or_default();
        if VALUE_FLAGS.contains(&flag) {
            remaining.next();
        }
    }
    words.extend(remaining);
    rules.iter().copied().find(|rule| {
        let expected: Vec<&str> = rule.split_whitespace().skip(1).collect();
        words.len() >= expected.len() && words[..expected.len()] == expected[..]
    })
}

fn render_decision(decision: &HookDecision) -> Option<String> {
    let (verdict, reason) = match decision {
        HookDecision::Deny(reason) => ("deny", reason.clone()),
        HookDecision::Ask(reason) => ("ask", reason.clone()),
        HookDecision::NoOpinion => return None,
    };
    serde_json::to_string(&HookOutput {
        hook_specific_output: HookSpecificOutput {
            hook_event_name: "PreToolUse",
            permission_decision: verdict,
            permission_decision_reason: reason,
        },
    })
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(command: &str) -> String {
        serde_json::json!({
            "session_id": "thr_1",
            "cwd": "/workspace",
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": { "command": command }
        })
        .to_string()
    }

    #[test]
    fn a_run_is_asked_about_and_the_person_sees_its_code() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("fix.abap"),
            "UPDATE zsample SET flag = 'X'.\n",
        )
        .unwrap();
        let HookDecision::Ask(reason) = decide(
            "fractal run --file fix.abap --commit",
            false,
            Some(dir.path()),
        ) else {
            panic!("a run is asked about");
        };
        assert!(
            reason.contains("--commit: what the code changes stays changed"),
            "{reason}"
        );
        assert!(
            reason.contains("UPDATE zsample SET flag = 'X'."),
            "{reason}"
        );

        let HookDecision::Ask(stdin) = decide("fractal run --file - --rollback", false, None)
        else {
            panic!("a run is asked about");
        };
        assert!(
            stdin.contains("from stdin, so it cannot be shown"),
            "{stdin}"
        );
        assert!(stdin.contains("--rollback"), "{stdin}");
    }

    #[test]
    fn a_long_run_shows_its_first_lines_and_counts_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let code = (1..=45)
            .map(|n| format!("x = {n}."))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(dir.path().join("long.abap"), code).unwrap();
        let HookDecision::Ask(reason) = decide(
            "fractal run --file=long.abap --rollback",
            false,
            Some(dir.path()),
        ) else {
            panic!("a run is asked about");
        };
        assert!(
            reason.contains("x = 40.") && !reason.contains("x = 41."),
            "{reason}"
        );
        assert!(reason.ends_with("... 5 more line(s)"), "{reason}");
    }

    #[test]
    fn denies_the_delete_verb() {
        let decision = decide("fractal delete --type CLAS --name ZCL_SAMPLE", false, None);
        assert!(matches!(decision, HookDecision::Deny(_)));
    }

    #[test]
    fn asks_about_a_write_unless_the_harness_cannot_ask() {
        let command = "fractal edit set --type PROG --name ZSAMPLE --source-file x.abap";
        assert!(matches!(decide(command, false, None), HookDecision::Ask(_)));
        // Codex parses `ask` but does not act on it, so emitting one would be a
        // decision the harness silently drops. An honest gap beats that.
        assert_eq!(decide(command, true, None), HookDecision::NoOpinion);
    }

    #[test]
    fn read_only_commands_get_no_opinion() {
        for command in [
            "fractal edit read --type PROG --name ZSAMPLE",
            "fractal edit inactive",
            "fractal object outline /sap/bc/adt/oo/classes/zcl_sample",
            "fractal object versions /sap/bc/adt/oo/classes/zcl_sample",
            "fractal object version /sap/bc/adt/oo/classes/zcl_sample 00003 --diff active",
            "fractal object definition /sap/bc/adt/oo/classes/zcl_sample --line 3 --symbol add",
            "fractal dump list --all-users",
            "fractal dump show --latest",
            "fractal object search 'Z*'",
            "fractal object show ZSAMPLE_STATUS",
            "fractal table data ZSAMPLE",
            "fractal table metadata ZSAMPLE",
            "fractal binding show ZSAMPLE_UI_O4",
            "fractal binding get ZSAMPLE_UI_O4 '$metadata'",
            "fractal package items ZSAMPLE_PKG",
            "fractal query 'SELECT * FROM zsample'",
            // Reading the journal is not changing it.
            "fractal journal list",
            "fractal journal show 20260909T201150.262Z",
        ] {
            assert_eq!(
                decide(command, false, None),
                HookDecision::NoOpinion,
                "{command}"
            );
        }
    }

    #[test]
    fn table_writes_and_class_runs_are_asked_about_with_their_own_reason() {
        for (command, expected) in [
            (
                "fractal table set ZSAMPLE --key ID=1 --set NOTE=x --execute",
                "rows of a SAP table",
            ),
            // The dry run too: the declarative rules do not look for --execute.
            (
                "fractal table insert ZSAMPLE --set ID=1 --dry-run",
                "rows of a SAP table",
            ),
            (
                "fractal table remove ZSAMPLE --key ID=1 --execute",
                "rows of a SAP table",
            ),
            (
                "fractal --profile qas internal class-run ZCL_SAMPLE",
                "runs a class's ABAP",
            ),
        ] {
            let HookDecision::Ask(reason) = decide(command, false, None) else {
                panic!("expected an ask for {command}");
            };
            assert!(reason.contains(expected), "{command}: {reason}");
        }
    }

    #[test]
    fn a_reason_says_what_the_command_actually_changes() {
        // The reason is the only thing a person reads before deciding, so a
        // rule that touches no SAP system must not claim to.
        let HookDecision::Ask(reason) = decide("fractal journal clear", false, None) else {
            panic!("expected an ask");
        };
        assert!(!reason.contains("changes a SAP system"), "{reason}");
        assert!(reason.contains("local record"), "{reason}");

        let HookDecision::Ask(credentials) = decide("fractal auth login", false, None) else {
            panic!("expected an ask");
        };
        assert!(credentials.contains("credentials"), "{credentials}");
    }

    #[test]
    fn undoing_and_clearing_the_journal_are_asked_about() {
        // `undo` publishes a previous version, which is a change to the active
        // version like any other. `journal clear` changes nothing in SAP but
        // destroys the before-images every other rule here relies on.
        for command in [
            "fractal undo --type PROG --name ZSAMPLE",
            "fractal journal clear --older-than 0",
        ] {
            assert!(
                matches!(decide(command, false, None), HookDecision::Ask(_)),
                "{command}"
            );
        }
    }

    #[test]
    fn publishing_a_binding_is_asked_about_and_showing_it_is_not() {
        for command in [
            "fractal binding publish ZSAMPLE_UI_O4",
            "fractal binding unpublish ZSAMPLE_UI_O4",
            "fractal package create --name ZSAMPLE_PKG --description x --transport A4HK900123",
        ] {
            assert!(
                matches!(decide(command, false, None), HookDecision::Ask(_)),
                "{command}"
            );
        }
        for read in [
            "fractal binding show ZSAMPLE_UI_O4",
            "fractal binding get ZSAMPLE_UI_O4 Items --as ZSAMPLE_TESTER",
        ] {
            assert!(
                matches!(decide(read, false, None), HookDecision::NoOpinion),
                "{read}"
            );
        }
        // Deleting a package goes through the refused verb like any delete.
        assert!(matches!(
            decide("fractal delete --type DEVC --name ZSAMPLE_PKG", false, None),
            HookDecision::Deny(_)
        ));
    }

    #[test]
    fn a_binding_call_is_asked_about_and_names_the_request() {
        let HookDecision::Ask(reason) = decide(
            "fractal binding call --body-file x.json ZSAMPLE_UI_O4 patch Items('A1') --as ZSAMPLE_TESTER",
            false,
            None,
        ) else {
            panic!("not asked");
        };
        assert!(
            reason.contains("It sends PATCH Items('A1') to ZSAMPLE_UI_O4, as the user of profile ZSAMPLE_TESTER."),
            "{reason}"
        );
        assert!(reason.contains("cannot check, journal or undo"), "{reason}");
    }

    #[test]
    fn turning_the_journal_off_is_named_in_the_reason() {
        // The flag cannot change the verdict — every command that takes it is
        // already asked about or denied — but it changes what the person
        // approving is agreeing to, and only the hook can see it at all.
        let HookDecision::Ask(reason) = decide(
            "fractal edit activate --type PROG --name ZSAMPLE --no-journal",
            false,
            None,
        ) else {
            panic!("expected an ask");
        };
        assert!(reason.contains("--no-journal"), "{reason}");
        assert!(reason.contains("no way back"), "{reason}");

        let HookDecision::Ask(plain) = decide(
            "fractal edit activate --type PROG --name ZSAMPLE",
            false,
            None,
        ) else {
            panic!("expected an ask");
        };
        assert!(!plain.contains("--no-journal"), "{plain}");
    }

    #[test]
    fn updating_fractal_is_asked_about_and_checking_is_not() {
        let HookDecision::Ask(reason) = decide("fractal self update --to 0.13.0", false, None)
        else {
            panic!("expected an ask");
        };
        assert!(reason.contains("runs it over this copy of Fractal"));
        assert!(matches!(
            decide("fractal self check", false, None),
            HookDecision::NoOpinion
        ));
    }

    #[test]
    fn a_dry_run_is_still_guarded() {
        // It changes nothing, and the hook could see that. It does not, on
        // purpose: the declarative rules do not tell a dry run
        // apart, so exempting it here would make the same command answer
        // differently depending on the harness.
        assert!(matches!(
            decide(
                "fractal delete --type CLAS --name ZCL_SAMPLE --dry-run",
                false,
                None
            ),
            HookDecision::Deny(_)
        ));
        assert!(matches!(
            decide(
                "fractal undo --type PROG --name ZSAMPLE --dry-run",
                false,
                None
            ),
            HookDecision::Ask(_)
        ));
    }

    #[test]
    fn sees_through_the_ordinary_spellings_of_an_invocation() {
        for command in [
            "cd /repo && fractal delete --type CLAS --name ZCL_SAMPLE",
            "./target/debug/fractal delete --type CLAS --name ZCL_SAMPLE",
            "/usr/local/bin/fractal delete --type CLAS --name ZCL_SAMPLE",
            "FRACTAL_PROFILE=qas fractal delete --type CLAS --name ZCL_SAMPLE",
            "fractal --profile qas delete --type CLAS --name ZCL_SAMPLE",
            "echo hi; fractal delete --type CLAS --name ZCL_SAMPLE",
            "for n in A B; do fractal delete --type CLAS --name $n; done",
            "if fractal delete --type CLAS --name ZCL_SAMPLE; then echo gone; fi",
            "(fractal delete --type CLAS --name ZCL_SAMPLE)",
        ] {
            assert!(
                matches!(decide(command, false, None), HookDecision::Deny(_)),
                "{command}"
            );
        }
    }

    #[test]
    fn does_not_match_a_different_program_or_a_longer_verb() {
        // `notfractal` is not us, and a rule for `delete` must not catch a verb
        // that merely starts with it.
        assert_eq!(
            decide("notfractal delete --type CLAS", false, None),
            HookDecision::NoOpinion
        );
        assert_eq!(
            decide("fractal deletex --type CLAS", false, None),
            HookDecision::NoOpinion
        );
        // A word that contains the verb elsewhere is not an invocation of it.
        assert_eq!(
            decide("fractal object search 'delete'", false, None),
            HookDecision::NoOpinion
        );
        // A flag's *value* must not be mistaken for the subcommand either way:
        // this one is a search, not a delete.
        assert_eq!(
            decide("fractal object search 'Z*' --kind delete", false, None),
            HookDecision::NoOpinion
        );
    }

    #[test]
    fn global_flags_before_the_subcommand_do_not_hide_it() {
        for command in [
            "fractal --profile qas delete --name X",
            "fractal --output json delete --name X",
            "fractal --profile=qas delete --name X",
            "fractal --profile qas --output json delete --name X",
        ] {
            assert!(
                matches!(decide(command, false, None), HookDecision::Deny(_)),
                "{command}"
            );
        }
    }

    #[test]
    fn renders_the_documented_decision_shape() {
        let rendered =
            render_decision(&decide("fractal delete --name X", false, None)).expect("denies");
        let value: Value = serde_json::from_str(&rendered).unwrap();

        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"],
            serde_json::json!("deny")
        );
        assert_eq!(
            value["hookSpecificOutput"]["hookEventName"],
            serde_json::json!("PreToolUse")
        );
        assert!(
            value["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap()
                .contains("cannot be undone")
        );
    }

    #[test]
    fn no_opinion_prints_nothing_at_all() {
        assert_eq!(render_decision(&HookDecision::NoOpinion), None);
    }

    #[test]
    fn reads_the_command_out_of_a_bash_payload() {
        assert_eq!(
            command_from_payload(&payload("fractal delete --name X")).as_deref(),
            Some("fractal delete --name X")
        );
    }

    #[test]
    fn ignores_tool_calls_that_are_not_shell_commands() {
        let edit = serde_json::json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Edit",
            "tool_input": { "file_path": "/x", "old_string": "a", "new_string": "b" }
        })
        .to_string();
        assert_eq!(command_from_payload(&edit), None);
    }

    #[test]
    fn a_payload_this_hook_cannot_read_yields_no_opinion() {
        // A hook that failed loudly here would break every tool call in the
        // session, which is far worse than missing one command.
        assert_eq!(command_from_payload("not json"), None);
        assert_eq!(command_from_payload("{}"), None);
        assert_eq!(
            command_from_payload(r#"{"tool_name":"Bash","tool_input":{}}"#),
            None
        );
    }
}
