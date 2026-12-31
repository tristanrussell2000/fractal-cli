//! Repository object-type models shared across ADT operations.
//!
//! These are models, not operation code: `package.rs` and `editable_source.rs`
//! both depend on them, so they must not live inside an operation module.

use thiserror::Error;

use crate::{
    reportable_error::{Report, ReportableError},
    suggested_command,
};

#[derive(Debug, Error)]
#[error("unknown repository kind '{0}'")]
pub struct RepositoryKindParseError(pub String);

impl ReportableError for RepositoryKindParseError {
    fn report(&self) -> Report {
        Report::new("invalid_repository_kind")
            .with_hint("Use a kind such as CLAS, INTF, TABL, PROG, DDLS, or OTHER.")
            .with_command(suggested_command::object_kinds())
    }
}

/// ADT's type and subtype, as search results and object documents carry it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdtObjectType {
    ClasOc,
    IntfOi,
    TablDt,
    TablDs,
    TtypTt,
    TtypDa,
    ViewDv,
    DtelDe,
    DomaDd,
    DdlsDf,
    BdefBdo,
    SrvdSrv,
    SrvbSvb,
    MsagN,
    DclsDl,
    DdlxEx,
    FugrF,
    FugrFf,
    FugrI,
    ProgP,
    ProgI,
    EnhoXhh,
    EnhoXhb,
    EnhsXs,
    EnhsXsb,
    EnhsXsd,
    EnhsXb,
    DevcK,
    Unknown(String),
}

impl AdtObjectType {
    #[must_use]
    pub fn parse(value: &str) -> Self {
        match value {
            "CLAS/OC" => Self::ClasOc,
            "INTF/OI" => Self::IntfOi,
            "TABL/DT" => Self::TablDt,
            "TABL/DS" => Self::TablDs,
            "TTYP/TT" => Self::TtypTt,
            "TTYP/DA" => Self::TtypDa,
            "VIEW/DV" => Self::ViewDv,
            "DTEL/DE" => Self::DtelDe,
            "DOMA/DD" => Self::DomaDd,
            "DDLS/DF" => Self::DdlsDf,
            "BDEF/BDO" => Self::BdefBdo,
            "SRVD/SRV" => Self::SrvdSrv,
            "SRVB/SVB" => Self::SrvbSvb,
            "MSAG/N" => Self::MsagN,
            "DCLS/DL" => Self::DclsDl,
            "DDLX/EX" => Self::DdlxEx,
            "FUGR/F" => Self::FugrF,
            "FUGR/FF" => Self::FugrFf,
            "FUGR/I" => Self::FugrI,
            "PROG/P" => Self::ProgP,
            "PROG/I" => Self::ProgI,
            "ENHO/XHH" => Self::EnhoXhh,
            "ENHO/XHB" => Self::EnhoXhb,
            "ENHS/XS" => Self::EnhsXs,
            "ENHS/XSB" => Self::EnhsXsb,
            "ENHS/XSD" => Self::EnhsXsd,
            "ENHS/XB" => Self::EnhsXb,
            "DEVC/K" => Self::DevcK,
            _ => Self::Unknown(value.to_owned()),
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::ClasOc => "CLAS/OC",
            Self::IntfOi => "INTF/OI",
            Self::TablDt => "TABL/DT",
            Self::TablDs => "TABL/DS",
            Self::TtypTt => "TTYP/TT",
            Self::TtypDa => "TTYP/DA",
            Self::ViewDv => "VIEW/DV",
            Self::DtelDe => "DTEL/DE",
            Self::DomaDd => "DOMA/DD",
            Self::DdlsDf => "DDLS/DF",
            Self::BdefBdo => "BDEF/BDO",
            Self::SrvdSrv => "SRVD/SRV",
            Self::SrvbSvb => "SRVB/SVB",
            Self::MsagN => "MSAG/N",
            Self::DclsDl => "DCLS/DL",
            Self::DdlxEx => "DDLX/EX",
            Self::FugrF => "FUGR/F",
            Self::FugrFf => "FUGR/FF",
            Self::FugrI => "FUGR/I",
            Self::ProgP => "PROG/P",
            Self::ProgI => "PROG/I",
            Self::EnhoXhh => "ENHO/XHH",
            Self::EnhoXhb => "ENHO/XHB",
            Self::EnhsXs => "ENHS/XS",
            Self::EnhsXsb => "ENHS/XSB",
            Self::EnhsXsd => "ENHS/XSD",
            Self::EnhsXb => "ENHS/XB",
            Self::DevcK => "DEVC/K",
            Self::Unknown(value) => value,
        }
    }

    #[must_use]
    pub const fn kind(&self) -> RepositoryKind {
        match self {
            Self::ClasOc => RepositoryKind::Clas,
            Self::IntfOi => RepositoryKind::Intf,
            Self::TablDt => RepositoryKind::Tabl,
            Self::TablDs => RepositoryKind::Stru,
            Self::TtypTt | Self::TtypDa => RepositoryKind::Ttyp,
            Self::ViewDv => RepositoryKind::View,
            Self::DtelDe => RepositoryKind::Dtel,
            Self::DomaDd => RepositoryKind::Doma,
            Self::DdlsDf => RepositoryKind::Ddls,
            Self::BdefBdo => RepositoryKind::Bdef,
            Self::SrvdSrv => RepositoryKind::Srvd,
            Self::SrvbSvb => RepositoryKind::Srvb,
            Self::MsagN => RepositoryKind::Msag,
            Self::DclsDl => RepositoryKind::Dcls,
            Self::DdlxEx => RepositoryKind::Ddlx,
            Self::FugrF => RepositoryKind::Fugr,
            // A function *module* inside a group, not a group. The two were
            // mapped to the same kind until a group's `objectstructure` showed
            // its FUGR/FF children: `--kind FUGR` was returning containers and
            // their contents as though they were one thing.
            Self::FugrFf => RepositoryKind::Func,
            Self::ProgP => RepositoryKind::Prog,
            // A program's include and a function group's are both INCL: what
            // tells them apart is where they live, which resolution finds.
            Self::ProgI | Self::FugrI => RepositoryKind::Incl,
            Self::EnhoXhh | Self::EnhoXhb => RepositoryKind::Enho,
            Self::EnhsXs | Self::EnhsXsb | Self::EnhsXsd | Self::EnhsXb => RepositoryKind::Enhs,
            Self::DevcK => RepositoryKind::Devc,
            Self::Unknown(_) => RepositoryKind::Other,
        }
    }
}

/// What Fractal calls a type. These are SAP's repository types, except `STRU`
/// and `OTHER`, which are Fractal's: SAP files structures under `TABL`, and
/// only ADT's subtype tells them from tables.
///
/// What one command can act on is a subset, converted from this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepositoryKind {
    Clas,
    Intf,
    Tabl,
    Stru,
    Ttyp,
    View,
    Dtel,
    Doma,
    Ddls,
    Dcls,
    Ddlx,
    Bdef,
    Srvd,
    Srvb,
    Msag,
    Fugr,
    Func,
    Prog,
    Incl,
    Enho,
    Enhs,
    Devc,
    Other,
}

/// Collections whose URI plus a name is the object's URI, for code that builds
/// one of these kinds' URIs directly.
pub const CLASSES: &str = RepositoryKind::Clas.collection_path().unwrap();
pub const TABLES: &str = RepositoryKind::Tabl.collection_path().unwrap();
pub const STRUCTURES: &str = RepositoryKind::Stru.collection_path().unwrap();

/// The URI of the object named `name` in an ADT collection. A namespace's
/// slashes and a local package's `$` are encoded so the name stays one path
/// segment.
#[must_use]
pub fn uri_under(collection: &str, name: &str) -> String {
    let segment = name
        .trim()
        .to_ascii_lowercase()
        .replace('/', "%2f")
        .replace('$', "%24");
    format!("{collection}/{segment}")
}

impl RepositoryKind {
    /// Parses a kind as Fractal writes it (`PROG`) or as ADT types an object
    /// (`PROG/P`), in any case. Every type a caller names is read here.
    ///
    /// # Errors
    ///
    /// Returns [`RepositoryKindParseError`] when the value is not a supported kind.
    pub fn parse(value: &str) -> Result<Self, RepositoryKindParseError> {
        let name = value.trim().to_ascii_uppercase();
        let kind = if name.contains('/') {
            Some(AdtObjectType::parse(&name).kind()).filter(|kind| *kind != Self::Other)
        } else {
            Self::ALL.into_iter().find(|kind| kind.as_str() == name)
        };
        kind.ok_or_else(|| RepositoryKindParseError(value.to_owned()))
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Clas => "CLAS",
            Self::Intf => "INTF",
            Self::Tabl => "TABL",
            Self::Stru => "STRU",
            Self::Ttyp => "TTYP",
            Self::View => "VIEW",
            Self::Dtel => "DTEL",
            Self::Doma => "DOMA",
            Self::Ddls => "DDLS",
            Self::Dcls => "DCLS",
            Self::Ddlx => "DDLX",
            Self::Bdef => "BDEF",
            Self::Srvd => "SRVD",
            Self::Srvb => "SRVB",
            Self::Msag => "MSAG",
            Self::Fugr => "FUGR",
            Self::Func => "FUNC",
            Self::Prog => "PROG",
            Self::Incl => "INCL",
            Self::Enho => "ENHO",
            Self::Enhs => "ENHS",
            Self::Devc => "DEVC",
            Self::Other => "OTHER",
        }
    }

    /// The ADT collection whose URI plus the object name is the object's URI.
    /// `None` where the name alone does not place the object: a function
    /// module's group is in its URI, an include may be a program's or a
    /// function group's, and an enhancement's subtype.
    #[must_use]
    pub const fn collection_path(self) -> Option<&'static str> {
        Some(match self {
            Self::Clas => "/sap/bc/adt/oo/classes",
            Self::Intf => "/sap/bc/adt/oo/interfaces",
            Self::Prog => "/sap/bc/adt/programs/programs",
            Self::Fugr => "/sap/bc/adt/functions/groups",
            Self::Tabl => "/sap/bc/adt/ddic/tables",
            Self::Stru => "/sap/bc/adt/ddic/structures",
            Self::Ttyp => "/sap/bc/adt/ddic/tabletypes",
            Self::Dtel => "/sap/bc/adt/ddic/dataelements",
            Self::Doma => "/sap/bc/adt/ddic/domains",
            Self::Ddls => "/sap/bc/adt/ddic/ddl/sources",
            Self::Ddlx => "/sap/bc/adt/ddic/ddlx/sources",
            Self::Dcls => "/sap/bc/adt/acm/dcl/sources",
            Self::Srvd => "/sap/bc/adt/ddic/srvd/sources",
            Self::Bdef => "/sap/bc/adt/bo/behaviordefinitions",
            Self::Srvb => "/sap/bc/adt/businessservices/bindings",
            // Not under `ddic/`, unlike its DDIC neighbours.
            Self::Msag => "/sap/bc/adt/messageclass",
            Self::Devc => "/sap/bc/adt/packages",
            Self::View | Self::Func | Self::Incl | Self::Enho | Self::Enhs | Self::Other => {
                return None;
            }
        })
    }

    /// The URI of the object of this kind named `name`, where the kind has a
    /// [`collection_path`](Self::collection_path).
    #[must_use]
    pub fn object_uri(self, name: &str) -> Option<String> {
        Some(uri_under(self.collection_path()?, name))
    }

    /// The value of the repository search's `objectType` parameter that
    /// selects this kind, narrowed to the subtype where SAP's main type would
    /// mix kinds (`TABL` is tables and structures). `OTHER` has none.
    #[must_use]
    pub const fn search_object_type(self) -> Option<&'static str> {
        Some(match self {
            Self::Tabl => "TABL/DT",
            Self::Stru => "TABL/DS",
            Self::Fugr => "FUGR/F",
            Self::Func => "FUGR/FF",
            // A function group's includes are not in the search; resolution
            // finds them by their name instead.
            Self::Incl => "PROG/I",
            Self::Devc => "DEVC/K",
            Self::Other => return None,
            kind => kind.as_str(),
        })
    }

    /// Every known kind, in the same order as [`Self::as_str`].
    pub const ALL: [Self; 23] = [
        Self::Clas,
        Self::Intf,
        Self::Tabl,
        Self::Stru,
        Self::Ttyp,
        Self::View,
        Self::Dtel,
        Self::Doma,
        Self::Ddls,
        Self::Dcls,
        Self::Ddlx,
        Self::Bdef,
        Self::Srvd,
        Self::Srvb,
        Self::Msag,
        Self::Fugr,
        Self::Func,
        Self::Prog,
        Self::Incl,
        Self::Enho,
        Self::Enhs,
        Self::Devc,
        Self::Other,
    ];

    /// A short, human-readable description of the kind for reference/lookup use.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Clas => "Class — an ABAP object-oriented class",
            Self::Intf => "Interface — an ABAP object-oriented interface",
            Self::Tabl => "Database table — a DDIC transparent table",
            Self::Stru => "Structure — a DDIC structure with no database table behind it",
            Self::Ttyp => "Table type — a DDIC type for internal tables",
            Self::View => "View — a classic DDIC database view",
            Self::Dtel => "Data element — a DDIC field type carrying semantic meaning and labels",
            Self::Doma => "Domain — a DDIC value range and technical type for data elements",
            Self::Ddls => "CDS view — a Core Data Services view definition (DDL source)",
            Self::Dcls => "Access control — a CDS DCL source restricting who may read a view",
            Self::Ddlx => {
                "Metadata extension — UI and semantic annotations layered onto a CDS view"
            }
            Self::Bdef => {
                "Behavior definition — a RAP (RESTful ABAP Programming) behavior definition"
            }
            Self::Srvd => "Service definition — a RAP service definition exposing CDS views",
            Self::Srvb => {
                "Service binding — a RAP service binding (e.g. OData) for a service definition"
            }
            Self::Msag => "Message class — a container of ABAP messages",
            Self::Fugr => "Function group — a container of function modules",
            Self::Func => "Function module — one callable routine inside a function group",
            Self::Prog => "Program — a classic ABAP report or executable program",
            Self::Incl => {
                "Include — source included by a program or a function group (L<group>TOP, F01, …)"
            }
            Self::Enho => {
                "Enhancement implementation — an implementation of an enhancement spot or BAdI"
            }
            Self::Enhs => {
                "Enhancement spot — a defined extension point (BAdI definition, source plug-in)"
            }
            Self::Devc => "Package — a container of repository objects",
            Self::Other => {
                "Any object type not covered by the kinds above — check the raw object_type field for the exact SAP ADT type code"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_stays_one_path_segment() {
        assert_eq!(
            uri_under("/sap/bc/adt/ddic/domains", "/ACME/SAMPLE_TEXT"),
            "/sap/bc/adt/ddic/domains/%2facme%2fsample_text"
        );
        assert_eq!(
            uri_under("/sap/bc/adt/packages", "$ZSAMPLE"),
            "/sap/bc/adt/packages/%24zsample"
        );
    }

    #[test]
    fn parses_repository_kinds() {
        assert_eq!(RepositoryKind::parse("clas").unwrap(), RepositoryKind::Clas);
        assert_eq!(
            RepositoryKind::parse("OTHER").unwrap(),
            RepositoryKind::Other
        );
        assert!(RepositoryKind::parse("invalid").is_err());
        // As ADT types it, so a search result's type can be passed back.
        assert_eq!(
            RepositoryKind::parse("PROG/P").unwrap(),
            RepositoryKind::Prog
        );
        assert_eq!(
            RepositoryKind::parse(" tabl/ds ").unwrap(),
            RepositoryKind::Stru
        );
        assert_eq!(
            RepositoryKind::parse("DEVC/K").unwrap(),
            RepositoryKind::Devc
        );
        // An include is not a program.
        assert_eq!(
            RepositoryKind::parse("PROG/I").unwrap(),
            RepositoryKind::Incl
        );
        assert_eq!(
            RepositoryKind::parse("FUGR/I").unwrap(),
            RepositoryKind::Incl
        );
    }

    #[test]
    fn parses_known_and_unknown_object_types() {
        assert_eq!(AdtObjectType::parse("CLAS/OC").as_str(), "CLAS/OC");
        // A code no system has been seen to send still round-trips as itself.
        assert_eq!(AdtObjectType::parse("ZZZZ/QQ").as_str(), "ZZZZ/QQ");
        assert_eq!(
            AdtObjectType::parse("ZZZZ/QQ").kind(),
            RepositoryKind::Other
        );
    }

    /// Codes taken from a live system, each of which used to fall through to
    /// `Other`.
    ///
    /// The symptom was silent: `object search --kind TTYP` answered
    /// successfully with an empty list, which is indistinguishable from a
    /// system that genuinely has no table types. An earlier test asserted
    /// `TTYP/DA` *was* unknown, pinning a guessed code (`TTYP/TT`) as the only
    /// real one.
    #[test]
    fn maps_the_subtype_codes_a_live_system_actually_sends() {
        for (code, expected) in [
            ("TTYP/DA", RepositoryKind::Ttyp),
            ("FUGR/FF", RepositoryKind::Func),
            ("ENHO/XHB", RepositoryKind::Enho),
            ("DCLS/DL", RepositoryKind::Dcls),
            ("DDLX/EX", RepositoryKind::Ddlx),
        ] {
            assert_eq!(
                AdtObjectType::parse(code).kind(),
                expected,
                "{code} is sent by a live system and must not classify as Other"
            );
            assert_eq!(AdtObjectType::parse(code).as_str(), code);
        }
    }

    /// A function module is not a function group.
    ///
    /// Both codes are real and both were mapped to `FUGR`, so
    /// `object search --kind FUGR` returned containers and their contents as
    /// though they were one thing. A group's `objectstructure` lists its
    /// `FUGR/FF` children, which is how the conflation showed up.
    #[test]
    fn a_function_module_is_not_classified_as_its_group() {
        assert_eq!(AdtObjectType::parse("FUGR/F").kind(), RepositoryKind::Fugr);
        assert_eq!(AdtObjectType::parse("FUGR/FF").kind(), RepositoryKind::Func);
        assert_ne!(RepositoryKind::Fugr, RepositoryKind::Func);
    }

    #[test]
    fn keeps_the_variant_codes_that_were_already_correct() {
        // Both function-group codes occur: replacing rather than adding would
        // have broken the one that already worked.
        assert_eq!(AdtObjectType::parse("FUGR/F").kind(), RepositoryKind::Fugr);
        assert_eq!(AdtObjectType::parse("TTYP/TT").kind(), RepositoryKind::Ttyp);
        assert_eq!(
            AdtObjectType::parse("ENHO/XHH").kind(),
            RepositoryKind::Enho
        );
    }

    #[test]
    fn the_new_kinds_are_selectable_by_name() {
        assert_eq!(RepositoryKind::parse("DCLS").unwrap(), RepositoryKind::Dcls);
        assert_eq!(RepositoryKind::parse("DDLX").unwrap(), RepositoryKind::Ddlx);
        // Listed too, or `object kinds` would not mention them.
        assert!(RepositoryKind::ALL.contains(&RepositoryKind::Dcls));
        assert!(RepositoryKind::ALL.contains(&RepositoryKind::Ddlx));
    }

    #[test]
    fn maps_known_and_unknown_object_types() {
        let cases = [
            ("CLAS/OC", RepositoryKind::Clas),
            ("INTF/OI", RepositoryKind::Intf),
            ("TABL/DT", RepositoryKind::Tabl),
            ("TABL/DS", RepositoryKind::Stru),
            ("DDLS/DF", RepositoryKind::Ddls),
            ("ENHS/XSD", RepositoryKind::Enhs),
            ("ENHS/XS", RepositoryKind::Enhs),
            ("UNKNOWN/X", RepositoryKind::Other),
        ];
        for (object_type, expected) in cases {
            assert_eq!(AdtObjectType::parse(object_type).kind(), expected);
        }
    }

    #[test]
    fn a_kind_is_searched_for_by_the_type_that_selects_only_it() {
        for kind in RepositoryKind::ALL {
            let Some(object_type) = kind.search_object_type() else {
                assert_eq!(kind, RepositoryKind::Other);
                continue;
            };
            assert_eq!(RepositoryKind::parse(object_type).unwrap(), kind);
        }
        assert_eq!(RepositoryKind::Stru.search_object_type(), Some("TABL/DS"));
    }
}
