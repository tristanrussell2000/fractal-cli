use std::fmt::Write as _;

use serde::Serialize;
use thiserror::Error;

use super::{connect, edit_set::resolve_replacement_source, selected_profile};
use crate::{
    cli::RunArgs,
    output::{OutputFormat, print_json},
    reported::Reported,
};
use fractal::journal::recorder::Journal;
use fractal::reportable_error::{Report, ReportableError};
use fractal::sap::abap_run::{RunMode, run_abap};
use fractal::suggested_command::writes;

#[derive(Debug, Serialize)]
pub struct RunOutput {
    ok: bool,
    profile: String,
    committed: bool,
    /// Every line the code wrote, in order.
    output: Vec<String>,
    /// The journal entry recording a committed run.
    #[serde(skip_serializing_if = "Option::is_none")]
    journal_entry: Option<String>,
}

/// A profile that has not opted in to `fractal run`.
#[derive(Debug, Error)]
#[error("profile {0} does not allow `fractal run`")]
pub struct RunNotAllowed(String);

impl ReportableError for RunNotAllowed {
    fn report(&self) -> Report {
        Report::new("run_not_allowed")
            .with_hint("Running ABAP is off until a profile allows it, because no rule Fractal applies to its own writes reaches code it did not write.")
            .with_command(writes::auth_allow_run())
    }
}

pub async fn run(explicit_profile: Option<&str>, args: &RunArgs) -> Result<RunOutput, Reported> {
    let code = {
        let stdin = std::io::stdin();
        let mut stdin = stdin.lock();
        resolve_replacement_source(&args.file, &mut stdin)?
    };
    let mode = if args.commit {
        RunMode::Commit
    } else {
        RunMode::Rollback
    };
    let (profile_name, profile) = selected_profile(explicit_profile)?;
    if !profile.allow_run {
        return Err(RunNotAllowed(profile_name).into());
    }
    let (profile_name, profile, mut client) = connect(explicit_profile).await?;
    let journal = match mode {
        RunMode::Commit => Some(Journal::open(&profile_name, &profile)?),
        RunMode::Rollback => None,
    };
    let outcome = run_abap(
        &mut client,
        &profile.username,
        &code,
        mode,
        journal.as_ref(),
    )
    .await?;
    Ok(RunOutput {
        ok: true,
        profile: profile_name,
        committed: mode == RunMode::Commit,
        output: outcome.output,
        journal_entry: outcome.journal_entry,
    })
}

pub fn print_run(result: &RunOutput, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }
    out!("{}", render(result));
}

fn render(result: &RunOutput) -> String {
    let mut text = String::new();
    for line in &result.output {
        let _ = writeln!(text, "{line}");
    }
    let _ = writeln!(
        text,
        "-- {} on {}{}",
        if result.committed {
            "committed"
        } else {
            "rolled back"
        },
        result.profile,
        result
            .journal_entry
            .as_ref()
            .map_or_else(String::new, |entry| format!(", journal entry {entry}"))
    );
    text
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::cli::{Cli, Command};

    #[test]
    fn a_run_must_say_whether_it_commits() {
        let parse = |extra: &[&str]| {
            let mut argv = vec!["fractal", "run", "--file", "fix.abap"];
            argv.extend_from_slice(extra);
            Cli::try_parse_from(argv)
        };
        assert!(parse(&[]).is_err(), "neither");
        assert!(parse(&["--commit", "--rollback"]).is_err(), "both");
        let Command::Run(args) = parse(&["--rollback"]).unwrap().command else {
            panic!("expected run");
        };
        assert!(args.rollback && !args.commit);
    }

    #[test]
    fn the_output_says_how_the_run_ended() {
        let result = RunOutput {
            ok: true,
            profile: "DEV".to_owned(),
            committed: true,
            output: vec!["3 rows".to_owned()],
            journal_entry: Some("e1".to_owned()),
        };
        assert_eq!(
            render(&result),
            "3 rows\n-- committed on DEV, journal entry e1\n"
        );
    }
}
