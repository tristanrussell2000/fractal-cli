pub mod abap_run;
pub mod abap_unit;
pub mod activation_request;
pub mod adt_message_severity;
pub mod adt_object_identity;
pub mod adt_object_uri;
pub mod adt_response;
pub mod adt_version;
pub mod atc;
pub mod cds_entity;
pub mod class_include;
pub mod class_run;
pub mod client;
pub mod ddic_fields;
pub mod ddic_structure;
pub mod ddic_type;
pub mod docs;
pub mod edit_session;
pub mod editable_source;
pub mod exec_class;
pub mod executor_lock;
pub mod function_group;
pub mod function_group_lifecycle;
pub mod group_activation;
mod inactive_source_save;
pub mod message_class;
pub mod metadata_activation;
pub mod metadata_document;
pub mod metadata_object;
pub mod object_address;
pub mod object_compare;
pub mod object_creation;
pub mod object_deletion;
pub mod object_family;
pub mod object_info;
pub mod object_search;
pub mod object_source;
pub mod object_usages;
pub mod outline;
pub mod package;
pub mod package_authorization;
pub mod package_lifecycle;
mod query_rows;
mod read_limit;
pub mod repository_kind;
pub mod roles;
pub mod runtime_dump;
pub mod service_binding;
pub mod source_activation;
pub mod source_check;
pub mod source_discard;
pub mod source_grep;
pub mod source_patch;
pub mod source_replace;
pub mod staged_work;
pub mod table;
pub mod table_undo;
pub mod table_write;
pub mod text_elements;
pub mod transport;
pub mod transport_check;
pub mod transport_search;
pub mod undo;
pub mod versions;
pub mod worklist;

/// Trims an XML attribute value and turns blank into `None`. Shared by every
/// `sap` submodule's parser — SAP consistently uses empty-but-present
/// attributes (`colType=""`, self-closed fields) to mean "no value" rather
/// than omitting the attribute.
pub(crate) fn non_empty_attribute(value: Option<&str>) -> Option<String> {
    let value = value?.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

/// Returns an XML attribute value by local name, independent of its namespace
/// prefix. SAP may bind the same ADT schema under different prefixes.
pub(crate) fn find_attribute_value<'a>(
    node: roxmltree::Node<'a, '_>,
    name: &str,
) -> Option<&'a str> {
    node.attributes()
        .find(|attribute| attribute.name() == name)
        .map(|attribute| attribute.value())
}

/// Returns an attribute by local name, treating blank as absent.
///
/// The pairing of [`find_attribute_value`] and [`non_empty_attribute`] that
/// most SAP parsing wants: namespace-independent lookup, and SAP's habit of
/// sending `attr=""` instead of omitting the attribute.
pub(crate) fn find_non_empty_attribute(
    node: roxmltree::Node<'_, '_>,
    name: &str,
) -> Option<String> {
    non_empty_attribute(find_attribute_value(node, name))
}

/// Finds the first child element with the given local (namespace-stripped)
/// tag name. Shared by every `sap` submodule's parser.
pub(crate) fn find_child<'a, 'i>(
    node: roxmltree::Node<'a, 'i>,
    name: &str,
) -> Option<roxmltree::Node<'a, 'i>> {
    node.children()
        .find(|child| child.is_element() && child.tag_name().name() == name)
}

/// The trimmed text of the first child element with this local name, treating
/// blank as absent.
pub(crate) fn find_child_text(node: roxmltree::Node<'_, '_>, name: &str) -> Option<String> {
    find_child(node, name)?
        .text()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// Every direct child element with this local name, in document order.
pub(crate) fn find_children<'a, 'i>(
    node: roxmltree::Node<'a, 'i>,
    name: &'a str,
) -> impl Iterator<Item = roxmltree::Node<'a, 'i>> + 'a {
    node.children()
        .filter(move |child| child.is_element() && child.tag_name().name() == name)
}
