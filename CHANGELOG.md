# Changelog

## Unreleased

### Added

- **Text elements can be read and set**: `fractal text list PROG:<name>` (also `FUGR:` and
  `CLAS:`) lists text symbols with their room for translations, selection texts and list headings,
  and `fractal text set` changes them with `--symbol 001=…`, `--selection P_TEST=…`, `--heading
  listHeader=…`, `--max-length` and `--remove`. Only the texts named change; the rest are written
  back as stored, under the pool's lock. A write activates the texts at once, because while they
  are staged SAP's syntax check of the program fails, and it is refused while another user has them
  staged. Lengths are checked first, including the 71 and 255 characters SAP would silently cut a
  list or column header to. Each write is journaled, and `fractal undo` puts the texts back.

### Fixed

- Creating or deleting a function group's include judged the activation of the group's main
  program by SAP's reply, which can say `activationExecuted="false"` after an activation that
  worked. It now checks that the main program has left the worklist.

## 0.21.0

### Added

- **Function modules and includes can be edited**: `edit read`, `set`, `patch`, `check`,
  `activate` and `discard` take `--type FUNC` and `--type INCL`, and `undo` reverses them. A
  module is found in its group by name. `INCL` is a new type for both a program's includes and a
  function group's (`LZSAMPLETOP`, `F01`, …); the namespace and package rules apply to a group's
  include through its group. Each module and include locks and activates on its own, so two people
  can work in one group.
- **Function groups, modules and includes can be created and deleted.** `edit create --type FUGR`
  creates a group, which SAP creates active. `--type FUNC --group <group>` creates a module in its
  group's package, and `--type INCL` creates a group's include with `--group` or a program's with
  `--package`. `fractal delete` takes all three. Creating or deleting a group's include also
  activates the group's main program, which lists its includes, and is refused while another user
  has that program staged. A group is deleted only once nothing but its generated TOP and UXX is
  left in it and TOP declares nothing, because SAP deletes a group with everything in it, other
  users' unactivated work included. A deleted module's restore recipe in `journal show` names its
  group.
- **`fractal object outline FUGR:<group>` lists a group's function modules and includes**, each
  named the way `object source FUNC:` or `INCL:` reads it.
- **`object grep` reads function groups and includes**: a group is searched as all its modules and
  includes, and a package search covers them, so it no longer reports them as unread.
- **`object compare` compares function modules and includes.**

### Changed

- `edit inactive` names a staged function module `FUNC:` and an include `INCL:`, as `edit activate
  --object` takes them, instead of by SAP's main type.

### Fixed

- `object definition` read the wrong source for a definition in a function group's include.
- `fractal delete` no longer counts an object's own container as a reference to it: a group's main
  program lists each of its includes, and SAP drops that line itself.

## 0.20.0

### Added

- **`fractal object grep` finds text in source**, in the objects you name (`--object`, repeated) or
  in a package and its subpackages (`--package`). Several texts match any of them; matching is
  literal and ignores case unless `--regex` or `--case-sensitive`. A class is searched in every
  include it has. Each match gives the line, the method, form, module, function or event block it
  is in, and whether the line is a comment; `--context N` adds lines around it. A package search
  reads four sources at a time and says `complete: false`, naming each object it did not read,
  when the package holds function groups, program includes, enhancements or other code Fractal
  does not search yet. Agents had looped `object source` into `grep` in about 230 calls.
- **`fractal object compare OBJECT... --with PROFILE`** compares objects on this profile's system
  with another's. Each is `identical`, `layout_only`, `different` with a unified diff, or `missing`
  on a named side; a class is compared include by include. Layout is blank lines, trailing
  whitespace and letter case outside string literals, which systems write differently for SAP's
  generated lines. Kinds without source compare their document without what each system stamps
  for itself (`changedAt`, `responsible` and the like). Two profiles on one system are refused.
  Agents had read the same object on two profiles and diffed it by hand about 25 times.
- **`fractal docs` reads the system's own ABAP keyword documentation as text**, matching its
  release. `fractal docs COMMIT ENTITIES` answers with the statement's page; a term without a page
  of its own (`fractal docs determination`) with the pages it appears in, each with the name
  `--page` reads it by. A page comes with its path and the pages it links to. It covers ABAP, RAP,
  BDL and CDS statements, not CDS annotations. Agents had guessed page names in loops of
  hand-written requests, or looked the topics up on the web, about 20 times.

## 0.19.0

### Added

- **`fractal run` runs ABAP you supply**, the body of a method with `out->write( )` to print, in
  your executor class, and returns what it printed. Off until a profile allows it
  (`auth set --allow-run true`). Every run says `--commit` or `--rollback`; a rollback is refused
  when the code commits on its own. An uncaught exception rolls the work back and is reported with
  what was printed before it, and a compile error with the line offset to your file. A committed
  run is journaled with its code and output, which `undo` refuses to reverse. The guard asks
  about every run and shows the person approving it the code. Agents had used unit tests as code
  runners and hand-built ADT sessions to run one-off data fixes.
- **`fractal binding call` writes through a published service**: POST, PUT, PATCH, MERGE or
  DELETE, with the body from `--body`, `--body-file` or stdin. Actions, draft steps and `$batch`
  are POSTs. Fractal fetches the CSRF token from the service, and a PUT, PATCH, MERGE or DELETE
  first reads the entity's ETag and sends it as `If-Match`, so a change made meanwhile refuses the
  write (`--if-match` overrides it). These writes go through the application, so no repository
  rule, journal, dry run or undo applies; the guard asks about every call and names the request.
  Agents had sent these by hand with `curl` and Python in about 35 calls.
- **`--as PROFILE` on `binding get` and `binding call`** sends the request as another saved
  profile's user on the same system, its password staying in the credential store. The service is
  still found with your own profile, so the other user needs no ADT access. Agents compared what
  test users may see through a script holding their passwords, in about 30 calls in December.

## 0.18.0

### Added

- **`edit patch` takes several `--find`/`--replace` pairs**, written in one locked write, all or
  nothing. Every find is matched against the source as read, so order does not matter, and two may
  not overlap; a failing pair is named in the error and nothing is written. Agents ran two to four
  patches on one object in one call, or patched it again straight after, about 25 times.
- **`test` gives each program its own verdict.** A run over several classes now lists every program
  under `programs`, with its own `green`, its counts, and its passes per test class; the readable
  output adds a line per program. Agents looped over classes one run at a time in about 100 calls to
  get this. `programs` replaces `passed_by_class`.
- **`--activate` on `edit set`, `edit patch` and `edit set-xml`** activates the object once the
  write lands, as `edit activate` would, journal included, and adds the activation to the answer.
  Agents chained a write to `edit activate` in about 240 calls. If the activation fails, the
  command fails with the activation's own code, and the error says the write is saved inactive,
  with its SHA-256 to build the fix on. It cannot be combined with `--dry-run`.
- **`fractal guide` prints every command on one page**, about 11 KB against 81 KB for the whole
  help tree: each command with its arguments and flags, and a short block of the conventions they
  share. It is generated from the installed CLI, so it always matches it. Agents read about 1.2 MB of
  help in the usage review, often looping over every command; the top-level help now points here.
- **`role find`, `role show` and `user show` read roles and users**, which agents queried from
  `AGR_*` and `USR02` by hand about 130 times. `role find --object OBJ --field FIELD=VALUE` lists
  the roles whose authorization allows every value in the same authorization, as an authorization
  check does: by the value, `*`, a pattern such as `Z*`, a range, or an org level such as `$BUKRS`,
  with each role's users today. `role show` gives a role's text, composite and derived roles, users
  with their validity, and values by object and authorization. `user show` gives a user's type,
  locks, validity, last logon and roles. Read-only; the password columns are never read.
- **`transport find` finds requests by object, text or owner**, across every owner and status:
  `--object TYPE:NAME` or a name or `*` pattern (a method or class include counts as its class;
  `TABU:ZTABLE` finds table entries), `--text` (a substring, or a pattern with `*`), `--user`,
  `--type`, `--status`. Each request comes with its tasks and the entries that matched.
- **`transport create --type customizing` creates a customizing request**, with no `--package`:
  SAP takes its target from the client's transport settings.
- **`transport show` gives the request's type, last change and source client**, and with `--keys`
  the table keys under each customizing entry.
- **`--raw` on `edit read`, `object source` and `object xml` prints only the source or XML**, ready
  for `> file`. Errors and notes go to stderr, so a failed read leaves the file empty. It takes
  precedence over `--output`. The SHA-256 of a saved `edit read --raw` is the one
  `--expected-sha256` takes.
- **`query --raw` and `table data --raw` print only the rows**, tab-separated under one header line.
  A tab, line break or backslash in a cell is escaped, and stderr says when more rows follow.
- **Reading a behaviour pool's main source says where its code is.** The main source is a stub, so
  `edit read` and `object source` name the command that reads the `implementations` include: in
  `note` in JSON, on a `note:` line otherwise.
- **An error names the profile and system it ran against**, and says when the profile was only the
  default: `error [not_found] on DEV (default profile; sap.example:8001, client 100): …`. JSON adds
  `profile`, `is_default_profile`, `base_url` and `client`. An error from before a profile is chosen
  is unchanged.

### Changed

- **`transport list` reads the transport tables and lists every request type**: workbench,
  customizing and transport of copies, narrowed with `--type`. `--status modifiable|released|any`
  replaces `--released`, and `--limit` caps the list. Each request carries its type, status, owner,
  last change and target, and each task its type, owner and status; `status` is a word, not SAP's
  code. JSON's `total`, `user` and `status_filter` become `returned` and `more`.
- **The `object` commands take a name or `TYPE:NAME` wherever they took a URI**: `source`, `xml`,
  `info`, `outline`, `definition`, `versions`, `version` and `usages`. `TYPE:NAME` is built from
  the type's ADT path with no request, as `edit`, `atc` and `test` already did. A bare name, or a
  function module (its group is in the path), is looked up in any package. A name several objects
  share is refused as `object_name_ambiguous` with each one as `TYPE:NAME`; one nothing has is
  `object_not_found`.
- **A URI ending in `/source/main` is taken as its object.** The `doubled_source_suffix` error is
  gone.
- **`binding show`, `get`, `publish` and `unpublish` take the binding name positionally**:
  `fractal binding show ZSAMPLE_UI_O4`. `--name` is gone.
- **`--type` replaces `--kind` on `object search` and `package items`**, as on every other command.
  On `package items` it also takes SAP's subtype such as `TTYP/DA`, replacing `--object-type`.
- **`query` and `table data` return each row as an object with its numbers as numbers.** In JSON,
  `{"MANDT": "100", "N": 269}` replaces `["100", "269 "]`. Integers and floats are JSON numbers.
  Decimals stay text, because JSON readers round long ones, but without SAP's padding and with the
  sign first: `"-12.50"`, not `"12.50-"`. SAP sends a null number as 0, so the two look the same.
- **Readable tables print every cell whole**, in every command, instead of cutting it at 40
  characters. A longer one pushes the rest of its own row to the right.
- **A readable error prints its `error [code]` line last**, after `try:` and `hint:`, so `tail -1`
  keeps it.
- **`edit set-xml` refuses a document SAP already holds** with `edit_xml_no_change`, as `edit set`
  does. It used to write it, report `changed: true` because SAP had moved the change time, and leave
  an inactive version of an active object behind.
- **Source is LF text everywhere.** Fractal converts it as it reads and writes it back with the line
  endings SAP stores, so `edit set` and `edit patch` take either kind and no longer change an
  object's. Sizes, offsets and SHA-256s are of the LF text: a hash noted from an earlier version no
  longer matches a source stored with CRLF, so read it again. Journal entries from earlier versions
  can still be undone. `edit patch` no longer reports `line_endings_adapted_to`.
- `edit set` answers `source_replacement_no_change` when only line endings or trailing blank space
  differ, instead of staging an unchanged source. SAP adding or dropping a trailing line break no
  longer counts as SAP changing what was sent.
- **Writes no longer send the source back.** The JSON of `edit set`, `edit patch` and `edit set-xml`
  leaves out `replacement_source`, `proposed_source`, `stored_source`, `stored_xml`, `find` and
  `replace`, and readable `edit patch` its `find` and `replace` lines. Sizes, hashes and status stay;
  read the object to see what is stored.
- **A command that failed on something underneath it passes on what that failure knows.** More
  failures carry a `suggested_command`: `system test` when SAP could not be reached or refused the
  login, `transport show` when another request holds a message class, and for `table insert`, `set`,
  `remove` and their undo, `transport list`, `table metadata` or `dump show --latest`. More of them
  report SAP's HTTP `status`. No suggestion writes anything, and codes and hints are unchanged.
- A package that cannot be locked reads `could not lock the package: …`, without its name.

### Fixed

- **`transport list --released` found nothing.** SAP's organizer answers an empty list for released
  requests even where the tables hold them; the list now reads the tables.
- **A lost connection no longer claims that nothing happened.** When a change was sent and SAP's
  answer never arrived, the hint says the change may have been made. It used to say the object was
  not changed, created or deleted.
- **A refused lock says why.** The hint was always to close an editor. It now explains "currently
  editing", your own lost session included, says an enhanced object needs SAP GUI, and otherwise
  gives the advice for the error SAP sent.
- A source line over 255 characters gets a hint that says to break it, and `table metadata` on a CDS
  entity points at `object show`.
- **`guard` covers a command with a flag in front of it.** In Claude Code,
  `fractal --profile DEV delete …` got past the rule that denies `fractal delete`, and writes past
  the rules that ask. `guard install` now adds a second rule per command; run it again to add them
  to an existing settings file. They also stop a read that has such a word on its own after a leading
  flag, as in `fractal --profile DEV object search delete`: put the flag last. The Codex hook now
  sees a command inside a loop or a condition.
- `edit set-xml` reports a `stored_sha256` the next `--expected-sha256` accepts. It was taken over
  the document with its navigation links, which the check leaves out, so it was always refused. The
  readable output prints it too.
- **A command Fractal tells you to run carries your profile.** With `--profile` or `FRACTAL_PROFILE`
  set, suggestions, hints, next steps and the restore steps of `journal show` end in
  `--profile <name>`. Without it they ran against the default profile, possibly another system: the
  `--execute` command a `table set --dry-run` prints was one of them.
- A printed command quotes what a shell would split or expand: `--package $TMP` in the restore steps
  of `journal show` expanded to nothing, and `--key` and `--set` values with spaces fell apart.
- When `edit set-xml` could not read its result back, it suggested
  `fractal object xml <the object uri>`, placeholder included. It now names the object, and reads the
  inactive version, which is the one the command wrote.

## 0.17.0

### Added

- **`fractal undo` reverses a `message set`.** Each `message set` is journalled with every
  message it wrote, before and after; `--no-journal` skips it. The undo puts changed messages'
  text and flag back and deletes added ones, in one write under the class lock, then reads the
  class back. A message already as it was is left alone; one changed since refuses the undo
  (`undo_messages_changed_since`) unless `--force`, which reports what it overrode. Long texts are
  guarded as in `message set`, and a transportable class needs `--transport`.

### Fixed

- **Every command takes a type as `object search` prints it.** `PROG/P`, `TABL/DS` or `DEVC/K`
  now work wherever `PROG`, `STRU` or `DEVC` do, in any case, for `--type`, `--kind` and
  `--object TYPE:NAME`; each was refused, under four different codes. `object show --type` took
  lower case only, and now also reads `TABL` and `VIEW`.
- `object search` lists packages as `DEVC` instead of `OTHER`, and `--kind DEVC` finds them.
- `journal list --type` and `undo --type` refuse a type that does not exist
  (`invalid_repository_kind`) instead of reporting that nothing is recorded.
- **`query` and `table data` can page past row 5,000.** The 5,000-row maximum covered `--offset`
  plus `--limit`, so later rows were unreachable and a `next_offset` of 5000 was refused. A page is
  now at most 5,000 rows and can end at row 100,000. The refusals say which limit was hit and how
  to read on: `page_too_large` and `page_out_of_reach` replace `table_preview_range_too_large`,
  whose message talked about a "table-data range" even for `query`.
- **`query` reports only a total it has counted.** Its total was SAP's, which counts the rows a
  statement matches rather than returns, so `COUNT(*)` printed `rows: 1 of 21` (or `1 of 0`) and
  a `next_offset` that fetched nothing; `MAX`, `SELECT SINGLE` and `DISTINCT` did the same. `query`
  now fetches one row past the page. When none is there, `total_rows` is the rows returned, counted.
  When one is, `total_rows` is null, the readable line says `of more than N`, and `next_offset` is
  set. SAP's figure is kept as `sap_matched_rows`.
- **Activating a class reports each include's SHA-256, not only the main include's.** The
  top-level hashes were always the main include's, so after writing another include an agent
  passed the wrong one to `--expected-sha256` and the next write was refused. The readable output
  prints `published <include>: SHA-256 …` per include. In JSON, a class (also as a member of a
  grouped activation) leaves out the top-level `inactive_sha256_before`, `active_sha256_after` and
  byte counts; `published` carries each include's hashes, and in a group it changes from a list of
  names to a list of objects.
- **An error on a class include suggests reading that include.** A missed anchor, a stale
  `--expected-sha256` or an unverified write from `edit patch` or `edit set --include
  implementations` suggested `edit read` without `--include`, so the caller read the main class
  instead. Every `edit read` suggestion is now built in one place from the object and include.
- **`object versions` and `object version` work on behaviour definitions, service definitions,
  metadata extensions and tables.** SAP links their history from the parent folder
  (`./<name>/source/main/versions`); Fractal appended that to the object's URI, doubling the name,
  and got a 404.
- **`object search --kind` finds objects beyond SAP's first 500 hits.** The kind was filtered
  locally after SAP's cap, so `object search 'Z*' --kind PROG` found no programs when the first
  500 hits were other types. SAP now filters by type before the cap. `--kind ENHS` also finds
  enhancement spots typed `ENHS/XS`, which were listed as `OTHER`.
- A capped search says so on its count line, "SAP stopped at 500, so there may be more", instead
  of on a separate warning line.
- **`edit patch` refuses to patch another user's unactivated edit**, naming them, as `edit set`
  does (`edit_staged_by_another_user`). The patch made their change yours, published by your next
  activation. `--force` or a matching `--expected-sha256` overrides it.
- **`delete` refuses to delete an object another user has unactivated work on**, naming them.
  Their work was destroyed with the object, and the journal keeps only the active version.
  `--delete-staged` overrides it; a dry run reports it as `staged_by_another`.
- `edit discard` with nothing of yours staged names whoever has work on the object, instead of
  saying there is nothing to discard.
- `edit set-xml` on a profile with a package allowlist: a failed read of the object before the
  write was reported as `edit_xml_verification_failed`, "the write may have been applied", though
  nothing was written. It is now `object_package_lookup_failed`, like every other write.

## 0.16.0

### Added

- **`fractal message list <CLASS>`** lists a message class's messages: number, text, whether each
  is self-explanatory, and whether it has a long text.
- **`fractal message set <CLASS> --message NNN=TEXT …`** adds and changes messages, leaving every
  other message alone; `--self-explanatory NNN=true|false` sets the flag, on its own or with a new
  text. Refused before anything is sent: a text over 73 characters
  (`message_text_too_long`), a flag-only change to a message that does not exist, and a write that
  would delete a long text (`message_long_text_at_risk`). A class outside a local package needs
  `--transport` (`message_class_transport_required`). The result is read back and any message that
  did not land is reported (`message_class_write_not_applied`). Not journalled.
- `fractal guard` asks before `fractal message set`.

### Changed

- **A grouped `edit activate` reports `activated` and `verified`** at the top level and on each
  member, as a single activation does; they read as `null` before. A member's status `activated`
  is now `activated_verified`, the word a single activation uses.
- **`table set | insert | remove` need `--execute` or `--dry-run`.** There is no default any more:
  with neither, nothing is sent and the command fails with `table_write_mode_required`. A silent
  default dry run exits 0, which a script could take for a write.

### Fixed

- `edit create --description` is kept for data elements, domains and table types. SAP created
  them without it, so the next `set-xml` of the document `object xml` returned failed with
  `edit_xml_description_missing`. If storing it fails, the object still exists and the error says
  so (`edit_create_description_not_stored`).
- `object info` no longer reports the package's description for an object that has none.
- Output piped into a reader that stops early, such as `| head`, no longer makes Fractal panic
  (exit 101) and skip logging off its SAP session. The output stops quietly and the command keeps
  its own exit code.
- Every dry run says so on stderr ("dry run: nothing was written", and how to write), where it is
  seen even when stdout is captured. `binding publish` reports `dry_run` in its JSON like every
  other command that can dry-run.
- A `query` or `table data --where` with a clause over 255 characters on one line, such as a long
  `IN` list or `LIKE … OR` chain, runs instead of failing with an unrelated SAP refusal ("Only one
  SELECT statement is allowed", a literal "longer than 255 characters", a grammar error). Fractal
  breaks such a line at a blank or after a comma; a stretch with neither is refused before sending
  with `table_query_line_too_long`.
- `fractal table` and `fractal edit` say in their headlines what they can change: table rows, and
  objects without source as well as source.
- **Fractal logs off every SAP session it made stateful** when a command ends, including on Ctrl-C
  (exit code 130). An ADT lock lives as long as its session, and each locking command used to leave
  its session, and any lock a failure stranded in it, open for SAP's session timeout (30 minutes by
  default). When SAP refuses an unlock, Fractal now logs the session off, which releases the lock,
  and checks from a new session that it went; only a lock that survives that is reported as stuck.
  A lock request whose answer is lost or names no handle also ends in a logoff.
- A stateful session SAP loses part-way (HTTP 400 "Session not found") is reported as
  `sap_session_lost`, whichever step it broke, instead of a bare "Bad Request".
- `message set` whose messages landed but whose lock could not be released is a success with a
  warning, not `edit_unlock_failed`. A write that added messages and then failed on the changes says
  which were added rather than "Nothing was written", and a transport refusal is classified the same
  way as every other write's.
- A package delete that fails no longer hides a lock it could not release, and an object or package
  delete SAP refuses over its transport reports `edit_transport_refused` and names the holding
  request.
- `edit set-xml` that cannot read the document under its lock reports
  `edit_xml_locked_read_failed` ("the object was not changed") instead of a verification failure
  saying the write may have landed.
- A stuck lock is no longer lost from the error when a later step (a read-back, a discard's
  activation, a delete's check) also fails.
- `edit set-xml --type MSAG` refused by SAP for a text over 73 characters, or a raw `&` or `<`, now
  says so (`edit_xml_message_class_unreadable`) instead of naming SAP's transformation. Its help
  lists every metadata type it accepts.
- Message classes are created and written with the media type SAP serves,
  `application/vnd.sap.adt.mc.messageclass+xml`.

- Two `fractal table set | insert | remove` commands by the same SAP user no longer fail each other
  with a 403 when they run at the same time. The second waits for the first (saying so on stderr)
  and after 60 seconds gives up with `table_write_executor_busy`, having written nothing.
- A table write whose result came from another Fractal's write, from another machine or
  installation as the same SAP user, is refused with `table_write_executor_crossed` instead of
  reporting the other write's result as its own.

## 0.15.0

### Added

- **`fractal self update`** replaces this copy of Fractal with the latest release, or with
  `--to <VERSION>` a specific one, older or newer. It downloads that release's installer from
  GitHub and runs it into the directory this copy was installed to. Only a copy installed by the
  shell or PowerShell installer can do this; any other (an MSI install, a build from source) is
  refused with `self_update_unmanaged`, naming where the installer's copy is, if there is one.
  An unknown version is `self_update_version_not_found`; a failed install,
  `self_update_install_failed`, with the installer's output.
- **`fractal self check`** says whether a newer release exists. It changes nothing and works for
  any copy.
- `fractal guard` asks before `fractal self update`; `fractal self check` is not guarded.

## 0.14.0

### Added

- **`fractal object versions <URI>`** lists an object's versions, newest first, with the request,
  its description and the author of each; `--include` picks a class include, since each has its
  own history. `00000` is the active version and `99999` the staged one; numbered versions come
  from released or imported transports, so an object still in development has no others.
- **`fractal object version <URI> <VERSION>`** prints one version, or with `--diff <OTHER>` a
  unified diff against another (`active` and `inactive` work in place of numbers). Line endings
  are ignored. A data element's versions are listed but SAP will not serve their content, and
  Fractal says so.
- **`fractal object outline <URI>`** lists a class's or interface's interfaces, types,
  constants, attributes, methods and local classes, with visibility and the lines each is
  declared and implemented at, in whichever include holds it. `--version inactive` outlines
  staged source. Programs are refused: SAP's structure for them has no lines.
- **`fractal object source <URI> --method NAME`** reads one method's implementation, numbered
  with the lines of its source: `NAME`, `IF_X~NAME`, or `LCL_Y=>NAME` for a local class's.
- **`fractal object definition <URI> --line N --symbol NAME`** says where a name used on that
  line is declared (another object's source, or a line of this one), with the line's text.
  `--implementation` goes to the implementation instead, `--occurrence` picks a repeated name,
  `--column` (counted from 1) replaces `--symbol`, and `--include` names a class include. It
  reads the inactive version by default, since SAP looks the name up in the text it is sent.

### Changed

- **A write SAP refuses over its transport now names the request holding the object**, with its
  owner and description, and suggests `fractal transport show` on it. This covers `edit set`,
  `edit patch`, `edit set-xml`, `undo`, `edit discard` and the transport step of
  `edit activate`.
  - Every such refusal has one code, **`edit_transport_refused`**, whichever step SAP refused
    at; it replaces the step's own lock or write failure code in that case.
  - With no `--transport`, SAP answers only "Parameter corrNr could not be found"; the hint now
    says which request to name.
  - Naming a task gets its request back, and naming another request says which one already
    holds the object, and whether it belongs to someone else.
  - An object no open request holds yet points at `fractal transport list`.
- **`fractal query` explains more of SAP's refusals**, each with its own code:
  `table_query_ambiguous_column`, `table_query_client_field_in_join`,
  `table_query_type_mismatch`, `table_query_unknown_alias` and `table_query_missing_group_by`.
  - After a refusal, Fractal reads the fields of the tables the statement names (at most four)
    to say more: the closest real columns to an unknown one, qualified by table or alias when the
    statement joins several; which tables hold an ambiguous column, as `TABLE~COLUMN`; and a
    mismatched column's type. An unknown column in a single table suggests
    `fractal table metadata` on it. A successful query makes no extra request.

## 0.13.0

### Added

- **`fractal atc`** runs the ABAP Test Cockpit on objects (`--type`/`--name`, or repeated
  `--object TYPE:NAME`) or a package (`--object DEVC:NAME`), with the system's own check variant
  unless `--variant` names another.
  - Each finding has its priority, check, message, and the source line it is at; a class finding
    also names its method and the line within it.
  - Exit 0 when nothing at priority 1 or 2 was found and every check ran; 1 when something was
    found, or SAP reported a check it could not run; 2 when ATC could not be run. `--fail-on 3`
    fails on every finding.
  - Every object asked about is listed, including those with no findings, and a name that does
    not exist is refused, since ATC would report it as clean.
  - `--explain` adds each finding's documentation. A target with staged changes is noted: ATC
    checks the active version.
- **`object show` reads CDS entities**: a view entity, a projection, or a classic CDS view. It
  lists the fields with their keys, types, data elements and currency or unit references; the
  associations with their target, cardinality and kind (association, composition, to parent);
  and any parameters. Detection tries it after the existing kinds, and `--type ddls` goes to it
  directly. Annotations are left out unless `--annotations` is passed.
  - It describes the active entity only, so `--version inactive` is refused
    (`cds_inactive_version_not_served`).
  - An entity that exists but was never activated is reported as `cds_entity_not_active`, with
    the activation command, rather than as missing.
- **`fractal dump list` and `fractal dump show`** read ABAP short dumps (ST22).
  - `dump list` lists your dumps from the last 24 hours, newest first, each with the `dump show`
    command that reads it. `--since` (`30m`, `2h`, `7d` or a date), `--limit`, `--user` and
    `--all-users` change what is listed.
  - `dump show <ID>`, or `dump show --latest` for your newest, prints the runtime error, the
    exception, the termination point as a source URI and line that `edit read` opens, the
    developer chapters (what happened, error analysis, how to correct, the exception chain, where
    it stopped, the source extract) and the call stack. Selected Variables, which hold the
    program's data, and the memory, kernel and system chapters come only with `--full`.
  - A `class-run` that fails with a server error, and a `binding get` answered with one, now
    suggest `fractal dump show --latest`.

## 0.12.0

### Added

- **`fractal test`** runs ABAP Unit tests and says whether they are green, for a class, program,
  function group or package (with its sub-packages), several at once with repeated
  `--object TYPE:NAME`. On a class, `--test-class` and `--method` narrow the run to one local test
  class or some of its methods.
  - **Green** means at least one test passed and nothing failed, errored, was skipped, or blocked a
    whole test class (a failing `class_setup`) or program (syntax errors). A run narrowed to a
    selection also has to have run exactly that.
  - **Exit codes:** 0 when green; 1 when the run completed and is not green, with the failures in
    the output; 2 when it could not be run.
  - Each failure carries the include URI and line, which `edit read --include testclasses` opens.
  - A missing object is refused up front (`unit_test_target_not_found`), because SAP answers it
    exactly like an object without tests. An unknown `--test-class` or `--method` is refused with
    the class's real ones listed.
  - Harmless and dangerous tests, short and medium, run by default; `--risk` and `--duration` add
    critical and long. The run waits up to `--timeout` seconds (default 300).
  - `guard install` asks before it.
- **`fractal edit inactive`** lists what you have staged and not activated, grouped by transport
  request, with objects on no transport last. Each object is also given as `TYPE:NAME`, ready for
  `edit activate --object`; a class shows which of its includes and sections are staged. SAP keeps
  this list per user, so it is yours only.
- **`fractal auth password [profile]`** changes a profile's stored password and nothing else,
  where `auth login` would ask for every value again. The password stays where it was kept;
  `--store-plaintext` and `--password-stdin` work as they do for `auth login`.

### Changed

- **`auth list` reports where each profile's password would come from**: `environment` (with
  the variable), `password_command`, `plaintext_file`, `os_keychain`, or `missing`. It used to
  look only in the keychain, and said `stored` even when an environment variable won.
- **`auth login` and `auth password` return `warnings` (a list)** in place of `warning`, and warn
  when a `FRACTAL_PASSWORD_*` variable is set that will be used instead of the password just
  stored.

### Fixed

- **A rejected password did not say where it came from.** A stale `FRACTAL_PASSWORD_<PROFILE>`
  outranks the keychain, so a password updated with `auth login` went unused with nothing to say
  why. An `authentication_failed` message now ends with the source, for example "The password
  came from the FRACTAL_PASSWORD_DEV environment variable."
- **Storing a password in the keychain left an older one in the plaintext file**, which
  outranks the keychain and so stayed in use. `auth login` and `auth password` now remove it.

- **`delete` refused a class whose own local tests use it** (`edit_delete_object_in_use`, naming
  "Local Test Classes"). The 0.11.0 where-used change counted a hit inside the object's own
  includes as a usage. References from within the object itself are now ignored.

- **`guard install` let agents write table rows and run classes without asking.** `table set`,
  `insert` and `remove` and `internal class-run` are now on the ask list, in both the Claude Code
  rules and the Codex hook. The table writes are asked about even as a dry run, since a prefix rule
  cannot see `--execute`. Re-run `fractal guard install` to add the new rules.

## 0.11.0

### Added

- **`fractal edit activate --object TYPE:NAME --object TYPE:NAME …`** activates several source
  objects in one request. This is the only way to activate objects that need each other, such as a
  new root view with a `composition` and its child view with an `association to parent`: neither
  can be activated first. Each object is written type, colon, name (`--object
  DDLS:ZRAP_R_TRAVEL`); `--type`/`--name` stays the single-object form.
  - The group skips Fractal's own syntax pre-check, which cannot pass for such a pair. SAP still
    checks every object as it activates.
  - **SAP does not roll a group back.** With one object broken, it reports the activation
    cancelled, yet still publishes the others' source, leaving them listed as inactive. So each
    object is judged by its own state afterwards:
    - `activated`;
    - `published_still_listed`;
    - `not_activated`, with SAP's message;
    - `unverified`.

    Anything short of all activated is the error `edit_activation_incomplete`, and running the
    same command again after a fix finishes the group.
  - An object with nothing staged is left out, and named under `nothing_to_activate`.
  - Each object gets its own journal entry, so `undo` works per object. The entries share a
    `group` id, which `journal list` shows.
  - Source-based types only.

### Fixed

- **A failed read was taken to mean "there is nothing there"** in four places, each of which could
  leave the journal or an undo wrong:
  - the active version recorded before activating any source object other than a class;
  - the same for a metadata object (data element, domain, service binding…);
  - `undo`'s read of the current active version;
  - `undo`'s read of the current pending version, which guards your staged work.

  A 500 or a timeout was recorded as "never activated", so an undo would have treated that
  activation as the object's first; or it hid pending work an undo would then write over. Now only
  a 404 means absent. Anything else stops the activation (`edit_activation_before_image_unreadable`)
  or the undo (`undo_current_state_unreadable`) before anything is written.
- **Activation hints repeated SAP's messages**, such as "DDLS … was not activated" twice. Identical
  messages are now listed once.

- **`delete` let through objects that CDS views or classes still used.** The where-used guard
  counted only references SAP flags `isResult="true"`, and SAP leaves that flag false on a CDS
  view selecting from the object and on a class whose method uses it. So deleting a table under
  active views went ahead and broke them. Deleting one of two views that reference each other
  failed with a bare `400 … could not be deleted`. The guard now also counts what SAP grades a
  usage (`usageInformation`), and names each referencing object once, as the class rather than the
  method. `object usages --direct-results` lists those usages too.
- When `--force` overrides the guard and SAP still refuses, the hint now says SAP will not delete
  an object that active objects use, and names them, instead of a generic message.

## 0.10.0

### Breaking

- **A table write that did not write the row is now an error.** `table set`, `insert` and
  `remove` used to answer `ok: true` with the reason only in `status`, so an agent checking `ok`
  took a refusal for success. These now exit non-zero with `ok: false` and a code:
  `table_write_conflict`, `table_write_row_not_found`, `table_write_row_exists`,
  `table_write_row_locked`, `table_write_transport_refused`,
  `table_write_transport_key_too_long`, `table_write_transport_key_not_character`,
  `table_write_exception` or `table_write_not_applied`. The same goes for a dry run that would be
  refused. `status` on a success is now `applied`, `applied_with_transport_entry`,
  `applied_without_transport_entry` (with a `warning`: the row changed but the transport entry
  was refused) or `would_apply`.

### Added

- **`fractal package create`** creates a package and reads it back.
  - A `$NAME` package is local: it is never transported and takes no transport.
  - Any other package needs `--transport`, plus a software component and transport layer, which
    default to the parent's when `--parent` is given.
  - The name has to be in the customer namespaces and, on a profile with a package allowlist, on
    the allowlist.
  - `guard install` asks before it.
- **`fractal delete --type DEVC`** deletes a package, and only an empty one: any object or
  subpackage in it refuses the delete (`package_not_empty`) before it is locked. A transportable
  package whose objects were deleted under an unreleased request is refused by SAP. Fractal reports
  that as `package_pending_deletions` and says to release the request first. Package deletes are
  not journaled.

### Fixed

- **`undo` of a table write reported any refusal as "the row has moved".** A lock held by another
  session, or a refused transport entry, now surfaces as itself. Only a row that changed since the
  write is reported as a divergence.
- **A deleted object's name could not be reused for half an hour or more.** SAP's editing lock
  outlives the object it was taken on, and Fractal released it only when a delete failed, so
  recreating the same name was refused as "User … is currently editing" until the session timed
  out. The lock is now released after a successful delete too, for every object type and for
  packages. If that release fails, the delete is still reported done, with a `warning` that the
  name is held.
- **`package items` and `package tree` failed on an empty package** with
  `package_response_parse_error`. SAP answers an empty package and a missing one with the same
  empty body. An empty package now lists as empty, and a missing one is reported as
  `package_not_found`.

## 0.9.2

### Fixed

- **`table insert`, `set` and `remove` failed on a table with a RAW key**, such as a RAP table keyed
  on `sysuuid_x16`. The generated class did not activate and nothing was written. The lock key is
  now built the way SE16N builds it: the table's key fields, client included, cast byte for byte.
- **The table lock left out the client on an application table**, so it never collided with
  SE16N's lock on the same row. It now always includes it.
- **Key fields given out of table order produced a wrong lock and transport key** on a table with
  more than one key field. They are now put in the table's order.

### Changed

- A customizing table whose key is not all character fields (a RAW UUID, an integer) now refuses a
  transport entry with status `transport_key_not_character`, and writes nothing. SE16N would
  record a generic `*` key, which transports every row; Fractal does not widen an entry silently.

## 0.9.1

0.9.0 was tagged but never released: its Apple Silicon build could not get a runner after GitHub
retired the macos-14 image. 0.9.1 is the same release, built on macos-15.

### Added

- **`fractal binding get --name <SRVB> <PATH>`** reads from a published service. `PATH` is the
  part of the URL after the service root, written as in `/IWFND/GW_CLIENT` (`'$metadata'`,
  `'Items?$top=5&$count=true'`, `"Items('A1')?\$expand=_Child"`). Fractal takes the root from the
  service's registration, so nobody has to assemble V4's `srvd/…/0001/` form. It is GET-only,
  refuses a path that would leave the service root, and refuses an unpublished service up front
  (V2 would answer a misleading 403). The JSON output carries the URL, status, content type and
  body, which is parsed when SAP answers JSON.
- **SAP's message is now reported for OData JSON errors**, such as "Invalid token 'Nope' at
  position '1'" for a bad `$filter`, where before only "Bad Request" came through.
- **`fractal binding show | publish | unpublish`** — publish a service binding, the last step to a
  callable RAP service. OData V2 and V4 both work; the binding's own protocol decides which
  endpoints are used. Success is proved by reading the registration back, never by SAP's answer,
  which reports a refusal as HTTP 200. Publishing a published service, or unpublishing an
  unpublished one, sends nothing. `show` reports the service URL and entity sets, and the binding's
  own `published` flag beside the registration's, because the two have been seen to disagree.
  `show` works on any binding; `publish` and `unpublish` are limited to the customer namespaces.
  Publishing is not journaled: it changes no content, and unpublish is its inverse. It needs no
  transport, even for a binding in a transportable package; the gateway objects travel with the
  binding's activation.
  `guard install` asks before `binding publish` and `unpublish`.
- **Deleting a published binding says to unpublish it first** (`edit_delete_binding_published`)
  instead of a generic `edit_delete_request_failed`.
- **`--include` reads a class's other source streams**: `definitions` (class-relevant local
  types), `implementations` (local types, where RAP handlers live), `macros` and `testclasses`.
  On `edit read`, and on `object source`, which also accepts an include's own URI
  (`…/includes/implementations`). The version and author reported are that include's own, not the
  class's.
- **`edit set --include` and `edit patch --include` write a class's other includes.** Writing
  `testclasses` creates the include first if the class has none; a dry run says it would
  (`creates_include`). A patch never creates an include, and a missing one is reported as
  `edit_include_not_found`.

### Breaking

- **The journal's entry format changed, and old entries are not read.** An entry is now one type
  covering the operation, the object and its content, and a class records every include. Entries
  written by earlier versions are listed under `unreadable` by `journal list`; delete the journal
  directory to clear them.
- `fractal undo --output json` reports per-stream fields under `streams` instead of top-level
  `restore_sha256` and friends.
- `edit discard --output json` reports per-stream fields under `streams` (with `include` for a
  class) instead of top-level `discarded_sha256`, `active_sha256_before` and friends.

### Fixed

- **A multi-line `edit patch` anchor never matched ABAP source.** SAP serves ABAP with CRLF line
  endings, so a `--find` typed with LF reported `patch_anchor_not_found`. When the anchor does not
  match as given and the source uses one line-ending convention throughout, the anchor and the
  replacement are now rewritten to it; the output says so in `line_endings_adapted_to`. The
  replacement is always written in the source's convention, so a patch no longer leaves a source
  with mixed line endings. An exact match still wins, and a source that already mixes them is
  matched literally.
- **Writing `main` was refused while a colleague had any include staged.** The check for another
  user's staged edit looked at the class as a whole, whose marker goes inactive when any include is
  staged. It now looks at the include being written, so a colleague's staged local types no longer
  block a write to `main`, and a refusal names the include.

- **Undoing a class activation restored only `main`.** An activation publishes every include the
  caller has staged, local types included, and the journal recorded only `main`, so an undo
  reported success with the other includes still changed. Activations and deletes of a class now
  record every include, and undo restores each one.
- **A class activation failed verification when someone else was editing the class.** Activation
  publishes only the caller's staged includes, but verification always compared `main`, so a
  colleague's staged `main` made a successful activation report
  `edit_activation_verification_mismatch`. Each include the activation published is now verified
  instead, and `edit activate` reports `published` and `staged_by_others` for a class.
- **`edit discard` on a class published staged includes instead of discarding them.** It restored
  only `main`, then activated the class, which publishes every include the caller has staged.
  Every staged include is now restored first, and each is checked afterwards. Discard also no
  longer refuses when SAP drops a trailing line break on the restore; a line-ending change still
  refuses.
- **A class delete kept only `main`.** Its restore recipe now names each include's content.
- A journal entry that could not be read vanished from `journal list` without a word. It is now
  listed as unreadable.
- **Syntax-check messages had no line number.** SAP gives a message's position only in its URI
  (`…#start=9,9`), and Fractal read a `line` attribute SAP does not send. Messages now carry
  `line`, `column`, `uri` and, for a class, the `include` they are in — so an error in local types
  is no longer reported as if it were in the global class.

### Known gaps

- **`table insert`, `set` and `remove` fail on a table with a RAW key** (such as a RAP table keyed
  on `sysuuid_x16`): the generated class does not activate, and nothing is written. Seed such a
  table through its business object instead.

## 0.8.0

### Breaking

- **`ddic show` is now `object show`**, and the `ddic` command group is gone. The old group held
  one command, and "DDIC" named a category that spans most of what Fractal already reads.
  `fractal ddic show ZFIELD` becomes `fractal object show ZFIELD`.

### Fixed

Three of these returned a wrong answer without reporting an error.

- **Table and structure field lists were incomplete.** A table's DDL source is not its field list:
  an `include` names a structure whose fields are spliced in but never shown, and an append
  structure does not appear in the source at all. `T005T` reported 7 of its 8 fields and said
  nothing about the eighth, so a write to `prq_spregt` was refused as an unknown field; tables
  carrying an include (`MARA`, `T001`, `BKPF`) failed to parse entirely. Fields now come from
  `DD03L`, where both kinds are already flattened.
- **`object source` could not say which layer it returned.** `--version inactive` on an object with
  nothing staged was served the *active* source under an `inactive` label. A source response cannot
  answer this — the HTTP headers for both layers are byte-identical — so the command now reads the
  object's document as well and reports the version that arrived, plus who last changed it. Costs
  one extra request; `edit read` deliberately does not pay it.
- **A class whose components sat in several tasks could not be edited.** Sending `corrNr` on the
  editing lock makes SAP validate the whole object's task membership up front, and refuse with
  "object components locked in different tasks" when any component belongs to a task under a
  different request. The lock is now taken bare and `corrNr` sent only on the source write, which is
  what Eclipse does. The change is still recorded against the transport, and SAP still enforces
  membership — on the write, where the same diagnostic fires.
- **The `object xml` hash could not be used as a token.** It was taken over the returned *page*, so
  `--limit 50` produced a hash `edit set-xml --expected-sha256` could never match, and it moved
  whenever anybody staged or discarded pending work, because ADT rewrites `atom:link` etags. It is
  now taken over the whole document with those links stripped — the same thing the write and journal
  paths hash. It is a token, not a checksum of the printed XML.
- **Column type handling corrected for older releases.** SAP serves `colType` only from SAP_BASIS
  758; on 757 the attribute arrives present but empty. Client-column detection and NUMC padding no
  longer depend on a field that is absent on most systems.

### Added

- **`object show` reads structures, tables, append structures and DDIC views.** Fields are
  flattened through includes and appends, and each one reports its data element, domain, DDIC type,
  ABAP runtime type, length, check table and description. The object is labelled as what `DD02L`
  says it is rather than as whatever collection served it — ADT's own `adtcore:type` reflects the
  URI you asked through, so the same table calls itself a structure when fetched that way.
- **`table data --types`** adds each column's data element, DDIC type and key flag to the output.
  Opt-in, and JSON only: it costs an extra read, and the readable grid has nowhere to show it.

### Internal

- Integration tests build as one binary instead of 31, and the shared ADT mock is compiled once
  rather than eight times.
- `object show` and `table metadata` now share a single field reader, so they can no longer drift.
  The data preview left the metadata path entirely; descriptions come from `DD04T` on both.

### Known gaps

- The lock change is covered by tests but has not been confirmed against a live system: the class
  that prompted it was held by a stray `EU510` enqueue that blocks every lock attempt regardless.
- `object show` still cannot read a CDS view (`DDLS`); it reads the classic DDIC view generated
  behind one.
