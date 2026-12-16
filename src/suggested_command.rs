//! Construction of the `fractal` commands that errors offer as remedies.
//!
//! Deciding *which* remedy applies is workflow knowledge and stays with the
//! operation that failed — only that code knows a missing patch anchor means
//! "read the current source". Deciding *how the command is spelled* is the
//! CLI's knowledge, and it lives here so the subcommand paths and flag names
//! appear in exactly one place rather than being retyped beside each error.
//!
//! These builders take plain strings so this module depends on nothing: the
//! `sap` operations depend on it, never the reverse.
//!
//! Everything produced here must be read-only. A caller may execute a
//! `suggested_command` directly, so a mutation appearing in one would defeat
//! the save-only, activate-explicitly discipline the edit design rests on.
//! `src/sap/error_diagnostics.rs` asserts that rule, and `src/cli.rs` asserts
//! that every command built here actually parses as a CLI invocation.

/// Verifies connectivity, credentials, and the selected client.
///
/// Takes no arguments, so transport failures can name it without knowing which
/// profile was selected.
#[must_use]
pub fn system_test() -> String {
    "fractal system test".to_owned()
}

/// Shows the caller's newest short dump: what an empty HTTP 500 left behind.
#[must_use]
pub fn dump_show_latest() -> String {
    "fractal dump show --latest".to_owned()
}

/// Reads one stored source version of an editable object, or of one of a
/// class's includes.
#[must_use]
pub fn edit_read(object_type: &str, name: &str, include: Option<&str>, version: &str) -> String {
    include.map_or_else(
        || edit("read", object_type, name, version),
        |include| {
            format!(
                "fractal edit read --type {object_type} --name {name} --include {include} --version {version}"
            )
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
    format!("fractal object search {name} --kind {object_type}")
}

/// Lists the caller's own modifiable change requests.
#[must_use]
pub fn transport_list() -> String {
    "fractal transport list".to_owned()
}

/// Shows one request, its tasks and the objects it holds.
#[must_use]
pub fn transport_show(request: &str) -> String {
    format!("fractal transport show {request}")
}

/// Says whether a newer Fractal release exists.
#[must_use]
pub fn self_check() -> String {
    "fractal self check".to_owned()
}

/// Lists every repository kind the CLI accepts.
#[must_use]
pub fn object_kinds() -> String {
    "fractal object kinds".to_owned()
}

/// Retrieves an object's full metadata XML.
#[must_use]
pub fn object_xml(uri: &str) -> String {
    format!("fractal object xml {uri}")
}

/// Reads one of a class's source streams by the class's URI.
#[must_use]
pub fn object_source_include(uri: &str, include: &str, version: &str) -> String {
    format!("fractal object source {uri} --include {include} --version {version}")
}

/// Retrieves the document a staged write left behind, which the default read
/// does not show.
#[must_use]
pub fn inactive_object_xml(uri: &str) -> String {
    format!("fractal object xml {uri} --version inactive")
}

/// Lists the objects that use this one directly.
#[must_use]
pub fn object_usages(uri: &str) -> String {
    format!("fractal object usages {uri} --direct-results")
}

/// Shows what one journal entry recorded.
#[must_use]
pub fn journal_show(id: &str) -> String {
    format!("fractal journal show {id}")
}

/// Lists the journal, or only what it holds for one object's type and name.
#[must_use]
pub fn journal_list(object: Option<(&str, &str)>) -> String {
    object.map_or_else(
        || "fractal journal list".to_owned(),
        |(object_type, name)| format!("fractal journal list --type {object_type} --name {name}"),
    )
}

/// Shows a service binding and whether each of its services is published.
#[must_use]
pub fn binding_show(name: &str) -> String {
    format!("fractal binding show --name {name}")
}

/// Lists the objects in one package.
#[must_use]
pub fn package_items(package: &str) -> String {
    // A local package starts with `$`, which a shell would expand.
    if package.contains('$') {
        format!("fractal package items '{package}'")
    } else {
        format!("fractal package items {package}")
    }
}

/// Lists the fields of one DDIC entity.
#[must_use]
pub fn table_metadata(entity: &str) -> String {
    format!("fractal table metadata {entity}")
}

fn edit(operation: &str, object_type: &str, name: &str, version: &str) -> String {
    format!("fractal edit {operation} --type {object_type} --name {name} --version {version}")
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
            "fractal object search ZIF_MISSING --kind INTF"
        );
        assert_eq!(object_kinds(), "fractal object kinds");
        assert_eq!(
            package_items("$SAMPLE_LOCAL"),
            "fractal package items '$SAMPLE_LOCAL'"
        );
        assert_eq!(
            binding_show("ZSAMPLE_UI_O4"),
            "fractal binding show --name ZSAMPLE_UI_O4"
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
    fn preserves_registered_namespace_names() {
        assert_eq!(
            edit_read("CLAS", "/ACME/EXAMPLE", None, "active"),
            "fractal edit read --type CLAS --name /ACME/EXAMPLE --version active"
        );
    }
}
