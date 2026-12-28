use std::fmt::Write as _;
use std::io::{BufRead, IsTerminal, Read, Write};

use serde::Serialize;
use thiserror::Error;

use fractal::reportable_error::{Report, ReportableError};

use crate::cli::{AuthPasswordArgs, AuthSetArgs, LoginArgs, ProfileArgs};
use crate::output::{OutputFormat, print_json};
use crate::reported::Reported;
use fractal::{config, credentials};

/// A failure in the local profile and credential workflow.
///
/// These are CLI-level failures with no SAP request behind them, and several
/// describe a half-completed change — a credential removed but the config not
/// saved — so each variant owns the recovery advice for that exact state.
#[derive(Debug, Error)]
pub enum AuthCommandError {
    #[error("profile '{0}' was not found")]
    ProfileNotFound(String),
    #[error("credential removed, but profile config could not be saved: {0}")]
    ConfigWriteAfterCredentialRemoval(#[source] config::ConfigError),
    #[error("could not read password from stdin: {0}")]
    PasswordStdin(#[source] std::io::Error),
    /// A value was neither passed as a flag nor obtainable by asking.
    #[error("{value} is required")]
    MissingValue {
        value: &'static str,
        flag: &'static str,
    },
    #[error("could not read {value} from the terminal: {source}")]
    Prompt {
        value: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("{0}")]
    PasswordPrompt(#[source] std::io::Error),
    #[error("password cannot be empty")]
    EmptyPassword,
    #[error(
        "profile '{0}' takes its password from a password command; Fractal stores none to change"
    )]
    PasswordFromCommand(String),
    #[error("could not save profile config: {0}")]
    ConfigWrite(#[source] config::ConfigError),
    #[error("profile config saved, but the credential could not be stored: {source}")]
    CredentialStoreAfterConfigSave {
        profile: String,
        /// Boxed to keep this error small: it rides on every `Result` in this
        /// module, and `CredentialError` grew when the credential fallbacks
        /// went in.
        #[source]
        source: Box<credentials::CredentialError>,
    },
}

impl ReportableError for AuthCommandError {
    fn report(&self) -> Report {
        match self {
            Self::ProfileNotFound(_) => Report::new("profile_not_found")
                .with_hint("Run `fractal auth list` to see configured profiles."),
            Self::ConfigWriteAfterCredentialRemoval(error) => error
                .report()
                .with_code("config_write_error_after_credential_removal")
                .with_hint("Retry `fractal auth remove` for this profile; credential deletion is idempotent."),
            Self::PasswordStdin(_) => Report::new("password_stdin_error")
                .with_hint("Provide the password through stdin or omit --password-stdin to use the secure prompt."),
            Self::MissingValue { flag, .. } => Report::new("missing_profile_value")
                .with_hint(format!(
                    "Pass {flag}, or run `fractal auth login` in an interactive terminal to be asked for it."
                )),
            Self::Prompt { .. } => Report::new("prompt_read_error")
                .with_hint("Pass every value as a flag instead; prompting needs a terminal to read from."),
            Self::PasswordPrompt(_) => Report::new("password_prompt_error"),
            Self::EmptyPassword => Report::new("empty_password")
                .with_hint("Provide a non-empty password through the secure prompt or --password-stdin."),
            Self::PasswordFromCommand(_) => Report::new("password_from_command")
                .with_hint("Change the password wherever the command reads it, or run `fractal auth login` without --password-command to have Fractal store one."),
            Self::ConfigWrite(error) => error
                .report()
                .with_code("config_write_error")
                .with_hint("Check that Fractal's application config directory is writable."),
            // The inner error knows why the store refused and what to do
            // instead. Replacing that with "retry" would send the caller round
            // a loop that fails identically — which is what it used to do on a
            // machine with no working keychain.
            Self::CredentialStoreAfterConfigSave { profile, source, .. } => source
                .report()
                .with_code("credential_store_error_after_config_save")
                .led_by(&format!("The profile '{profile}' is saved; only the password was not stored.")),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct AuthLoginResult {
    ok: bool,
    profile: String,
    config_path: String,
    became_default: bool,
    /// Where the password now lives: `os_keychain`, `plaintext_file`, or
    /// `password_command` when Fractal keeps nothing at all.
    password_storage: String,
    /// The password was stored unencrypted, or will not be used.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    warnings: Vec<String>,
    message: String,
}

#[derive(Debug, Serialize)]
pub struct AuthPasswordResult {
    ok: bool,
    profile: String,
    /// `os_keychain` or `plaintext_file`.
    password_storage: String,
    /// The password was stored unencrypted, or will not be used.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    warnings: Vec<String>,
    message: String,
}

#[derive(Debug, Serialize)]
pub struct AuthListResult {
    ok: bool,
    config_path: String,
    default_profile: Option<String>,
    profiles: Vec<AuthProfileSummary>,
}

#[derive(Debug, Serialize)]
struct AuthProfileSummary {
    name: String,
    base_url: String,
    client: String,
    username: String,
    insecure_tls: bool,
    customer_namespaces: Vec<String>,
    /// Absent when the profile grants every package.
    #[serde(skip_serializing_if = "Option::is_none")]
    edit_packages: Option<Vec<String>>,
    allow_temporary_package: bool,
    allow_run: bool,
    /// Where a connection would take the password from: `environment`,
    /// `password_command`, `plaintext_file`, `os_keychain`, `missing`, or
    /// `unavailable` when the store could not be read.
    credential: String,
    /// The variable, when `credential` is `environment`.
    #[serde(skip_serializing_if = "Option::is_none")]
    credential_variable: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    credential_error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct AuthRemoveResult {
    ok: bool,
    profile: String,
    config_path: String,
    removed_default: bool,
    message: String,
}

pub fn auth_list() -> Result<AuthListResult, Reported> {
    let loaded = config::load()?;
    let profiles = loaded
        .config
        .profiles
        .iter()
        .map(|(name, profile)| {
            let (credential, credential_variable, credential_error) =
                match credentials::password_source(name, profile) {
                    Ok(Some(source)) => (
                        source.code().to_owned(),
                        source.variable().map(str::to_owned),
                        None,
                    ),
                    Ok(None) => (
                        "missing".to_owned(),
                        None,
                        Some(credentials::CredentialError::Missing(name.clone()).to_string()),
                    ),
                    Err(error) => ("unavailable".to_owned(), None, Some(error.to_string())),
                };

            AuthProfileSummary {
                name: name.clone(),
                base_url: profile.base_url.clone(),
                client: profile.client.clone(),
                username: profile.username.clone(),
                insecure_tls: profile.insecure_tls,
                customer_namespaces: profile.customer_namespaces.clone(),
                edit_packages: profile.edit_packages.clone(),
                allow_temporary_package: profile.allow_temporary_package,
                allow_run: profile.allow_run,
                credential,
                credential_variable,
                credential_error,
            }
        })
        .collect();

    Ok(AuthListResult {
        ok: true,
        config_path: loaded.path.display().to_string(),
        default_profile: loaded.config.default_profile,
        profiles,
    })
}

// The flags are the JSON contract: each answers a question a caller must be
// able to ask without parsing prose.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Serialize)]
pub struct AuthSetResult {
    ok: bool,
    profile: String,
    config_path: String,
    customer_namespaces: Vec<String>,
    /// Absent when the profile grants every package.
    #[serde(skip_serializing_if = "Option::is_none")]
    edit_packages: Option<Vec<String>>,
    allow_temporary_package: bool,
    allow_run: bool,
    restricts_packages: bool,
    /// The default profile as it stands after this command.
    #[serde(skip_serializing_if = "Option::is_none")]
    default_profile: Option<String>,
    /// Whether this command is what made it the default.
    is_new_default: bool,
}

/// Changes what a profile is allowed to edit, and nothing else.
///
/// Deliberately not part of `auth login`: that command rebuilds the whole
/// profile from its flags, so using it to add a package pattern would reset the
/// customer namespaces and drop `password_command`, and it would demand a
/// password to change a permission.
pub fn auth_set(
    explicit_profile: Option<&str>,
    args: &AuthSetArgs,
) -> Result<AuthSetResult, Reported> {
    let mut loaded = config::load()?;
    let name = match args.name.as_deref() {
        Some(name) => name.to_owned(),
        None => config::resolve_profile(&loaded.config, explicit_profile)?
            .0
            .to_owned(),
    };
    let profile = loaded
        .config
        .profiles
        .get_mut(&name)
        .ok_or_else(|| AuthCommandError::ProfileNotFound(name.clone()))?;

    apply_edit_policy_args(profile, args);
    let policy = profile.edit_policy();
    let allow_run = profile.allow_run;

    let is_new_default =
        args.default && set_default_profile(&mut loaded.config.default_profile, &name);
    let config_path = config::save(&loaded.config).map_err(AuthCommandError::ConfigWrite)?;

    Ok(AuthSetResult {
        ok: true,
        profile: name,
        config_path: config_path.display().to_string(),
        customer_namespaces: policy.customer_namespaces.clone(),
        edit_packages: policy.edit_packages.clone(),
        allow_temporary_package: policy.allow_temporary_package,
        allow_run,
        restricts_packages: policy.restricts_packages(),
        default_profile: loaded.config.default_profile.clone(),
        is_new_default,
    })
}

/// Points the default at this profile. Returns whether that changed anything.
fn set_default_profile(current: &mut Option<String>, name: &str) -> bool {
    let changed = current.as_deref() != Some(name);
    *current = Some(name.to_owned());
    changed
}

/// Applies only the flags that were actually given.
///
/// Kept separate from the command so it can be tested without reading or
/// writing the caller's real configuration file. Each field is independent, so
/// one setting can be adjusted without restating the others.
fn apply_edit_policy_args(profile: &mut config::Profile, args: &AuthSetArgs) {
    if args.any_package {
        // Back to unrestricted. Without this there is no way out of a
        // restriction except hand-editing the file, which would make the
        // setting feel like a trap rather than a preference.
        profile.edit_packages = None;
    } else if args.no_package {
        profile.edit_packages = Some(Vec::new());
    } else if !args.package.is_empty() {
        profile.edit_packages = Some(args.package.clone());
    }
    if !args.namespace.is_empty() {
        profile.customer_namespaces.clone_from(&args.namespace);
    }
    if let Some(allow) = args.allow_temporary_package {
        profile.allow_temporary_package = allow;
    }
    if let Some(allow) = args.allow_run {
        profile.allow_run = allow;
    }
}

pub fn auth_remove(args: &ProfileArgs) -> Result<AuthRemoveResult, Reported> {
    let mut loaded = config::load()?;
    if !loaded.config.profiles.contains_key(&args.name) {
        return Err(AuthCommandError::ProfileNotFound(args.name.clone()).into());
    }

    let removed_default = loaded.config.default_profile.as_deref() == Some(args.name.as_str());
    // Both stores, not whichever one this machine happens to have: leaving a
    // password behind in a file after "remove" reported success would be the
    // worst possible outcome of this command.
    credentials::delete_plaintext_password(&args.name)?;
    // No credential store on this machine means nothing of ours can be in one,
    // so there is nothing to remove. Failing here would make `remove`
    // impossible on exactly the machines that keep passwords elsewhere.
    if let Err(error) = credentials::delete_password(&args.name)
        && !matches!(error, credentials::CredentialError::StoreUnavailable(_))
    {
        return Err(error.into());
    }
    config::remove_profile(&mut loaded.config, &args.name);
    let config_path = config::save(&loaded.config)
        .map_err(AuthCommandError::ConfigWriteAfterCredentialRemoval)?;

    let message = if removed_default {
        "Profile removed. No default profile is set; pass --profile <name> for commands or set a new default with `fractal auth login <name> --default`.".to_owned()
    } else {
        "Profile and credential removed.".to_owned()
    };

    Ok(AuthRemoveResult {
        ok: true,
        profile: args.name.clone(),
        config_path: config_path.display().to_string(),
        removed_default,
        message,
    })
}

/// The four values that identify a profile, however the caller supplied them.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LoginDetails {
    name: String,
    url: String,
    client: String,
    username: String,
}

/// Fills in whatever the caller did not pass as a flag.
///
/// Flags win where present, so a scripted call behaves exactly as before and
/// never blocks on a prompt. Only the gaps are asked for, and only when there
/// is a terminal to ask: without one, a missing value is an error naming the
/// flag rather than a process that hangs waiting on a pipe.
fn resolve_login_details<R: BufRead, W: Write>(
    args: &LoginArgs,
    interactive: bool,
    input: &mut R,
    output: &mut W,
) -> Result<LoginDetails, AuthCommandError> {
    Ok(LoginDetails {
        name: resolve_value(
            args.name.as_deref(),
            "a profile name",
            "the profile name as the first argument",
            "Profile name (for example DEV)",
            interactive,
            input,
            output,
        )?,
        url: resolve_value(
            args.url.as_deref(),
            "a base URL",
            "--url",
            "SAP base URL (for example https://sap.example:8001)",
            interactive,
            input,
            output,
        )?
        .trim_end_matches('/')
        .to_owned(),
        client: resolve_value(
            args.client.as_deref(),
            "a SAP client",
            "--client",
            "SAP client (for example 100)",
            interactive,
            input,
            output,
        )?,
        username: resolve_value(
            args.username.as_deref(),
            "a username",
            "--username",
            "SAP username",
            interactive,
            input,
            output,
        )?,
    })
}

fn resolve_value<R: BufRead, W: Write>(
    supplied: Option<&str>,
    value: &'static str,
    flag: &'static str,
    prompt: &str,
    interactive: bool,
    input: &mut R,
    output: &mut W,
) -> Result<String, AuthCommandError> {
    // An empty flag is treated as absent rather than accepted: a blank profile
    // name or URL cannot be used later, so asking beats storing it.
    if let Some(supplied) = supplied
        .map(str::trim)
        .filter(|supplied| !supplied.is_empty())
    {
        return Ok(supplied.to_owned());
    }
    if !interactive {
        return Err(AuthCommandError::MissingValue { value, flag });
    }

    loop {
        write!(output, "{prompt}: ")
            .and_then(|()| output.flush())
            .map_err(|source| AuthCommandError::Prompt { value, source })?;

        let mut line = String::new();
        let read = input
            .read_line(&mut line)
            .map_err(|source| AuthCommandError::Prompt { value, source })?;
        if read == 0 {
            // End of input: nobody is there to answer, so this is the same
            // situation as having no terminal at all.
            return Err(AuthCommandError::MissingValue { value, flag });
        }

        let answer = line.trim();
        if !answer.is_empty() {
            return Ok(answer.to_owned());
        }
        let _ = writeln!(output, "That cannot be empty.");
    }
}

pub fn auth_login(args: &LoginArgs) -> Result<AuthLoginResult, Reported> {
    // Prompts read the terminal, so they are only offered when there is one.
    let interactive = std::io::stdin().is_terminal();
    let details = {
        let stdin = std::io::stdin();
        let mut input = stdin.lock();
        // Prompts go to stderr so that stdout stays the command's result.
        let mut output = std::io::stderr();
        resolve_login_details(args, interactive, &mut input, &mut output)?
    };

    // A password command supplies the secret on every use, so there is nothing
    // to ask for and nothing to keep. Asking anyway would collect a password
    // that is then never read.
    let password = if args.password_command.is_some() {
        None
    } else {
        Some(read_new_password(args.password_stdin, interactive)?)
    };

    let mut loaded = config::load()?;
    let profile = config::Profile {
        base_url: details.url.clone(),
        client: details.client.clone(),
        username: details.username.clone(),
        insecure_tls: args.insecure_tls,
        customer_namespaces: if args.namespace.is_empty() {
            vec!["Z*".to_owned(), "Y*".to_owned()]
        } else {
            args.namespace.clone()
        },
        password_command: args.password_command.clone(),
        allow_run: false,
        edit_packages: (!args.package.is_empty()).then(|| args.package.clone()),
        allow_temporary_package: true,
    };
    let became_default = config::update_profile(
        &mut loaded.config,
        details.name.clone(),
        profile,
        args.default,
    );

    let config_path = config::save(&loaded.config).map_err(AuthCommandError::ConfigWrite)?;
    let storage = store_password(&details.name, password.as_deref(), args.store_plaintext)
        .map_err(|source| AuthCommandError::CredentialStoreAfterConfigSave {
            profile: details.name.clone(),
            source: Box::new(source),
        })?;

    Ok(AuthLoginResult {
        ok: true,
        profile: details.name,
        config_path: config_path.display().to_string(),
        became_default,
        password_storage: storage.description.to_owned(),
        warnings: storage.warnings,
        message: if became_default {
            "Profile saved and selected as the default profile.".to_owned()
        } else {
            "Profile saved; the existing default profile was preserved.".to_owned()
        },
    })
}

/// Where the password went, and whether that is worth warning about.
struct PasswordStorage {
    description: &'static str,
    warnings: Vec<String>,
}

/// Reads a new password from stdin or the secure prompt. Never empty.
fn read_new_password(password_stdin: bool, interactive: bool) -> Result<String, AuthCommandError> {
    let password = if password_stdin {
        let mut password = String::new();
        std::io::stdin()
            .read_to_string(&mut password)
            .map_err(AuthCommandError::PasswordStdin)?;
        password.trim_end_matches(['\r', '\n']).to_owned()
    } else if interactive {
        rpassword::prompt_password("Password: ").map_err(AuthCommandError::PasswordPrompt)?
    } else {
        // The secure prompt needs a terminal. Saying so beats letting it fail
        // with whatever error reading a pipe produces.
        return Err(AuthCommandError::MissingValue {
            value: "a password",
            flag: "--password-stdin",
        });
    };
    if password.is_empty() {
        return Err(AuthCommandError::EmptyPassword);
    }
    Ok(password)
}

/// Changes a profile's stored password and nothing else.
///
/// The password stays where it was kept: the plaintext file if the profile has
/// an entry there, otherwise the OS credential store. `--store-plaintext`
/// moves it to the file.
pub fn auth_password(
    explicit_profile: Option<&str>,
    args: &AuthPasswordArgs,
) -> Result<AuthPasswordResult, Reported> {
    let loaded = config::load()?;
    let name = match args.name.as_deref() {
        Some(name) => name.to_owned(),
        None => config::resolve_profile(&loaded.config, explicit_profile)?
            .0
            .to_owned(),
    };
    let profile = loaded
        .config
        .profiles
        .get(&name)
        .ok_or_else(|| AuthCommandError::ProfileNotFound(name.clone()))?;
    if profile.password_command.is_some() {
        return Err(AuthCommandError::PasswordFromCommand(name).into());
    }

    let password = read_new_password(args.password_stdin, std::io::stdin().is_terminal())?;
    let store_plaintext = args.store_plaintext || credentials::has_plaintext_password(&name)?;
    let storage = store_password(&name, Some(&password), store_plaintext)?;
    Ok(AuthPasswordResult {
        ok: true,
        profile: name,
        password_storage: storage.description.to_owned(),
        warnings: storage.warnings,
        message: "Password changed; the rest of the profile is unchanged.".to_owned(),
    })
}

pub fn print_auth_password(result: &AuthPasswordResult, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }
    out!("{}", render_auth_password_readable(result));
}

fn render_auth_password_readable(result: &AuthPasswordResult) -> String {
    let mut output = String::new();
    let _ = writeln!(output, "profile: {}", result.profile);
    let _ = writeln!(output, "password: {}", result.password_storage);
    for warning in &result.warnings {
        let _ = writeln!(output, "warning: {warning}");
    }
    let _ = writeln!(output, "{}", result.message);
    output
}

/// Warns when an environment variable will be used instead of what was just
/// stored. Nothing else reports it, and the stale value keeps failing.
fn overridden_warning(profile_name: &str) -> Option<String> {
    credentials::overriding_password_variable(profile_name).map(|variable| {
        format!(
            "{variable} is set and takes precedence, so this password will not be used until it is unset or corrected."
        )
    })
}

/// Puts the password wherever the caller chose.
///
/// Three outcomes: no password at all when a command supplies it on each use,
/// a plain file when the caller explicitly asked for one, or the OS credential
/// store. The plaintext choice is never reached by falling back — a machine
/// with no keychain gets an error naming the options instead, so the downgrade
/// is always something the caller asked for.
fn store_password(
    profile_name: &str,
    password: Option<&str>,
    store_plaintext: bool,
) -> Result<PasswordStorage, credentials::CredentialError> {
    let overridden = overridden_warning(profile_name);
    let Some(password) = password else {
        return Ok(PasswordStorage {
            description: "password_command",
            warnings: overridden.into_iter().collect(),
        });
    };

    if store_plaintext {
        let path = credentials::save_plaintext_password(profile_name, password)?;
        return Ok(PasswordStorage {
            description: "plaintext_file",
            warnings: std::iter::once(format!(
                "The password is stored unencrypted in {}, readable only by your user. Anything that can read your files can read it.",
                path.display()
            ))
            .chain(overridden)
            .collect(),
        });
    }

    credentials::save_password(profile_name, password)?;
    // A plaintext entry outranks the credential store, so leaving one behind
    // would keep the old password in use.
    credentials::delete_plaintext_password(profile_name)?;
    Ok(PasswordStorage {
        description: "os_keychain",
        warnings: overridden.into_iter().collect(),
    })
}

pub fn print_auth_login(result: &AuthLoginResult, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }

    out!("{}", render_auth_login_readable(result));
}

fn render_auth_login_readable(result: &AuthLoginResult) -> String {
    let mut output = String::new();
    let _ = writeln!(output, "profile: {}", result.profile);
    let _ = writeln!(output, "config: {}", result.config_path);
    let _ = writeln!(output, "default profile: {}", yes_no(result.became_default));
    let _ = writeln!(output, "password: {}", result.password_storage);
    for warning in &result.warnings {
        let _ = writeln!(output, "warning: {warning}");
    }
    let _ = writeln!(output, "{}", result.message);
    output
}

pub fn print_auth_list(result: &AuthListResult, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }

    out!("{}", render_auth_list_readable(result));
}

fn render_auth_list_readable(result: &AuthListResult) -> String {
    let mut output = String::new();
    let _ = writeln!(output, "config: {}", result.config_path);
    let _ = writeln!(
        output,
        "default profile: {}",
        result.default_profile.as_deref().unwrap_or("(none)")
    );
    if result.profiles.is_empty() {
        let _ = writeln!(output, "profiles: (none)");
        return output;
    }

    let _ = writeln!(output, "profiles:");
    for profile in &result.profiles {
        // The default profile is the one every command uses without --profile,
        // so it is worth spotting at a glance.
        let marker = if result.default_profile.as_deref() == Some(profile.name.as_str()) {
            "*"
        } else {
            " "
        };
        let _ = writeln!(output, "  {marker} {}", profile.name);
        let _ = writeln!(output, "      url: {}", profile.base_url);
        let _ = writeln!(
            output,
            "      client {} user {}{}",
            profile.client,
            profile.username,
            if profile.insecure_tls {
                "  (TLS verification off)"
            } else {
                ""
            }
        );
        let _ = writeln!(
            output,
            "      credential: {}{}{}",
            profile.credential,
            profile
                .credential_variable
                .as_deref()
                .map_or_else(String::new, |variable| format!(
                    " ({variable}, ahead of anything stored)"
                )),
            profile
                .credential_error
                .as_deref()
                .map_or_else(String::new, |error| format!(" - {error}"))
        );
        let _ = writeln!(
            output,
            "      namespaces: {}",
            render_patterns(&profile.customer_namespaces)
        );
        let _ = writeln!(
            output,
            "      edit packages: {}",
            render_edit_packages(profile.edit_packages.as_deref())
        );
        let _ = writeln!(
            output,
            "      temporary package: {}",
            if profile.allow_temporary_package {
                "allowed"
            } else {
                "not allowed"
            }
        );
        if profile.allow_run {
            let _ = writeln!(output, "      fractal run: allowed");
        }
    }
    output
}

pub fn print_auth_set(result: &AuthSetResult, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }

    out!("{}", render_auth_set_readable(result));
}

fn render_auth_set_readable(result: &AuthSetResult) -> String {
    let mut output = String::new();
    let _ = writeln!(
        output,
        "profile: {}{}",
        result.profile,
        if result.is_new_default {
            "  (now the default)"
        } else {
            ""
        }
    );
    let _ = writeln!(output, "config: {}", result.config_path);
    let _ = writeln!(
        output,
        "namespaces: {}",
        render_patterns(&result.customer_namespaces)
    );
    let _ = writeln!(
        output,
        "edit packages: {}",
        render_edit_packages(result.edit_packages.as_deref())
    );
    let _ = writeln!(
        output,
        "temporary package: {}",
        if result.allow_temporary_package {
            "allowed"
        } else {
            "not allowed"
        }
    );
    let _ = writeln!(
        output,
        "fractal run: {}",
        if result.allow_run {
            "allowed"
        } else {
            "not allowed"
        }
    );
    output
}

pub fn print_auth_remove(result: &AuthRemoveResult, output: OutputFormat) {
    if matches!(output, OutputFormat::Json) {
        print_json(result);
        return;
    }

    out!("{}", render_auth_remove_readable(result));
}

fn render_auth_remove_readable(result: &AuthRemoveResult) -> String {
    let mut output = String::new();
    let _ = writeln!(output, "profile: {} removed", result.profile);
    let _ = writeln!(output, "config: {}", result.config_path);
    let _ = writeln!(output, "{}", result.message);
    output
}

/// An empty pattern list is a real setting, not missing data: it means the
/// profile may edit nothing.
fn render_edit_packages(packages: Option<&[String]>) -> String {
    match packages {
        None => "any package".to_owned(),
        Some([]) => "none".to_owned(),
        Some(packages) => packages.join(", "),
    }
}

fn render_patterns(patterns: &[String]) -> String {
    if patterns.is_empty() {
        return "(none)".to_owned();
    }

    patterns.join(", ")
}

const fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::AuthSetArgs;

    #[test]
    fn readable_list_output_marks_the_default_and_names_a_credential_problem() {
        let result = AuthListResult {
            ok: true,
            config_path: "/home/u/.config/fractal/config.toml".to_owned(),
            default_profile: Some("dev".to_owned()),
            profiles: vec![
                AuthProfileSummary {
                    name: "dev".to_owned(),
                    base_url: "https://sap.example:44300".to_owned(),
                    client: "900".to_owned(),
                    username: "ZSAMPLE".to_owned(),
                    insecure_tls: false,
                    customer_namespaces: vec!["Z*".to_owned(), "Y*".to_owned()],
                    edit_packages: Some(vec!["ZAPP*".to_owned()]),
                    allow_temporary_package: true,
                    allow_run: false,
                    credential: "environment".to_owned(),
                    credential_variable: Some("FRACTAL_PASSWORD_DEV".to_owned()),
                    credential_error: None,
                },
                AuthProfileSummary {
                    name: "qas".to_owned(),
                    base_url: "https://sap3.example:44300".to_owned(),
                    client: "900".to_owned(),
                    username: "ZSAMPLE".to_owned(),
                    insecure_tls: true,
                    customer_namespaces: Vec::new(),
                    edit_packages: None,
                    allow_temporary_package: false,
                    allow_run: false,
                    credential: "missing".to_owned(),
                    credential_variable: None,
                    credential_error: Some("no password stored for profile 'qas'".to_owned()),
                },
            ],
        };

        let rendered = render_auth_list_readable(&result);

        assert!(rendered.contains("  * dev"));
        assert!(rendered.contains("    qas"));
        assert!(rendered.contains("edit packages: ZAPP*"));
        assert!(rendered.contains("edit packages: any package"));
        assert!(rendered.contains("credential: missing - no password stored"));
        assert!(
            rendered.contains(
                "credential: environment (FRACTAL_PASSWORD_DEV, ahead of anything stored)"
            )
        );
        assert!(rendered.contains("(TLS verification off)"));
        assert!(rendered.contains("namespaces: Z*, Y*"));
    }

    #[test]
    fn readable_set_output_says_when_a_profile_may_edit_nothing() {
        let result = AuthSetResult {
            ok: true,
            profile: "dev".to_owned(),
            config_path: "/home/u/.config/fractal/config.toml".to_owned(),
            customer_namespaces: vec!["Z*".to_owned()],
            edit_packages: Some(Vec::new()),
            allow_temporary_package: false,
            allow_run: false,
            restricts_packages: true,
            default_profile: Some("dev".to_owned()),
            is_new_default: false,
        };

        let rendered = render_auth_set_readable(&result);

        assert!(rendered.contains("edit packages: none"));
        assert!(rendered.contains("temporary package: not allowed"));
    }

    #[test]
    fn readable_set_output_says_when_the_default_moved() {
        let result = AuthSetResult {
            ok: true,
            profile: "DEV".to_owned(),
            config_path: "/home/u/.config/fractal/config.toml".to_owned(),
            customer_namespaces: vec!["Z*".to_owned()],
            edit_packages: None,
            allow_temporary_package: true,
            allow_run: false,
            restricts_packages: false,
            default_profile: Some("DEV".to_owned()),
            is_new_default: true,
        };

        assert!(render_auth_set_readable(&result).contains("now the default"));
    }

    #[test]
    fn readable_login_output_keeps_the_plaintext_warning() {
        let result = AuthLoginResult {
            ok: true,
            profile: "dev".to_owned(),
            config_path: "/home/u/.config/fractal/config.toml".to_owned(),
            became_default: true,
            password_storage: "plaintext_file".to_owned(),
            warnings: vec!["The password is stored unencrypted.".to_owned()],
            message: "Profile saved and selected as the default profile.".to_owned(),
        };

        let rendered = render_auth_login_readable(&result);

        assert!(rendered.contains("default profile: yes"));
        assert!(rendered.contains("password: plaintext_file"));
        assert!(rendered.contains("warning: The password is stored unencrypted."));
    }

    fn set_args() -> AuthSetArgs {
        AuthSetArgs {
            name: None,
            package: Vec::new(),
            no_package: false,
            any_package: false,
            namespace: Vec::new(),
            allow_temporary_package: None,
            allow_run: None,
            default: false,
        }
    }

    #[test]
    fn makes_a_profile_the_default() {
        let mut current = Some("qas".to_owned());
        assert!(set_default_profile(&mut current, "DEV"));
        assert_eq!(current.as_deref(), Some("DEV"));
    }

    #[test]
    fn setting_the_default_it_already_has_changes_nothing() {
        let mut current = Some("DEV".to_owned());
        assert!(!set_default_profile(&mut current, "DEV"));
        assert_eq!(current.as_deref(), Some("DEV"));
    }

    #[test]
    fn sets_the_first_default_when_there_is_none() {
        let mut current = None;
        assert!(set_default_profile(&mut current, "DEV"));
        assert_eq!(current.as_deref(), Some("DEV"));
    }

    fn configured_profile() -> config::Profile {
        config::Profile {
            base_url: "https://sap.example:8001".to_owned(),
            client: "100".to_owned(),
            username: "developer".to_owned(),
            insecure_tls: false,
            customer_namespaces: vec!["Z*".to_owned(), "Y*".to_owned()],
            password_command: Some("pass show sap/dev".to_owned()),
            allow_run: false,
            edit_packages: None,
            allow_temporary_package: true,
        }
    }

    #[test]
    fn setting_packages_leaves_every_other_profile_field_alone() {
        let mut profile = configured_profile();
        let args = AuthSetArgs {
            package: vec!["ZPROJ*".to_owned()],
            ..set_args()
        };
        apply_edit_policy_args(&mut profile, &args);

        assert_eq!(profile.edit_packages, Some(vec!["ZPROJ*".to_owned()]));
        // The reason this is not `auth login`: that command would have reset
        // the namespaces to the defaults and dropped the password command.
        assert_eq!(profile.customer_namespaces, vec!["Z*", "Y*"]);
        assert_eq!(
            profile.password_command.as_deref(),
            Some("pass show sap/dev")
        );
        assert_eq!(profile.username, "developer");
    }

    #[test]
    fn no_package_is_the_explicit_off_switch() {
        let mut profile = configured_profile();
        profile.edit_packages = Some(vec!["ZPROJ*".to_owned()]);
        apply_edit_policy_args(
            &mut profile,
            &AuthSetArgs {
                no_package: true,
                ..set_args()
            },
        );

        // Empty, not absent: absent would grant everything.
        assert_eq!(profile.edit_packages, Some(Vec::new()));
        assert!(profile.edit_policy().restricts_packages());
    }

    #[test]
    fn a_restriction_can_be_lifted_again() {
        let mut profile = configured_profile();
        profile.edit_packages = Some(vec!["ZPROJ*".to_owned()]);
        apply_edit_policy_args(
            &mut profile,
            &AuthSetArgs {
                any_package: true,
                ..set_args()
            },
        );

        // Absent, not empty: empty would mean "nothing is editable".
        assert_eq!(profile.edit_packages, None);
        assert!(!profile.edit_policy().restricts_packages());
    }

    #[test]
    fn omitted_flags_change_nothing() {
        let mut profile = configured_profile();
        profile.edit_packages = Some(vec!["ZPROJ*".to_owned()]);
        profile.allow_temporary_package = false;
        apply_edit_policy_args(&mut profile, &set_args());

        assert_eq!(profile.edit_packages, Some(vec!["ZPROJ*".to_owned()]));
        assert!(!profile.allow_temporary_package);
        assert_eq!(profile.customer_namespaces, vec!["Z*", "Y*"]);
    }

    #[test]
    fn scratch_access_can_be_turned_off_and_back_on() {
        let mut profile = configured_profile();
        apply_edit_policy_args(
            &mut profile,
            &AuthSetArgs {
                allow_temporary_package: Some(false),
                ..set_args()
            },
        );
        assert!(!profile.allow_temporary_package);

        apply_edit_policy_args(
            &mut profile,
            &AuthSetArgs {
                allow_temporary_package: Some(true),
                ..set_args()
            },
        );
        assert!(profile.allow_temporary_package);
    }

    use clap::Parser;

    use super::{
        AuthCommandError, LoginArgs, LoginDetails, apply_edit_policy_args, config, credentials,
        resolve_login_details,
    };
    use crate::cli::{AuthCommand, Cli, Command};
    use fractal::reportable_error::ReportableError;

    fn args(
        name: Option<&str>,
        url: Option<&str>,
        client: Option<&str>,
        username: Option<&str>,
    ) -> LoginArgs {
        LoginArgs {
            name: name.map(str::to_owned),
            url: url.map(str::to_owned),
            client: client.map(str::to_owned),
            username: username.map(str::to_owned),
            insecure_tls: false,
            namespace: Vec::new(),
            package: Vec::new(),
            default: false,
            password_stdin: false,
            password_command: None,
            store_plaintext: false,
        }
    }

    /// Runs the resolution against scripted answers, as a terminal would give.
    fn answered(
        args: &LoginArgs,
        answers: &str,
    ) -> Result<(LoginDetails, String), AuthCommandError> {
        let mut input = answers.as_bytes();
        let mut output = Vec::new();
        let details = resolve_login_details(args, true, &mut input, &mut output)?;
        Ok((details, String::from_utf8(output).unwrap()))
    }

    #[test]
    fn asks_for_every_value_in_order_when_none_were_passed() {
        let (details, prompts) = answered(
            &args(None, None, None, None),
            "DEV\nhttps://sap.example:8001\n100\nmparker\n",
        )
        .unwrap();

        assert_eq!(details.name, "DEV");
        assert_eq!(details.url, "https://sap.example:8001");
        assert_eq!(details.client, "100");
        assert_eq!(details.username, "mparker");
        // Asked in the order a person would expect to answer them.
        let order: Vec<_> = ["Profile name", "SAP base URL", "SAP client", "SAP username"]
            .iter()
            .map(|label| prompts.find(label).expect("every value is prompted for"))
            .collect();
        assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{prompts}");
    }

    #[test]
    fn asks_only_for_what_the_flags_left_out() {
        // A half-scripted call must not re-ask for what it already said.
        let (details, prompts) = answered(
            &args(Some("DEV"), Some("https://sap.example:8001"), None, None),
            "100\nmparker\n",
        )
        .unwrap();

        assert_eq!(details.client, "100");
        assert_eq!(details.username, "mparker");
        assert!(!prompts.contains("Profile name"), "{prompts}");
        assert!(!prompts.contains("SAP base URL"), "{prompts}");
    }

    #[test]
    fn flags_alone_never_touch_the_terminal() {
        // The scripted path must not block on a prompt, so nothing is read and
        // nothing is written even when a terminal is available.
        let (details, prompts) = answered(
            &args(
                Some("DEV"),
                Some("https://sap.example:8001/"),
                Some("100"),
                Some("mparker"),
            ),
            "",
        )
        .unwrap();

        assert!(prompts.is_empty(), "{prompts}");
        // A trailing slash would double up when paths are appended.
        assert_eq!(details.url, "https://sap.example:8001");
    }

    #[test]
    fn a_missing_value_without_a_terminal_names_the_flag_to_pass() {
        let mut input = std::io::empty();
        let mut output = Vec::new();

        let error = resolve_login_details(
            &args(
                None,
                Some("https://sap.example:8001"),
                Some("100"),
                Some("mparker"),
            ),
            false,
            &mut input,
            &mut output,
        )
        .unwrap_err();

        assert_eq!(error.code(), "missing_profile_value");
        assert!(error.hint().unwrap().contains("first argument"));
        // Nothing was asked, because there is nobody to answer.
        assert!(output.is_empty());
    }

    #[test]
    fn an_empty_flag_is_treated_as_absent_rather_than_stored() {
        // A blank profile name cannot select anything later, so it is asked
        // for rather than written to the config.
        let (details, prompts) = answered(
            &args(
                Some("   "),
                Some("https://sap.example:8001"),
                Some("100"),
                Some("mparker"),
            ),
            "DEV\n",
        )
        .unwrap();

        assert_eq!(details.name, "DEV");
        assert!(prompts.contains("Profile name"));
    }

    #[test]
    fn an_empty_answer_is_asked_again() {
        let (details, prompts) = answered(
            &args(
                None,
                Some("https://sap.example:8001"),
                Some("100"),
                Some("mparker"),
            ),
            "\n\nDEV\n",
        )
        .unwrap();

        assert_eq!(details.name, "DEV");
        assert_eq!(prompts.matches("That cannot be empty.").count(), 2);
    }

    #[test]
    fn input_that_ends_mid_prompt_is_the_same_as_having_no_terminal() {
        // Otherwise the loop would spin forever on a closed pipe.
        let error = answered(&args(None, None, None, None), "DEV\n").unwrap_err();

        assert_eq!(error.code(), "missing_profile_value");
        assert!(error.hint().unwrap().contains("--url"));
    }

    #[test]
    fn parses_auth_login_options_from_cli() {
        let cli = Cli::try_parse_from([
            "fractal",
            "auth",
            "login",
            "DEV_100",
            "--url",
            "https://sap.example:8001",
            "--client",
            "903",
            "--username",
            "mparker",
            "--insecure-tls",
            "--namespace",
            "Z*",
            "--namespace",
            "Y*",
            "--default",
            "--password-stdin",
        ])
        .unwrap();

        let Command::Auth {
            command: AuthCommand::Login(args),
        } = cli.command
        else {
            panic!("expected auth login command");
        };
        assert_eq!(args.name.as_deref(), Some("DEV_100"));
        assert_eq!(args.url.as_deref(), Some("https://sap.example:8001"));
        assert_eq!(args.client.as_deref(), Some("903"));
        assert_eq!(args.username.as_deref(), Some("mparker"));
        assert!(args.insecure_tls);
        assert_eq!(args.namespace, vec!["Z*", "Y*"]);
        assert!(args.default);
        assert!(args.password_stdin);
    }

    #[test]
    fn auth_password_takes_only_the_password_flags() {
        let cli = Cli::try_parse_from(["fractal", "auth", "password", "dev", "--password-stdin"])
            .unwrap();
        let Command::Auth {
            command: AuthCommand::Password(args),
        } = cli.command
        else {
            panic!("expected auth password command");
        };
        assert_eq!(args.name.as_deref(), Some("dev"));
        assert!(args.password_stdin);
        assert!(!args.store_plaintext);
        assert!(
            Cli::try_parse_from(["fractal", "auth", "password", "--url", "https://x"]).is_err(),
            "nothing but the password changes"
        );
    }

    #[test]
    fn a_profile_with_a_password_command_says_where_to_change_it() {
        let error = AuthCommandError::PasswordFromCommand("dev".to_owned());
        assert_eq!(error.code(), "password_from_command");
        assert!(error.hint().unwrap().contains("--password-command"));
    }

    #[test]
    fn auth_login_options_default_to_prompted_password_and_no_namespace_override() {
        let cli = Cli::try_parse_from([
            "fractal",
            "auth",
            "login",
            "DEV_100",
            "--url",
            "https://sap.example:8001",
            "--client",
            "903",
            "--username",
            "mparker",
        ])
        .unwrap();

        let Command::Auth {
            command: AuthCommand::Login(args),
        } = cli.command
        else {
            panic!("expected auth login command");
        };
        assert!(!args.insecure_tls);
        assert!(args.namespace.is_empty());
        assert!(!args.default);
        assert!(!args.password_stdin);
    }

    #[test]
    fn parses_auth_list_command_from_cli() {
        let cli = Cli::try_parse_from(["fractal", "auth", "list"]).unwrap();

        assert!(matches!(
            cli.command,
            Command::Auth {
                command: AuthCommand::List
            }
        ));
    }

    #[test]
    fn parses_auth_remove_options_from_cli() {
        let cli = Cli::try_parse_from(["fractal", "auth", "remove", "DEV_100"]).unwrap();

        let Command::Auth {
            command: AuthCommand::Remove(args),
        } = cli.command
        else {
            panic!("expected auth remove command");
        };
        assert_eq!(args.name, "DEV_100");
    }

    /// The login wrapper must not bury what the credential error said.
    ///
    /// It used to answer every storage failure with "retry `auth login`",
    /// which on a machine with no working keychain is a loop that fails
    /// identically — the profile is already saved, and only the password
    /// needs supplying another way.
    #[test]
    fn a_failed_store_after_login_keeps_the_credential_errors_guidance() {
        let error = AuthCommandError::CredentialStoreAfterConfigSave {
            profile: "dev".to_owned(),
            source: Box::new(credentials::CredentialError::Store {
                profile: "dev".to_owned(),
                source: keyring::Error::NoStorageAccess(Box::new(std::io::Error::other(
                    "SS error: result not returned from SS API",
                ))),
            }),
        };

        let hint = error.hint().unwrap();
        assert!(hint.contains("is saved"), "{hint}");
        assert!(hint.contains("FRACTAL_PASSWORD_DEV"), "{hint}");
        assert!(hint.contains("password_command"), "{hint}");
        assert!(
            !hint.contains("retry"),
            "retrying fails identically: {hint}"
        );
    }
}
