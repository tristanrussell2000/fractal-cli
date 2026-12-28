pub mod atc;
pub mod auth;
pub mod binding;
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
pub mod object_delete;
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
pub mod transport;
pub mod undo;
pub mod unit_test;

mod result_set;
mod tabular;

use crate::reported::Reported;
use fractal::{
    config, credentials, sap::client::SapClient, sap::staged_work::StagedEditPolicy,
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
