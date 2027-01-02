use clap::{ArgGroup, Args, Parser, Subcommand, ValueEnum};
use fractal::sap::{adt_version::AdtVersion, class_include::ClassInclude};

use crate::output::OutputFormat;

#[derive(Debug, Parser)]
#[command(
    name = "fractal",
    version,
    about = "Explore and edit SAP S/4HANA development systems",
    after_help = "Agents: `fractal guide` prints every command on one page."
)]
pub struct Cli {
    /// Select the SAP profile for this command.
    #[arg(long, global = true, env = "FRACTAL_PROFILE")]
    pub(crate) profile: Option<String>,

    /// Select the output format. Without this flag, TTY output is readable and non-TTY output is JSON.
    #[arg(long, value_enum, global = true)]
    pub(crate) output: Option<OutputFormat>,

    #[command(subcommand)]
    pub(crate) command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Every command on one page, with the conventions they share.
    Guide,
    /// Manage saved SAP profiles and credentials.
    Auth {
        #[command(subcommand)]
        command: AuthCommand,
    },
    /// Inspect configured SAP environments.
    System {
        #[command(subcommand)]
        command: SystemCommand,
    },
    /// Browse ABAP packages.
    Package {
        #[command(subcommand)]
        command: PackageCommand,
    },
    /// Discover and inspect repository objects.
    Object {
        #[command(subcommand)]
        command: ObjectCommand,
    },
    /// Read rows of tables and views, and insert, change or remove rows of customer tables.
    Table {
        #[command(subcommand)]
        command: TableCommand,
    },
    /// Run a complete `OpenSQL` SELECT statement.
    Query(QueryArgs),
    /// Run ABAP you supply: the body of a method, with `out->write( )` to print.
    ///
    /// Off unless the profile allows it: `fractal auth set --allow-run true`.
    /// The code runs in your executor class in `$TMP`, and ends with a commit
    /// or a rollback, which you choose. Fractal cannot check or undo what it
    /// changes: no namespace or package rule applies to it, and a committed
    /// run is journaled as a record of its code and output, not as something
    /// `undo` can reverse. A rollback covers the database only: an update
    /// task, an outgoing call or a mail still happens.
    ///
    ///     fractal run --file fix.abap --rollback
    ///     fractal run --file fix.abap --commit
    #[command(verbatim_doc_comment)]
    Run(RunArgs),
    /// Read the system's own ABAP keyword documentation, as text.
    ///
    ///     fractal docs COMMIT ENTITIES
    ///     fractal docs determination
    ///     fractal docs --page ABENBDL_DETERMINATIONS
    ///
    /// A statement or term with its own page answers with that page; anything
    /// else with the pages it appears in, each with the name --page reads it
    /// by. A page lists the pages it links to the same way. The documentation
    /// comes from the system, so it matches its release. It covers ABAP, RAP,
    /// BDL and CDS statements, not CDS annotations.
    #[command(verbatim_doc_comment)]
    Docs(DocsArgs),
    /// Read and change the messages of a message class (MSAG), one by one.
    ///
    ///     fractal message list ZSAMPLE_MESSAGES
    ///     fractal message set ZSAMPLE_MESSAGES --message '012=Order &1 is locked by &2'
    ///
    /// A write names only the messages it changes; every other message is left
    /// alone. Messages are live as soon as they are written: there is nothing
    /// to activate.
    Message {
        #[command(subcommand)]
        command: MessageCommand,
    },
    /// Read and set the text elements of a program, function group or class:
    /// text symbols (TEXT-001), selection texts and list headings.
    ///
    /// A write names only the texts it changes; every other text is kept as
    /// stored. It activates the texts at once: while they are staged, SAP's
    /// syntax check of the program fails.
    Text {
        #[command(subcommand)]
        command: TextCommand,
    },
    /// Probes used while building a feature. Not a supported surface.
    #[command(hide = true)]
    Internal {
        #[command(subcommand)]
        command: InternalCommand,
    },
    /// Inspect and manage change requests in the transport system.
    Transport {
        #[command(subcommand)]
        command: TransportCommand,
    },
    /// Read roles: what they grant and who holds them. Read-only.
    Role {
        #[command(subcommand)]
        command: RoleCommand,
    },
    /// Read a user: type, locks, validity, last logon and roles. Read-only.
    User {
        #[command(subcommand)]
        command: UserCommand,
    },
    /// Inspect what Fractal recorded before it changed an object.
    ///
    /// A short-horizon undo buffer for the active version, not a backup. Only
    /// operations that change the active version are recorded — an activation
    /// and a delete — and entries are pruned by age and by count.
    ///
    /// Inactive edits are not covered. `edit set`, `edit patch` and
    /// `edit set-xml` stage work without publishing it; what gets recorded is
    /// the activation that follows.
    ///
    /// The journal is local to this machine and this user.
    Journal {
        #[command(subcommand)]
        command: JournalCommand,
    },
    /// Write agent-harness permission rules for Fractal's mutating commands.
    Guard {
        #[command(subcommand)]
        command: GuardCommand,
    },
    /// Delete a repository object.
    ///
    /// Kept out of `edit` deliberately. This is the one irreversible verb, and
    /// a permission rule in an agent harness matches `fractal delete` by
    /// prefix, with nothing read-only sharing that prefix.
    Delete(ObjectDeleteArgs),
    /// Reverse an operation Fractal recorded, restoring what was there before.
    ///
    /// An activation is reversed in three steps: the previous active version
    /// is written as inactive, activated, and the pending work the original
    /// activation consumed is put back. A table row write is reversed by one
    /// statement. A `message set` is reversed in one write: changed messages
    /// get their text and flag back, added ones are deleted. A delete is
    /// recorded in full, and `fractal journal show` prints the steps to
    /// restore one by hand.
    ///
    /// It acts only on operations this machine's journal recorded, and only
    /// while the object still holds what the operation left — otherwise it
    /// refuses and prints where the content is.
    ///
    /// A top-level verb for the same reason `delete` is one: it mutates, and a
    /// harness rule matches it by prefix.
    Undo(UndoArgs),
    /// Show and publish OData service bindings.
    ///
    /// An activated binding is not yet a service: nothing answers at its URL
    /// until it is published, which registers it with the gateway. Whether a
    /// binding is OData V2 or V4 was fixed when it was created; it publishes
    /// as what it is.
    Binding {
        #[command(subcommand)]
        command: BindingCommand,
    },
    /// Run ABAP Unit tests and say whether they are green.
    ///
    ///     fractal test --type CLAS --name ZRAP_BP_TRAVEL
    ///     fractal test --type CLAS --name ZRAP_BP_TRAVEL --test-class LTC_TRAVEL
    ///     fractal test --type CLAS --name ZRAP_BP_TRAVEL --test-class LTC_TRAVEL --method VALIDATES_DATES
    ///     fractal test --object CLAS:ZRAP_BP_TRAVEL --object DEVC:ZRAP_TRAVEL
    ///
    /// Targets are classes (CLAS), programs (PROG), function groups (FUGR) or
    /// packages (DEVC, with their sub-packages). Several targets use one
    /// --object TYPE:NAME each (type, a colon, the name; no spaces).
    ///
    /// Green means at least one test passed and nothing failed, errored, was
    /// skipped, or blocked a whole test class (a failing `class_setup`) or
    /// program (syntax errors). Exit code 0 is green; 1 is a run that
    /// completed and is not green, with the failures in the output; 2 is a
    /// run that could not be done.
    ///
    /// Tests run as your SAP user. Harmless and dangerous tests, short and
    /// medium, run by default; dangerous tests may change data. Critical and
    /// long tests run only when named in --risk and --duration.
    #[command(verbatim_doc_comment)]
    Test(TestArgs),
    /// Run the ABAP Test Cockpit on objects or a package and list its findings.
    ///
    ///     fractal atc --type CLAS --name ZRAP_BP_TRAVEL
    ///     fractal atc --object CLAS:ZRAP_BP_TRAVEL --object DDLS:ZRAP_R_TRAVEL
    ///     fractal atc --object DEVC:ZRAP_TRAVEL
    ///
    /// Uses the system's own check variant, the one transport release uses,
    /// unless --variant names another. Each finding comes with its priority,
    /// the check, the message, and the source line it is at, which
    /// `edit read` opens; a class finding also names its method.
    ///
    /// Exit code 0 when nothing at priority 1 or 2 was found (or 3 with
    /// --fail-on 3) and every check ran; 1 when something was found or a
    /// check could not run; 2 when ATC could not be run at all. ATC checks the
    /// active version: staged changes are not checked until activated.
    #[command(verbatim_doc_comment)]
    Atc(AtcArgs),
    /// Create, read, change and activate repository objects: their source, or the XML of those without.
    Edit {
        #[command(subcommand)]
        command: EditCommand,
    },
    /// Read ABAP short dumps (ST22): what an empty HTTP 500 left behind.
    ///
    ///     fractal dump list
    ///     fractal dump show --latest
    Dump {
        #[command(subcommand)]
        command: DumpCommand,
    },
    /// Check for and install new releases of Fractal itself.
    #[command(name = "self")]
    SelfManage {
        #[command(subcommand)]
        command: SelfCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum SelfCommand {
    /// Say whether a newer release exists. Changes nothing.
    Check,
    /// Replace this copy of Fractal with the latest release, or the one --to names.
    ///
    /// Downloads that release's installer from GitHub and runs it into the
    /// directory this copy was installed to. Only a copy installed by the
    /// shell or PowerShell installer can update itself.
    Update(SelfUpdateArgs),
}

#[derive(Debug, Args)]
pub struct SelfUpdateArgs {
    /// The release to install instead of the latest, such as 0.13.0; may be older.
    #[arg(long, value_name = "VERSION")]
    pub(crate) to: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum MessageCommand {
    /// List a class's messages: number, text, whether it is self-explanatory,
    /// and whether it has a long text.
    List(MessageListArgs),
    /// Add or change messages. A new message is self-explanatory unless
    /// --self-explanatory says otherwise; an existing one keeps its flag.
    ///
    /// Refused when a text is longer than 73 characters, and when the write
    /// would delete a long text (SAP deletes one on a self-explanatory message,
    /// and on any message without an active English version of it).
    Set(MessageSetArgs),
}

#[derive(Debug, Args)]
pub struct MessageListArgs {
    /// Message class name.
    pub(crate) name: String,
}

#[derive(Debug, Args)]
pub struct MessageSetArgs {
    /// Message class name, which must be inside a configured customer namespace.
    pub(crate) name: String,
    /// One message, as NNN=TEXT, such as `012=Order &1 is locked`. Repeat for more.
    #[arg(long = "message", value_name = "NNN=TEXT")]
    pub(crate) messages: Vec<String>,
    /// Whether a message is self-explanatory (has no long text), as
    /// NNN=true|false. Repeat for more. On its own it changes only the flag.
    #[arg(long = "self-explanatory", value_name = "NNN=true|false")]
    pub(crate) self_explanatory: Vec<String>,
    /// Parent transport request. Required unless the class is in a local
    /// ($) package.
    #[arg(long)]
    pub(crate) transport: Option<String>,
    /// Write without recording the messages' previous texts, which gives up
    /// `fractal undo` for this write.
    #[arg(long, default_value_t = false)]
    pub(crate) no_journal: bool,
}

#[derive(Debug, Subcommand)]
pub enum TextCommand {
    /// List the text elements: symbols with their key, text and room for
    /// translations, selection texts, and list headings.
    List(TextListArgs),
    /// Set or remove text elements, then activate them.
    ///
    ///     fractal text set PROG:ZSAMPLE --symbol 001='Open items' --selection P_TEST='Test mode'
    ///
    /// A new symbol gets room for its own text unless --max-length says more;
    /// an existing one keeps its room, grown to fit. Setting a selection text
    /// drops its Dictionary reference. Refused while another user has the
    /// texts staged, since activating would publish their change.
    #[command(verbatim_doc_comment)]
    Set(TextSetArgs),
}

#[derive(Debug, Args)]
pub struct TextListArgs {
    /// The owner, as PROG:NAME, FUGR:NAME or CLAS:NAME.
    pub(crate) object: String,
    /// Read the active texts. Without it, the newest saved ones.
    #[arg(long, value_enum)]
    pub(crate) version: Option<VersionArg>,
}

#[derive(Debug, Args)]
pub struct TextSetArgs {
    /// The owner, as PROG:NAME, FUGR:NAME or CLAS:NAME, inside a configured
    /// customer namespace.
    pub(crate) object: String,
    /// A text symbol, as KEY=TEXT, such as `001=Open items`; ABAP reads it as
    /// TEXT-001. Repeat for more.
    #[arg(long = "symbol", value_name = "KEY=TEXT")]
    pub(crate) symbols: Vec<String>,
    /// A selection text, as NAME=TEXT for a PARAMETERS or SELECT-OPTIONS name.
    /// At most 30 characters. Not for a class.
    #[arg(long = "selection", value_name = "NAME=TEXT")]
    pub(crate) selections: Vec<String>,
    /// A list heading, as `listHeader=TEXT` or `columnHeader_1=TEXT` to
    /// `columnHeader_4`. Not for a class.
    #[arg(long = "heading", value_name = "KEY=TEXT")]
    pub(crate) headings: Vec<String>,
    /// A symbol's room for translations, as KEY=N, at most 132. On its own it
    /// changes only the room.
    #[arg(long = "max-length", value_name = "KEY=N")]
    pub(crate) max_lengths: Vec<String>,
    /// A text to remove, as symbol:KEY, selection:NAME or heading:KEY.
    #[arg(long = "remove", value_name = "SECTION:KEY")]
    pub(crate) removals: Vec<String>,
    /// Parent transport request. Required unless the owner is in a local ($)
    /// package.
    #[arg(long)]
    pub(crate) transport: Option<String>,
    /// Write without recording the previous texts, which gives up `fractal
    /// undo` for this write.
    #[arg(long, default_value_t = false)]
    pub(crate) no_journal: bool,
}

#[derive(Debug, Subcommand)]
pub enum DumpCommand {
    /// List short dumps, newest first. Your own from the last 24 hours unless
    /// told otherwise. Each comes with the `dump show` command that reads it.
    List(DumpListArgs),
    /// Show one dump: the runtime error, where it stopped (as a source URI and
    /// line `edit read` can open), the developer chapters and the call stack.
    ///
    /// The Selected Variables chapter, which is usually most of a dump and
    /// holds the program's data, and the memory, kernel and system chapters
    /// are left out unless --full is passed.
    Show(DumpShowArgs),
}

#[derive(Debug, Args)]
pub struct AtcArgs {
    /// What to check: a source type such as CLAS or DDLS, FUGR, or DEVC for
    /// a package. Not with --object.
    #[arg(
        long = "type",
        required_unless_present = "objects",
        conflicts_with = "objects"
    )]
    pub(crate) object_type: Option<String>,
    /// Object or package name. Not with --object.
    #[arg(long, required_unless_present = "objects", conflicts_with = "objects")]
    pub(crate) name: Option<String>,
    /// One target of several, written TYPE:NAME, such as `CLAS:ZRAP_BP_TRAVEL`.
    /// Repeat it once per target.
    #[arg(long = "object", value_name = "TYPE:NAME")]
    pub(crate) objects: Vec<String>,
    /// Check variant to run instead of the system's own.
    #[arg(long)]
    pub(crate) variant: Option<String>,
    /// Also fetch each finding's documentation: what the check looks for and,
    /// usually, the pragma that suppresses it. One request per finding.
    #[arg(long, default_value_t = false)]
    pub(crate) explain: bool,
    /// The lowest priority that fails the run: 2 by default, 3 to fail on
    /// every finding.
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u8).range(1..=3))]
    pub(crate) fail_on: u8,
}

#[derive(Debug, Args)]
pub struct DumpListArgs {
    /// How far back to look: minutes, hours or days such as 30m, 2h or 7d, or
    /// a date such as 2026-11-17 (UTC midnight).
    #[arg(long, default_value = "24h")]
    pub(crate) since: String,
    /// Most dumps to list.
    #[arg(long, default_value_t = 20)]
    pub(crate) limit: usize,
    /// Another user's dumps instead of your own.
    #[arg(long, conflicts_with = "all_users")]
    pub(crate) user: Option<String>,
    /// Every user's dumps.
    #[arg(long, default_value_t = false)]
    pub(crate) all_users: bool,
}

#[derive(Debug, Args)]
pub struct DumpShowArgs {
    /// The dump's id, as `dump list` prints it. Quote it: it contains spaces.
    #[arg(required_unless_present = "latest", conflicts_with = "latest")]
    pub(crate) id: Option<String>,
    /// Your newest dump, however old.
    #[arg(long, default_value_t = false)]
    pub(crate) latest: bool,
    /// Every chapter of the dump, including Selected Variables.
    #[arg(long, default_value_t = false)]
    pub(crate) full: bool,
}

#[derive(Debug, Subcommand)]
pub enum BindingCommand {
    /// Show a binding's protocol and, for each service version, whether it is
    /// published, its URL and its entity sets.
    ///
    /// Reports the binding's own `published` flag beside the registration's,
    /// because the two can disagree; the registration is the one that holds.
    Show(BindingShowArgs),
    /// Publish one service version of an active binding, and confirm it.
    ///
    /// Sends nothing when the service is already published.
    Publish(BindingPublishArgs),
    /// Unpublish one service version of a binding, and confirm it.
    ///
    /// Sends nothing when the service is not published. A published binding
    /// cannot be deleted, so this comes first.
    Unpublish(BindingPublishArgs),
    /// Read from a binding's published service: GET only.
    ///
    /// PATH is the part of the URL after the service root, written as in
    /// `/IWFND/GW_CLIENT`; the root is taken from the service's registration.
    /// Single-quote it so the shell leaves `$` alone. Any binding can be read,
    /// not only one in the customer namespaces.
    ///
    ///     fractal binding get ZSAMPLE_UI_O4 '$metadata'
    ///     fractal binding get ZSAMPLE_UI_O4 'Items?$top=5&$count=true'
    ///     fractal binding get ZSAMPLE_UI_O4 "Items('A1')?\$expand=_Child"
    ///     fractal binding get ZSAMPLE_UI_O2 'Items?$top=5&$format=json'
    ///
    /// OData V2 answers Atom XML unless the path asks for `$format=json`; V4
    /// answers JSON. Reads go through the service, so its access control
    /// applies: an empty result may mean the DCLS filtered every row out.
    /// `--as PROFILE` reads as that profile's user, to see what it may see.
    #[command(verbatim_doc_comment)]
    Get(BindingGetArgs),
    /// Write to a binding's published service: POST, PUT, PATCH, MERGE, DELETE.
    ///
    /// PATH is as for `binding get`. Actions, draft steps and `$batch` are
    /// POSTs. A PUT, PATCH, MERGE or DELETE first reads the entity's ETag and
    /// sends it as If-Match, so a change made meanwhile refuses the write;
    /// --if-match overrides it, and '*' writes regardless.
    ///
    ///     fractal binding call ZSAMPLE_UI_O4 POST Items --body '{"Name":"A"}'
    ///     fractal binding call ZSAMPLE_UI_O4 PATCH "Items(ID='A1',IsActiveEntity=false)" --body-file item.json
    ///     fractal binding call ZSAMPLE_UI_O4 POST "Items(ID='A1',IsActiveEntity=true)/SAP__self.Edit" --body '{"PreserveChanges":true}'
    ///     fractal binding call ZSAMPLE_UI_O4 DELETE "Items(ID='A1',IsActiveEntity=true)"
    ///     fractal binding call ZSAMPLE_UI_O4 POST '$batch' --body-file batch.txt --content-type 'multipart/mixed; boundary=b1'
    ///
    /// These writes go through the application: no repository rule, journal,
    /// dry run or undo applies. `--as PROFILE` sends it as that profile's user,
    /// whose password stays in the credential store.
    #[command(verbatim_doc_comment)]
    Call(BindingCallArgs),
}

#[derive(Debug, Args)]
pub struct BindingGetArgs {
    /// Service binding name.
    pub(crate) name: String,
    /// Service version to read, such as 0001. Needed only when the binding
    /// has more than one.
    #[arg(long)]
    pub(crate) service_version: Option<String>,
    /// The URL after the service root: entity set, key, navigation,
    /// `$metadata`, and query options. Empty reads the service document.
    #[arg(default_value = "")]
    pub(crate) path: String,
    /// Send the request as this saved profile's user, on the same system.
    #[arg(long = "as", value_name = "PROFILE")]
    pub(crate) as_profile: Option<String>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CallMethodArg {
    #[value(name = "POST")]
    Post,
    #[value(name = "PUT")]
    Put,
    #[value(name = "PATCH")]
    Patch,
    #[value(name = "MERGE")]
    Merge,
    #[value(name = "DELETE")]
    Delete,
}

#[derive(Debug, Args)]
pub struct BindingCallArgs {
    /// Service binding name.
    pub(crate) name: String,
    #[arg(value_enum, ignore_case = true)]
    pub(crate) method: CallMethodArg,
    /// The URL after the service root, as for `binding get`.
    pub(crate) path: String,
    /// Service version, such as 0001. Needed only when the binding has more than one.
    #[arg(long)]
    pub(crate) service_version: Option<String>,
    /// The request body.
    #[arg(long, conflicts_with = "body_file", allow_hyphen_values = true)]
    pub(crate) body: Option<String>,
    /// Read the request body from this file, or - for stdin.
    #[arg(long, value_name = "PATH", allow_hyphen_values = true)]
    pub(crate) body_file: Option<String>,
    /// The body's Content-Type.
    #[arg(long, default_value = "application/json")]
    pub(crate) content_type: String,
    /// The If-Match to send, in place of the ETag read before the write.
    #[arg(long)]
    pub(crate) if_match: Option<String>,
    /// Send the request as this saved profile's user, on the same system.
    #[arg(long = "as", value_name = "PROFILE")]
    pub(crate) as_profile: Option<String>,
}

#[derive(Debug, Args)]
pub struct BindingShowArgs {
    /// Service binding name.
    pub(crate) name: String,
}

#[derive(Debug, Args)]
pub struct BindingPublishArgs {
    /// Service binding name.
    pub(crate) name: String,
    /// Service version to act on, such as 0001. Needed only when the binding
    /// has more than one.
    #[arg(long)]
    pub(crate) service_version: Option<String>,
    /// Read the current state and report the request without sending it.
    #[arg(long, default_value_t = false)]
    pub(crate) dry_run: bool,
}

#[derive(Debug, Args)]
pub struct TestArgs {
    /// What to test: CLAS, PROG, FUGR or DEVC. Not with --object.
    #[arg(
        long = "type",
        required_unless_present = "objects",
        conflicts_with = "objects"
    )]
    pub(crate) object_type: Option<String>,
    /// Object or package name. Not with --object.
    #[arg(long, required_unless_present = "objects", conflicts_with = "objects")]
    pub(crate) name: Option<String>,
    /// One target of several, written TYPE:NAME, such as `CLAS:ZRAP_BP_TRAVEL`.
    /// Repeat it once per target.
    #[arg(long = "object", value_name = "TYPE:NAME")]
    pub(crate) objects: Vec<String>,
    /// Run only this local test class of the class named by --name.
    #[arg(long, requires = "name")]
    pub(crate) test_class: Option<String>,
    /// Run only this method of --test-class. Repeat it for more.
    #[arg(long = "method", requires = "test_class")]
    pub(crate) methods: Vec<String>,
    /// Risk levels to run, comma-separated: harmless, dangerous, critical.
    #[arg(long, value_delimiter = ',', default_value = "harmless,dangerous")]
    pub(crate) risk: Vec<RiskArg>,
    /// Durations to run, comma-separated: short, medium, long.
    #[arg(long, value_delimiter = ',', default_value = "short,medium")]
    pub(crate) duration: Vec<DurationArg>,
    /// Seconds to wait for SAP to finish every test.
    #[arg(long, default_value_t = 300)]
    pub(crate) timeout: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RiskArg {
    Harmless,
    Dangerous,
    Critical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DurationArg {
    Short,
    Medium,
    Long,
}

#[derive(Debug, Subcommand)]
pub enum AuthCommand {
    /// Save or update a profile and its password in the OS keychain.
    Login(LoginArgs),
    /// List saved profile names.
    List,
    /// Change what a profile may edit, or make it the default, without
    /// touching its stored password.
    Set(AuthSetArgs),
    /// Change a profile's stored password, and nothing else.
    Password(AuthPasswordArgs),
    /// Remove a saved profile and its keychain credential.
    Remove(ProfileArgs),
}

// Command-line flags are independent switches by nature, and collapsing them
// into an enum would change what the user types. Same reasoning as the edit
// output structs.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Args)]
pub struct LoginArgs {
    /// Name used to select this profile, for example `DEV_100`. Prompted for
    /// when omitted and the terminal is interactive.
    pub(crate) name: Option<String>,
    /// SAP base URL, for example `<https://sap.example:8001>`. Prompted for
    /// when omitted.
    #[arg(long)]
    pub(crate) url: Option<String>,
    /// SAP client, for example 903. Prompted for when omitted.
    #[arg(long)]
    pub(crate) client: Option<String>,
    /// SAP username. Prompted for when omitted.
    #[arg(long)]
    pub(crate) username: Option<String>,
    /// Allow invalid TLS certificates. Use only for development systems.
    #[arg(long, default_value_t = false)]
    pub(crate) insecure_tls: bool,
    /// Customer namespace patterns. Repeat for multiple patterns; defaults to Z* and Y*.
    #[arg(long)]
    pub(crate) namespace: Vec<String>,
    /// Packages whose objects this profile may edit. Repeat for multiple
    /// patterns. Without this, every package is editable. `$TMP` stays editable
    /// either way unless `auth set --allow-temporary-package false` says not.
    #[arg(long)]
    pub(crate) package: Vec<String>,
    /// Make this profile the default, replacing the current default.
    #[arg(long, default_value_t = false)]
    pub(crate) default: bool,
    /// Read the password from standard input instead of prompting.
    #[arg(long, default_value_t = false)]
    pub(crate) password_stdin: bool,
    /// Command that prints this profile's password, for example
    /// `pass show sap/dev`. Stored in the profile and run on each use, so no
    /// password is kept by Fractal at all.
    #[arg(long)]
    pub(crate) password_command: Option<String>,
    /// Store the password in a plain, unencrypted file readable only by you,
    /// instead of the OS credential store. For machines that have no keychain.
    #[arg(long, default_value_t = false)]
    pub(crate) store_plaintext: bool,
}

#[derive(Debug, Args)]
pub struct ProfileArgs {
    /// Saved profile name.
    pub(crate) name: String,
}

#[derive(Debug, Args)]
pub struct AuthPasswordArgs {
    /// Profile whose password to change. Defaults to the selected profile.
    pub(crate) name: Option<String>,
    /// Read the password from standard input instead of prompting.
    #[arg(long, default_value_t = false)]
    pub(crate) password_stdin: bool,
    /// Store the password in the plain, unencrypted file instead of the OS
    /// credential store. Without this it stays where it was kept.
    #[arg(long, default_value_t = false)]
    pub(crate) store_plaintext: bool,
}

#[derive(Debug, Args)]
pub struct AuthSetArgs {
    /// Profile to change. Defaults to the selected profile.
    pub(crate) name: Option<String>,
    /// Replace the packages this profile may edit. Repeat for multiple patterns.
    #[arg(long)]
    pub(crate) package: Vec<String>,
    /// Grant no packages at all, making every object read-only for this
    /// profile. Distinct from having never set a list, which grants everything.
    #[arg(long, default_value_t = false, conflicts_with = "package")]
    pub(crate) no_package: bool,
    /// Remove the package restriction entirely, so every package is editable
    /// again. The way back from --package or --no-package.
    #[arg(
        long,
        default_value_t = false,
        conflicts_with_all = ["package", "no_package"]
    )]
    pub(crate) any_package: bool,
    /// Replace the customer namespace patterns. Repeat for multiple patterns.
    #[arg(long)]
    pub(crate) namespace: Vec<String>,
    /// Whether the `$TMP` scratch package stays editable regardless of --package.
    #[arg(long)]
    pub(crate) allow_temporary_package: Option<bool>,
    /// Whether `fractal run` may execute ABAP on this system. Off until set.
    #[arg(long)]
    pub(crate) allow_run: Option<bool>,
    /// Make this the default profile, replacing the current default.
    #[arg(long, default_value_t = false)]
    pub(crate) default: bool,
}

#[derive(Debug, Subcommand)]
pub enum JournalCommand {
    /// List recorded operations, newest first.
    List(JournalListArgs),
    /// Show one entry and the paths of the content it holds.
    ///
    /// Prints paths rather than content, so `diff` and an editor can do the
    /// work. For a delete it also prints what recreating the object needs.
    Show(JournalShowArgs),
    /// Apply the retention policy, then delete content nothing references.
    ///
    /// Destroys before-images permanently. The newest entry for each object is
    /// always kept, whatever its age.
    Clear(JournalClearArgs),
}

#[derive(Debug, Args)]
pub struct JournalListArgs {
    /// Only entries for objects of this type.
    #[arg(long = "type")]
    pub(crate) object_type: Option<String>,
    /// Only entries for this object name.
    #[arg(long)]
    pub(crate) name: Option<String>,
    /// Most recent entries to show.
    #[arg(long, default_value_t = 20)]
    pub(crate) limit: usize,
    /// List every system's entries, not only the selected profile's.
    #[arg(long, default_value_t = false)]
    pub(crate) all_systems: bool,
}

#[derive(Debug, Args)]
pub struct JournalShowArgs {
    /// Entry id, as printed by `fractal journal list`.
    pub(crate) id: String,
    /// Search every system, not only the selected profile's.
    #[arg(long, default_value_t = false)]
    pub(crate) all_systems: bool,
}

#[derive(Debug, Args)]
pub struct JournalClearArgs {
    /// Drop entries older than this many days.
    #[arg(long)]
    pub(crate) older_than: Option<u64>,
    /// Entries to keep per object.
    #[arg(long)]
    pub(crate) keep: Option<usize>,
    /// Report what would be removed without removing it.
    #[arg(long, default_value_t = false)]
    pub(crate) dry_run: bool,
}

#[derive(Debug, Args)]
pub struct UndoArgs {
    /// Entry id, as printed by `fractal journal list`.
    #[arg(long, conflicts_with_all = ["object_type", "name"])]
    pub(crate) entry: Option<String>,
    /// Object type, to undo that object's most recent recorded operation.
    #[arg(long = "type", requires = "name")]
    pub(crate) object_type: Option<String>,
    /// Object name, to undo its most recent recorded operation.
    #[arg(long, requires = "object_type")]
    pub(crate) name: Option<String>,
    /// Change request the restore is recorded in, for a transportable object.
    ///
    /// Never defaulted to the transport in the entry: that request may since
    /// have been released, and SAP would refuse it.
    #[arg(long)]
    pub(crate) transport: Option<String>,
    /// Report what undoing would do, and change nothing.
    #[arg(long, default_value_t = false)]
    pub(crate) dry_run: bool,
    /// Proceed past a refusal that is a judgement call, and report which.
    #[arg(long, default_value_t = false)]
    pub(crate) force: bool,
}

#[derive(Debug, Subcommand)]
pub enum GuardCommand {
    /// Write the rules into an agent harness's settings file.
    Install(GuardInstallArgs),
    /// Decide one tool call, reading a `PreToolUse` payload from stdin.
    ///
    /// Not meant to be run by hand: `guard install --harness codex` points the
    /// harness at this, because Codex's permission layer is a hook program
    /// rather than a list of rules.
    Hook(GuardHookArgs),
}

#[derive(Debug, Args)]
pub struct GuardHookArgs {
    /// Never answer `ask`, for a harness that parses that decision but cannot
    /// act on it. Those commands get no opinion instead.
    #[arg(long, default_value_t = false)]
    pub(crate) no_ask: bool,
}

#[derive(Debug, Args)]
pub struct GuardInstallArgs {
    /// Agent harness to configure. Defaults to Claude Code.
    #[arg(long, value_enum)]
    pub(crate) harness: Option<GuardHarnessArg>,
    /// Project directory to write into. Defaults to the current directory.
    #[arg(long)]
    pub(crate) dir: Option<std::path::PathBuf>,
    /// Write to the personal, gitignored settings file instead of the shared
    /// project one.
    #[arg(long, default_value_t = false)]
    pub(crate) local: bool,
    /// Prompt for every mutating command instead of refusing the destructive
    /// ones outright.
    #[arg(long, default_value_t = false)]
    pub(crate) ask_only: bool,
    /// Show what would be written without writing it.
    #[arg(long, default_value_t = false)]
    pub(crate) dry_run: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum GuardHarnessArg {
    /// Claude Code, via `.claude/settings.json`.
    Claude,
    /// Codex, via a `PreToolUse` hook in `.codex/hooks.json`.
    Codex,
}

#[derive(Debug, Subcommand)]
pub enum SystemCommand {
    /// List saved SAP environments.
    List,
    /// Verify connectivity and authentication for the selected profile.
    Test,
}

#[derive(Debug, Subcommand)]
pub enum PackageCommand {
    /// Walk a package and show its package hierarchy.
    Tree(PackageTreeArgs),
    /// List objects contained in a package.
    Items(PackageItemsArgs),
    /// Create a package, and confirm it by reading it back.
    ///
    /// A name starting with $ makes a local package, which is never
    /// transported and takes no transport. Any other needs --transport, and a
    /// software component and transport layer, which default to the parent's
    /// when --parent is given. Delete one with `fractal delete --type DEVC`;
    /// only an empty package is deleted.
    Create(PackageCreateArgs),
}

#[derive(Debug, Args)]
pub struct PackageCreateArgs {
    /// Package name: a customer name such as `ZPROJ_UTIL`, or `$NAME` for a local package.
    #[arg(long)]
    pub(crate) name: String,
    /// Short description SAP stores as the package's text.
    #[arg(long)]
    pub(crate) description: String,
    /// Parent (super) package. Its software component and transport layer are
    /// the defaults.
    #[arg(long)]
    pub(crate) parent: Option<String>,
    /// Software component, such as HOME. Required without --parent for a
    /// transportable package.
    #[arg(long)]
    pub(crate) software_component: Option<String>,
    /// Transport layer. Required without --parent for a transportable package.
    #[arg(long)]
    pub(crate) transport_layer: Option<String>,
    /// Transport request the package is recorded in. Required unless the
    /// package is local.
    #[arg(long)]
    pub(crate) transport: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum ObjectCommand {
    /// Search for repository objects by name.
    Search(SearchArgs),
    /// Read an object's source.
    ///
    /// Reads the active version by default. A read that names no version is
    /// served the inactive one whenever it exists, which is why this always
    /// names one.
    Source(SourceArgs),
    /// Read an object's metadata XML.
    ///
    /// Reads the active version by default and reports which version arrived,
    /// which is not always the one requested: SAP serves the other layer rather
    /// than refusing when the requested one does not exist.
    Xml(XmlArgs),
    /// Read an object's authoritative short description.
    Info(UriArgs),
    /// Show one data element, domain, structure, table, view or CDS entity by
    /// name.
    ///
    /// A data element resolves to its domain. A structure lists its fields,
    /// with anything an include or append contributed already in place — and
    /// so do tables and views, which are labelled as what they are rather than
    /// as structures.
    ///
    /// A CDS entity (a view entity, a projection) lists its fields with their
    /// keys, types and currency or unit references, its associations with
    /// their targets, cardinality and kind (association, composition, to
    /// parent), and its parameters. Its annotations are left out unless
    /// --annotations is passed. A CDS entity is described as it is active:
    /// one never activated has no field list yet.
    ///
    /// Reads the active version by default, and reports which version it got.
    /// Those are two separate answers: SAP serves the other layer rather than
    /// refusing when the requested one does not exist, and an object that has
    /// never been activated declares itself "new".
    Show(ObjectShowArgs),
    /// List a class's or interface's types, constants, attributes, methods
    /// and local classes, with the lines each is declared and implemented at;
    /// or a function group's function modules and includes.
    ///
    /// Read one method with `object source <OBJECT> --method NAME`, and one
    /// part of a group with `object source FUNC:NAME` or `INCL:NAME`.
    Outline(OutlineArgs),
    /// Find where a name used in a source is declared.
    ///
    ///     fractal object definition /sap/bc/adt/oo/classes/zcl_x --line 38 --symbol sum_of
    ///
    /// Prints the source and line it is declared at, with that line's text.
    /// --implementation goes to the implementation instead, such as a
    /// method's METHOD line.
    #[command(verbatim_doc_comment)]
    Definition(DefinitionArgs),
    /// List an object's versions, newest first, with the request, its
    /// description and the author of each.
    ///
    /// SAP writes a version when a transport is released or imported, so an
    /// object still in development lists only `active` (00000) and, when
    /// something is staged, `inactive` (99999).
    Versions(VersionsArgs),
    /// Print one version, or compare two with --diff.
    ///
    ///     fractal object version /sap/bc/adt/oo/classes/zcl_x 00005
    ///     fractal object version /sap/bc/adt/oo/classes/zcl_x 00005 --diff active
    ///
    /// The diff is unified, as `git diff` prints it, and ignores line endings.
    #[command(verbatim_doc_comment)]
    Version(VersionArgs),
    /// Find objects that reference an object (where-used).
    Usages(UsagesArgs),
    /// Find text in the source of named objects, or of a whole package.
    ///
    ///     fractal object grep InProcessByUser --object CLAS:ZBP_I_SAMPLE --object BDEF:ZI_SAMPLE
    ///     fractal object grep c_auth_spt c_auth_prd --object ZCL_SAMPLE_CONSTANTS --context 2
    ///     fractal object grep 'zsample_cl_logger=>' --package ZSAMPLE
    ///
    /// Several texts match any of them. Matching is literal and ignores case,
    /// as ABAP does; --regex and --case-sensitive change that. A class is
    /// searched in every include it has. Each match names the method, form,
    /// module or function it is in, and whether the whole line is a comment.
    ///
    /// A package search covers its subpackages and lists every object with
    /// code it did not read, such as function groups, with `complete: false`.
    /// For which objects use a class or table, `object usages` asks SAP's
    /// where-used index instead.
    #[command(verbatim_doc_comment)]
    Grep(GrepArgs),
    /// Compare objects on this profile's system with another system's.
    ///
    ///     fractal object compare ZCL_SAMPLE --with QAS
    ///     fractal object compare CLAS:ZCL_SAMPLE DDLS:ZI_SAMPLE DTEL:ZSAMPLE_STATUS --with QAS
    ///
    /// Each object is `identical`, `layout_only`, `different` (with a diff),
    /// or `missing` on one side. Layout is blank lines, trailing whitespace,
    /// and letter case on lines without a string literal: systems lay out
    /// SAP's generated lines differently. A class is compared include by
    /// include. Kinds without source compare their document, leaving out
    /// what each system stamps for itself, such as `changedAt`.
    ///
    /// Two profiles on one system share its repository, so comparing them is
    /// refused.
    #[command(verbatim_doc_comment)]
    Compare(CompareArgs),
    /// List known repository kinds with plain-text descriptions.
    Kinds,
}

#[derive(Debug, Args)]
pub struct ObjectShowArgs {
    /// Data element, domain, structure, table, view or CDS entity name.
    pub(crate) name: String,
    /// Skip detection and read this type directly: DTEL, DOMA, STRU, TABL, VIEW, or DDLS for a CDS entity.
    #[arg(long = "type")]
    pub(crate) object_type: Option<String>,
    /// Report the data element alone, without reading its domain. Means
    /// nothing for a domain or a structure.
    #[arg(long, default_value_t = false)]
    pub(crate) no_resolve: bool,
    /// Also report a CDS entity's annotations, for the entity and for each
    /// field. Left out unless this is passed: a standard view carries dozens
    /// per field. Means nothing for other kinds.
    #[arg(long, default_value_t = false)]
    pub(crate) annotations: bool,
    /// Stored version to read. A resolved domain is read at the same version.
    /// If the requested version does not exist, SAP serves the other one, and
    /// the reported version says which arrived.
    #[arg(long, value_enum, default_value = "active")]
    pub(crate) version: VersionArg,
}

#[derive(Debug, Subcommand)]
pub enum TableCommand {
    /// Preview rows from one table or view.
    Data(TableDataArgs),
    /// Show fields, keys, declared types, and DDIC column metadata for one table.
    Metadata(TableMetadataArgs),
    /// Change fields of one row, addressed by its complete key.
    Set(TableSetArgs),
    /// Add one row. Every key field is given with --set, like any other field.
    Insert(TableSetArgs),
    /// Delete one row, addressed by its complete key.
    Remove(TableSetArgs),
}

#[derive(Debug, Args)]
pub struct TableSetArgs {
    /// DDIC table name, which must be inside a configured customer namespace.
    pub(crate) name: String,
    /// One key field, as FIELD=VALUE. Repeat until the key is complete; the
    /// client field is the session's and is never given here.
    #[arg(long = "key", value_name = "FIELD=VALUE")]
    pub(crate) keys: Vec<String>,
    /// One field to change, as FIELD=VALUE. Repeat for more.
    #[arg(long = "set", value_name = "FIELD=VALUE")]
    pub(crate) sets: Vec<String>,
    /// Commit the change. One of --execute and --dry-run is required.
    #[arg(long, conflicts_with = "dry_run")]
    pub(crate) execute: bool,
    /// Run the statement and roll it back: show what would change, write nothing.
    #[arg(long)]
    pub(crate) dry_run: bool,
    /// Change request or task to record a customizing change in. Required for a
    /// delivery-class C or G table, ignored for an application table.
    #[arg(long)]
    pub(crate) transport: Option<String>,
}

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("what").required(true).args(["query", "page"])))]
pub struct DocsArgs {
    /// What to look up: a statement, keyword or term.
    pub(crate) query: Vec<String>,
    /// Read the page with this name, such as one from a hit list.
    #[arg(long, value_name = "NAME", conflicts_with = "query")]
    pub(crate) page: Option<String>,
}

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("settle").required(true).args(["commit", "rollback"])))]
pub struct RunArgs {
    /// Read the code from this file, or - for stdin.
    #[arg(long, value_name = "PATH", allow_hyphen_values = true)]
    pub(crate) file: String,
    /// End with COMMIT WORK, and record the run in the journal.
    #[arg(long)]
    pub(crate) commit: bool,
    /// End with ROLLBACK WORK. Refused when the code commits on its own.
    #[arg(long)]
    pub(crate) rollback: bool,
}

#[derive(Debug, Subcommand)]
pub enum InternalCommand {
    /// Run an already-activated class through the ADT console endpoint.
    ClassRun(ClassRunArgs),
}

#[derive(Debug, Args)]
pub struct ClassRunArgs {
    /// Name of an activated class implementing `if_oo_adt_classrun`.
    pub(crate) class: String,
}

#[derive(Debug, Subcommand)]
pub enum RoleCommand {
    /// One role: its text, composite members, users and authorization values.
    Show(RoleShowArgs),
    /// Find the roles that grant an authorization object, with field values.
    ///
    /// Every --field must be allowed by the same authorization, as an
    /// authorization check requires:
    ///
    ///     fractal role find --object S_TCODE --field TCD=SE16N
    ///     fractal role find --object S_TABU_NAM --field ACTVT=03 --field TABLE=ZSAMPLE_T
    ///     fractal role find --object ZSAMPLE_AUTH --role 'Z*'
    #[command(verbatim_doc_comment)]
    Find(RoleFindArgs),
}

#[derive(Debug, Args)]
pub struct RoleShowArgs {
    /// Role name.
    pub(crate) name: String,
}

#[derive(Debug, Args)]
pub struct RoleFindArgs {
    /// Authorization object, such as `S_TCODE`.
    #[arg(long)]
    pub(crate) object: String,
    /// FIELD=VALUE the authorization must allow, by the value itself, `*`, a
    /// pattern such as `Z*`, a range, or an org level. Repeatable.
    #[arg(long = "field")]
    pub(crate) fields: Vec<String>,
    /// Only roles whose name matches, `*` as a wildcard.
    #[arg(long)]
    pub(crate) role: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum UserCommand {
    /// One user: type, locks, validity, last logon, and roles.
    Show(UserShowArgs),
}

#[derive(Debug, Args)]
pub struct UserShowArgs {
    /// User name.
    pub(crate) name: String,
}

#[derive(Debug, Subcommand)]
pub enum TransportCommand {
    /// List the requests a user owns, or holds a task in, newest first.
    List(TransportListArgs),
    /// Find requests by the objects they hold, their text, or their owner.
    ///
    /// Searches every owner and every status unless told otherwise:
    ///
    ///     fractal transport find --object CLAS:ZCL_SAMPLE
    ///     fractal transport find --object 'ZSAMPLE*' --status modifiable
    ///     fractal transport find --text '/ui5/RA/*'
    ///     fractal transport find --object TABU:ZSAMPLE_CONFIG --type customizing
    #[command(verbatim_doc_comment)]
    Find(TransportFindArgs),
    /// Create a workbench or customizing request.
    Create(TransportCreateArgs),
    /// Show one request: its metadata, its tasks, and the objects it holds.
    Show(TransportShowArgs),
}

/// A kind of request, as SAP's organizer groups them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RequestTypeArg {
    Workbench,
    Customizing,
    /// Transport of copies.
    Copies,
}

/// A kind of request this CLI creates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CreateRequestTypeArg {
    /// Repository objects. Needs --package.
    Workbench,
    /// Client-specific settings and table entries.
    Customizing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RequestStatusArg {
    Modifiable,
    Released,
    Any,
}

#[derive(Debug, Args)]
pub struct TransportShowArgs {
    /// Request number. A task number resolves to its parent request, which is
    /// what SAP returns.
    pub(crate) number: String,
    /// Also list the table keys each customizing entry carries.
    #[arg(long)]
    pub(crate) keys: bool,
}

#[derive(Debug, Args)]
pub struct TransportCreateArgs {
    /// Short description SAP stores as the request text.
    #[arg(long)]
    pub(crate) description: String,
    /// Package whose transport layer decides the target system. Required for
    /// a workbench request; a customizing request takes its target from the
    /// client.
    #[arg(long)]
    pub(crate) package: Option<String>,
    #[arg(long = "type", value_enum, default_value_t = CreateRequestTypeArg::Workbench)]
    pub(crate) request_type: CreateRequestTypeArg,
}

#[derive(Debug, Args)]
pub struct TransportListArgs {
    /// Owner to list requests for. Defaults to the profile's user.
    #[arg(long)]
    pub(crate) user: Option<String>,
    /// Only this kind of request. Every kind by default.
    #[arg(long = "type", value_enum)]
    pub(crate) request_type: Option<RequestTypeArg>,
    #[arg(long, value_enum, default_value_t = RequestStatusArg::Modifiable)]
    pub(crate) status: RequestStatusArg,
    /// Most requests to return.
    #[arg(long, default_value_t = 50)]
    pub(crate) limit: usize,
}

#[derive(Debug, Args)]
#[command(group(clap::ArgGroup::new("filter").required(true).multiple(true).args(["object", "text", "user"])))]
pub struct TransportFindArgs {
    /// An object the request holds: TYPE:NAME or a name, `*` as a wildcard. A
    /// type is a repository type such as CLAS, or the transport's own code
    /// such as TABU for table entries.
    #[arg(long)]
    pub(crate) object: Option<String>,
    /// Text in the request's description, any case. With `*` it is a pattern
    /// for the whole description.
    #[arg(long)]
    pub(crate) text: Option<String>,
    /// Owner of the request or of one of its tasks.
    #[arg(long)]
    pub(crate) user: Option<String>,
    /// Only this kind of request.
    #[arg(long = "type", value_enum)]
    pub(crate) request_type: Option<RequestTypeArg>,
    #[arg(long, value_enum, default_value_t = RequestStatusArg::Any)]
    pub(crate) status: RequestStatusArg,
    /// Most requests to return.
    #[arg(long, default_value_t = 50)]
    pub(crate) limit: usize,
}

#[derive(Debug, Subcommand)]
pub enum EditCommand {
    /// Create an empty object shell. Fill it with `edit set`; does not activate.
    /// A function group is the exception: SAP creates it active.
    Create(EditObjectCreateArgs),
    /// Read complete source and revision metadata for a future edit.
    ///
    /// Defaults to the **inactive** version, which is the one a later write
    /// replaces and so the one to build an edit on. When nobody has staged
    /// anything, that is the active source, because SAP falls back. Pass
    /// `--version active` to read what is running instead.
    Read(EditSourceReadArgs),
    /// Replace one exact fragment and save it inactive; `--activate` activates it too.
    Patch(EditSourcePatchArgs),
    /// Replace complete source and save it inactive; `--activate` activates it too.
    Set(EditSourceSetArgs),
    /// Replace the complete XML of an object that has no source: DTEL, DOMA,
    /// TTYP, MSAG or SRVB. Read it first with `object xml`. For a message
    /// class's messages, `fractal message set` is simpler and safer.
    SetXml(EditXmlSetArgs),
    /// Run SAP's syntax checker against a stored source version.
    Check(EditSourceCheckArgs),
    /// List what you have staged and not activated, grouped by transport.
    ///
    /// SAP keeps this list per user, so it shows your inactive objects only.
    /// Each is also written TYPE:NAME, the form `edit activate --object` takes.
    Inactive,
    /// Activate and verify an object's stored inactive source.
    ///
    /// One object:
    ///
    ///     fractal edit activate --type DDLS --name ZRAP_R_TRAVEL
    ///
    /// Several objects in one request, with one --object per object, each
    /// written TYPE:NAME (type, a colon, then the name; no spaces):
    ///
    ///     fractal edit activate --object DDLS:ZRAP_R_TRAVEL --object DDLS:ZRAP_R_BOOKING
    ///
    /// Use the group form for objects that need each other to activate, such
    /// as a new root view with a composition and its child view with an
    /// association to parent: neither can be activated first on its own. The
    /// group skips Fractal's own syntax pre-check, which cannot pass for such a
    /// pair; SAP still checks every object as it activates. SAP does not roll
    /// a group back: if one object fails, others may still activate, so each
    /// object's outcome is reported, and running the same command again after
    /// a fix finishes the group. Covers source-based types only.
    #[command(verbatim_doc_comment)]
    Activate(EditActivateArgs),
    /// Discard inactive changes while preserving the current active source.
    Discard(EditSourceDiscardArgs),
}

#[derive(Debug, Args)]
pub struct EditObjectCreateArgs {
    /// Object type to create: a source type (PROG, CLAS, INTF, DDLS, TABL, STRU, BDEF, SRVD, DDLX, DCLS), a function group, module or include (FUGR, FUNC, INCL) or a metadata type (DTEL, DOMA, TTYP, MSAG).
    #[arg(long = "type")]
    pub(crate) object_type: String,
    /// Object name, which must be inside a configured customer namespace.
    #[arg(long)]
    pub(crate) name: String,
    /// Package the object is created in. Use $TMP for a local object. Not for
    /// a function module or a group's include, which go in their group's.
    #[arg(long, required_unless_present = "group")]
    pub(crate) package: Option<String>,
    /// Function group a FUNC or INCL is created in. A group's include is named
    /// L, the group's name, and three more characters, such as LZSAMPLEF01;
    /// creating or deleting one activates the group's main program, which
    /// lists the group's includes.
    #[arg(long, conflicts_with = "package")]
    pub(crate) group: Option<String>,
    /// Short description SAP stores as the object's text.
    #[arg(long)]
    pub(crate) description: String,
    /// Parent transport request, required for a transportable package.
    #[arg(long)]
    pub(crate) transport: Option<String>,
    /// Service definition a SRVB binding exposes. Only for --type SRVB.
    #[arg(long)]
    pub(crate) service_definition: Option<String>,
    /// Protocol a SRVB binding exposes its service over: odata-v2-ui,
    /// odata-v2-web-api, odata-v4-ui, or odata-v4-web-api. Only for --type SRVB.
    #[arg(long)]
    pub(crate) binding_type: Option<String>,
}

// Each flag is a separate override a harness rule or a reader must see by name.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Args)]
pub struct ObjectDeleteArgs {
    /// Object type to delete. DEVC deletes a package, and only an empty one.
    /// FUGR deletes a function group, and only one left with nothing but its
    /// generated TOP and UXX includes.
    #[arg(long = "type")]
    pub(crate) object_type: String,
    /// Object name, which must be inside a configured customer namespace.
    #[arg(long)]
    pub(crate) name: String,
    /// Parent transport request, required for a transportable object.
    #[arg(long)]
    pub(crate) transport: Option<String>,
    /// Delete even though other objects still reference this one.
    #[arg(long, default_value_t = false)]
    pub(crate) force: bool,
    /// Delete even though another user has unactivated work on the object.
    ///
    /// Their work is lost: the journal keeps only the active version. Without
    /// this, such a delete is refused and names who staged it.
    #[arg(long, default_value_t = false)]
    pub(crate) delete_staged: bool,
    /// Report what would be deleted, and what references it, without deleting.
    #[arg(long, default_value_t = false)]
    pub(crate) dry_run: bool,
    /// Delete without recording what the object held.
    ///
    /// The journal keeps the only copy of what a delete destroys, so this
    /// removes the sole route back.
    #[arg(long, default_value_t = false)]
    pub(crate) no_journal: bool,
}

#[derive(Debug, Args)]
pub struct EditSourceReadArgs {
    /// Source object type: CLAS, INTF, PROG, INCL, FUNC, DDLS, TABL, STRU, BDEF, SRVD, DDLX, or DCLS.
    #[arg(long = "type")]
    pub(crate) object_type: String,
    /// ABAP repository object name.
    #[arg(long)]
    pub(crate) name: String,
    /// Stored source version to request. Defaults to the version a write would
    /// replace: the inactive one, or the active one when nothing is staged.
    #[arg(long, value_enum, default_value = "inactive")]
    pub(crate) version: VersionArg,
    /// Which of a class's source streams to read. Classes only; defaults to
    /// the global class.
    #[arg(long, value_enum)]
    pub(crate) include: Option<ClassIncludeArg>,
    /// Print only the source, ready to redirect into a file. Errors and
    /// notes go to stderr. Takes precedence over --output.
    #[arg(long, default_value_t = false)]
    pub(crate) raw: bool,
}

/// Which stored layer of an object to read. Shared by every command that
/// selects one, because they all become the same `?version=` on the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum VersionArg {
    Active,
    Inactive,
}

/// One of a class's separately stored source streams, by ADT's own name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ClassIncludeArg {
    /// The global class.
    Main,
    /// Class-relevant local types.
    Definitions,
    /// Local types, including RAP handler and saver classes.
    Implementations,
    /// Macros.
    Macros,
    /// Test classes. A class has none until one is created.
    Testclasses,
}

impl From<ClassIncludeArg> for ClassInclude {
    fn from(include: ClassIncludeArg) -> Self {
        match include {
            ClassIncludeArg::Main => Self::Main,
            ClassIncludeArg::Definitions => Self::Definitions,
            ClassIncludeArg::Implementations => Self::Implementations,
            ClassIncludeArg::Macros => Self::Macros,
            ClassIncludeArg::Testclasses => Self::Testclasses,
        }
    }
}

impl From<VersionArg> for AdtVersion {
    fn from(version: VersionArg) -> Self {
        match version {
            VersionArg::Active => Self::Active,
            VersionArg::Inactive => Self::Inactive,
        }
    }
}

#[derive(Debug, Args)]
pub struct EditSourceCheckArgs {
    /// Source object type: CLAS, INTF, PROG, INCL, FUNC, DDLS, TABL, STRU, BDEF, SRVD, DDLX, or DCLS.
    #[arg(long = "type")]
    pub(crate) object_type: String,
    /// ABAP repository object name.
    #[arg(long)]
    pub(crate) name: String,
    /// Stored source version to check.
    #[arg(long, value_enum, default_value = "inactive")]
    pub(crate) version: VersionArg,
}

#[derive(Debug, Args)]
pub struct EditActivateArgs {
    /// Object type to activate: a source type (CLAS, INTF, PROG, INCL, FUNC,
    /// DDLS, TABL, STRU, BDEF, SRVD, DDLX, DCLS) or a metadata type (DTEL,
    /// DOMA, TTYP, MSAG, SRVB). Not with --object.
    #[arg(
        long = "type",
        required_unless_present = "objects",
        conflicts_with = "objects"
    )]
    pub(crate) object_type: Option<String>,
    /// ABAP repository object name. Not with --object.
    #[arg(long, required_unless_present = "objects", conflicts_with = "objects")]
    pub(crate) name: Option<String>,
    /// One object of a group to activate together, written TYPE:NAME, such as
    /// `DDLS:ZRAP_R_TRAVEL`. Repeat it once per object. A namespaced name keeps
    /// its slashes: `DDLS:/ACME/R_TRAVEL`. Source-based types only.
    #[arg(long = "object", value_name = "TYPE:NAME")]
    pub(crate) objects: Vec<String>,
    /// Parent CTS change request to attach before activation, for example AB1K900575.
    #[arg(long)]
    pub(crate) transport: Option<String>,
    /// Skip the journal for this activation.
    ///
    /// The journal is the only record of what the active version was
    /// beforehand, so this gives up any chance of undoing it. Intended for a
    /// machine where the journal cannot be written at all.
    #[arg(long, default_value_t = false)]
    pub(crate) no_journal: bool,
}

#[derive(Debug, Args)]
pub struct EditSourceDiscardArgs {
    /// Source object type: CLAS, INTF, PROG, INCL, FUNC, DDLS, TABL, STRU, BDEF, SRVD, DDLX, or DCLS.
    #[arg(long = "type")]
    pub(crate) object_type: String,
    /// ABAP repository object name.
    #[arg(long)]
    pub(crate) name: String,
    /// Parent CTS change request to use while restoring the active source.
    #[arg(long)]
    pub(crate) transport: Option<String>,
}

#[derive(Debug, Args)]
pub struct EditSourcePatchArgs {
    /// Source object type: CLAS, INTF, PROG, INCL, FUNC, DDLS, TABL, STRU, BDEF, SRVD, DDLX, or DCLS.
    #[arg(long = "type")]
    pub(crate) object_type: String,
    /// ABAP repository object name.
    #[arg(long)]
    pub(crate) name: String,
    /// Which of a class's source streams to write. Classes only; defaults to
    /// the global class. Writing `testclasses` creates the include if the
    /// class has none yet.
    #[arg(long, value_enum)]
    pub(crate) include: Option<ClassIncludeArg>,
    /// Exact literal source text that must occur once. Repeat `--find` and
    /// `--replace` for several changes in one write: they pair up in order,
    /// each find is matched against the source as read, no two may overlap,
    /// and if any pair fails nothing is written.
    #[arg(long, required = true, allow_hyphen_values = true)]
    pub(crate) find: Vec<String>,
    /// Replacement source text, one for each `--find`.
    #[arg(long, required = true, allow_hyphen_values = true)]
    pub(crate) replace: Vec<String>,
    /// Only patch source matching this SHA-256 from a previous read or preview.
    #[arg(long)]
    pub(crate) expected_sha256: Option<String>,
    /// Parent CTS change request to associate with the write, for example AB1K900575.
    #[arg(long)]
    pub(crate) transport: Option<String>,
    /// Validate and preview the change without locking or writing the object.
    #[arg(long)]
    pub(crate) dry_run: bool,
    /// Activate the object once the write lands, as `edit activate` would. If
    /// activation fails, the write stays saved inactive.
    #[arg(long, conflicts_with = "dry_run")]
    pub(crate) activate: bool,
    /// Patch another user's unactivated edit anyway.
    ///
    /// The patch lands on their staged version and makes it yours, so your
    /// next activation publishes their change. Without this, such a patch is
    /// refused and names who staged it.
    #[arg(long)]
    pub(crate) force: bool,
}

#[derive(Debug, Args)]
pub struct EditSourceSetArgs {
    /// Source object type: CLAS, INTF, PROG, INCL, FUNC, DDLS, TABL, STRU, BDEF, SRVD, DDLX, or DCLS.
    #[arg(long = "type")]
    pub(crate) object_type: String,
    /// ABAP repository object name.
    #[arg(long)]
    pub(crate) name: String,
    /// Which of a class's source streams to write. Classes only; defaults to
    /// the global class. Writing `testclasses` creates the include if the
    /// class has none yet.
    #[arg(long, value_enum)]
    pub(crate) include: Option<ClassIncludeArg>,
    /// Read complete UTF-8 replacement source from this file, or - for stdin.
    #[arg(long, value_name = "PATH", allow_hyphen_values = true)]
    pub(crate) source_file: String,
    /// Only replace source matching this SHA-256 from a previous read or preview.
    #[arg(long)]
    pub(crate) expected_sha256: Option<String>,
    /// Parent CTS change request to associate with the write, for example AB1K900575.
    #[arg(long)]
    pub(crate) transport: Option<String>,
    /// Validate and preview the complete replacement without locking or writing.
    #[arg(long)]
    pub(crate) dry_run: bool,
    /// Activate the object once the write lands, as `edit activate` would. If
    /// activation fails, the write stays saved inactive.
    #[arg(long, conflicts_with = "dry_run")]
    pub(crate) activate: bool,
    /// Replace another user's unactivated edit anyway.
    ///
    /// A whole-source write replaces the inactive version outright, so it
    /// destroys work somebody else has staged there. Without this, such a write
    /// is refused and names who staged it.
    #[arg(long)]
    pub(crate) force: bool,
}

#[derive(Debug, Args)]
pub struct EditXmlSetArgs {
    /// Metadata object type: DTEL, DOMA, TTYP, MSAG or SRVB.
    #[arg(long = "type")]
    pub(crate) object_type: String,
    /// ABAP repository object name.
    #[arg(long)]
    pub(crate) name: String,
    /// Read the complete replacement XML from this file, or - for stdin.
    #[arg(long, value_name = "PATH", allow_hyphen_values = true)]
    pub(crate) xml_file: String,
    /// Parent CTS change request to associate with the write.
    #[arg(long)]
    pub(crate) transport: Option<String>,
    /// Activate the object once the write lands, as `edit activate` would. If
    /// activation fails, the write stays saved inactive.
    #[arg(long)]
    pub(crate) activate: bool,
    /// Refuse the write unless the stored document still has this SHA-256.
    ///
    /// Take it from `fractal object xml`, which reports the hash of what it
    /// read. SAP does not keep retrievable version content for these objects,
    /// so an overwrite based on a stale read is unrecoverable.
    #[arg(long)]
    pub(crate) expected_sha256: Option<String>,
    /// Replace another user's unactivated edit anyway.
    ///
    /// A whole-document write replaces the inactive version outright, so it
    /// destroys work somebody else has staged there. Without this, such a write
    /// is refused and names who staged it.
    #[arg(long)]
    pub(crate) force: bool,
}

#[derive(Debug, Args)]
pub struct TableDataArgs {
    /// DDIC table or view name.
    pub(crate) name: String,
    /// Comma-separated fields to select. Omit to select every field.
    #[arg(long)]
    pub(crate) fields: Option<String>,
    /// `OpenSQL` WHERE fragment.
    #[arg(long = "where")]
    pub(crate) where_clause: Option<String>,
    /// Number of matching rows to skip locally. Every row before the page is
    /// still read, so a page can end at row 100,000 at most.
    #[arg(long, default_value_t = 0)]
    pub(crate) offset: usize,
    /// Maximum number of rows to return, at most 5,000.
    #[arg(long, default_value_t = 100)]
    pub(crate) limit: usize,
    /// Add each column's data element, DDIC type and key flag to the output.
    /// Costs one extra read, and applies to JSON output only.
    #[arg(long)]
    pub(crate) types: bool,
    /// Print only the rows, tab-separated under one header line. A tab, line
    /// break or backslash in a cell is escaped. Errors and notes go to stderr.
    /// Takes precedence over --output.
    #[arg(long, default_value_t = false)]
    pub(crate) raw: bool,
}

#[derive(Debug, Args)]
pub struct TableMetadataArgs {
    /// DDIC table name.
    pub(crate) name: String,
    /// Run an accurate, potentially expensive `COUNT(*)` query.
    #[arg(long)]
    pub(crate) count: bool,
}

#[derive(Debug, Args)]
pub struct QueryArgs {
    /// Complete `OpenSQL` SELECT statement. Use `-` to read it from standard input.
    #[arg(allow_hyphen_values = true)]
    pub(crate) query: String,
    /// Number of matching rows to skip locally. Every row before the page is
    /// still read, so a page can end at row 100,000 at most.
    #[arg(long, default_value_t = 0)]
    pub(crate) offset: usize,
    /// Maximum number of rows to return, at most 5,000.
    #[arg(long, default_value_t = 100)]
    pub(crate) limit: usize,
    /// Print only the rows, tab-separated under one header line. A tab, line
    /// break or backslash in a cell is escaped. Errors and notes go to stderr.
    /// Takes precedence over --output.
    #[arg(long, default_value_t = false)]
    pub(crate) raw: bool,
}

#[derive(Debug, Args)]
pub struct PackageTreeArgs {
    /// ABAP package name.
    pub(crate) name: String,
    /// Inspect only this package instead of recursively walking subpackages.
    #[arg(long)]
    pub(crate) no_recursive: bool,
}

#[derive(Debug, Args)]
pub struct PackageItemsArgs {
    /// ABAP package name.
    pub(crate) name: String,
    /// Include objects from subpackages.
    #[arg(long)]
    pub(crate) recursive: bool,
    /// Restrict results to one type: CLAS or PROG, or SAP's subtype such as
    /// TTYP/DA.
    #[arg(long = "type")]
    pub(crate) object_type: Option<String>,
    /// Case-insensitive substring match against object names.
    #[arg(long)]
    pub(crate) name_substring: Option<String>,
    /// Number of matching items to skip.
    #[arg(long, default_value_t = 0)]
    pub(crate) offset: usize,
    /// Maximum number of items to return.
    #[arg(long, default_value_t = 100)]
    pub(crate) limit: usize,
}

#[derive(Debug, Args)]
pub struct NameArgs {
    /// ABAP package name.
    pub(crate) name: String,
}

#[derive(Debug, Args)]
pub struct SearchArgs {
    /// Name substring or SAP-style pattern.
    pub(crate) query: String,
    /// Restrict results to one type, such as CLAS or PROG.
    #[arg(long = "type")]
    pub(crate) object_type: Option<String>,
    /// Restrict results to matching package/name globs. Repeat for multiple patterns.
    #[arg(long = "package-pattern")]
    pub(crate) package_patterns: Vec<String>,
    /// Number of matching results to skip.
    #[arg(long, default_value_t = 0)]
    pub(crate) offset: usize,
    /// Maximum number of results to return.
    #[arg(long, default_value_t = 100)]
    pub(crate) limit: usize,
}

#[derive(Debug, Args)]
pub struct SourceArgs {
    /// The object: its ADT URI, TYPE:NAME such as `CLAS:ZCL_X`, or its name. A
    /// class include's own URI (`…/includes/<name>`) is also accepted.
    #[arg(value_name = "OBJECT")]
    pub(crate) uri: String,
    /// Which of a class's source streams to read. Classes only; defaults to
    /// the global class.
    #[arg(long, value_enum)]
    pub(crate) include: Option<ClassIncludeArg>,
    /// Stored version to read. ABAP source carries no marker saying which
    /// version it is, so ask for the one you mean.
    #[arg(long, value_enum, default_value = "active")]
    pub(crate) version: VersionArg,
    /// Byte offset to start returning from.
    #[arg(long, default_value_t = 0)]
    pub(crate) offset: usize,
    /// Maximum bytes to return. Omit to return the complete source.
    #[arg(long)]
    pub(crate) limit: Option<usize>,
    /// Read only this method's implementation, numbered with the lines of the
    /// source it is in. `NAME`, `IF_X~NAME` for an interface method, or
    /// `LCL_Y=>NAME` for a local class's. Classes only.
    #[arg(long, conflicts_with_all = ["include", "offset", "limit"])]
    pub(crate) method: Option<String>,
    /// Print only the source, ready to redirect into a file. Errors and
    /// notes go to stderr. Takes precedence over --output.
    #[arg(long, default_value_t = false, conflicts_with_all = ["offset", "limit"])]
    pub(crate) raw: bool,
}

#[derive(Debug, Args)]
pub struct VersionsArgs {
    /// The object: its ADT URI, TYPE:NAME such as `CLAS:ZCL_X`, or its name.
    #[arg(value_name = "OBJECT")]
    pub(crate) uri: String,
    /// Which of a class's source streams; each has its own history.
    /// Defaults to the global class.
    #[arg(long, value_enum)]
    pub(crate) include: Option<ClassIncludeArg>,
}

#[derive(Debug, Args)]
pub struct VersionArgs {
    /// The object: its ADT URI, TYPE:NAME such as `CLAS:ZCL_X`, or its name.
    #[arg(value_name = "OBJECT")]
    pub(crate) uri: String,
    /// A version number from `object versions`, or `active` or `inactive`.
    pub(crate) version: String,
    /// Compare it with this version instead of printing it: a number,
    /// `active` or `inactive`.
    #[arg(long)]
    pub(crate) diff: Option<String>,
    /// Which of a class's source streams. Defaults to the global class.
    #[arg(long, value_enum)]
    pub(crate) include: Option<ClassIncludeArg>,
}

#[derive(Debug, Args)]
pub struct OutlineArgs {
    /// The class, interface or function group: its ADT URI, TYPE:NAME, or
    /// its name. A group lists its function modules and includes.
    #[arg(value_name = "OBJECT")]
    pub(crate) uri: String,
    /// Stored version to outline.
    #[arg(long, value_enum, default_value = "active")]
    pub(crate) version: VersionArg,
}

#[derive(Debug, Args)]
pub struct DefinitionArgs {
    /// The object whose source holds the name: its ADT URI, TYPE:NAME, or
    /// its name.
    #[arg(value_name = "OBJECT")]
    pub(crate) uri: String,
    /// Line the name is on, counted from 1.
    #[arg(long)]
    pub(crate) line: u32,
    /// The name to look up, as written on the line. Found as a whole word,
    /// ignoring case.
    #[arg(long, required_unless_present = "column", conflicts_with = "column")]
    pub(crate) symbol: Option<String>,
    /// Which match of --symbol on the line, when it appears more than once.
    #[arg(long, default_value_t = 1, requires = "symbol")]
    pub(crate) occurrence: usize,
    /// Column of the name instead of --symbol, counted from 1.
    #[arg(long)]
    pub(crate) column: Option<u32>,
    /// Which of a class's source streams the line is in. Defaults to the
    /// global class.
    #[arg(long, value_enum)]
    pub(crate) include: Option<ClassIncludeArg>,
    /// Go to the implementation, such as a method's METHOD line, instead of
    /// the declaration.
    #[arg(long, default_value_t = false)]
    pub(crate) implementation: bool,
    /// Which stored version the line refers to. SAP looks the name up in that
    /// text, so it should be the one you are reading.
    #[arg(long, value_enum, default_value = "inactive")]
    pub(crate) version: VersionArg,
}

#[derive(Debug, Args)]
pub struct XmlArgs {
    /// The object: its ADT URI, TYPE:NAME such as `CLAS:ZCL_X`, or its name.
    #[arg(value_name = "OBJECT")]
    pub(crate) uri: String,
    /// Stored version to read. Pass `inactive` when reading a document in order
    /// to edit it: that is the version `edit set-xml` compares its
    /// --expected-sha256 against, so the two agree.
    #[arg(long, value_enum, default_value = "active")]
    pub(crate) version: VersionArg,
    /// Byte offset to start returning from.
    #[arg(long, default_value_t = 0)]
    pub(crate) offset: usize,
    /// Maximum bytes to return. Omit to return the complete XML.
    #[arg(long)]
    pub(crate) limit: Option<usize>,
    /// Print only the XML, ready to redirect into a file. Errors and
    /// notes go to stderr. Takes precedence over --output.
    #[arg(long, default_value_t = false, conflicts_with_all = ["offset", "limit"])]
    pub(crate) raw: bool,
}

#[derive(Debug, Args)]
pub struct CompareArgs {
    /// The objects: each an ADT URI, TYPE:NAME, or name.
    #[arg(required = true, value_name = "OBJECT")]
    pub(crate) objects: Vec<String>,
    /// The profile of the other system.
    #[arg(long, value_name = "PROFILE")]
    pub(crate) with: String,
    /// Stored version to compare, on both systems.
    #[arg(long, value_enum, default_value = "active")]
    pub(crate) version: VersionArg,
}

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("scope").required(true).args(["objects", "package"])))]
pub struct GrepArgs {
    /// The text to find. Several match any of them.
    #[arg(required = true)]
    pub(crate) terms: Vec<String>,
    /// An object to search: its ADT URI, TYPE:NAME, or name. Repeat for several.
    #[arg(long = "object", value_name = "OBJECT")]
    pub(crate) objects: Vec<String>,
    /// Search every object in this package and its subpackages.
    #[arg(long, conflicts_with = "objects")]
    pub(crate) package: Option<String>,
    /// Treat each text as a regex (Rust syntax).
    #[arg(long)]
    pub(crate) regex: bool,
    /// Match case exactly.
    #[arg(long)]
    pub(crate) case_sensitive: bool,
    /// Stored version to search.
    #[arg(long, value_enum, default_value = "active")]
    pub(crate) version: VersionArg,
    /// Lines to show before and after each match.
    #[arg(long, default_value_t = 0)]
    pub(crate) context: usize,
    /// Report at most this many matches; the count still covers them all.
    #[arg(long, default_value_t = 500)]
    pub(crate) max_matches: usize,
}

#[derive(Debug, Args)]
pub struct UsagesArgs {
    /// The object: its ADT URI, TYPE:NAME such as `CLAS:ZCL_X`, or its name.
    #[arg(value_name = "OBJECT")]
    pub(crate) uri: String,
    /// Only include direct usage hits; omit hierarchy/context rows (containing
    /// object, method, package) that SAP also reports.
    #[arg(long)]
    pub(crate) direct_results: bool,
}

#[derive(Debug, Args)]
pub struct UriArgs {
    /// The object: its ADT URI, TYPE:NAME such as `CLAS:ZCL_X`, or its name.
    #[arg(value_name = "OBJECT")]
    pub(crate) uri: String,
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::{Cli, Command, EditCommand, ObjectCommand, SystemCommand, TableCommand};
    use fractal::suggested_command::{self, writes};

    /// Every command an error can offer as a remedy must actually parse as a
    /// `fractal` invocation. Without this, renaming a flag or a subcommand in
    /// this file would silently start handing callers instructions that do not
    /// run, and nothing would fail to compile.
    #[test]
    fn every_suggested_command_parses_as_a_cli_invocation() {
        let commands = [
            suggested_command::system_test(),
            suggested_command::edit_read("CLAS", "ZCL_SAMPLE", None, "inactive"),
            suggested_command::edit_read("CLAS", "/ACME/EXAMPLE", None, "active"),
            suggested_command::edit_check("PROG", "ZSAMPLE", "inactive"),
            suggested_command::object_kinds(),
            suggested_command::object_search("INTF", "ZIF_SAMPLE"),
            suggested_command::object_search_any("ZIF_SAMPLE"),
            suggested_command::object_xml("/sap/bc/adt/ddic/domains/zdomain"),
            suggested_command::table_metadata("ZDEMO_EVENT_LOG"),
            suggested_command::edit_read("CLAS", "ZCL_SAMPLE", Some("implementations"), "inactive"),
            suggested_command::object_source_include(
                "/sap/bc/adt/oo/classes/zcl_sample",
                "implementations",
                "inactive",
            ),
            suggested_command::binding_show("ZSAMPLE_UI_O4"),
            suggested_command::package_items("ZSAMPLE_PKG"),
            suggested_command::dump_show_latest(),
            suggested_command::transport_list(),
            suggested_command::transport_show("A4HK900101"),
            suggested_command::self_check(),
            suggested_command::dump_list(),
            suggested_command::dump_list_all_users(),
            suggested_command::dump_show("DUMP1"),
            suggested_command::table_data("ZDEMO_EVENT_LOG"),
            suggested_command::object_show("ZDEMO_EVENT_LOG"),
            writes::edit_create("PROG", "ZSAMPLE", None, None, true),
            writes::edit_set("PROG", "ZSAMPLE", None),
            writes::edit_set_xml("DTEL", "ZSAMPLE_DE", "sample.xml"),
            writes::edit_activate("PROG", "ZSAMPLE"),
            writes::table_write(
                "set",
                "ZDEMO_EVENT_LOG",
                &["ID=1".to_owned()],
                &["TEXT=x".to_owned()],
            ),
            writes::binding_publish("ZSAMPLE_UI_O4"),
            writes::binding_unpublish("ZSAMPLE_UI_O4"),
            writes::auth_grant_package(),
            writes::auth_allow_temporary_package(),
        ];

        for command in commands {
            assert!(
                Cli::try_parse_from(command.split(' ')).is_ok(),
                "suggested command does not parse: {command}"
            );
        }
    }

    #[test]
    fn grep_terms_stop_at_the_first_flag_wherever_it_is() {
        for command in [
            "fractal object grep a b --object X --object Y",
            "fractal object grep --object X a b --object Y",
            "fractal object grep --object X --object Y -- a b",
        ] {
            let cli = Cli::try_parse_from(command.split(' ')).unwrap();
            let Command::Object {
                command: ObjectCommand::Grep(args),
            } = cli.command
            else {
                panic!("expected object grep");
            };
            assert_eq!(args.terms, ["a", "b"], "{command}");
            assert_eq!(args.objects, ["X", "Y"], "{command}");
        }
    }

    #[test]
    fn suggested_commands_bind_their_arguments_to_the_intended_flags() {
        // Parsing is not enough: a renamed flag could still parse while
        // carrying the value into the wrong field.
        let cli = Cli::try_parse_from(
            suggested_command::edit_read("CLAS", "ZCL_SAMPLE", None, "inactive").split(' '),
        )
        .unwrap();
        let Command::Edit {
            command: EditCommand::Read(args),
        } = cli.command
        else {
            panic!("expected edit read");
        };
        assert_eq!(args.object_type, "CLAS");
        assert_eq!(args.name, "ZCL_SAMPLE");
        assert_eq!(args.version, super::VersionArg::Inactive);

        let cli =
            Cli::try_parse_from(suggested_command::object_search("INTF", "ZIF_SAMPLE").split(' '))
                .unwrap();
        let Command::Object {
            command: ObjectCommand::Search(args),
        } = cli.command
        else {
            panic!("expected object search");
        };
        assert_eq!(args.query, "ZIF_SAMPLE");
        assert_eq!(args.object_type.as_deref(), Some("INTF"));

        let cli =
            Cli::try_parse_from(suggested_command::table_metadata("ZDEMO").split(' ')).unwrap();
        let Command::Table {
            command: TableCommand::Metadata(args),
        } = cli.command
        else {
            panic!("expected table metadata");
        };
        assert_eq!(args.name, "ZDEMO");

        let cli = Cli::try_parse_from(suggested_command::system_test().split(' ')).unwrap();
        assert!(matches!(
            cli.command,
            Command::System {
                command: SystemCommand::Test
            }
        ));
    }
}
