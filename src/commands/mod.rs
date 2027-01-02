pub mod atc;
pub mod auth;
pub mod binding;
pub mod docs;
pub mod dry_run;
pub mod dump;
pub mod edit_activate;
pub mod edit_check;
pub mod edit_create;
pub mod edit_discard;
pub mod edit_inactive;
pub mod edit_lock_warning;
pub mod edit_object_identity;
pub mod edit_patch;
pub mod edit_read;
pub mod edit_set;
pub mod edit_set_xml;
pub mod guard;
pub mod guard_hook;
pub mod guide;
pub mod internal;
pub mod journal;
pub mod message;
pub mod object;
pub mod object_compare;
pub mod object_delete;
pub mod object_grep;
pub mod object_outline;
pub mod object_show;
pub mod object_versions;
pub mod package;
pub mod package_lifecycle;
pub mod query;
pub mod role;
pub mod run;
pub mod self_update;
pub mod system;
pub mod table;
pub mod table_write;
pub mod text;
pub mod transport;
pub mod undo;
pub mod unit_test;

mod result_set;
mod tabular;

use crate::reported::Reported;
use fractal::{
    config, credentials,
    reportable_error::{Report, ReportableError},
    sap::client::SapClient,
    sap::staged_work::StagedEditPolicy,
    selected_system::SelectedSystem,
};

/// What a write should do about an edit somebody else has staged.
pub fn staged_edit_policy(force: bool, username: &str) -> StagedEditPolicy {
    if force {
        StagedEditPolicy::Overwrite
    } else {
        StagedEditPolicy::Protect(username.to_owned())
    }
}

/// Which layer the caller is actually looking at.
///
/// Asking for a layer is not getting it: SAP serves the other one rather than
/// refusing, and an object that has never been activated declares itself `new`.
pub fn render_version(requested: &'static str, declared: Option<&str>) -> String {
    match declared {
        None => "unknown (the document does not say)".to_owned(),
        Some("new") => "new (never activated)".to_owned(),
        Some(version) if version == requested => version.to_owned(),
        Some(version) => {
            format!("{version} (asked for {requested}; this object has none)")
        }
    }
}

/// The profile this command runs against. Any error from here on names it.
pub fn selected_profile(
    explicit_profile: Option<&str>,
) -> Result<(String, config::Profile), Reported> {
    let loaded = config::load()?;
    let (name, profile) = config::resolve_profile(&loaded.config, explicit_profile)?;
    SelectedSystem {
        profile: name.to_owned(),
        // `--profile` and `FRACTAL_PROFILE` both arrive as `explicit_profile`.
        is_default_profile: explicit_profile.is_none(),
        base_url: profile.base_url.clone(),
        client: profile.client.clone(),
    }
    .select();
    Ok((name.to_owned(), profile.clone()))
}

/// Opens a client for another saved profile on the same system as `own`, for a
/// request sent as that profile's user. The command's own profile stays the
/// one its output and errors name.
pub async fn connect_as(name: &str, own: &config::Profile) -> Result<SapClient, Reported> {
    let loaded = config::load()?;
    let (name, profile) = config::resolve_profile(&loaded.config, Some(name))?;
    let same_url = profile.base_url.trim_end_matches('/') == own.base_url.trim_end_matches('/');
    if !same_url || profile.client != own.client {
        return Err(OtherSystem(name.to_owned()).into());
    }
    let (password, source) = credentials::resolve_password(name, profile)?;
    Ok(SapClient::new(profile, password)?.with_password_source(source))
}

/// Opens a client for a saved profile on another system than `own`.
pub fn connect_other(name: &str, own: &config::Profile) -> Result<SapClient, Reported> {
    let loaded = config::load()?;
    let (name, profile) = config::resolve_profile(&loaded.config, Some(name))?;
    if same_system(&profile.base_url, &own.base_url) {
        return Err(SameSystem(name.to_owned()).into());
    }
    let (password, source) = credentials::resolve_password(name, profile)?;
    Ok(SapClient::new(profile, password)?.with_password_source(source))
}

/// Whether two base URLs reach one system: the same host, whatever the
/// scheme, port or client.
fn same_system(left: &str, right: &str) -> bool {
    let host = |base_url: &str| {
        url::Url::parse(base_url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
    };
    host(left).is_some() && host(left) == host(right)
}

#[cfg(test)]
mod same_system_tests {
    #[test]
    fn one_host_is_one_system_whatever_the_port_or_case() {
        assert!(super::same_system(
            "https://dev.example:8001",
            "http://DEV.example:8000/"
        ));
        assert!(!super::same_system(
            "https://dev.example:8001",
            "https://qas.example:8001"
        ));
        assert!(!super::same_system("not a url", "not a url"));
    }
}

/// A profile on the same system where another system's is needed.
#[derive(Debug, thiserror::Error)]
#[error("profile {0} is on the same system as this command's profile")]
pub struct SameSystem(String);

impl ReportableError for SameSystem {
    fn report(&self) -> Report {
        Report::new("compare_same_system").with_hint(
            "Clients of one system share its repository, so every object would compare identical. Name a profile on another system.",
        )
    }
}

/// `--as` naming a profile on another system or client.
#[derive(Debug, thiserror::Error)]
#[error("profile {0} is on another system or client than this command's profile")]
pub struct OtherSystem(String);

impl ReportableError for OtherSystem {
    fn report(&self) -> Report {
        Report::new("as_profile_other_system").with_hint(
            "--as sends the request as another user of the same system: its profile needs the same URL and client.",
        )
    }
}

/// Resolves the selected profile, loads its keychain password, and opens a
/// `SapClient`. Shared by every command that needs to reach SAP; the profile
/// is returned as an owned value (rather than borrowed from a local config
/// load) so callers that need it past the connection setup — e.g. to read
/// `customer_namespaces` or pass it into a request — don't fight lifetimes.
pub async fn connect(
    explicit_profile: Option<&str>,
) -> Result<(String, config::Profile, SapClient), Reported> {
    let (profile_name, profile) = selected_profile(explicit_profile)?;
    // Not the keychain directly: an environment variable, a password command
    // or an opted-in plain file all supply the password on machines that have
    // no credential store.
    let (password, source) = credentials::resolve_password(&profile_name, &profile)?;
    let client = SapClient::new(&profile, password)?.with_password_source(source);
    Ok((profile_name, profile, client))
}
