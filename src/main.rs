// First, so its `out!` and `outln!` are in scope in every module after it.
#[macro_use]
mod output;

mod cli;
mod commands;
mod reported;

use clap::Parser;
use cli::{
    AuthCommand, BindingCommand, Cli, Command, DumpCommand, EditCommand, GuardCommand,
    InternalCommand, JournalCommand, MessageCommand, ObjectCommand, PackageCommand, RoleCommand,
    SelfCommand, SystemCommand, TableCommand, TextCommand, TransportCommand, UserCommand,
};
use commands::auth::{
    auth_list, auth_login, auth_password, auth_remove, auth_set, print_auth_list, print_auth_login,
    print_auth_password, print_auth_remove, print_auth_set,
};
use commands::dump::{dump_list, dump_show, print_dump_list, print_dump_show};
use commands::edit_activate::{edit_object_activate, print_edit_object_activate};
use commands::edit_check::{edit_source_check, print_edit_source_check};
use commands::edit_create::{edit_object_create, print_edit_object_create};
use commands::edit_discard::{edit_source_discard, print_edit_source_discard};
use commands::edit_inactive::{edit_inactive, print_edit_inactive};
use commands::edit_patch::{edit_source_patch, print_edit_source_patch};
use commands::edit_read::{edit_source_read, print_edit_source_read};
use commands::edit_set::{edit_source_set, print_edit_source_set};
use commands::edit_set_xml::{edit_xml_set, print_edit_xml_set};
use commands::guard::{guard_install, print_guard_install};
use commands::guard_hook::guard_hook;
use commands::internal::{class_run, print_class_run};
use commands::journal::{
    journal_clear, journal_list, journal_show, print_journal_clear, print_journal_list,
    print_journal_show,
};
use commands::message::{message_list, message_set, print_message_list, print_message_set};
use commands::object::{
    object_info, object_kinds, object_search, object_source, object_usages, object_xml,
    print_object_info, print_object_kinds, print_object_search, print_object_source,
    print_object_usages, print_object_xml,
};
use commands::object_delete::{object_delete, print_object_delete};
use commands::object_show::{object_show, print_object_show};
use commands::package::{package_items, package_tree, print_package_items, print_package_tree};
use commands::query::{print_query, query};
use commands::role::{
    print_role_find, print_role_show, print_user_show, role_find, role_show, user_show,
};
use commands::self_update::{print_self_check, print_self_update, self_check, self_update};
use commands::system::{print_system_list, print_system_test, system_list, system_test};
use commands::table::{print_table_data, print_table_metadata, table_data, table_metadata};
use commands::table_write::{print_table_set, table_set};
use commands::transport::{
    print_transport_create, print_transport_list, print_transport_show, transport_create,
    transport_find, transport_list, transport_show,
};
use commands::undo::{object_undo, print_object_undo};
use fractal::journal::entry::RowOperation;
use fractal::sap::repository_kind::RepositoryKind;
use fractal::sap::service_binding::PublishOperation;
use output::{OutputFormat, default_output_format, run_and_print_with, run_and_print_with_async};
use reported::Reported;

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let output = cli.output.unwrap_or_else(default_output_format);
    let exit_code = tokio::select! {
        exit_code = run(&cli, output) => exit_code,
        _ = tokio::signal::ctrl_c() => {
            eprintln!("interrupted; logging off the SAP session to release its locks");
            130
        }
    };
    fractal::sap::client::end_open_sessions().await;
    if exit_code != 0 {
        std::process::exit(exit_code);
    }
}

// A flat dispatch table: one arm per command, each forwarding to its handler.
// Splitting it into per-family functions would add a layer of indirection
// without making any arm easier to read, and `run` is deliberately nothing but
// this table.
#[allow(clippy::too_many_lines)]
async fn run(cli: &Cli, output: OutputFormat) -> i32 {
    match &cli.command {
        Command::Auth {
            command: AuthCommand::Login(args),
        } => run_and_print_with(|| auth_login(args), print_auth_login, output),
        Command::Auth {
            command: AuthCommand::List,
        } => run_and_print_with(auth_list, print_auth_list, output),
        Command::Auth {
            command: AuthCommand::Set(args),
        } => run_and_print_with(
            || auth_set(cli.profile.as_deref(), args),
            print_auth_set,
            output,
        ),
        Command::Auth {
            command: AuthCommand::Password(args),
        } => run_and_print_with(
            || auth_password(cli.profile.as_deref(), args),
            print_auth_password,
            output,
        ),
        Command::Auth {
            command: AuthCommand::Remove(args),
        } => run_and_print_with(|| auth_remove(args), print_auth_remove, output),
        Command::System {
            command: SystemCommand::List,
        } => run_and_print_with(system_list, print_system_list, output),
        Command::System {
            command: SystemCommand::Test,
        } => {
            run_and_print_with_async(
                || system_test(cli.profile.as_deref()),
                print_system_test,
                output,
            )
            .await
        }
        Command::Object {
            command: ObjectCommand::Versions(args),
        } => {
            run_and_print_with_async(
                || commands::object_versions::object_versions(cli.profile.as_deref(), args),
                commands::object_versions::print_object_versions,
                output,
            )
            .await
        }
        Command::Object {
            command: ObjectCommand::Version(args),
        } => {
            run_and_print_with_async(
                || commands::object_versions::object_version(cli.profile.as_deref(), args),
                commands::object_versions::print_object_version,
                output,
            )
            .await
        }
        Command::Object {
            command: ObjectCommand::Compare(args),
        } => {
            run_and_print_with_async(
                || commands::object_compare::object_compare(cli.profile.as_deref(), args),
                commands::object_compare::print_object_compare,
                output,
            )
            .await
        }
        Command::Object {
            command: ObjectCommand::Grep(args),
        } => {
            run_and_print_with_async(
                || commands::object_grep::object_grep(cli.profile.as_deref(), args),
                commands::object_grep::print_object_grep,
                output,
            )
            .await
        }
        Command::Object {
            command: ObjectCommand::Outline(args),
        } => {
            run_and_print_with_async(
                || commands::object_outline::object_outline(cli.profile.as_deref(), args),
                commands::object_outline::print_object_outline,
                output,
            )
            .await
        }
        Command::Object {
            command: ObjectCommand::Definition(args),
        } => {
            run_and_print_with_async(
                || commands::object_outline::object_definition(cli.profile.as_deref(), args),
                commands::object_outline::print_object_definition,
                output,
            )
            .await
        }
        Command::Object {
            command: ObjectCommand::Show(args),
        } => {
            run_and_print_with_async(
                || object_show(cli.profile.as_deref(), args),
                print_object_show,
                output,
            )
            .await
        }
        Command::Object {
            command: ObjectCommand::Search(args),
        } => {
            run_and_print_with_async(
                || object_search(cli.profile.as_deref(), args),
                print_object_search,
                output,
            )
            .await
        }
        Command::Object {
            command: ObjectCommand::Source(args),
        } => {
            run_and_print_with_async(
                || object_source(cli.profile.as_deref(), args),
                print_object_source,
                output.or_raw(args.raw),
            )
            .await
        }
        Command::Object {
            command: ObjectCommand::Xml(args),
        } => {
            run_and_print_with_async(
                || object_xml(cli.profile.as_deref(), args),
                print_object_xml,
                output.or_raw(args.raw),
            )
            .await
        }
        Command::Object {
            command: ObjectCommand::Info(args),
        } => {
            run_and_print_with_async(
                || object_info(cli.profile.as_deref(), args),
                print_object_info,
                output,
            )
            .await
        }
        Command::Object {
            command: ObjectCommand::Usages(args),
        } => {
            run_and_print_with_async(
                || object_usages(cli.profile.as_deref(), args),
                print_object_usages,
                output,
            )
            .await
        }
        Command::Object {
            command: ObjectCommand::Kinds,
        } => run_and_print_with(object_kinds, print_object_kinds, output),
        Command::Package {
            command: PackageCommand::Tree(args),
        } => {
            run_and_print_with_async(
                || package_tree(cli.profile.as_deref(), args),
                print_package_tree,
                output,
            )
            .await
        }
        Command::Package {
            command: PackageCommand::Create(args),
        } => {
            run_and_print_with_async(
                || commands::package_lifecycle::package_create(cli.profile.as_deref(), args),
                commands::package_lifecycle::print_package_create,
                output,
            )
            .await
        }
        Command::Package {
            command: PackageCommand::Items(args),
        } => {
            run_and_print_with_async(
                || package_items(cli.profile.as_deref(), args),
                print_package_items,
                output,
            )
            .await
        }
        Command::Table {
            command: TableCommand::Data(args),
        } => {
            run_and_print_with_async(
                || table_data(cli.profile.as_deref(), args, output.or_raw(args.raw)),
                print_table_data,
                output.or_raw(args.raw),
            )
            .await
        }
        Command::Table {
            command: TableCommand::Metadata(args),
        } => {
            run_and_print_with_async(
                || table_metadata(cli.profile.as_deref(), args),
                print_table_metadata,
                output,
            )
            .await
        }
        Command::Internal {
            command: InternalCommand::ClassRun(args),
        } => {
            run_and_print_with_async(
                || class_run(cli.profile.as_deref(), args),
                print_class_run,
                output,
            )
            .await
        }
        Command::Table {
            command: TableCommand::Set(args),
        } => {
            run_and_print_with_async(
                || table_set(cli.profile.as_deref(), args, RowOperation::Update),
                print_table_set,
                output,
            )
            .await
        }
        Command::Table {
            command: TableCommand::Insert(args),
        } => {
            run_and_print_with_async(
                || table_set(cli.profile.as_deref(), args, RowOperation::Insert),
                print_table_set,
                output,
            )
            .await
        }
        Command::Table {
            command: TableCommand::Remove(args),
        } => {
            run_and_print_with_async(
                || table_set(cli.profile.as_deref(), args, RowOperation::Delete),
                print_table_set,
                output,
            )
            .await
        }
        Command::Run(args) => {
            run_and_print_with_async(
                || commands::run::run(cli.profile.as_deref(), args),
                commands::run::print_run,
                output,
            )
            .await
        }
        Command::Docs(args) => {
            run_and_print_with_async(
                || commands::docs::docs(cli.profile.as_deref(), args),
                commands::docs::print_docs,
                output,
            )
            .await
        }
        Command::Guide => {
            out!("{}", commands::guide::guide());
            0
        }
        Command::Query(args) => {
            run_and_print_with_async(
                || query(cli.profile.as_deref(), args),
                print_query,
                output.or_raw(args.raw),
            )
            .await
        }
        Command::Role {
            command: RoleCommand::Show(args),
        } => {
            run_and_print_with_async(
                || role_show(cli.profile.as_deref(), args),
                print_role_show,
                output,
            )
            .await
        }
        Command::Role {
            command: RoleCommand::Find(args),
        } => {
            run_and_print_with_async(
                || role_find(cli.profile.as_deref(), args),
                print_role_find,
                output,
            )
            .await
        }
        Command::User {
            command: UserCommand::Show(args),
        } => {
            run_and_print_with_async(
                || user_show(cli.profile.as_deref(), args),
                print_user_show,
                output,
            )
            .await
        }
        Command::Transport {
            command: TransportCommand::Show(args),
        } => {
            run_and_print_with_async(
                || transport_show(cli.profile.as_deref(), args),
                print_transport_show,
                output,
            )
            .await
        }
        Command::Transport {
            command: TransportCommand::Create(args),
        } => {
            run_and_print_with_async(
                || transport_create(cli.profile.as_deref(), args),
                print_transport_create,
                output,
            )
            .await
        }
        Command::Transport {
            command: TransportCommand::Find(args),
        } => {
            run_and_print_with_async(
                || transport_find(cli.profile.as_deref(), args),
                print_transport_list,
                output,
            )
            .await
        }
        Command::Transport {
            command: TransportCommand::List(args),
        } => {
            run_and_print_with_async(
                || transport_list(cli.profile.as_deref(), args),
                print_transport_list,
                output,
            )
            .await
        }
        Command::Binding {
            command: BindingCommand::Show(args),
        } => {
            run_and_print_with_async(
                || commands::binding::binding_show(cli.profile.as_deref(), args),
                commands::binding::print_binding_show,
                output,
            )
            .await
        }
        Command::Binding {
            command: BindingCommand::Get(args),
        } => {
            run_and_print_with_async(
                || commands::binding::binding_get(cli.profile.as_deref(), args),
                commands::binding::print_binding_get,
                output,
            )
            .await
        }
        Command::Binding {
            command: BindingCommand::Call(args),
        } => {
            run_and_print_with_async(
                || commands::binding::binding_call(cli.profile.as_deref(), args),
                commands::binding::print_binding_call,
                output,
            )
            .await
        }
        Command::Binding {
            command: BindingCommand::Publish(args),
        } => {
            run_and_print_with_async(
                || {
                    commands::binding::binding_publish(
                        cli.profile.as_deref(),
                        args,
                        PublishOperation::Publish,
                    )
                },
                commands::binding::print_binding_publish,
                output,
            )
            .await
        }
        Command::Binding {
            command: BindingCommand::Unpublish(args),
        } => {
            run_and_print_with_async(
                || {
                    commands::binding::binding_publish(
                        cli.profile.as_deref(),
                        args,
                        PublishOperation::Unpublish,
                    )
                },
                commands::binding::print_binding_publish,
                output,
            )
            .await
        }
        Command::Atc(args) => {
            output::run_and_print_with_exit_async(
                || commands::atc::atc(cli.profile.as_deref(), args),
                commands::atc::print_atc,
                commands::atc::exit_code,
                output,
            )
            .await
        }
        Command::Test(args) => {
            output::run_and_print_with_exit_async(
                || commands::unit_test::unit_test(cli.profile.as_deref(), args),
                commands::unit_test::print_unit_test,
                commands::unit_test::exit_code,
                output,
            )
            .await
        }
        Command::Undo(args) => {
            run_and_print_with_async(
                || object_undo(cli.profile.as_deref(), args),
                print_object_undo,
                output,
            )
            .await
        }
        Command::SelfManage {
            command: SelfCommand::Check,
        } => run_and_print_with_async(self_check, print_self_check, output).await,
        Command::SelfManage {
            command: SelfCommand::Update(args),
        } => run_and_print_with_async(|| self_update(args), print_self_update, output).await,
        Command::Message {
            command: MessageCommand::List(args),
        } => {
            run_and_print_with_async(
                || message_list(cli.profile.as_deref(), args),
                print_message_list,
                output,
            )
            .await
        }
        Command::Message {
            command: MessageCommand::Set(args),
        } => {
            run_and_print_with_async(
                || message_set(cli.profile.as_deref(), args),
                print_message_set,
                output,
            )
            .await
        }
        Command::Text {
            command: TextCommand::List(args),
        } => {
            run_and_print_with_async(
                || commands::text::text_list(cli.profile.as_deref(), args),
                commands::text::print_text_list,
                output,
            )
            .await
        }
        Command::Text {
            command: TextCommand::Set(args),
        } => {
            run_and_print_with_async(
                || commands::text::text_set(cli.profile.as_deref(), args),
                commands::text::print_text_set,
                output,
            )
            .await
        }
        Command::Dump {
            command: DumpCommand::List(args),
        } => {
            run_and_print_with_async(
                || dump_list(cli.profile.as_deref(), args),
                print_dump_list,
                output,
            )
            .await
        }
        Command::Dump {
            command: DumpCommand::Show(args),
        } => {
            run_and_print_with_async(
                || dump_show(cli.profile.as_deref(), args),
                print_dump_show,
                output,
            )
            .await
        }
        Command::Edit {
            command: EditCommand::Create(args),
        } => {
            run_and_print_with_async(
                || edit_object_create(cli.profile.as_deref(), args),
                print_edit_object_create,
                output,
            )
            .await
        }
        Command::Journal {
            command: JournalCommand::List(args),
        } => run_and_print_with(
            || journal_list(cli.profile.as_deref(), args),
            print_journal_list,
            output,
        ),
        Command::Journal {
            command: JournalCommand::Show(args),
        } => run_and_print_with(
            || journal_show(cli.profile.as_deref(), args),
            print_journal_show,
            output,
        ),
        Command::Journal {
            command: JournalCommand::Clear(args),
        } => run_and_print_with(
            || journal_clear(cli.profile.as_deref(), args),
            print_journal_clear,
            output,
        ),
        Command::Guard {
            command: GuardCommand::Install(args),
        } => run_and_print_with(|| guard_install(args), print_guard_install, output),
        Command::Guard {
            command: GuardCommand::Hook(args),
        } => run_and_print_with(
            || {
                guard_hook(args);
                Ok::<_, Reported>(())
            },
            |(), _| {},
            output,
        ),
        Command::Delete(args)
            if RepositoryKind::parse(&args.object_type)
                .is_ok_and(|kind| kind == RepositoryKind::Devc) =>
        {
            run_and_print_with_async(
                || commands::package_lifecycle::package_delete(cli.profile.as_deref(), args),
                commands::package_lifecycle::print_package_delete,
                output,
            )
            .await
        }
        Command::Delete(args) => {
            run_and_print_with_async(
                || object_delete(cli.profile.as_deref(), args),
                print_object_delete,
                output,
            )
            .await
        }
        Command::Edit {
            command: EditCommand::Read(args),
        } => {
            run_and_print_with_async(
                || edit_source_read(cli.profile.as_deref(), args),
                print_edit_source_read,
                output.or_raw(args.raw),
            )
            .await
        }
        Command::Edit {
            command: EditCommand::Patch(args),
        } => {
            run_and_print_with_async(
                || edit_source_patch(cli.profile.as_deref(), args),
                print_edit_source_patch,
                output,
            )
            .await
        }
        Command::Edit {
            command: EditCommand::Set(args),
        } => {
            run_and_print_with_async(
                || edit_source_set(cli.profile.as_deref(), args),
                print_edit_source_set,
                output,
            )
            .await
        }
        Command::Edit {
            command: EditCommand::SetXml(args),
        } => {
            run_and_print_with_async(
                || edit_xml_set(cli.profile.as_deref(), args),
                print_edit_xml_set,
                output,
            )
            .await
        }
        Command::Edit {
            command: EditCommand::Inactive,
        } => {
            run_and_print_with_async(
                || edit_inactive(cli.profile.as_deref()),
                print_edit_inactive,
                output,
            )
            .await
        }
        Command::Edit {
            command: EditCommand::Check(args),
        } => {
            run_and_print_with_async(
                || edit_source_check(cli.profile.as_deref(), args),
                print_edit_source_check,
                output,
            )
            .await
        }
        Command::Edit {
            command: EditCommand::Activate(args),
        } if args.objects.len() > 1 => {
            run_and_print_with_async(
                || commands::edit_activate::edit_group_activate(cli.profile.as_deref(), args),
                commands::edit_activate::print_group_activate,
                output,
            )
            .await
        }
        Command::Edit {
            command: EditCommand::Activate(args),
        } => {
            run_and_print_with_async(
                || edit_object_activate(cli.profile.as_deref(), args),
                print_edit_object_activate,
                output,
            )
            .await
        }
        Command::Edit {
            command: EditCommand::Discard(args),
        } => {
            run_and_print_with_async(
                || edit_source_discard(cli.profile.as_deref(), args),
                print_edit_source_discard,
                output,
            )
            .await
        }
    }
}
