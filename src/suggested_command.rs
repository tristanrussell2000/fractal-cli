//! Construction of every `fractal` command that Fractal tells its caller to run.
//!
//! Deciding *which* remedy applies is workflow knowledge and stays with the
//! operation that failed — only that code knows a missing patch anchor means
//! "read the current source". Deciding *how the command is spelled* is the
//! CLI's knowledge, and it lives here so the subcommand paths and flag names
//! appear in exactly one place rather than being retyped beside each error.
//!
//! Each one ends in the selected profile when that was not the default, so it
//! runs against the same system from a new shell.
//!
//! These builders take plain strings: the `sap` operations depend on this
//! module, never the reverse.
//!
//! An error's `suggested_command` must be read-only. A caller may execute it
//! directly, so a mutation appearing in one would defeat the save-only,
//! activate-explicitly discipline the edit design rests on. Commands that
//! change something are in [`writes`], for hints and next steps only.
//! `src/cli.rs` asserts that the commands built here parse.

use crate::selected_system::SelectedSystem;

/// Verifies connectivity, credentials, and the selected client.
///
/// Takes no arguments, so transport failures can name it without knowing which
/// profile was selected.
#[must_use]
pub fn system_test() -> String {
    finish("fractal system test")
}

/// Shows the caller's newest short dump: what an empty HTTP 500 left behind.
#[must_use]
pub fn dump_show_latest() -> String {
    finish("fractal dump show --latest")
}

/// Lists the caller's recent short dumps.
#[must_use]
pub fn dump_list() -> String {
    finish("fractal dump list")
}

/// Lists every user's recent short dumps.
#[must_use]
pub fn dump_list_all_users() -> String {
    finish("fractal dump list --all-users")
}

/// Shows one short dump.
#[must_use]
pub fn dump_show(id: &str) -> String {
    finish(&format!("fractal dump show {}", shell_word(id)))
}

/// Reads one stored source version of an editable object, or of one of a
/// class's includes.
#[must_use]
pub fn edit_read(object_type: &str, name: &str, include: Option<&str>, version: &str) -> String {
    include.map_or_else(
        || edit("read", object_type, name, version),
        |include| {
            finish(&format!(
                "fractal edit read --type {object_type} --name {name} --include {include} --version {version}"
            ))
        },
    )
}

/// Syntax-checks one stored source version of an editable object.
#[must_use]
pub fn edit_check(object_type: &str, name: &str, version: &str) -> String {
    edit("check", object_type, name, version)
}

/// Locates an object whose name may be wrong.
#[must_use]
pub fn object_search(object_type: &str, name: &str) -> String {
    finish(&format!(
        "fractal object search {} --type {object_type}",
        shell_word(name)
    ))
}

/// Searches every type for names that start with `name`.
#[must_use]
pub fn object_search_any(name: &str) -> String {
    finish(&format!(
        "fractal object search {}",
        shell_word(&format!("{name}*"))
    ))
}

/// Lists the caller's own modifiable change requests.
#[must_use]
pub fn transport_list() -> String {
    finish("fractal transport list")
}

/// Shows one request, its tasks and the objects it holds.
#[must_use]
pub fn transport_show(request: &str) -> String {
    finish(&format!("fractal transport show {request}"))
}

/// Says whether a newer Fractal release exists.
#[must_use]
pub fn self_check() -> String {
    "fractal self check".to_owned()
}

/// Lists every repository kind the CLI accepts.
#[must_use]
pub fn object_kinds() -> String {
    finish("fractal object kinds")
}

/// Retrieves an object's full metadata XML.
#[must_use]
pub fn object_xml(uri: &str) -> String {
    finish(&format!("fractal object xml {uri}"))
}

/// Reads one of a class's source streams by the class's URI.
#[must_use]
pub fn object_source_include(uri: &str, include: &str, version: &str) -> String {
    finish(&format!(
        "fractal object source {uri} --include {include} --version {version}"
    ))
}

/// Retrieves the document a staged write left behind, which the default read
/// does not show.
#[must_use]
pub fn inactive_object_xml(uri: &str) -> String {
    finish(&format!("fractal object xml {uri} --version inactive"))
}

/// Lists the objects that use this one directly.
#[must_use]
pub fn object_usages(uri: &str) -> String {
    finish(&format!("fractal object usages {uri} --direct-results"))
}

/// Shows what one journal entry recorded.
#[must_use]
pub fn journal_show(id: &str) -> String {
    finish(&format!("fractal journal show {id}"))
}

/// Lists the journal, or only what it holds for one object's type and name.
#[must_use]
pub fn journal_list(object: Option<(&str, &str)>) -> String {
    object.map_or_else(
        || finish("fractal journal list"),
        |(object_type, name)| {
            finish(&format!(
                "fractal journal list --type {object_type} --name {name}"
            ))
        },
    )
}

/// Shows a service binding and whether each of its services is published.
#[must_use]
pub fn binding_show(name: &str) -> String {
    finish(&format!("fractal binding show {name}"))
}

/// Lists the objects in one package.
#[must_use]
pub fn package_items(package: &str) -> String {
    finish(&format!("fractal package items {}", shell_word(package)))
}

/// What a name is, with the fields of a table, structure or CDS entity.
#[must_use]
pub fn object_show(name: &str) -> String {
    finish(&format!("fractal object show {}", shell_word(name)))
}

/// Lists the fields of one DDIC entity.
#[must_use]
pub fn table_metadata(entity: &str) -> String {
    finish(&format!("fractal table metadata {entity}"))
}

/// Reads rows of one table.
#[must_use]
pub fn table_data(table: &str) -> String {
    finish(&format!("fractal table data {table}"))
}

/// Commands that change something. Never an error's `suggested_command`.
pub mod writes {
    use super::{finish, shell_word};

    /// Creates an object. `None` for what is not known leaves a placeholder.
    #[must_use]
    pub fn edit_create(
        object_type: &str,
        name: &str,
        package: Option<&str>,
        description: Option<&str>,
        needs_transport: bool,
    ) -> String {
        let package = package.map_or_else(|| "<package>".to_owned(), shell_word);
        let description = description.map_or_else(|| "<description>".to_owned(), shell_word);
        let transport = if needs_transport {
            " --transport <request>"
        } else {
            ""
        };
        finish(&format!(
            "fractal edit create --type {object_type} --name {name} --package {package} --description {description}{transport}"
        ))
    }

    /// Creates a function module or include in function group `group`.
    #[must_use]
    pub fn edit_create_in_group(
        object_type: &str,
        name: Option<&str>,
        group: &str,
        description: Option<&str>,
        needs_transport: bool,
    ) -> String {
        let name = name.unwrap_or("<name>");
        let description = description.map_or_else(|| "<description>".to_owned(), shell_word);
        let transport = if needs_transport {
            " --transport <request>"
        } else {
            ""
        };
        finish(&format!(
            "fractal edit create --type {object_type} --name {name} --group {} --description {description}{transport}",
            shell_word(group)
        ))
    }

    /// The start of a create in `request`; the caller adds the object.
    #[must_use]
    pub fn edit_create_in_request(request: &str) -> String {
        finish(&format!("fractal edit create --transport {request}"))
    }

    /// Writes a whole source. `None` leaves a placeholder for the file.
    #[must_use]
    pub fn edit_set(object_type: &str, name: &str, file: Option<&str>) -> String {
        let file = file.map_or_else(|| "<path>".to_owned(), shell_word);
        finish(&format!(
            "fractal edit set --type {object_type} --name {name} --source-file {file}"
        ))
    }

    #[must_use]
    pub fn edit_set_xml(object_type: &str, name: &str, file: &str) -> String {
        finish(&format!(
            "fractal edit set-xml --type {object_type} --name {name} --xml-file {}",
            shell_word(file)
        ))
    }

    #[must_use]
    pub fn edit_activate(object_type: &str, name: &str) -> String {
        finish(&format!(
            "fractal edit activate --type {object_type} --name {name}"
        ))
    }

    /// `verb` is `set`, `insert` or `remove`; each key and value is
    /// `FIELD=VALUE`.
    #[must_use]
    pub fn table_write(verb: &str, table: &str, keys: &[String], sets: &[String]) -> String {
        let fields: String = keys
            .iter()
            .map(|key| format!(" --key {}", shell_word(key)))
            .chain(sets.iter().map(|set| format!(" --set {}", shell_word(set))))
            .collect();
        finish(&format!("fractal table {verb} {table}{fields} --execute"))
    }

    #[must_use]
    pub fn binding_publish(name: &str) -> String {
        finish(&format!("fractal binding publish {name}"))
    }

    #[must_use]
    pub fn binding_unpublish(name: &str) -> String {
        finish(&format!("fractal binding unpublish {name}"))
    }

    /// Grants the profile a package pattern the caller fills in.
    #[must_use]
    pub fn auth_grant_package() -> String {
        finish("fractal auth set --package <pattern>")
    }

    #[must_use]
    pub fn auth_allow_temporary_package() -> String {
        finish("fractal auth set --allow-temporary-package true")
    }

    #[must_use]
    pub fn auth_allow_run() -> String {
        finish("fractal auth set --allow-run true")
    }
}

fn finish(command: &str) -> String {
    on_profile(command, SelectedSystem::current())
}

/// The flag goes last: `guard` rules match how a command starts.
fn on_profile(command: &str, system: Option<&SelectedSystem>) -> String {
    match system {
        Some(system) if !system.is_default_profile => {
            format!("{command} --profile {}", shell_word(&system.profile))
        }
        _ => command.to_owned(),
    }
}

/// `value` as one word of a shell command.
fn shell_word(value: &str) -> String {
    let plain = |character: char| character.is_alphanumeric() || "_-./:=,@%+".contains(character);
    if !value.is_empty() && value.chars().all(plain) {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', r"'\''"))
    }
}

fn edit(operation: &str, object_type: &str, name: &str, version: &str) -> String {
    finish(&format!(
        "fractal edit {operation} --type {object_type} --name {name} --version {version}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_the_documented_command_spellings() {
        assert_eq!(system_test(), "fractal system test");
        assert_eq!(
            edit_read("CLAS", "ZCL_EXAMPLE", None, "inactive"),
            "fractal edit read --type CLAS --name ZCL_EXAMPLE --version inactive"
        );
        assert_eq!(
            edit_read("CLAS", "ZCL_EXAMPLE", Some("implementations"), "inactive"),
            "fractal edit read --type CLAS --name ZCL_EXAMPLE --include implementations --version inactive"
        );
        assert_eq!(
            edit_check("DDLS", "ZVIEW", "active"),
            "fractal edit check --type DDLS --name ZVIEW --version active"
        );
        assert_eq!(
            object_search("INTF", "ZIF_MISSING"),
            "fractal object search ZIF_MISSING --type INTF"
        );
        assert_eq!(object_kinds(), "fractal object kinds");
        assert_eq!(
            package_items("$SAMPLE_LOCAL"),
            "fractal package items '$SAMPLE_LOCAL'"
        );
        assert_eq!(
            binding_show("ZSAMPLE_UI_O4"),
            "fractal binding show ZSAMPLE_UI_O4"
        );
        assert_eq!(
            object_xml("/sap/bc/adt/ddic/domains/zdomain"),
            "fractal object xml /sap/bc/adt/ddic/domains/zdomain"
        );
        assert_eq!(
            object_usages("/sap/bc/adt/ddic/domains/zdomain"),
            "fractal object usages /sap/bc/adt/ddic/domains/zdomain --direct-results"
        );
        assert_eq!(journal_show("J1"), "fractal journal show J1");
        assert_eq!(journal_list(None), "fractal journal list");
        assert_eq!(
            journal_list(Some(("PROG", "ZSAMPLE"))),
            "fractal journal list --type PROG --name ZSAMPLE"
        );
        assert_eq!(
            table_metadata("ZDEMO_EVENT_LOG"),
            "fractal table metadata ZDEMO_EVENT_LOG"
        );
    }

    #[test]
    fn a_profile_that_was_not_the_default_goes_last() {
        let system = |profile: &str, is_default_profile| SelectedSystem {
            profile: profile.to_owned(),
            is_default_profile,
            base_url: "https://sap.example:8001".to_owned(),
            client: "100".to_owned(),
        };
        let command = "fractal transport list";
        assert_eq!(
            on_profile(command, Some(&system("DEV", false))),
            "fractal transport list --profile DEV"
        );
        assert_eq!(
            on_profile(command, Some(&system("My box", false))),
            "fractal transport list --profile 'My box'"
        );
        assert_eq!(on_profile(command, Some(&system("DEV", true))), command);
        assert_eq!(on_profile(command, None), command);
    }

    #[test]
    fn values_a_shell_would_split_or_expand_are_quoted() {
        assert_eq!(
            writes::edit_create("PROG", "ZSAMPLE", Some("$TMP"), Some("Bob's report"), false),
            r"fractal edit create --type PROG --name ZSAMPLE --package '$TMP' --description 'Bob'\''s report'"
        );
        assert_eq!(
            writes::table_write(
                "set",
                "ZSAMPLE_LOG",
                &["ID=1".to_owned()],
                &["TEXT=two words".to_owned()]
            ),
            "fractal table set ZSAMPLE_LOG --key ID=1 --set 'TEXT=two words' --execute"
        );
    }

    #[test]
    fn preserves_registered_namespace_names() {
        assert_eq!(
            edit_read("CLAS", "/ACME/EXAMPLE", None, "active"),
            "fractal edit read --type CLAS --name /ACME/EXAMPLE --version active"
        );
    }
}
