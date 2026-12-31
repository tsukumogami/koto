# Changelog

All notable changes to the koto crate are documented here. The format
follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and
the project's pre-1.0 versioning treats MINOR as MAJOR per the Cargo
0.x semver convention (`0.10.0` is breaking-change-eligible relative
to `0.9.x`).

## [Unreleased]

### Compatibility

- **Mixed versions don't get the start-copy keep
  ([koto#1052](https://github.com/tsukumogami/koto/issues/1052)).**
  `koto init --supersede` now writes a write-once record,
  `koto/start-copy-owed`, in the predecessor's store before its supersede
  marker, and `koto session needed` keeps the predecessor while that record is
  there and the successor has no completion marker. The record is its own key
  rather than a marker field because 0.58.0 and 0.59.x parse the marker
  strictly and would refuse one with an unknown field. Older releases never
  read the record and ignore it, so they read new lines as before. Their
  `needed` still clears the predecessor as it always has, which loses nothing
  compared with those releases, since they copied nothing either. The keep
  holds only once every host that runs `koto session needed` against the same
  bucket runs this release or later.
- **A start-copy owed on a host that's gone stays owed
  ([koto#1143](https://github.com/tsukumogami/koto/issues/1143)).** The tick
  and `koto session ensure` finish an owed start-copy only from the owed mark
  on the host that wrote it. If that host is gone, or init stopped after the
  owed record and before the successor existed, the predecessor is kept and
  its successor waits. Running the same `koto init <successor> --continues
  <predecessor> --supersede` from another host finishes it.
- **`koto session replace` refuses a session holding decision copies
  ([koto#1155](https://github.com/tsukumogami/koto/issues/1155)).** A session
  whose children sent it decision copies, or that holds a start-copy's
  completion marker or owed signal, refuses `replace_not_alone` with a
  `copies` tie, since a replace doesn't carry those yet. Before, the replace
  went ahead and left them behind. There's no way round it yet.

- **`koto session chain` and `koto session reports` read through
  `koto_session_reader`
  ([koto#895](https://github.com/tsukumogami/koto/issues/895)).** Over every
  store koto writes, both print what they printed before, apart from the
  successor pointers below. A store edited by hand can read differently.
  `koto session chain` now reports `broken_hop` where a record names a
  digit-leading name, where a predecessor has more than one successor
  pointer, and where a pointer's id doesn't match its successor. A session
  directory that is a symlink, a path through a symlinked directory, a
  header with a newer schema version, a log over 512 MiB and a pointer
  body at a `v` other than 1 are refused as unreadable, while a header
  line over 256 KiB is now read. A stamp that doesn't parse reads
  `pointers_predate_record`. `koto session reports` lists at most 1,000
  dispatched pointers and past them reads `complete: false` with
  `stop: request_budget`. It counts a directory entry it can't read as
  `unverified` rather than exiting 3, ignores a stray entry in a child's
  `dispatched-by` directory, and skips a pointer removed while it was being
  read. Both verbs exit 3 on a store whose layout marker names a newer
  layout.
- **Rust paths `koto::session::succession` and `koto::session::reports::read`
  are removed.** They were never promised. Read chains and reports with
  `koto_session_reader::chain::holder_chain` and
  `koto_session_reader::chain::reports`, which `docs/STABILITY.md` now
  promises.
- **Older releases misread a run another run replaced
  ([koto#739](https://github.com/tsukumogami/koto/issues/739)).**
  `koto init NEW --replaces OLD` and `koto session replace OLD --by NEW`
  close OLD with a `workflow_cancelled` carrying `replaced_by` and a
  `session_superseded` fence carrying `replaced: true`. Both fields are
  additive, so every release that knows the supersede fence still refuses
  writes to OLD, but releases before this one read the close in five ways
  this one doesn't. The one that fails open comes first:
  `koto init OLD --replace-terminal` on an older release takes OLD's cancel
  for a finished run and starts a fresh, unfenced run under OLD's name,
  beside NEW. It doesn't revive OLD's log. This release refuses it with
  `session_replaced`. Second, a stale `koto init NEW --continues OLD
  --supersede` on an older release is taken for an interrupted supersede
  and turns the restart into a confirmed supersede; OLD still isn't
  revived. Third, the decision chain reads the fence as an unconfirmed
  supersede hop, so where OLD's chain is broken a reversal from NEW of one
  of OLD's decisions is accepted as `asserted` there and refused here; with
  a complete chain only the reason code differs. Fourth, the wake ring
  rings NEW for requests that name OLD, which costs one stray re-poll.
  Fifth, stale-wake recovery reads NEW's log time for requests that name
  OLD, which is harmless. `koto status` also differs: an older release
  reads OLD in the kept-cancelled shape, `is_terminal: false` with no
  `status` and no `replaced_by`. Every host that touches a replaced run
  should run this release or later.
- **A missing name's lookup that can't finish exits 3 with
  `session_lookup_failed`
  ([koto#638](https://github.com/tsukumogami/koto/issues/638),
  [koto#597](https://github.com/tsukumogami/koto/issues/597)).** Under the
  cloud backend, a command naming a session with no copy on this host asks
  the bucket whether any workspace prefix holds it. When that lookup
  couldn't finish (a listing that still failed after its retries) the
  command exited 2 with no `code`, the status a plain not-found gets, and
  when the bucket couldn't be reached at all the name read as absent. Both
  now exit 3 with `code: "session_lookup_failed"` and `session`, so a caller
  tells "no session has this name" from "koto couldn't find out" without
  reading the message. The lookup also has a 6-second deadline from its
  first request: one that hasn't answered by then gets the same reply,
  never not-found, and on an undeclared bucket of a few thousand prefixes a
  never-used name can get it until the bucket is declared with
  `koto session index audit`. A missing name the bucket answered for is
  still not-found, exit 2 with no code, and the local backend is unchanged.
  `koto init` doesn't make the lookup, so a session can still be created
  offline, and a session koto removed itself on this host still answers
  `koto status` from its finished record when the bucket can't be reached.
- **Cloud keys need PUT and LIST under `koto-names/` and GET of
  `koto-names/_complete`
  ([koto#607](https://github.com/tsukumogami/koto/issues/607)).** Before a
  session copy's first state object goes up, koto now writes an empty index
  object `koto-names/<name>/<prefix>`, once per copy and host; deleting a
  session leaves it. Keys that can't PUT it warn and push anyway, unless
  koto can't list `koto-names/_complete`, or finds it listed and can't
  read it, or finds a valid declaration in it: then the push fails as a
  failed state upload does. Nothing
  reads the index yet, so no command's reply changes.

- **The first release after v0.24.0 is the
  first release that honours pins in full.** Every host that shares a bucket
  needs it. koto v0.24.0 has pins
  on the local backend only, with the commands hidden: under the cloud
  backend it refuses to pin, and its removals read only their own host's
  copy, so it doesn't keep a session pinned in the bucket. koto v0.23.0
  reads a pin as a malformed link,
  which keeps the session's hierarchy, so its `koto session prune`,
  `koto workspace prune`, terminal tick and same-name replace keep a session
  pinned in a local store; its `koto session cleanup`, `koto cancel --cleanup`
  and `koto session import` don't honour pins and remove a pinned session or
  drop its pin. Under the cloud backend a pin is a bucket object older
  releases never read. Releases before v0.23.0 ignore pins entirely.
- **Pin and unpin write into a session another agent session or host owns.**
  They are a named exception to the rule that a koto command writes only into
  the session it opens, ticks, links or imports, and write only the pin and
  its release record, with no log event. They are listed with koto's other
  cross-session writers in
  [koto#445](https://github.com/tsukumogami/koto/issues/445).
- **`koto session import` keeps its source as a read-only predecessor.
  v0.32.0 is the first release that honours the relation it leaves.** The
  copy gets `koto/links/continues/<source>` and the source a back-reference,
  both written before the copy is pushed, and the migration marker follows
  the push. In the source's own workspace, `koto next`, `koto context add` and
  `remove`, `rewind`, `cancel`, `decisions record`, `overrides record`,
  `session link`, `session rebind`, `resolve`, `update`, `pin` and `unpin`
  still exit 2 with `session_migrated`; `koto status`, `koto context get`,
  `exists` and `list`, `koto decisions list` and `koto overrides list` now
  exit 0 and answer from its last pushed bucket copy, changing nothing. A
  re-run on a copy that holds a relation naming another session exits 2 with
  `relation_conflict`. `koto session prune --migrated-from` removes the
  marker and source only once the copy and any later member have no standing
  (reason `released`), so `session.cloud.marker_retain_days` and
  `--source-retired` are accepted but ignored; a run that uses either lists it
  under `ignored`. Older releases fall short in three ways: their local prunes
  over-keep a chain; under the cloud backend they can delete a predecessor
  whose successor they never pulled; and their import still retires its
  source.

- **Anchorless context reads are no longer written to the read session's
  log.** `koto context get` and `koto context exists` run with no reader
  anchor record their `context_read` in the host-local read spool,
  `context-reads.jsonl` beside the session's local copy, which never leaves
  the host. A reader that names another agent session's anchor records it in
  that anchor's log instead. A tool that counted `context_read` events in a
  session's own log should read the run journal's `context_reads` records,
  which fold in spooled reads, or the spool through
  `koto::session::read_spool::read`.
- **Most reads a session's own scripts make are no longer written to its log
  or the session feed.** This changes a documented interface: up to 0.61, every
  `koto context get` or `koto context exists` that a gate script or default
  action ran on its own session during a tick left a `context_read` event with
  `reader: "cli"` in the session's log. Now such a read is logged only when the
  log's last entry is more than two minutes old (or lies in the future), so a
  long script that only reads still counts as activity, or when the session is
  kept in a bucket and the script's settings name no bucket or another one, so
  the log still grows with such a script's reads. Every other one is
  recorded in the host-local read spool, `context-reads.jsonl` beside the
  session, as an anchorless read already was. The spool stays on the host that
  wrote it and is never uploaded, so other machines don't see those reads. A
  tool that joined such a read to a write by `seq` can join the spooled one by
  timestamp and hash until the visit ends or the file is summed (see the entry
  on `context-reads.jsonl` below). That order isn't certain within one
  millisecond or after a clock change. The run journal's `context_reads` still
  count all these reads, with these differences: when a visit's ticks run on two hosts, the
  host that closes it doesn't count the reads the other host spooled; a
  successor built from a session's log doesn't get its spool, so a visit open
  at that moment loses the earlier ones; and since a spooled read is placed by
  its time, a clock set back can count one as late or in the next visit. While
  a script only reads, the log can go without an entry for two minutes plus the time to its
  next read. A requester can be woken again while such a script runs when
  `request_store.stale_dispatch_timeout_seconds` (600 by default) is shorter
  than that. And while the bucket can't be read, `koto session hierarchy` can
  show an import's source as migrated for that long.
  `koto session import` on another host, or under another name (`--as`) on the
  same host, can now accept a session while a tick that submitted no evidence
  is running a script that has only read context: a read kept in the spool
  isn't a write waiting to be pushed. That tick then ends in
  `session_migrated`, and the imported copy's next `koto next` evaluates the
  gate again, so the script can run twice. The import was already accepted
  when the script read nothing.
  Reads koto makes
  itself (gates, result maps, deciders) stay in the log, logs already written
  read as before, and the feed's `schema_version` stays 1, since no field or
  event type changed. A run whose scripts poll no longer outgrows what koto
  reads of another session through its own reads, which made gates that look at
  it refuse (koto#1240).
- **A visit's end takes its context reads out of `context-reads.jsonl`
  ([koto#1240](https://github.com/tsukumogami/koto/issues/1240)).** The file
  beside a session on this host had no limit and was read whole at every
  visit's end. Now the reads leave it once they are in the run journal (or
  unrecorded, when the journal is turned off), and past 8 MB within one visit
  its lines are summed in place, one per state, key, reader and access. Reads
  older than
  the visit that ends (another host ended theirs, or the journal couldn't be
  written) are written once as `context_reads` records with the new field
  `koto.context.late`, without `koto.seq` or `koto.visit.seq`. Their count is
  an upper limit that can include reads already counted, so don't add it to a
  visit's numbers. The first visit that ends after the upgrade writes what
  older releases left in the file that way. An older koto on the same host
  passes over the summed lines, so a visit it ends counts fewer reads.
- **The koto-skills plugin now registers a SessionStart hook.**
  `hooks/session-start.sh` runs at every agent session start, resume,
  compaction and `/clear`. With a koto older than the anchor verbs it opens
  no anchor, and its block in `CLAUDE_ENV_FILE` unsets `KOTO_ANCHOR` and
  `KOTO_DISPATCHER_ANCHOR`. Without koto or `jq` it does nothing. It always
  exits 0. It runs koto with the `KOTO_SESSION_*` variables removed, so a
  cloud backend chosen only through those variables, and not in a config
  file, gets no anchor its shells can see; set the backend in a config file.

### Added

- **A template can give a state a readable title
  ([koto#1485](https://github.com/tsukumogami/koto/issues/1485)).** A state's
  optional `title`, at most 60 characters, is shown beside the state's name
  and never in its place. `koto status`, `koto session list --state` and
  `--steps`, and `koto session workflows --json` carry it as `state_title`,
  `null` for a state without one, and a removed session's finished record
  keeps it. In Claude Code's `/workflows` screen the title replaces the words
  koto makes from the state's name; such an entry is at contract version 7 and
  names each phase's state and title in `koto.phaseStates`. Titles are for
  display only: transitions, gates, evidence and commands use the state's
  name. A session already open keeps the template it was opened with and shows
  none. koto 0.65.0 and earlier refuse a template with `title`. koto's own
  templates don't use it yet.
- **The change file says when a question changed
  ([koto#1310](https://github.com/tsukumogami/koto/issues/1310)).** After a
  question is raised, answered, withdrawn, settled, passed on or copied to
  another session, koto adds a line of the new kind `question` to
  `_changes.jsonl`. It names the session that raised the question or got the
  copy, and for a question passed between sessions both of them. It never says
  what changed, so it doesn't tell that a question was answered.
  `koto session dir --json` lists the kind.
- **A person's reply in a session another program hosts can be recorded
  ([koto#1344](https://github.com/tsukumogami/koto/issues/1344)).**
  `koto decisions answer --typed` refused every message a hosting program
  handed over (prompt source `sdk`). It now takes one as the person's reply
  when the program states so in the session's record: `turnOrigin` is `human`
  and `origin.kind` is `human`. A session that reads as unattended takes such
  a reply too, and still refuses every other one. All other checks on the turn
  are unchanged. koto believes the statement; it doesn't prove who typed.
- **A file that tells a program what changed in the store
  ([koto#1310](https://github.com/tsukumogami/koto/issues/1310)).** After a
  session is made, linked, unlinked or moved in the tree, takes a step or is
  cancelled, and after an anchor closes, koto adds one line to
  `_changes.jsonl` in the koto root, or in the directory `KOTO_SESSIONS_BASE`
  names. A line names the session and never says what changed, so a program
  following many sessions can watch one file and ask koto when it grows.
  `koto session dir --json` has a new `changes` field with the file's path, the
  format's version and the kinds of line. A line that can't be written is one
  warning and never changes a command's result. `docs/STABILITY.md` says what a
  reader may rely on.
- **A question says which koto home it was raised in
  ([koto#1314](https://github.com/tsukumogami/koto/issues/1314)).** Each koto
  root now gets a random id in `home-id.json`, made by the first `koto init`,
  `koto next`, `koto rewind`, `koto session import` or question raised in it.
  A question records it with the machine's name in `raised_in`,
  and `koto decisions open`, `show`, `history` and the `questions` on
  `koto next` add `raised_in_this_home`: `true`, `false`, or `null` with a
  reason. `koto session dir --json` prints `home_id` and `home_id_state`. A
  root copied to another machine is noticed and writes no id until a person
  runs the new `koto session new-home-id` there. A copy on the same machine
  isn't noticed; `koto session new-home-id --replace`, run on the copy, gives
  it an id of its own. The id proves nothing about who wrote it. Questions
  raised by an older koto have no `raised_in`.
- **A session's steps say which koto home took them
  ([koto#1319](https://github.com/tsukumogami/koto/issues/1319)).** The log
  lines that start, import or carry on a session have the optional fields
  `home_id` and `home_machine` beside `payload`. An older koto ignores them.
- **`koto session origin` lists a session's ties
  ([koto#1208](https://github.com/tsukumogami/koto/issues/1208)).** A new
  `ties` field says for each session above, now or earlier, whether it is the
  dispatcher, an earlier anchor of the same agent session, or a later change,
  since when, and what it replaced. What koto doesn't know reads as
  `unknown`. The field is always printed, so a reader that compares the whole
  object will notice it. Under the cloud backend the command now exits 3 when
  the bucket's list of links can't be read, and a `bucket not read` entry says
  when the bucket couldn't be asked.
- **A program can answer a question whose options are only in its content
  ([koto#1286](https://github.com/tsukumogami/koto/issues/1286)).**
  `koto decisions answer --program <name> --option <label>` used to refuse a
  question raised without recorded options. It now takes a label the
  question's stored content offers, when that content matches the digest the
  question was raised with. The answer carries the option and no `meaning`.
  When the content is missing, unreadable, changed or offers no options, the
  refusal says which. A need with recorded options is still answered by those
  only. A prompt answer to a question without recorded options now waits its
  turn with a program's answer to it, as one to a need with options does: if
  another answer is still being recorded after ten seconds, it's refused with
  `decision_write_failed`, nothing is written, and the command can be run again.
- **A superseding run starts with its predecessor's decision copies
  ([koto#1052](https://github.com/tsukumogami/koto/issues/1052)).**
  `koto init --supersede` copies the predecessor's reserved area into the
  successor and reports `start_copy` in its JSON: the counts, `"owed"` when
  a transient failure left the copy for the next tick or `koto session ensure`,
  or `already_complete`. Over 100,000 entries it exits 3 with
  `start_copy_over_cap`. When the copy didn't finish and couldn't be queued on
  this host, it refuses with the retryable `start_copy_unrecorded`, and the same
  command run again finishes it. A successor waits while its predecessor's own
  start-copy is owed, so a line is copied oldest first, and a copy that reaches
  a fenced run later is passed along the line to the current run.
  `koto session needed` keeps a predecessor until its successor holds the
  completion marker, including on a host that never pulled the successor.

- **A host program can attest that it ends a wait
  ([koto#1028](https://github.com/tsukumogami/koto/issues/1028)).**
  `koto wait set <name> --items <json> --ended-by-host <program>` records
  `activity_hook: host` and `ended_by: <program>` on the `wait_recorded`
  event. It is for a session that runs no koto hook, started and resumed by
  a host program that promises to end the wait before it sends the session
  back to work. Readers trust a `host` wait's `armed` and `blocking` as they
  do a `seen` wait's, and the read shows `ended_by`. `unseen` still means
  "can't tell", the session's own koto writes still end the wait as
  `activity`, and a `host` record naming no program reads `unseen`. The flag
  is refused whenever `KOTO_ANCHOR` is set (`ended_by_host_under_anchor`),
  and a program name outside 1 to 64 ASCII letters, digits, `.`, `_` or `-`
  is refused (`invalid_ended_by`); both exit 2 and write nothing. A host
  wait can read armed while a person types into the session directly, until
  the program's next pass clears it. The read stays at `"v": 1`: `ended_by`
  appears only on a `host` wait, so a log with no host wait reads exactly as
  before. `koto_session_reader::waits::ActivityHook::trusted` says which
  values a reader may trust. A reader must be on this release or later to
  trust a host wait: an older one can't parse the `wait_recorded` event and
  reads the session as having no wait in effect (`none-declared`, not
  armed). A writer can't record one from an older koto either, since
  `--ended-by-host` is an unknown argument there.

- **`koto old-forms [--json]`.** Some forms still work but are due to go
  once nothing runs them: `koto init --supersede`, `--expect-state` and
  `--carry`, `koto session import` (with `--as` and `--trust-template`),
  `koto session link --adopted-by`, `koto session anchor correct` and `koto
  session chain`. Each run of one appends a line to
  `<koto root>/_old_forms.jsonl` (mode 0600, best effort, never failing the
  command) with the forms, the time, the koto version, the directory and
  what ran koto: the parent process's command line, whether it looks like a
  script, an agent's command or a person's, and `KOTO_ANCHOR` when set.
  `koto old-forms` prints each form with its count, its last run and its
  callers.

- **`koto session list --execution-dir <dir> --steps` lists the states each
  session entered, with times
  ([koto#943](https://github.com/tsukumogami/koto/issues/943)).** Each row
  that isn't an anchor gains `steps`: `complete` and `entries`, one
  `{"state", "entered_at"}` per state the session entered, oldest first,
  the initial state and every loop or rewind included, each timed by the
  event that moved the session there. A log that can't be read to its end
  gives what was read, with `complete: false` and a `reason`. It reads the
  logs `--state` already reads and writes nothing. Under `--steps` a
  refusal is one JSON object on stderr, exit 2 for usage and 3 when the
  store can't be opened; without it the listing is unchanged.

- **`koto session chain` reads forward from a predecessor under the local
  backend ([koto#890](https://github.com/tsukumogami/koto/issues/890)).**
  A session started or linked with `--continues <P>` now leaves a pointer
  beside `P`, `ctx/koto/continued-by/<prefix>/<successor>`, and the first
  one in a sessions directory writes the stamp `.continued-by-since`. The
  chain read from `P` now lists the successor, and a chain whose newest
  member was created after the stamp reads `complete`, where before every
  local chain stopped with `pointers_predate_record`. A pointer that can't
  be written warns, the command still exits 0, and the successor's next
  tick writes it. Removing or moving aside the successor removes or moves
  its pointer. Chains whose newest member is older than the stamp still
  stop with `pointers_predate_record`.
- **`koto_session_reader` reads succession chains and dispatched reports
  ([koto#895](https://github.com/tsukumogami/koto/issues/895)).**
  `holder_chain` reads the chain of each of several names in one bounded
  read, `reports` reads a session's verified reports, and
  `names_with_prefix` lists the sessions of a seat without opening them.
  Each takes any `ChainSource`, so a dependent reads the same answer the
  verbs print without running koto.
- **`session_lookup_failed` says why, and what lets the lookup finish
  ([koto#675](https://github.com/tsukumogami/koto/issues/675)).** The
  refusal now carries `reason` and `index` beside `code` and `session`.
  `reason` is `timed_out` when a read got no answer before the lookup's
  6-second deadline or the deadline passed with prefixes left unasked, so
  the bucket may only be slow and asking again can succeed; `unreachable`
  when the bucket couldn't be reached; and `listing_failed` when the bucket
  answered a listing with a failure that persisted after koto asked again.
  `index` is `declared`, `undeclared` or `unknown`, as the lookup read the
  bucket's name index. On an undeclared bucket a name no session has needs
  the top-level listing and a listing of every workspace prefix, which on a
  bucket of many prefixes can't fit inside the deadline however often it is
  asked, so the message there names `koto session index audit` and
  `koto session index declare`, after which the lookup reads the index in a
  few requests. Exit 3 and the existing fields are unchanged. The deadline
  is unchanged too: giving the top-level listing more time inside it would
  leave none for the sweep that needs the whole listing.

- **Rules a directive carries, recorded as telemetry.** A state's new
  `directive_rules` list names the rules its directive hands the agent
  (`rule_id`, `check`, `extent` and `when_set`). Each time `koto next`
  prints that directive, it appends one `rule_delivered` event per entry
  whose `when_set` variable or capture is non-empty, after the response
  prints, with the new `via` value `directive` and `delivery: printed`.
  `koto status` records nothing, and the response is unchanged. The
  compiler checks each entry (`E-DIRECTIVE-RULE-*`).
- **`capture_allow_empty` on a `default_action`.** Beside
  `capture_stdout_as`, it delivers an empty output as the empty string
  instead of failing the tick, so a directive that interpolates it renders
  nothing. Without it an empty output fails as before. A template that uses
  neither new field compiles to the same bytes and hash; one that uses
  either needs this koto.
- **Check and evidence telemetry in the run journal.** `check_evaluated`
  gains `koto.check.reason` (why a check didn't pass: `rule_failed`,
  `undecided`, `no_finding`, `timed_out`, `spawn_failed` or `error`),
  `koto.check.not_ready` and `koto.check.pre_directive`, and
  `check_finding` gains `koto.finding.source` (`check` or `fallback`). A
  check says "not ready" by printing a line that starts with
  `::koto-not-ready::`, or, on a command gate, by exiting with a code the
  new optional `not_ready_exit_codes` field lists; it is telemetry only and
  changes no outcome, route or fallback finding. A new `evidence_field`
  record carries each enum or boolean field of the agent's evidence (a
  declared value, its digest, `other`, or `true`/`false`), never string or
  number values. In the session log, `instructions_delivered` is now
  appended for every printed directive with an additive
  `details_included`, which details suppression reads, and
  `evidence_submitted` gains an additive `exported_fields` map.
- **Command checks report rule deliveries.** A command gate's check that
  prints a line starting with `::koto-rule-delivered::` and holding a JSON
  object with exactly `rule_id`, `extent` (`summary` or `full`) and
  `delivery` (`printed` or `refused`) has it kept on `gate_evaluated` as
  `rules_delivered`, and `koto next` appends a `rule_delivered` event per
  line after its response prints. The event and its run-journal record gain
  `via` (`check_output`) and `delivery`, as `koto.rule.via` and
  `koto.rule.delivery`; a decider check's delivery carries neither.
  Malformed lines are ordinary output, and nothing routes on the record.
- **`koto review record` records document reviews as telemetry.** Four
  subcommands, `round-started`, `verdicts --file`, `decision` and
  `doc-checks --file`, append `review_round_started`,
  `review_verdict_recorded` (one per entry), `review_decision_recorded` and
  `doc_check_recorded` (one per entry) to a non-terminal session, and the
  run journal relays them as `review_round`, `review_verdict`,
  `review_decision` and `doc_checked`. Every value is checked first and
  stored in koto's words: closed sets for document type, verdict, decision
  and check outcome, a schema bucket, validated rule ids, positive counts,
  and seats and sections the template declares in the new optional
  `review_vocabulary` field (anything else is `other`). A batch holds at
  most 200 entries and a session 2,000 review events; one invalid entry
  refuses the whole batch, and errors never repeat a value the caller gave.
  Nothing routes on the events.
- **`koto review record` records a document's drafting as telemetry.**
  Three more subcommands: `rule-checks --doc-format --moment --file` (each
  check-held rule's outcome, `pass`, `fail`, `not_ready` or `error`, at
  `pre_jury`, `post_fix` or `post_create`), `section-written --doc-format
  --section --write first|rewrite`, and `fix --doc-format --answers
  jury_fail|check_fail [--round 1-50] --file` (entries of rule, section and
  the check rule that decides it, or `none`). Each call appends one event,
  `doc_rule_checks_recorded`, `doc_section_recorded` or `doc_fix_recorded`,
  and the run journal relays one `doc_rule_checked`, `doc_section_written`
  or `doc_fix_applied` record per entry, every record of a call under its
  `koto.seq` and carrying the session's state and `koto.doc.format`.
  `round-started`, `verdicts` and `decision` take an optional
  `--doc-format`, which adds `koto.doc.format` and accepts `vision`,
  `strategy` and `roadmap`, for which `koto.doc.type` is left out. The
  session cap of 2,000 now counts review entries, one per entry of a batch
  call. Checks and refusals work as for the four review events.
- **`koto review record code-round` records a code review round as its
  own kinds (koto#537).** `code-round --round <n> --head <head> --file`
  takes a JSON array of seats, each `{"seat", "model", "verdict"}` with
  `verdict` `pass` or `fail`, at most 200, and appends one
  `code_review_round_recorded` event. The run journal relays one
  `code_review_round` record (`koto.code_review.round`,
  `koto.code_review.seat_count`, `koto.code_review.head`) and one
  `code_review_verdict` per seat (`koto.code_review.seat`,
  `koto.code_review.model`, `koto.code_review.verdict`), all under the
  call's `koto.seq` and carrying `koto.state`, so a pull request review
  panel is never counted among the document review kinds. The head is
  stored only as its digest, never as the commit id given. A seat the
  template's `review_vocabulary` doesn't declare is `other`, so is a model
  outside the journal's name shape (an id with a `[1m]` suffix, say), and
  a malformed batch (a missing seat or model, an unknown verdict) is
  refused whole with nothing written. The round and each seat count against the
  session's 2,000 review entries. The document review subcommands and
  their records are unchanged.
- **`KOTO_HOME` moves the whole koto root (koto#459).** Sessions, the
  request store, `config.toml`, the terminal index, coordinator cursors,
  wake files, the decider ledger, the run journal and the root
  `koto session prune` walks all resolve from one place: `KOTO_HOME` when
  it's set, `~/.koto` otherwise, so with it unset nothing moves. Under
  `KOTO_HOME` the compiled-template cache moves to `$KOTO_HOME/cache`
  too, and a root created by a session or a cache write gets mode 0700. A test or
  trial can isolate koto with that one variable instead of overriding
  `HOME`. `koto session dir` with no name prints the resolved root without
  reading config or writing anything, and gates and default actions get
  `KOTO_HOME` when the ticking koto has it set, so a nested koto uses the
  same root. `KOTO_SESSIONS_BASE` keeps its meaning. `clippy.toml` now
  disallows `dirs::home_dir` outside `src/koto_home.rs`, so a new path built
  from the home directory fails the lint check.
- **Pin a finished session so no removal takes it (koto#441).**
  `koto session pin <name> --reason <text>` keeps a session from the terminal
  tick, the parent sweep, the same-name replace, both prunes,
  `koto session cleanup` and `koto cancel --cleanup` until
  `koto session unpin <name>`. A pin keeps its own session only, and every
  removal that keeps one names it (`kept_by_pin`, `pin` with its `source`, or
  `pin_unreadable`). A call by hand may unpin; an agent session may unpin only
  when its start was handed `KOTO_AUTHORITY=release-pin`, which the
  koto-skills start hook records in its anchor. `koto session list --pinned`
  lists every pin, and `koto session hierarchy` shows a session's pin and its
  latest release record. Under the cloud backend the pin is the bucket's own
  object: every host sharing the bucket keeps the session, a removal that
  can't check the bucket keeps it and reports `bucket_unchecked`, and pin and
  unpin write nothing else. `koto session import` carries the pin and its
  release record. The [session retention guide](docs/guides/session-retention.md)
  has the details.
- **Read a session in another workspace without importing it (koto#455).**
  `koto --workspace <id|path> status <name>`, and the same option before
  `context get`, `context exists` and `context list`, read a session under
  another workspace's prefix in the cloud bucket, in place. The read writes
  nothing to the bucket or to this host's session store and logs no
  `context_read`. Every other verb refuses the option with
  `workspace_read_only`. A missing session or workspace is reported as
  `session_not_found` or `workspace_not_found` (exit 2), and a bucket that
  can't be read as `workspace_unreadable` (exit 3).
- **A `reserved_actions` retry carries its evidence as a field (koto#405).**
  Each entry has `evidence`, the `{"retry_failed": {...}}` object its
  `invocation` submits. An agent writes it to a file and submits it with
  `koto next <parent> --with-data @<file>`, with no shell string to take
  apart; that matters behind a token-stripping prefix, where a quoted
  argument is refused. `invocation` is unchanged. koto-skills' batch
  references now point at `evidence`, and `scripts/check-inline-evidence.sh`
  no longer lets an inline `"invocation":` line through.
- **Each agent session with the koto-skills plugin opens its own anchor.**
  The plugin's start hook runs `koto session anchor open` for
  `anchor-<session id>`, linked to the anchor it inherited, and exports
  `KOTO_ANCHOR` and `KOTO_DISPATCHER_ANCHOR`, both naming that anchor, into
  the session's shells through its block of `CLAUDE_ENV_FILE`. It falls back
  to the `KOTO_ANCHOR` export line as `additionalContext` when that file
  can't be written safely. A detached watcher records niwa's reap key as the
  observed marker when it appears in the session's env files, and copies a
  `/clear` predecessor's marker. So the runs an agent session starts,
  dispatches or reads stay readable while it lives, without the agent naming
  an anchor. A test bounds the hook's synchronous part (the open and the env
  file write) at a 95th percentile under 300 ms.

- **The run journal carries what a routing decider answered, and what the
  agent answered for the same field.** `decider_consulted` now records the
  field (`koto.decider.field`), the decider's answer (`koto.decider.answer`:
  the winning declared value, or `below_threshold`, `escape` or
  `no_answer`), the declared mode for it (`koto.decider.mode`), whether it
  met its threshold (`koto.decider.threshold_met`) and the field count. A
  consultation of several fields writes one new `decider_field` record per
  field instead. When the agent answers a visit the decider didn't settle, a
  new `decider_answered` record carries its value
  (`koto.decider.agent_answer`) and the consultation's `koto.seq`
  (`koto.decider.consulted_seq`), so agreement, coverage and the
  below-threshold rate can be read from the journal. `decider_check_answered`
  is now relayed too, with the check, the criterion, the agent's answer and
  the reason the criterion fell back. Every answer is a value the template
  declares or a word koto defines: an agent's value outside the declared
  values is written `other`, and no probability is copied.
- **An `input_unavailable` consultation says why.** The `decider_consulted`
  event, the ledger's `consulted` line and the journal record now carry the
  reason (`unset`, `over_budget` or `not_text`), the declared label of the
  input that stopped it, and its size in bytes. `koto decider report` counts
  each question's `input_unavailable` consultations by reason; a ledger
  written before the reason existed reports as it did.
- **The run journal records every finding a check logs, passing or
  failing.** Each check evaluation now adds one `check_finding` line per
  distinct rule id and level among the findings its event logged, with how
  many findings had that pair, the state, the check (as `koto.check.name`,
  the path a tool that nests dotted names gives `check_evaluated`'s
  `koto.check`) and the attempt numbers.
  Error pairs come first, then warnings, then info, at most 50 lines per
  evaluation, in the same write as the evaluation's `check_evaluated`.
  `check_evaluated` gains `koto.check.finding_count`, always written (0
  included), and `koto.check.findings_truncated` when the check reported
  more findings than its event kept. `check_rule` is unchanged: it still
  counts the error rules of failing checks only. A dispute adds a
  `check_disputed` line with the state, the gate as `koto.check.name`, the
  disputed evaluation's attempt numbers (so it joins to exactly that
  evaluation), the rule id and who disputed it, never the reason. The line format stays at version 1, and tools that send
  journal lines off the host see the new kinds without a format change.

- **A passing check's warnings reach the agent as `advisories`.** When a
  `koto next` call evaluates a gate or default action that passes while
  reporting `warning` findings, the response carries a top-level
  `advisories` list, one entry per such check with its `state`, its `gate`
  (`__action__` for a default action) and those findings in the usual
  finding shape, at most 100 findings in all, with
  `advisories_truncated: true` beside it when that cap left warnings out. A
  response with none carries no `advisories` key and is otherwise unchanged. `koto next --to` and
  `koto status` never carry it, and a warning never blocks.

- **`koto disputes record` records that a finding is wrong without obeying
  it.** `koto disputes record <session> --gate <gate> --rule <rule-id>
  --reason <text> [--state <state>] [--by agent|person]` appends one
  `finding_disputed` event naming the state (the current one by default),
  gate, rule id, reason and source, and the disputed evaluation's attempt
  numbers, and prints `{"status":"recorded"}`. The
  gate must have a settled evaluation logged in that state (a polling gate
  that has only answered pending doesn't count); the rule needn't have a
  logged finding. The reason goes through koto's known-credential redaction
  before it's stored. A dispute changes no gate outcome, route or state, and
  the next `koto next` responds as it would have without it. A missing
  session exits 1; a gate not evaluated in the state (`gate_not_evaluated`),
  a rule id outside 1 to 128 bytes (`invalid_rule`), a reason outside 1 to
  1,000 bytes (`invalid_reason`) or a `--by` other than `agent` or `person`
  exits 2 and appends nothing. The event is additive: koto v0.14.1 reads a
  log holding it and reports the same current state.

- **The run journal records check evaluations.** Each gate evaluation and
  default-action run a session commits now adds a `check_evaluated` line to
  `~/.koto/_run_journal.jsonl`, with the check's outcome, attempt numbers,
  rule count and run time, followed by one `check_rule` line per error rule
  with the rule's visit and session counts. A polling gate that is still
  pending adds a `check_pending` line instead. Every check line carries
  `koto.seq`, the relayed event's sequence number in the session's log, and
  `koto.visit.seq`, the sequence number of the entry that opened its visit.
  A rule id outside the journal's name shape is written as `sha256:` and 32
  hex characters of its digest. The lines carry no check output, finding
  text, path or command. Unlike the identity records, check lines aren't
  flushed to disk on their own, so an operating-system crash can lose the
  ones written since the session's last state entry; a process crash loses
  none. `docs/reference/run-journal.md` documents the three kinds.

- **The run journal records decider calls and overrides.** Each decider
  consultation a session commits adds a `decider_consulted` line (provider,
  model, outcome, token counts, latency), each graded decider-check
  criterion a `decider_checked` line (the gate, the criterion's id, mode,
  outcome, reason, whether it blocked, tokens, attempts, latency), and each
  `koto overrides record` a `check_overridden` line naming the state and
  gate. They carry `koto.seq` and `koto.visit.seq` like check lines, so an
  override can be joined to the evaluation it moved past and decider tokens
  summed per model from the journal alone. A verdict koto reuses writes
  nothing. No line holds a probability, hash, threshold, endpoint, rule
  reference, rationale or override value.

- **The run journal records the context keys each state visit read.** When
  a visit ends (an arrival elsewhere, a rewind, a cancel, or a terminal's
  result), the journal gets one `context_reads` line per distinct key,
  reader and access the visit read, in first-read order, with the read
  count, how many reads found the key, and the first and last content
  hashes. A visit writes at most 51 such lines: past 50 tuples, one
  overflow line sums the rest. The lines come right before the
  `state_entered`, `cancelled` or `terminal` that ends the visit, carry
  `koto.seq` and `koto.visit.seq`, and never hold a context value, though
  the key's name and the content's unsalted SHA-256 can reveal what a
  session read, so the lines are host-local data to forward with care. A
  key, reader or access outside the journal's name shape is written as its
  digest. Reads made after a visit's terminal or cancel, and reads carried
  in by `koto session import`, aren't journaled.

- **The run journal records the size of each printed directive.** When
  `koto next` or `koto status` prints a non-terminal state's directive, koto
  now adds a `response` line with the state, the command (`next` or
  `status`), and the UTF-8 byte lengths of the printed `directive` and
  `details` (0 when the details were left out), never the text. Like check
  lines, it carries `koto.seq`, here the highest sequence number in the
  session's log when it was written, and `koto.visit.seq`, so a reader can
  sum the instruction bytes an agent received per visit. A chained tick
  writes one line, for the state it stopped in; terminal ticks, errors and
  refusals write none. The `instructions_delivered` event is unchanged.
  Writing the line never holds up `koto status`: it waits at most a few
  tens of milliseconds for the journal's lock and otherwise skips the line
  with the usual one warning, and it writes nothing else.

- **A session waiting on a request leg is woken when the leg changes.** Every
  write that records a leg's result (a promoted worker result, `koto request
  resolve`, or a refusal `koto init --koto-leg` records), abandons a leg or a
  whole request, or closes a request now appends one line to
  `~/.koto/wakes/<session>` for the request's coordinator of record and its
  requester, before the command that made the change returns. The wake carries
  no state, only "look again", so a lost or duplicate wake is harmless. A
  harness subscribes by watching that file, or with the new `koto request
  watch --session <id> --timeout-secs <n> [--since <cursor>]`, which exits 0
  with `woke` and a `cursor` within 1 second of the changing command
  returning, or at its timeout.
  The request group's `cli_contract` moves to 1.2. `koto request wait
  --timeout-secs` remains the way to wait with no subscriber. Wakes are local
  to one machine.

- **A `request-leg` gate routes on what another session reported.** A gate of
  type `request-leg` names a `request` and a `leg` (both may use `{{VAR}}`) and
  reads that leg from the request store: its `disposition` (`open`,
  `resolved`, `abandoned`, `missing`), whether a session is `bound`, the
  result's `source`, `status`, and `payload`, the promoted result's
  `final_state` and `template`, the payload's `outcome`, `step`, and `reason`,
  and a `valid` flag checked against an optional `expect` map. An open leg is a
  temporal block, so a coordinator waits on it without writing an arm for the
  wait, and a resolved or abandoned leg passes. A `when` clause can route on a
  key inside the payload (`gates.<gate>.payload.<key>`), the one place a
  `gates.*` path may run past three segments, and `context_assignments` can
  copy payload values into context. The gate never writes to the request log.
  A promoted leg result now records the terminal state it came from, shown as
  `result_final_state` in `koto request get`.

- **The strict reachability check exempts non-overridable gates.** Strict
  compilation requires that some gate-only transition fires when every gate
  takes its override value, so that an override can always move a stuck
  state. No override can apply to an `overridable: false` gate, so transitions
  referencing one are now left out of that check, and a state whose gate-only
  transitions all reference one is exempt. Before this, a non-overridable gate
  routed on values its default can't produce (a `request-leg` gate's
  `payload.outcome`, or a `context-matches` gate routed only on
  `matches: false`) could not compile strictly at all, since the
  `override_default` that would satisfy the check is an error on such a gate.
  Transitions on overridable gates are checked as before.

- **Transition `context_assignments` now run (koto#204).** A transition can
  write context keys when it fires: literals, `{{VAR}}`,
  `${evidence.<field>}`, and `${gates.<gate>.<path>}` (a dot path into any
  gate's structured output), alone or inside a string literal. The resolved
  values are recorded on the `transitioned` event, so they can't be separated
  from the transition, and a store write that fails afterwards is restored on
  the next `koto context get`, `koto context exists`, or context gate. An
  absent evidence field or gate path resolves to the empty string; resolved
  values are never expanded twice. Until now the compiler dropped these blocks
  without a word. **Breaking for templates that relied on that:** any
  transition key other than `target`, `when`, and `context_assignments` now
  fails compilation, and assignment references are checked against the
  state's `accepts` fields, gates, and declared variables. The W5 lint no
  longer warns for a `failure: true` terminal whose every incoming transition
  assigns `failure_reason`.

- **A gate can refuse overrides with `overridable: false`.** Until now any
  gate could be forced with `koto overrides record`, so one override on a gate
  that decides a merge or a report could drive any arm it routes, including
  arms nothing re-checks. A gate declared `overridable: false` (any gate type)
  now refuses the override with exit 2 and the typed code
  `gate_not_overridable`, with or without `--with-data`, and appends nothing;
  it reports `agent_actionable: false`; and `koto next` ignores any override
  for it already in the log and evaluates the gate for real. The field
  defaults to `true` and is omitted from the compiled JSON when `true`, so
  existing templates compile byte-identical and existing sessions' template
  hashes stay valid. Declaring `override_default` on a non-overridable gate is
  a compile error, as is an `overridable` value that isn't a boolean.
  Compatibility note: a gate declaration now rejects unknown keys, naming the
  state, gate, and key, so a misspelled `overrideable: false` can't compile
  and leave the gate overridable. A template that carried a stray key on a
  gate compiled before and fails now.

- **A terminal state can declare the result it reports.** A workflow's result
  used to carry whatever evidence was submitted on its terminal state, so the
  outcome a caller routed on was text an agent composed. A terminal state may
  now declare `result:`, a map of up to 32 keys whose values mix literal text,
  `{{VAR}}` and `${context.<key>}`. koto resolves it once, on the tick that
  lands in the terminal, and it becomes the result's `payload`; a key whose
  context reference does not resolve comes through empty and is listed in
  `payload.missing`. The result now also rides the terminal `koto next`
  response and `koto status` on a terminal session, as a new `result` field,
  alongside the places it already went: the child's log, a bound request leg,
  and the parent's `ChildCompleted`. A terminal without a map reports exactly
  what it did before.

- **`koto request attach` lets a root session answer a request leg.** Only a
  dispatched child could bind a leg, because the dispatch epoch was the only
  thing fencing it, so a workflow that runs another workflow as a stable root
  session had no way to have that session's result recorded against its
  request. `koto request attach <request> <leg> --session <name>` admits a
  root session in place of the epoch with checks that all run before any
  write, the ones that read the request inside its lock: the session isn't
  terminal or cancelled (`session_terminal`), it was built from a template
  file the leg names (`template_mismatch`), its non-`rebind` variables equal
  the leg's `inputs` (`input_mismatch`), the leg is open and unbound or
  already bound to it (a no-op), and it isn't answering another live leg
  (it moves only when its old leg was abandoned or its old request closed).
  The bind event records `attach: self` and the session's template identity,
  shown on the leg as `attach` and `bound_template`. On a self-attached leg
  `progress`, `resolve` and leg-scoped `abandon` are refused with
  `self_attached_leg` whatever `--dispatch-epoch` says; the result arrives by
  promotion from the session's terminal tick, including under
  `--no-cleanup`. A leg's `template` may now be a list of up to eight names,
  the leg view gains the `refused` result source (written only by koto's own
  refusal write, never by `resolve`), and `koto init` records the source
  template's file name on the session header as `template_source_file`. The
  request contract moves to 1.1; a dispatched child passed to `attach`
  binds exactly as `bind` binds it, and `bind` is unchanged.

- **`koto init` can attach, replace, and answer a request leg in one call.**
  A skill that reopened the same named session on every invocation had to
  read it first and pick between creating, resuming and cleaning up, and a
  finished session left behind by an earlier run blocked the name outright.
  Four new flags make that one step with one of four outcomes, reported as
  `outcome` in the output: `created`, `attached`, `replaced`, or a typed
  refusal. `--vars-file <path>` takes the variables as a JSON list of
  `["KEY", "VALUE"]` pairs, so a repeated key is refused as `duplicate_var`,
  and validates them before the name is looked up. `--replace-terminal`
  replaces a finished session and returns its `replaced_result`, refusing a
  running one (`session_live`). `--attach-live` joins a running session when
  it was built from a template file of the same name (`template_mismatch`),
  its new origin record matches the caller's worktree and session store
  (`origin_mismatch`), and every explicitly passed non-`rebind` variable
  equals the recorded one (`var_mismatch`); it then re-applies the
  `rebind: true` variables. `--koto-leg <request>:<leg>` binds the session to
  a request leg with every `koto request attach` check. All checks run
  before any write, and writes follow in a fixed order (create or replace,
  bind, rebind), so a refused or stale invocation changes nothing. Under
  `--koto-leg` every refusal is also recorded on an open, unbound leg as
  `result_source: refused` with a `{outcome, reason, var, recorded,
  requested}` payload, without changing the command's output. Every new
  session's header now carries `origin`; sessions created by earlier
  releases have none and are refused by `--attach-live` until they finish or
  are removed. Plain `koto init` without these flags behaves as before.

- **Template variables can declare `values:`, `pattern:`, and `rebind: true`.**
  A variable used to accept anything the character allowlist allowed, so a
  skill that needed `--intent` to be `continue` or `stop` had to check it in
  prose. Now `values:` names a closed set and `pattern:` a regular expression
  matched against the whole value, and both are enforced at `koto init` and on
  batch child spawns. A refused value exits 2 with no session and a typed
  `code` in the error body: `invalid_var` (with `var`, `value`, and
  `constraint`), `duplicate_var`, or `unknown_var`; the existing `error` text
  is unchanged. The compiler checks the declaration itself: a default must
  satisfy the constraint, an optional variable with no default needs a
  constraint that accepts the empty value, `values:` and `pattern:` are
  exclusive, and an unknown key in a variable declaration (a misspelled
  `valuez:`) is now a compile error instead of being dropped. `rebind: true`
  marks a per-invocation setting that a later attach re-applies on a live
  session; the engine records that as a new additive `variables_rebound` event,
  which the variable fold reads in order. The only command that rebinds a
  variable is an accepted `koto init --attach-live`. Templates that declare
  none of the new keys compile to byte-identical output, so existing sessions'
  template hashes still match.

- **`koto session rebind` moves a session whose checkout moved.** Execution
  anchoring shipped in 0.12.0 with the enforcement but not the repair: both
  refusals told the user to run `koto session rebind <session> --to <dir>`,
  and no such subcommand existed, so a developer whose checkout genuinely
  moved was refused and then sent to a command that did nothing. The verb now
  exists. `koto session rebind <name> [--to <dir>]` canonicalizes the target,
  defaulting to the directory it runs in, writes it to the session header,
  and appends an `execution_anchor_rebound` event carrying the directory the
  session left and the one it landed on, so a move is audited rather than
  silent. It is the only verb that changes an anchor, it works on a session
  created by another session exactly as on any other, and rebinding a child
  does not move its parent. Rebinding to the directory a session is already
  bound to appends nothing and reports `"rebound": false`; a target that does
  not resolve, names a file, or belongs to an unknown session is refused with
  the anchor left alone.

- **`koto session recover` brings back sessions the layout migration had to
  set aside.** The migration from the old per-repository layout flattens
  `sessions/<repo-id>/<name>/` into `sessions/<name>/`. A name reused across
  repositories has several sources and one destination, so only one of them
  can keep the name; the rest are moved into
  `sessions/.migration-conflicts/<repo-id>/<name>/`, where they are preserved
  and unreachable — not listed, not resumable, not nameable. One install
  reported a thousand sessions in that state. `koto session recover` reports
  what is in the quarantine, and `--apply` moves it back into the session
  list in one run; `--session <name>` narrows it to one workflow. A session
  returns as `r<repo-id>-<name>`, which is unique per originating repository
  and, because a session's parent is the dotted prefix of its own name, keeps
  a parent and its children pointing at each other. Recovery moves and never
  deletes, never writes over an existing session, and is safe to re-run. The
  migration now closes with one line naming the command.

### Changed

- **A person's answer is recorded only where the asking session runs
  ([koto#1319](https://github.com/tsukumogami/koto/issues/1319)).**
  `koto decisions answer` no longer records a person's answer for a session
  that runs in another koto home, signed or not; give the answer on the
  machine where the session runs. It exits 2 with `session_elsewhere`, naming
  the machine when it's known, or 3 with `session_place_unread` when koto
  can't tell where the session runs, and writes nothing. This holds for a
  prompt, a typed reply and a program. A session in a local store isn't
  looked up. A person's answer for a session of another store is refused with
  `store_mismatch` even under `--allow-store-mismatch`. A session's own
  answer, a settle and a withdrawal are as before.
- **On a bucket that carries a valid `koto-names/_complete`, a cloud lookup
  trusts the name index
  ([koto#609](https://github.com/tsukumogami/koto/issues/609)).** A name
  with no local copy reads as not-found after the own-prefix listing, the
  index listing and a GET of the declaration, three requests in two round
  trips however many workspace prefixes the bucket has; a session the
  index names is still confirmed by listing its prefix. A failed index or
  confirming listing is "can't tell" rather than not-found. This is the
  one reply that changes, and only on a declared bucket: a session only an
  older release wrote, with no index entry, reads as not-found from other
  prefixes. A missing, oversized or malformed declaration reads as
  undeclared and every reply stays as before. `cloud-index.json` now
  decides which requests a lookup starts: a remembered declaration skips
  the top-level listing, and one younger than
  `session.cloud.check_window_secs` skips the declaration read too. When
  that read gets no answer, the remembered declaration stands for up to 10
  minutes after the last read that did, and never with a check window of
  0. A name with more than 256 index entries is swept as before. The write
  path reads the bucket, never the memo.
- **A cloud lookup of a name with no local copy reads the name index first
  ([koto#608](https://github.com/tsukumogami/koto/issues/608)).** Beside
  the bucket's top-level listing, koto now lists `koto-names/<name>/` and
  reads `koto-names/_complete` in the same round trip, and confirms each
  prefix the index names by listing it. A confirmed hit answers without
  listing every other workspace prefix; a miss still lists every prefix the
  index didn't already rule out, so a session only an older release wrote is
  still found and no reply changes. A not-found costs two more requests than
  before, in the same round trip. A failed index listing or declaration read
  changes nothing, and a hand-planted `koto-names/_complete` is read but not
  acted on yet. The answer is kept in `cloud-index.json` beside the local
  session store, with no credentials in it. When that sweep of every prefix
  takes longer than two seconds, koto prints a one-line hint on stderr
  naming `koto session index audit`, which arrives in a later release;
  stdout and the exit code are unchanged. Every request to the bucket now
  sets rust-s3's 60-second request timeout explicitly.
- **A cloud `koto next` pushes its session once, before it returns.** The
  tick's own event appends, header rewrites and the evidence it copies into
  context now wait in the session's batch with its commands' writes, and the
  flush on the way out pushes the keys, the manifest, the state file and
  `version.json` once. A tick used to push the whole state file after almost
  every event it appended, so its upload grew with the number of events
  times the state file's size. Every tick that writes now pays the batch's
  fixed cost (the batch-open marker's PUT and DELETE, and the flush's version
  and migration checks), and a tick killed before its flush leaves the batch
  open: `koto session import` refuses the session until the next koto command
  on that host pushes it. The local backend is unchanged.
- **End-of-run removal no longer removes a session with a link or
  lineage.** The tick that lands a session in a terminal state now keeps
  it, with or without `--no-cleanup`, when it has a link of its own, a
  `parent_workflow`, a `chain/parent`, or another session naming it
  (`"retention": {"retained": true, "reason": "hierarchy"}`), and `koto
  session prune` reclaims it once its hierarchy is released past
  `retention.keep`. A lone session is still removed at its success
  terminal, and the check reads no retention setting, so no tick fails on
  one. A parent kept this way keeps its terminal children too: the sweep
  that removed them removes nothing, and the response lists them in
  `kept_children`, each with the links and lineage that keep it.
  `koto init --replace-terminal` on a finished session whose hierarchy the
  rule keeps moves it and its koto subtree aside to `<name>_r<N>` instead
  of deleting them, and its answer gains `moved_to`; a released one is
  replaced as before. A live descendant refuses the replace with the new
  `replace_held_live`, and a move that fails partway is undone and refused
  with `replace_failed`.
- **Both prunes apply the hierarchy retention rule.** `koto session prune`
  judges every session with the engine behind `koto session hierarchy`:
  rule `a` is now "alive" (a running or unreadable session, or an open
  anchor), and rules `b` and `c` are replaced by rule `h`, which keeps a
  session whose hierarchy has a live member, is inside `retention.keep`
  since its release instant, or holds something unreadable; its entry
  carries the hierarchy's JSON. A finished session is no longer removed the
  moment it stops: its hierarchy goes whole, once the retention has passed.
  Filters narrow the candidates only, `--older-than` measures from the stop
  instant instead of the last event, apply re-judges each hierarchy under
  its members' locks, and `--apply --plan` refuses only when it would
  remove something the plan didn't name (what it now keeps is skipped and
  listed). `koto workspace prune --root` removes only the subtree members
  the rule releases and lists the rest with reasons; `--force` passes the
  terminal-state gate but never the rule. Both prunes list stale observed
  anchors with their close commands, refuse a malformed retention setting
  (exit 2) and remove nothing when the store can't be read (exit 3).
  `koto session cleanup` and `koto cancel --cleanup` still remove, and now
  name the other live members of the hierarchy in `live_members`, with a
  warning on stderr.
- **`koto status` answers for a session koto removed.** koto removes a
  session at its success terminal (unless the tick passed `--no-cleanup`),
  and a parent removes its kept terminal children. Before either removal
  koto now writes a finished record to `.finished/<name>.json` under the
  sessions directory, and `koto status` on that name exits 0 with
  `removed: true`, `current_state`, `is_terminal: true`, `result`,
  `finished_at`, `session_id` and `execution_dir`, where it used to exit 2
  with `not found`. A caller that read exit 2 as "the run is gone" should
  read `removed: true` instead. `not found` now means no session and no
  record: the name never existed, a person removed it with
  `koto session cleanup` or `koto cancel --cleanup`, or `koto session
  prune` removed its record. Creating a session under the name, or a rewind
  moving a child session to it, deletes the record.

- **Gates and default actions run in an environment fixed when the session
  is created (koto#261).** Until now every command gate and default action
  ran as `sh -c` with the whole environment of whatever process called `koto
  next`, so a shim first on one shell's `PATH`, an exported shell function, or
  a `HOME` whose `.gitconfig` defines an alias could change a gate's verdict,
  even on a gate marked `overridable: false`. Now every command runs as
  `/bin/sh -c`, with standard input at end of file, in a cleared environment
  holding only: the live value, on each tick, of each name on koto's default
  list and each name the template declares in `pass_env:`; then `PATH`, `HOME`
  and `XDG_CONFIG_HOME` as recorded when the session was created (an unset
  `PATH` becomes `/usr/bin:/bin`); then `KOTO_TICK_SESSION` and
  `KOTO_SESSIONS_BASE`, set by koto. The default list covers the user and
  locale names, `TZ`, `TMPDIR`, `TERM`, `CI`, the XDG directories, TLS
  certificate paths, `SSH_AUTH_SOCK`, the `gh` and GitHub token and host
  names, and the proxy variables; the exact list is published in
  [What a command's environment is](docs/guides/default-action-authoring.md#what-a-commands-environment-is).
  `koto init` (every top-level form) makes the record, and a child, including
  one from `koto session start`, copies its parent's. `PATH` loses its empty and relative
  entries, a recorded value that contains a token's or proxy URL's value is recorded unset,
  and the `koto init` response reports both in a new `environment` object. The
  record can't be changed; the remedy for a wrong one is a new session (`koto
  cancel --cleanup <name>`, then `koto init`). A session created by an earlier
  koto adopts a record on its first `koto next`, from the ticking process,
  with an `environment_adopted` event and a one-time notice on the directive.

  A template declares extra names in a new top-level `pass_env:` list. Their
  values are read live and never recorded. `BASH_ENV`, `ENV`,
  `GIT_SSH_COMMAND`, `GIT_ASKPASS`, `GH_CONFIG_DIR`, and names starting
  `BASH_FUNC_` or `GIT_CONFIG` can never be passed: declaring one is a compile
  error, and koto filters them again at run time. Declaring a name koto sets
  itself compiles with warning W7.

  When a gate or action fails and a recorded value that existed at creation
  no longer exists, or the command wasn't found (exit 127, or the shell's
  `not found` message), the
  `koto next` response's directive opens with a note naming the gate or
  action, the missing values or the recorded `PATH`, and the remedy. Stale
  values with no failure get a notice, and a refused `--to` carries the note in
  its message. Gate evidence and action output are unchanged. `koto init
  --attach-live` from a shell whose `PATH`, `HOME` or `XDG_CONFIG_HOME`
  differs from the record still attaches, prints one stderr warning, and adds
  `environment_drift` to its output, naming the variables and never their
  values.

  **Breaking for templates whose commands read other variables.** A gate or
  action that reads a variable outside the default list now finds it unset.
  Declare the name in the template's `pass_env:`, or, for this release only,
  create the session with `koto init --legacy-environment`, which records that
  the session's commands run with the caller's whole environment as before.
  The flag is set only at creation, is refused with `--parent`, and **will be
  removed in the next release**, once shirabe's test harnesses have migrated
  off it. A gate that relied on `.` or another relative `PATH` entry must spell
  the path.

- **A session that reaches a failure terminal is kept, and keeping a session
  no longer withholds its result.** A tick that lands a session in a state
  declared `failure: true` no longer removes it, root or child, with or without
  `--no-cleanup`, so a parent's `retry_failed`, `koto rewind`, `koto status`
  and `koto context get` (a `failure_reason`, a skill's running record) still
  work after the failure. Every arrival at a terminal now records the result on
  the session's own log, writes the terminal-index entry and appends
  `ChildCompleted` to the parent, once, whether or not the session is kept, so
  `--no-cleanup` means only "keep the session": a child that passes it still
  delivers its result, and the parent's gate reports `results_in: true` for any
  parent shape. A child parked by an earlier koto without a recorded result
  delivers on its next tick. The `koto next` terminal response gains a
  `retention` field: `{"retained": false}`, `{"retained": true, "reason":
  "failure_terminal"}` or `{"retained": true, "reason": "no_cleanup"}`. When
  koto removes a parent at its terminal, or `koto init --attach-live
  --replace-terminal` replaces one, it first removes the parent's terminal
  descendants, never one that is still running, has anything running under it,
  can't be read, or has a request leg still waiting for its result. Kept
  sessions otherwise stay until `koto workspace prune` or `koto session
  cleanup` removes them.

- **`RequesterWoken` is now delivered.** The wake-candidates pass in `koto
  next` still records `RequesterWoken` with the same fields and the same
  `(child, epoch)` deduplication, but instead of printing a "not yet wired"
  line it rings the requester's wake file, through a new `SignalWaker`.
  `LoggingWaker` is removed.

### Removed

- **Unused lineage commands.** No known caller runs these,
  so they are gone: `koto init --continues PRED` without `--supersede` (the
  flag now requires it), `koto init --continues-from`, `--replaces`,
  `--abandon-tick` and `--wait`; `koto session replace`; `koto session link
  --continues`, `--continues-from` and `--adopter-prefix`; `koto session
  identity`; `koto session rebind --whole` and its `--wait` (plain `koto
  session rebind NAME --to DIR` stays); `koto session recover --apply` and
  `--session` (`koto session recover` now only reports what the old-layout
  migration set aside); `koto session start` without `--needs-agent` (a plain
  child session is opened with `koto init --parent`); and `koto session prune
  --source-retired`. Logs those commands wrote still read as before: the
  whole-move events, `origin.whole_epoch` and `whole_parts_owed`, and fences
  marked `replaced` keep their meaning, and the `whole_epoch` fence still
  applies. With `--whole` gone, the race in
  [koto#818](https://github.com/tsukumogami/koto/issues/818) between a
  supersede and a whole move's later parts can no longer start.

### Fixed

- **A person's answer can be recorded in the anchor that asked
  ([koto#1282](https://github.com/tsukumogami/koto/issues/1282)).** An agent
  session that drives no workflow asks a person in its anchor, and the person
  answers in the same conversation. `koto decisions answer <anchor> <id> --in
  <anchor> --by person:<handle>` refused that answer, so the question stayed
  open. It now takes one given with `--prompt` or `--typed`, and only from the
  conversation the anchor was opened for: evidence from another agent session
  is refused with `prompt_unverified`. When the anchor's log doesn't say whose
  it is, the answer is refused with `agent_session_unknown`. Under the cloud
  backend it goes through the same check of where the asking session runs as a person's
  other answers. A session's own answer is still refused there, and so is every
  `answered` answer whose `--in` names a workflow session that asked. When the
  anchor is removed, its answer goes with it: a copy left elsewhere doesn't
  stand for the question. The message that keeps a session for a person's answer
  to its own question no longer says that the answer was entered through a
  program, not even when it was. `koto decisions answer --help` says when `--in`
  may name the asking session.
- **`koto decisions answer` no longer reports a person's answer as recorded when it
  won't count ([koto#1489](https://github.com/tsukumogami/koto/issues/1489)).** When
  koto can't confirm on this machine that it checked a person's answer, it now
  records nothing and exits 3 with `decision_write_failed` and the reason, where it
  used to print `in-effect` with a warning on stderr. Once the cause is fixed, the
  same answer can be given again; a typed reply has to be typed again if a later
  turn has started or 15 minutes have passed. The output of a person's recorded
  answer now has `settled_by` and `reading`, as an answer through a program already
  had.
- **An unfinished last line no longer stops every later write to a session
  ([koto#1368](https://github.com/tsukumogami/koto/issues/1368)).** A koto
  that was killed, or ran out of room, while it wrote an event could leave
  part of a line at the end of the session's log. Every later command that
  writes then failed with `failed to parse last event line`, and under the
  cloud backend the line could reach the bucket. A command whose append fails
  now takes back what it wrote of the line. When a line is left behind all
  the same, the next command that writes cuts it off and records a
  `log_tail_cut` event in its place, and `koto session flush <name>` does so
  without writing anything else. When the flush can't cut the line on this
  host while something is owed to the bucket, its `push_owed` answer has the
  new `reason` `concurrent_access` (another koto process is writing the
  session) or `local_failure` (a full disk, a log that can't be written).
  Pushes send whole lines only, and a bucket
  copy that ends in an unfinished line doesn't replace a whole log. A host
  that takes such a copy gets its whole lines and says once on stderr what
  was left out. The next `koto next` says what was lost in `tail_cut` (and
  `tail_cuts`, when there is more than one cut) and records that it did in a
  `log_tail_seen` event. Until then the session is kept: a last tick answers
  `retention.reason: "tail_cut"`, `koto session prune` keeps it under rule
  `l`, a tree's `kept_children` lists it, `koto init --replace-terminal`
  moves it aside, and `koto session needed` answers that its path is needed,
  unless the session was imported into another workspace. `koto session
  cleanup` and `koto cancel --cleanup` remove it and warn, and so does a
  batch tick that replaces a running child with a skip marker. `koto session
  workflows` answers `complete: false` with the stop `truncated_tail` while
  a log it reads ends in such a line. `koto session import` and
  `koto init --supersede` still refuse a bucket copy that ends in one
  ([koto#1423](https://github.com/tsukumogami/koto/issues/1423)). Update
  every host that shares a bucket at about the same time: an older koto
  skips the two new events but gives a session no protection for them. While
  one of your machines still runs an older koto, its last `koto next` can
  remove a session whose lost line nobody has seen yet; use `--no-cleanup`
  there until it's updated.
- **A run moved aside and then replaced keeps its decisions
  ([koto#1482](https://github.com/tsukumogami/koto/issues/1482)).** After
  `koto init --replace-terminal` moved a run to another name and
  `koto session replace` replaced it there, `koto decisions raised` and
  `koto decisions history` no longer found its questions and answers,
  `koto decisions list` showed its records as unreadable, and
  `koto session cleanup` refused it because it couldn't read them. They now
  read as before the replace, and the listings of open questions count them
  again. Nothing stored changes, so a run already in this state reads right
  too. A record of another session with the same name is still refused.
- **A restarted session records the machine it was restarted on
  ([koto#1457](https://github.com/tsukumogami/koto/issues/1457)).** A session
  started by `koto session replace <name> --restart` recorded no machine name,
  so `koto dashboard` couldn't say where it runs. It now takes the name of the
  machine the command runs on, as a session made by `koto init` does. One that
  an older koto restarted stays without a name. As for a session made by
  `koto init`, a person's answer is refused with `session_place_unread` when
  the session's last step has no koto home id and the recorded machine isn't
  the one that wrote to it last, until the next `koto next` where the session
  runs. If that home's id file is damaged or was copied from another machine,
  a person runs `koto session new-home-id` there first.
- **A cancelled batch child no longer holds up its batch
  ([koto#1380](https://github.com/tsukumogami/koto/issues/1380)).** After
  `koto cancel <child>` the parent went on counting the child as running, the
  tasks behind it stayed blocked, and the batch never ended. The parent now
  counts it as failed, and the tasks behind it get what the batch's
  `failure_policy` gives them. Its gate entry has `reason` and `reason_source`
  `cancelled` and no `failure_mode`. A question or an answer in the child stays
  there. `retry_failed` refuses a call that names a cancelled child with the
  new reason `child_cancelled` and writes nothing, and koto offers no retry for
  such a child or for a task skipped because of it. The child's session has to
  stay until the batch has ended and no retry of another task will open it
  again; if it's removed earlier, the parent reports it as missing and waits
  for it, as before. A batch that is waiting for
  a cancelled child today goes on at the parent's next `koto next`. A
  `children-complete` gate on children started without a batch counts a
  cancelled child as failed too.
- **More questions raised in another koto home are listed
  ([koto#1442](https://github.com/tsukumogami/koto/issues/1442)).**
  `koto decisions open --person <handle> --at <position>` missed a session
  held by another home in two cases. It didn't read below a workflow it had
  reached through its anchor, so an anchor dispatched from there was left out
  with all it holds. And a session's holds pointer that the bucket refused, or
  lost later, was not written again. `koto next` under an anchor and
  `koto session anchor open` now compare the sessions the anchor holds in this
  home with the pointers in the bucket and write the missing ones, those of
  the closed anchors before it included. `koto init` names the pointer of a
  new session in its JSON as `pointer_owed` when the bucket refused it. For
  that it waits for the bucket before it prints: when the bucket doesn't
  answer, the JSON comes up to 5 seconds later than before, though the whole
  command ends sooner. An init that attaches to a running session, and a
  repeated `koto init --supersede` that finds its successor there, print first,
  as before, and only warn on stderr. `koto next` waits 5 seconds at most for
  the pointer of its own session, then warns, and a later one writes it. Under
  `--offline` nothing is compared.
  After the update, old questions that are still open can show up at the top
  all at once.
  A home where koto no longer runs writes no pointer; the guide says how to
  check there.
- **A `koto context add` that couldn't write its event says so
  ([koto#1340](https://github.com/tsukumogami/koto/issues/1340)).** Under the
  cloud backend, an add that stored its content and couldn't write the
  `context_added` event to this host's log printed `push_owed` with
  `applied: true` and advised a flush, which sent the content and left the
  event missing. On either backend the add now exits 3 with an error that says
  the content is stored and what became of the event: not written, and the same
  command adds it; not in the log, whose last line is unfinished, which
  `koto session flush <name>` cuts off, or which holds a line that can't be
  read; or in the log and not confirmed on disk. The add leaves no push of the
  log owed for an event that isn't there, unless it repaired the end of the
  log before it failed. An
  add whose event is written and whose push failed still prints `push_owed` with
  `applied: true`.
- **A question prompt that ended without an answer is no longer recorded as
  one ([koto#1344](https://github.com/tsukumogami/koto/issues/1344)).** A
  prompt that was skipped, dismissed or closed after a wait can still leave an
  accepted result, and `koto decisions answer --prompt` recorded the text in it
  as the person's answer. It now exits 2 with the new code
  `prompt_unanswered`, writes nothing and leaves the question open. Other
  questions on the same card that were answered are still recorded. A result
  with no entry for the question moves from `prompt_unverified` to the new
  code. `koto owner trust` refuses such a prompt with `owner_turn_required`.
- **An answer given in a hosted session is no longer stored as given in a
  terminal ([koto#1343](https://github.com/tsukumogami/koto/issues/1343)).**
  When the harness's record shows that another program hosts the session,
  `koto decisions answer` with `--typed` or `--prompt` now stores the person's
  answer with surface `hosted`. A record that doesn't show it still gives
  `terminal`. Such an answer reads, counts and closes the question as before,
  an older koto reads it too, and answers already stored don't change. Only
  koto writes the value: `--surface` refuses it, as it refuses `program`.
- **A parent no longer removes a running batch child that holds an open
  question ([koto#1364](https://github.com/tsukumogami/koto/issues/1364)).**
  When a task that a running child waits on failed or was skipped, the
  parent's next `koto next` replaced the child with a skip marker without
  looking at what it held. An open question raised in it was gone, and nobody
  was told. The parent now makes the check `koto session cleanup` makes. A
  child that holds a question, an answer or a pass-up, or whose decisions
  can't be read, keeps running, the tasks behind it stay blocked, and its
  entry in `scheduler.materialized_children` has a new `kept` object that
  names the question and says what frees the child. Every later `koto next`
  of the parent checks again. Replacing a skip marker, by `retry_failed` or
  once its task can run after all, still doesn't check.
- **A command that wrote nothing reports its own error, not another's push
  ([koto#1199](https://github.com/tsukumogami/koto/issues/1199)).** Under the
  cloud backend, a command that failed before it wrote anything, such as a
  `koto context add` refused because the state log was busy or a
  `koto context remove` given a key koto can't store, printed
  `push_owed` with `applied: true` when another command's push of the same
  session was still pending. It now prints its own error with its own exit
  code. If the session still owes a push, one line on stderr says so and
  names the `koto session flush` that sends it. A write the bucket refused
  isn't counted as made, and neither is the push of something an earlier
  command left owed. A `koto init` refused because another one took its name
  while it ran says that the session already exists; with `--parent` or
  `--supersede` it names the session whose log keeps an entry it wrote before
  that. A command that
  failed after it may have written still prints `push_owed`, and so does one
  that succeeded while another command's push is owed.
- **A refused answer in a home whose id can't be used says what helps
  ([koto#1466](https://github.com/tsukumogami/koto/issues/1466)).** In a koto
  home copied to a machine with another name, `koto decisions answer` could
  refuse a person's answer with `session_place_unread` and advise one `koto
  next`, which didn't help. The message now says first that a person can give
  the home an id of its own with `koto session new-home-id`. When the id file is
  in order and the system gives no identifier to check it against, it says to
  run `koto next` once the identifier is back. Only the messages change: the
  same answers are refused as before, with the same code, `reason` and exit
  status.
- **A `koto context add` that is killed or runs out of disk keeps the old value
  ([koto#375](https://github.com/tsukumogami/koto/issues/375)).** The add wrote
  over the key's file in place, so one that stopped half way left the key empty
  or cut short, and under the cloud backend the next push could put that in the
  bucket, or delete a value another host had written. An ordinary `koto next`
  whose action ran the add was affected too, not only a write window. The new
  content now goes to a temporary file that replaces the old one whole, and an
  add that fails takes back what it had recorded as owed. It exits 3 with its
  own error and no longer advises a flush. `koto session resolve --keep remote`
  and `koto config set` and `unset` replace their files the same way, and the
  resolve refuses, writing nothing, when a context key changed on this host
  while it read the bucket. A flush gets past half a line that a stopped write
  left in a write window's record. An add takes up to about twice as long as
  before on a local store, since it now flushes the content to disk once. After
  a power loss the old value can come back.
- **A push that keeps losing races is owed, not a conflict
  ([koto#1325](https://github.com/tsukumogami/koto/issues/1325)).** When the
  bucket's copy of the state log moved twice under one push, koto reported a
  `session conflict` without comparing the two logs, and advised
  `koto session resolve --keep` although the logs hadn't diverged. It now
  compares every copy it meets, up to four tries in all. A copy that holds
  the whole push ends it as done, and one the push extends is replaced. When
  the copy keeps changing under every try, the log stays owed as `push_owed`
  with `reason: unreachable`, and the next push carries it. Logs that
  diverged are still refused as a conflict, at any try.
- **A background action keeps its output when a leftover process holds the
  pipe open ([koto#1201](https://github.com/tsukumogami/koto/issues/1201)).**
  When the command left behind a process koto couldn't stop, such as one that
  called `setsid` on macOS, with stdout or stderr still open, koto waited 5
  seconds and then delivered that stream as empty, with no sign of the loss.
  It now delivers what it had read, and sets `stdout_truncated` or
  `stderr_truncated` for that stream. The text may stop anywhere, so when it
  ends in the first 8 or more bytes of a known credential, with or without
  line breaks after them, koto masks those bytes. A shorter piece stays as it
  is, and in a stream over 64 KB koto may not see the end. The wait is still 5
  seconds. An action with `capture_stdout_as` never delivers a stdout cut off
  this way: it fails as `redacted` when the text holds a redaction marker, else
  as `too_large` over 4096 bytes, else as `disallowed_character`, since koto's
  `[output truncated]` note is part of the text. Before, it failed as `empty`,
  or with `capture_allow_empty` went on with an empty value. The masking rule
  for the end of the text also holds for any action, gate or check koto stopped
  at its timeout.
- **koto looks for a known credential without its closing white space.** A
  stored value can end in line breaks, spaces or tabs, for example when it was
  read from a file, and commands usually print it without them. koto masks it
  in the output of an action, a gate or a check with or without them, if 8 or
  more bytes are left, and white space after it stays in the text. koto also
  looks for a token or the value of a proxy variable this way when it decides
  whether to leave `PATH`, `HOME` or `XDG_CONFIG_HOME` out of a session's
  recorded environment. White space at the start of a value counts as part of
  it.
- **koto masks the start of a credential when a process left behind held the
  stream ([koto#1453](https://github.com/tsukumogami/koto/issues/1453)).**
  When the command of a background action has exited and a process
  still holds its stdout or stderr open, koto ends the processes it can and
  masks the first 8 or more bytes of a known credential at the end of that
  stream, with or without line breaks after them. When it masks something in
  stdout, an action with `capture_stdout_as` fails as `redacted`, also when the
  text was complete. The stream isn't marked as truncated for this. In a stream
  over 64 KB koto may not see the end, and then the start of a credential there
  stays.
- **`koto decisions history` names the records it can't read
  ([koto#1245](https://github.com/tsukumogami/koto/issues/1245)).** When part
  of what it looks for couldn't be read, the history was just shorter. It now
  always prints `unread`, a list of `{machine, part, reason}` in the form
  `koto decisions open` uses, which is empty when there is nothing to name.
  It names an index, session or record the bucket or this machine couldn't
  give, a damaged copy of an answer that this machine holds, and a bucket
  that wasn't asked because the store is local.
  An index that isn't marked complete has a fixed `part` of its own,
  `completion mark of the index of aimed records`. The exit code and the
  other fields don't change. A session held here is now also compared with
  the bucket's copy, so a record this machine lacks is added, and sessions
  are told apart by their id. For an inherited question, the original's
  records are read too. The history `koto decisions inherit` stores carries
  the same list, unless the child is held here only as a copy.
- **The plugin's wait hook reads its input again, and a blocking question
  stays blocking ([koto#1451](https://github.com/tsukumogami/koto/issues/1451)).**
  On Linux, `hooks/pre-tool-use-wait.sh` couldn't read the payload Claude Code
  hands it through a socket and did nothing: every wait read
  `activity_hook: unseen`, and no tool call ended one. It now reads the payload,
  so a declared wait reads `seen` and ends at the session's next tool call.
  A subagent's tool call doesn't end it.

  An open question a wait names in a `need` item now reads `blocking: true`
  until it's answered or withdrawn, or until the session takes that back with
  `koto wait clear` or with a new `koto wait set` that doesn't name it. Before,
  the wait's end made it non-blocking, whoever made the call that ended it. A
  question a state's `wait:` marker named stops when the workflow leaves the
  state; while it stays there, every question the marker comes to name is added,
  and a `clear` holds until the next `koto next` that records the state's wait
  again. Nothing a host program does with `--ended-by-host` takes the mark back.
  `koto wait set` and `koto next` say on stderr when a question newly becomes
  blocking, and `koto wait show` exits 3 with `store_unreadable` when koto
  can't tell. `koto wait clear` works for this after the wait has ended too. A
  wait a subagent records with `koto wait set` as a command of its own, under
  its parent's `KOTO_ANCHOR`, no longer takes the place of the parent's wait. It
  reads `activity_hook: unseen`, and no tool call ends it.

  After the update, open questions whose wait a tool call ended earlier read as
  blocking again, all at once. Programs that link `koto-session-reader` need
  this version to compute the same answer. One whose `Lookups::open_needs`
  lists the questions of a continued run's earlier sessions has to implement
  `Lookups::earlier_logs` too: without it, those questions read non-blocking.
- **`koto decisions open` reads this machine's own sessions from disk
  ([koto#1250](https://github.com/tsukumogami/koto/issues/1250)).** Under the
  cloud backend, the read with `--person` and `--at` lists what the bucket
  holds of each session below the position that this machine also holds. When
  the listing shows that the copy here is current, koto reads the session from
  disk instead of fetching it. A session whose copy can't be checked, say
  because the listing doesn't answer or isn't complete, is named in `unread`
  under this machine's name, and `--gate` doesn't pass. Its reason is `this
  machine's copy couldn't be checked against the bucket`, or says which
  deadline passed.
- **`koto decisions open` reads below sessions only this machine's links lead
  to ([koto#1250](https://github.com/tsukumogami/koto/issues/1250)).** Under
  the cloud backend, children and held workflows of such a session that only
  the bucket knew were left out without a word, so `--gate` could pass while
  one of them had an open question. They're now read, or named in `unread`.
  The same goes for a session that records no store prefix, when looking up
  its place in the bucket fails or finds a copy in two places. Those lookups
  now run side by side within the read's 20 s. A session below that has the
  name of one koto already took from another place is named in `unread` too,
  unless it's the source `koto session import` left behind for that copy.
  The new reasons in `unread` for these cases are `the session's place in the
  bucket couldn't be looked up`, with what went wrong after it, `two places in
  the bucket hold a copy of it, and koto can't tell which one is the
  session's` and `a session of that name was already taken from another place,
  and this copy may hold records that one lacks`.
  The machine rule under the cloud backend is now: the position is listed
  under this machine; a session a pointer led to under the one the pointer
  names or, when read from disk, the one its log names, and the pointer's again
  when the log names none or the bucket's version record differs from the one
  here; a workflow a pointer led to under the machine of the session that holds
  it. A linked session's questions are listed under the machine its log names,
  or `machine not known`. The local backend still lists everything under this
  machine.
- **`koto decisions open --gate` doesn't pass when looking up the position's
  place in the bucket fails or finds two copies
  ([koto#1250](https://github.com/tsukumogami/koto/issues/1250)).** `koto
  decisions open --person <person> --at <position>` looks up where the bucket
  keeps the position itself when its log doesn't say. When that lookup failed
  or found two copies, koto read under the current folder's place instead, and
  what only the bucket holds could be missing without a word. The position is
  now named in `unread`, and `--gate` doesn't pass. When the lookup failed,
  run the command again once the bucket answers. When there are two copies,
  run it from the folder the session is bound to (its `execution_dir`, or the
  folder it was opened in when it has none): koto then reads that folder's
  copy.
- **`koto session needed` keeps the directory of a session an open question
  waits on ([koto#1215](https://github.com/tsukumogami/koto/issues/1215)).**
  It answered `not needed` for a session that a question had been passed up
  or carried to, unless that session or one below it had dispatched the
  session that raised it. It now answers `needed` whoever dispatched it. It
  also answered `not needed` when the session that raised a question
  couldn't be read. It now exits 2 and names that session, since a session
  whose decisions can't be read may have asked anybody. One such session holds
  up every directory with a session under it that nothing else keeps, until
  its records can be read again. That includes a session whose `ctx/koto` is a
  link, or whose `ctx` is a link to nothing. A pass-up koto refuses counts for
  the session it names, also when the session that recorded it is under the
  same path. A record of a session `koto session replace` sealed is left out
  only when a successor here holds the same one. A log that is gone or gives
  another id no longer hides what the session recorded for others. All this
  holds from the path index and from a full scan, and a question the index
  never learned of is found too.
- **On a question with no recorded options, a prompt answer replaces a
  program's ([koto#1305](https://github.com/tsukumogami/koto/issues/1305)).**
  On a question with no options on its record, a person's own answer at a
  prompt replaces one given through a program.
- **A pick on a question that was handed on is refused once the replacement is
  answered ([koto#1311](https://github.com/tsukumogami/koto/issues/1311)).**
  The refusal is `invalid_decision` with the reason `replacement_answered`, and
  it names the replacement and its answer. Until the replacement is answered,
  a pick on a question taken over with `koto decisions inherit` counts for the
  replacement too, as long as both ask the same thing with the same options.
  Otherwise it is refused with the reason `question_replaced`, which names the
  question to answer. A withdrawn or reversed replacement with no owner's
  answer takes none through the older question. When the older question was
  answered first, an answer the replacement gets later cites it in its
  `basis`. When a session on this machine names a replacement that isn't here,
  or a replacement's answer can't be verified here, the pick is refused with
  the new code `replacement_unreadable` (exit 3). koto learns of a
  replacement from the session that made it. When that session isn't on this
  machine, koto can't tell that the question was replaced. A question closed with
  `koto decisions moot --superseded-by` is checked the same way. An answer to a
  withdrawn question is refused, whether or not the question has options on its
  record.
- **A `/clear` follows the anchor opened last
  ([koto#1208](https://github.com/tsukumogami/koto/issues/1208)).** It was
  linked to the one written to last, so resuming or correcting an older
  anchor made the next `/clear` skip a newer one. `ties` shows anchors skipped
  that way in existing stores.
- **koto no longer waits two seconds each time it finds an anchor in another
  workspace still open
  ([koto#1148](https://github.com/tsukumogami/koto/issues/1148)).** Under the
  cloud backend, commands that follow a question up the session tree, such as
  `koto decisions record` and `koto decisions readdress`, check in the bucket
  whether an anchor there has closed. They fetched two objects an open anchor
  doesn't have, and the S3 client waits a second before it asks again for a
  missing object. koto now looks for each with a listing, and fetches only a
  close marker that is there. A listing that fails is a failed read, not an
  open anchor.
- **koto no longer waits a second or more for each session it looks for in the
  bucket and doesn't find
  ([koto#1308](https://github.com/tsukumogami/koto/issues/1308)).** Under the
  cloud backend, commands that follow a question up the session tree, such as
  `koto decisions open`, looked for a session by fetching its log. The S3
  client waits a second before it asks again for a missing object, so each
  session that is gone cost at least that. koto now looks with a listing, and
  fetches a log only when it needs one that is there. A listing that fails or
  ends early is a failed read, not a session that isn't there. A session that
  is read from the bucket costs one more request than before.
- **A session outside the tree costs `koto decisions open` no request to the
  bucket ([koto#1259](https://github.com/tsukumogami/koto/issues/1259)).**
  Under the cloud backend, a read with `--person` and `--at` listed the bucket
  once for each session in this machine's store that is outside the tree,
  records no store prefix and names another folder. On a large store it could
  end with `read_deadline` and list nothing. When these listings used up the
  read's 20 seconds, it also named the records aimed at a listed question in
  `unread`, though nothing kept it from reading them. It now looks up where a session
  is stored only when it has something of that session to name. A
  `read_deadline` error that has no count of sessions to give says only that
  the read was still waiting on the bucket.
- **`koto session needed` says when it can't read a record it needs
  ([koto#1233](https://github.com/tsukumogami/koto/issues/1233)).** It skipped
  a damaged decision record and could answer "not needed" for the directory of
  the session that asked, while the question in it was open. For that directory
  it now answers "can't decide" (exit 2) unless something else keeps it, so a
  removal that went through before can be refused. The line names the record,
  and the CLI guide says what to do. An answer recorded after its session was
  superseded no longer closes a question. When a question looks closed but a
  signed answer was passed over because the question it answers isn't on this
  machine, the answer is "can't decide" too, as a rule unless the question was
  dismissed or inherited. Where the path index led to "needed" (exit 1) for
  such a question before, a script now sees exit 2, unless something else there
  is open; the directory stays either way. In a few of these cases koto can
  release the directory only with `koto session cleanup --force`, which also
  discards every answer from a person that the session holds. An answer
  recorded further up, after the question was passed up, now closes
  it from the path index too
  ([koto#1185](https://github.com/tsukumogami/koto/issues/1185)).
- **An answer from the bucket that breaks off is now a failed read
  ([koto#1246](https://github.com/tsukumogami/koto/issues/1246)).** koto
  compares what arrived with the length the bucket announced, and a shorter
  body fails the read with the message and exit code of any other failed read.
  koto now also refuses an answer without a length when nothing shows that it's
  whole: neither its `Content-Range` nor an `ETag` that is its MD5. That can
  affect a store that sends objects without a length and whose ETags aren't
  plain MD5s.
- **`koto decisions open` names the records it can't read
  ([koto#1231](https://github.com/tsukumogami/koto/issues/1231)).** A record
  of a session in the tree that is damaged, over the size limit or can't be
  opened went unreported, and `--gate` could pass without it. Each is now
  named in `unread` with its machine, session and reason, `--gate` refuses
  while there is one, and the session's readable records still count. This
  doesn't change whether an imported session's earlier questions are listed;
  that is separate work.
- **koto doesn't warn about its own `.koto-probe` folder in the bucket
  ([koto#1232](https://github.com/tsukumogami/koto/issues/1232)).** Under the
  cloud backend, koto checks once that the bucket refuses a second create-only
  write, with an object of its own that can stay behind. Listing the sessions
  then warned about that folder and said to check who can write to the store.
  The folder is now left out without a warning. Any other name koto doesn't
  give a session is still named in one.
- **Recorded paths and bucket object names are checked before use.** koto
  reads a session's compiled template only from the template cache or the
  session's own copy, compiles no child template from inside a session's
  folder, and stops a tick when the session's recorded execution directory,
  `PATH`, `HOME` or `XDG_CONFIG_HOME` points inside a folder koto keeps
  session data or compiled templates in. `koto session resolve`, `import` and
  `replace` check every object name before they write a file for it, and
  refuse one that can't be a file name in the session's folder, naming the
  session and the object. Sessions made by earlier releases carry on when
  they're continued on the same machine with the same `HOME`, `KOTO_HOME` and
  `XDG_CACHE_HOME`, unless one records a path, or gives a command a value,
  that leads into a session's folder, a template cache or a process path such
  as `/proc/self/cwd`. koto refuses those, and a session whose template is
  neither in this machine's template caches nor the session's own copy, and
  the message says what to do.
- **`koto status` works on a machine that didn't create the session
  ([koto#1170](https://github.com/tsukumogami/koto/issues/1170)).** Under the
  cloud backend it exited 3 with `failed to read template: No such file or
  directory` there, because the log records the compiled template at a path in
  the creating machine's koto home. When that file is missing, `koto
  status`, `koto cancel` and `koto decisions record` now read the copy koto
  pushed to the bucket at `koto init`, and refuse one whose hash isn't the
  session's. `koto status <parent>` and `koto workflows --children` do the
  same for each child's template, so a finished child reads as finished.
  Nothing downloaded is kept, and `koto next` still takes a template from the
  bucket only through `koto session import --trust-template`.

- **A takeover from another workspace records its back-reference beside the
  old run.** Under the cloud backend, `koto init <new> --continues <old>
  --supersede` run from a workspace other than the old run's fenced the old
  run in its own workspace but wrote the old run's back-reference to its
  successor under the new run's workspace, beside a copy of the old run that
  doesn't exist. `koto session prune` and `koto session needed` then missed
  the successor from the old run's side. The back-reference now goes under
  the workspace the old run's copy on this host names, next to the fence.

- **A lane's successor lists the lane's questions
  ([koto#1006](https://github.com/tsukumogami/koto/issues/1006)).** After a
  lane manager handed its run to a successor opened by a new agent session
  (`koto init <new> --continues <old> --supersede` under a new anchor),
  `koto decisions open --person owner --at <new>` listed nothing, and the
  workers dispatched under the old anchor dropped out of every read at the
  successor. A position now covers the runs it, or a run below it,
  supersedes, and the anchor such a predecessor sat under when the
  successor sits under a different one. Both reads at the successor and at
  its anchor list the old run's questions, the old anchor's workers'
  questions and those addressed to the old run or anchor, each once. A read
  higher up lists them where it always did. Each item of the combined read
  adds `raised_by_now` and `waiting_on_now`, naming the session now
  standing for the raiser and for the recipient, so a reader can show a
  question beside the successor. The old anchor is taken over only when
  its agent session was replaced: every run it holds that was superseded
  went to the same successor and every other run it holds ended (cancelled,
  or at a state its template marks terminal), or the anchor reads closed.
  An anchor still holding a live run that wasn't handed over keeps it, and
  a plain `--continues` takes over nothing. Who may answer, pass up or
  carry a question is unchanged.

- **A dispatched session on a loaded host gets its anchor, and a failed start
  is recorded ([koto#985](https://github.com/tsukumogami/koto/issues/985)).**
  The koto-skills start hook gave each koto call five seconds, and an anchor
  open on a cloud store under load takes about that long, so most opens were
  killed and nothing recorded why. Each call now gets 20 seconds, the start's
  calls together get 25, inside the hook's 30-second timeout, and every call's
  outcome goes to `anchor-hook/<session id>.log` under the koto root. The
  `session anchor` verbs no longer run the cloud backend's ensure step: its
  once-per-workspace pointer migration took over 20 seconds on a loaded host,
  and a dispatched session's open is usually its workspace's first command.
  The migration now runs on the workspace's next ordinary command. It also
  costs less and survives being cut off: it settles another workspace's
  anchors from their own files instead of asking the bucket about each one
  (on a host with 92 such anchors, a new workspace's first command went
  from about 32 seconds to under one), and it lists each dispatcher's
  pointers once and writes only those missing, so a run killed before it
  left its marker resumes with the rest. An anchor that was never pushed
  is still taken by the workspace running the command, as before. An open
  that creates a dispatched anchor marks its children pointer owed before
  creating it, so an open cut off before the pointer write leaves it for
  the next command. The start hook removes logs untouched for 15 days or more.
  `koto session anchor close` for a harness session with no anchor on this host
  now prints `closed=0` and exits 0 even when the store can't be opened (a reap
  with the cloud bucket but not its key pair), instead of exiting 1; with an
  anchor on this host it exits 3, the verb's documented code.

- **Prune no longer undoes a carry that stands on a supersede hop
  ([koto#982](https://github.com/tsukumogami/koto/issues/982)).** A carry to
  a session in the raiser's tree only through `koto init <new> --continues
  <old> --supersede` counts while that hop confirms, which needs both the
  fenced `<old>`'s supersede marker and `<new>`'s continues link.
  `koto session prune` and `koto workspace prune` could remove either end
  once nothing else kept it: `<new>` when it was the carry's destination and
  only its own retention kept it, or `<old>` when the raiser sat under `<new>`
  and the destination under `<old>`. The question then went back to an
  earlier addressee. Now, while the question is open and its raiser stays,
  both prunes keep both ends of every hop the carry stands on, the
  destination, and every session the tree test climbs through between the
  raiser or the destination and the session where those climbs meet, each
  on its own under rule h with a detail naming the hop or the destination
  and the question. A carry whose raiser and destination share a dispatcher
  chain keeps nothing extra, and once the question closes both ends go under
  the usual rules. A store where no session holds a carry reads nothing more
  than before, and one that does reads its carries once per prune.

- **A question carries to the run that superseded a root lane
  ([koto#978](https://github.com/tsukumogami/koto/issues/978)).** After
  `koto init <new> --continues <old> --supersede` replaced a session with no
  dispatcher, `koto decisions carry --to session:<new>` was refused with
  `recipient_outside_tree`, so its workers' questions stayed waiting on the
  fenced `<old>`. A superseding session, directly or through a chain of
  supersedes, now counts as inside every tree its predecessor was in, with or
  without a dispatched-by link of its own, and so does every session
  dispatched below it: a carry to any of them is accepted and counts on read,
  the successor may moot what its predecessor could, and the successor of a
  root is the root that may settle on intent. Only a confirmed supersede
  counts: a plain `--continues`, or a continues link the predecessor's fence
  doesn't name, gives no standing, and a predecessor that can't be read gives
  none rather than failing the check. A carried question lists once at
  `<new>` under `koto decisions open --at` with its original raiser and raise
  time, and no longer at `<old>`. A carry to a session in neither tree is
  refused as before.

- **A prune says which stop released each session it removes
  ([koto#565](https://github.com/tsukumogami/koto/issues/565)).** Inside the
  retention, a kept session's `detail` named the member whose stop released
  its hierarchy and how it stopped, but once the retention passed the
  session moved to `remove` (or `removed`) with nothing saying what let it
  go, so an anchor that went quiet past `retention.idle_period` couldn't be
  told from one closed by its close command. Each session entry in
  `koto session prune`'s `remove` and `removed` now carries `detail`, the
  released verdict naming that member, its close kind and when the
  retention passed, and `retention`, the same release in the shape a kept
  entry's `hierarchy.retention` has. `koto workspace prune` adds a
  `released` map from each removed member to its `reason` and `retention`,
  and its preview's remove lines give each member's reason the way the keep
  lines do. In an apply both come from the judgment made under the lock
  just before the removal. Plan tokens are unchanged.

- **The koto-skills start hook opens the anchor in the store the agent
  session's shells use
  ([koto#564](https://github.com/tsukumogami/koto/issues/564)).** The hook
  ran every koto call with the `KOTO_SESSION_*` variables removed, so under
  a cloud backend configured in the environment alone the anchor was opened
  in the local store and never reached the bucket, and `koto session import`
  on another host couldn't find it; with the backend in a config file and
  the credentials in `KOTO_SESSION_CLOUD_ACCESS_KEY` and
  `KOTO_SESSION_CLOUD_SECRET_KEY`, the open failed and the session got no
  anchor. The hook's koto calls now keep those variables, and its watchers
  inherit the same environment, so the observed marker lands in the store
  the open used. The hook still removes `KOTO_ANCHOR`,
  `KOTO_DISPATCHER_ANCHOR` and `CLAUDE_CODE_SESSION_ID` from its koto calls,
  and its block of `CLAUDE_ENV_FILE` still sets no `KOTO_SESSION_*`
  variable. The earlier advice to set the backend in a config file for the
  hook no longer applies.

- **A gate-blocked session's `/workflows` entry reads as blocked on Claude
  Code 2.1.314, and a finished session's last phase reads done
  ([koto#553](https://github.com/tsukumogami/koto/issues/553),
  [koto#554](https://github.com/tsukumogami/koto/issues/554)).** koto wrote
  a gate-blocked session's top-level `status` as `blocked`, a word 2.1.314
  doesn't know, so the entry was counted as completed and its active step
  read Stopped with the gate's FAIL hidden; and a completed session's
  terminal phase read `0/1` with its step Stopped. The entry file is now
  contract version 5. Its top-level `status` is `running`, `completed` or
  `failed`, and a gate-blocked session is written `running`, with its
  active step as an `error` step carrying `blocked: true` and
  `error: "gate <name>: FAIL"`, which 2.1.314 draws as Blocked with that
  Outcome, and a summary ending `· blocked on gate <name>`. koto's own
  classification, `blocked` included, moves to the new `koto.status`. A
  completed session writes every step `done`; a cancelled or failed one
  writes its last step as an `error` reading `cancelled at <state>` or
  `ended at <state>`. Every template-derived string the screen draws is
  escaped. A reader that took the top-level `status` as koto's
  classification should read `koto.status` instead.

- **The koto-skills plugin's hook file moved to where Claude Code reads
  it, and registers no hook.** The plugin shipped its hooks in a root
  `hooks.json` with each command directly under its event, a place and a
  shape Claude Code doesn't load, so neither hook ever ran. The file is
  now `plugins/koto-skills/hooks/hooks.json`, in the matcher-group shape
  (each event maps to groups that carry a `hooks` list), and it registers
  no event: the /workflows `SessionStart` script and the `Stop` reminder
  stay off, since running them at every session start and every turn end
  would cost every plugin user a command each time. Both stay on disk,
  unregistered, as `hooks/session-start-workflows.sh` and
  `hooks/stop-workflows.sh` (the reminder's command text is unchanged),
  and CI's plugin smoke test now runs the reminder script directly.
  `tests/plugin_hooks_shape.rs` fails if the file goes missing, stops
  parsing, returns to the old shape or registers either script.

- **A held run-journal lock can no longer hang a koto command (koto#354).**
  Run-journal writes waited for the journal's lock with no limit, so a
  process that stopped while holding it left every later `koto next`
  stuck after printing its directive, never reaching its exit. Every
  journal write now waits at most five seconds for the lock (`koto status`
  keeps its 30 milliseconds), then skips that write's records with the
  usual one warning and carries on: the command's output, exit code and
  everything it does afterwards, a terminal tick's cleanup included, are
  unchanged. Once one write has given up, later writes try the lock once
  without waiting until one takes it again, so a held lock costs a
  command one wait, not one per write, and a long-running command
  recovers once the holder lets go. The wait isn't configurable and
  covers only taking the lock: a rotation that is slow while holding it
  still finishes, the writers behind it are the ones that give up, and the
  rotating writer gets a full wait of its own for the fresh file. A
  write's records still go to one file whole. `docs/reference/run-journal.md` describes the wait.

- **A failed batch offers its retry after the parent leaves the batching
  state (koto#277).** `reserved_actions` was built only from the batch
  scheduler, which runs only in a state that declares
  `materialize_children`. A coordinator that routes out of that state on the
  tick its batch completes -- the koto-author example routes to
  `analyze_failures` on `all_complete` and `needs_attention` -- stopped where
  the scheduler never runs, so the response had no `reserved_actions`, and the
  example's instruction to copy `reserved_actions[0].invocation` could not be
  followed. Now a non-terminal state that accepts evidence and has a transition guarded on
  `evidence.retry_failed` back to the batching state carries
  `reserved_actions` for the most recently recorded batch's failed, skipped
  and spawn-failed children that have a session, on the response that
  arrives there (by advance or by `koto next --to`) and on every later tick,
  until a `retry_failed` or a rewind starts the batch over. A dependent
  skipped because its upstream failed is left out when it has no skip marker
  yet; retrying the upstream brings it back. The response shape is
  unchanged; it appears in more places. A state without that route, and a
  terminal state, still carries none.

- **A failed child's `reason` is the `failure_reason` it wrote, on every
  batch surface (koto#278).** The koto-user batch reference said a failed
  child in the `children-complete` output has a `reason` string, but only
  `koto status` had one; the gate output and the `batch_final_view` frozen
  from it had `failure_mode` and `reason_source` only. And the reason was
  never the one the worker gave: nothing read a child's `failure_reason`
  context key, so `reason_source: "failure_reason"` was never emitted and
  `koto status` showed the state name. Failed children now carry `reason` in
  the gate output, `batch_final_view` and `koto status`. It is the child's
  `failure_reason` when the child wrote one during its current run, with
  `reason_source: "failure_reason"`, and the state name otherwise, with
  `reason_source: "state_name"`. koto resolves it on the child's terminal
  tick, with the child's result, and records it beside the result: a new
  optional `failure_reason` field on the child's `request_store.result`
  event and on the parent's `child_completed` event. So a child that has
  been cleaned up keeps its reason, and a write after the child failed
  changes nothing. A reason from before a `retry_failed` or `koto rewind`
  restarted the child doesn't count. The text is folded onto one line and
  cut to at most 500 characters. `failure_mode` is still the state name, so
  a consumer reading it sees no change. A view frozen by an older koto gains
  `reason` (the state name) when the terminal response or `koto status`
  reads it; the `batch_final_view` context key it wrote is left as written.
  The koto-author batch pages recommended declaring `failure_reason` in the
  failure terminal's `accepts`, which never stores it: evidence writes no
  context, and koto refuses evidence for a session already in a terminal
  state. They now show a `context_assignments` entry on the edge that takes
  the evidence, and warn that `${evidence.<field>}` on an auto-advancing
  state's edge resolves to an empty value that overwrites the reason. The W5
  compile warning no longer counts `failure_reason` in a failure terminal's
  `accepts` as storing the key, and its remedy names the assignment form
  instead, so a template that relied on that declaration now sees W5.

- **A completed batch is recorded even when the completing tick leaves the
  batching state (koto#263).** The `BatchFinalized` event and the
  `batch_final_view` context key were written only when the tick that saw the
  batch complete also stopped in the state that declares
  `materialize_children`. A parent that routes out of that state on
  `gates.<gate>.all_complete: true`, the usual way to reach a summary state,
  left in the same tick and got neither: `koto context get <parent>
  batch_final_view` exited 3 and the event log had no `BatchFinalized`. Both
  are now written once per completed batch, decided against the batching
  state, whether the tick stays there, advances out of it (even if it then
  stops on an error in a later state), or leaves with `koto next --to`. A
  tick that completes the batch and advances onto a terminal state now also
  carries `batch_final_view` in its response (a `--to` response still
  doesn't). A consumer that read the
  key after such a batch and went on without it when it was missing now gets
  the view.

- **Each batch in a session is recorded as its own (koto#275).** Whether a
  batch was already recorded was decided across the whole log, so once one
  batch had a `BatchFinalized`, a later batch (a second `materialize_children`
  state, or the same state re-entered through an ordinary transition) never
  got one, and `batch_final_view` kept the earlier batch's view. A batching
  state reached before its task list was submitted could also be recorded
  at once, with the earlier batch's children. The decision is now made per
  batching state: a state's batch exists once its task list is submitted,
  and it is recorded when it completes, again after a retry of one of its
  own children (including one submitted in another state that routes back)
  or a rewind, and again whenever its per-child outcomes differ from the last
  record (a new task list on a later visit); a visit that finds the same
  children and outcomes, with no retry of them or rewind since, records
  nothing. With the fix above alone, a parent with two batches in sequence
  would have read the first batch's view after the second.

- **A variable value may contain `+` (koto#266).** The value allowlist now
  accepts letters, digits, `.`, `_`, `-`, `/`, `:`, `@`, `+` and spaces
  (`^[a-zA-Z0-9._/:@+ \-]*$`). A path such as a directory named
  `workspace+instance`, or a version like `1.2.0+build`, used to be refused
  with `invalid_var` at `koto init --var` and `--vars-file`. `+` is safe to
  admit because no POSIX shell gives it a meaning inside a `sh -c` word, and
  where a value lands in a `context-matches` pattern it is escaped to match
  itself. Every other character stays refused, shell metacharacters included,
  and a variable's own `values:` or `pattern:` still decides what it accepts.
  The one allowlist is shared by every place a value is checked, so a rebind
  through `--attach-live`, `--replace-terminal`, and a captured command output
  accept the same values. A context key still may not contain `+`. A session
  whose variables hold a `+` can't be advanced by an older koto, which
  re-checks every recorded value on each tick: its `koto next` exits with
  `persistence_error` and `variable re-validation failed`. A skill that passes
  such a value should require this release.

- **The `children-complete` gate no longer shows a retried child's old result.**
  It reads only the result a child recorded for its current arrival, and it no
  longer answers a child it can read from its own log with the parent's
  `ChildCompleted` copy, which could belong to an earlier arrival.

- **A cleaned-up `<parent>.<task>` child of a parent without a batch hook is
  no longer outstanding forever.** The gate listed it as `<task>`, so it never
  matched the result the parent held under its full name.

- **`koto workspace prune` removes a tree deepest first.** It used to remove a
  parent before its children and stop at the first failure, which could leave a
  grandchild whose parent was already gone, out of reach of the next prune. A
  `parent_workflow` cycle no longer hangs its walk.

- **`koto next --to` no longer walks past a failing `overridable: false`
  gate (koto#251).** A directed transition skipped gate evaluation entirely,
  so one `--to` could bypass a gate that `koto overrides record` refuses to
  force. `--to` now evaluates the non-overridable gates the edge to its target
  depends on, the way `koto next` would route it, and when their result doesn't
  satisfy the edge it exits 1 with `gate_blocked`, names the gate, and appends
  nothing. An edge that routes on the gate failing stays reachable while it
  fails, and an edge that needs an output the gate isn't producing is refused
  even while the gate passes. Overridable gates are still skipped, so `--to`
  remains the recovery path for a stuck session. The rule is in
  `docs/guides/cli-usage.md`, under "Directed transitions and non-overridable
  gates".

- **The decider ledger records `koto next --to` exits from consulted visits
  (koto#254).** The ledger paired a consultation only with an `answered`
  record, which only `--with-data` writes, so a visit the agent left with
  `--to` was counted as a consultation and then dropped from every paired
  metric. Those are the visits where the agent most likely overrode the
  decider. `--to` now appends a `directed_exit` record, naming the state left,
  its `visit_seq`, and the target, when the visit being left holds a
  consultation that wasn't applied and the agent hasn't answered it (a visit
  answered first is already a paired observation). It's written after the
  `directed_transition` event is recorded, so a `--to` the non-overridable
  gate check refuses (koto#251) writes no record. `koto decider report` counts
  directed exits per question and per value, lists them with the disagreeing
  visits, and adds a promotion condition, `ledger_directed_exits`: a value
  isn't eligible while any visit where the decider chose it confidently was
  left with `--to`. Directed exits aren't paired observations, so recall and
  the confusion matrix don't change. An older koto reading the ledger counts
  the new lines as an unknown kind and skips them, so its report doesn't apply
  the new condition: judge promotion with this version or later.

- **`koto context add` and `koto context remove` refuse a session that has no
  state log, instead of creating a log koto can't read.** Both verbs append an
  event to the session's log, and neither checked that the log existed. The
  context store created the session directory and the append created the log,
  so a write to a batch child that was still `blocked`, to a session that had
  finished and been cleaned up, or to a child a parent's `koto rewind` had moved
  left a log whose first line was an event. From then on every command on that
  session failed with `failed to parse header: missing field workflow`, the
  session dropped out of `koto session list`, and a stranded batch child kept
  its parent's batch from ever settling (koto#236). The same path produces the
  one-line headerless log in koto#200.

  Both verbs now exit 2 with `workflow '<name>' not found`, the same as
  `koto status`, before anything is stored. That is a behavior change: a script
  that added context before `koto init` used to get exit 0 and a corrupted
  session, and now gets exit 2. Underneath the verbs, every append to a state
  log refuses, and writes nothing, unless the log exists and its first line is a
  header. So an empty log, or one that lost its header some other way, can't
  gain a headerless event either, and the next event can no longer reuse
  `seq: 1`. A log that already has no header reports `state log has no header`
  instead of a parse error, and the error-code reference says how to clear one.

  Eight integration tests, all of which fail against the previous release, and
  six unit tests.
  Closes koto#236 and koto#200.

- **A gate field that reads an undelivered capture is now refused instead of
  handing the raw token to whatever the field feeds.** A `{{KEY}}` naming
  another state's `capture_stdout_as` compiles inside a gate, and it should: a
  state that has already run may well have produced the value the gate wants to
  test. Nothing checked at run time that it had. When it had not, substitution
  left the token in place and the literal `{{KEY}}` reached `sh -c`, the context
  store or the regex engine. A gate that grepped for the value tested a string
  nobody wrote and could pass; one that consumed it ran a command with a nonsense
  argument and often exited 0; a `name_filter` became a prefix no child name
  starts with, so the gate counted zero children and blocked forever with no
  diagnostic at all. In every case the run carried on and nothing said the
  reference was why.

  Every field `Gate::substitutable_fields` enumerates is now checked before any
  gate is substituted, so nothing is spawned, no context key is read and no
  regex is compiled first. The run stops with `capture_unset` (exit 3), naming
  the state, the gate, the field, the capture and the state that would have
  delivered it. A gate on a state whose own polling action delivers the name gets
  its own wording, because that value cannot exist while the command is still
  running and the general sentence would report a state the run is standing in as
  one it has not entered.

  It is deliberately not a gate error, which is the shape a `pattern` or a
  `name_filter` that resolves to empty gets. Those fire on a value that resolved
  and turned out unusable, and a default fixes them. An undelivered capture
  resolves to nothing at all and no run-time input fixes it -- the template's
  state ordering is wrong. Reporting it as a gate outcome would put it in the
  channel templates route on: gate output is injected into the evidence map
  whatever the outcome, and a recorded override can force a gate to pass, so a
  template could have carried the run past the defect with the value still unset.
  That is the argument koto#221 recorded for the action case, and it is stronger
  for a gate, where the conditions are the routing surface.

  A delivered capture resolves exactly as before, whether it arrived on an
  earlier tick or from an earlier state on the same one, and a gate reading the
  capture its own state's non-polling action delivers still resolves -- the
  action runs first. The empty-`pattern` and empty-`name_filter` refusals keep
  their existing messages. Seven integration tests, four of which fail against
  the previous release.
  Closes koto#225.

- **A `children-complete` gate's `name_filter` resolves `{{KEY}}` references,
  and a `default_action`'s `fallback` no longer accepts one in silence.**
  `name_filter` scopes a gate to one fan-out among several, and the natural way
  to write that scope is against the parent's own name -- children spawned as
  `{{SESSION_NAME}}.research.1`, a gate reading
  `name_filter: "{{SESSION_NAME}}.research."`. The reference reached the gate
  verbatim, no child name started with it, the gate counted zero children and
  blocked, and the compile-time warning that catches a missing trailing dot
  said nothing because the trailing dot was there. It now substitutes, in the
  plain form -- a name prefix is neither a shell word nor a regex -- and an
  undeclared reference is refused at compile time naming the gate and the
  field. A `name_filter` that resolves to an empty string is refused at the
  gate with a reason: an empty prefix does not narrow a gate, it removes the
  filter, so a gate written to watch one fan-out would silently watch every
  child of the parent. Declaring no `name_filter` still means "watch every
  child" and is unaffected.

  `fallback` is the opposite decision, deliberately. It is spliced onto a
  failure response's directive after substitution has run, so the prose reaches
  the agent as written; that is intended and documented on the field, and it
  does not change. What changes is that an author who writes a `{{KEY}}` there
  used to compile clean and find out from an agent that could not follow a
  pointer to `{{SESSION_DIR}}`. The compiler now refuses the reference, names
  the state and the field, and points at the directive, which does resolve one.
  Any reference is refused, not only an undeclared one: the field is never
  expanded, so a declared reference is exactly as undelivered.

  Underneath both is the shape rather than the two fields. `Gate` already
  enumerated its substitutable fields once, next to the struct, with the
  compiler and the tick both reading that list. `ActionDecl` now has the same
  thing, split in two because the promises differ: `substitutable_fields` for
  `command` and `working_dir`, whose references resolve, and `literal_fields`
  for `fallback`, whose references are refused. Every accessor destructures its
  struct exhaustively, so a field added later cannot compile until someone says
  which list it belongs to -- which is what turns four consecutive fixes of the
  same drift into a compile error rather than a fifth. Seven integration tests,
  five of which fail against the previous release.

- **A `default_action` that reads an undelivered capture name is now
  refused instead of handing the raw token to `sh -c`.** A `{{KEY}}`
  naming another state's `capture_stdout_as` compiles inside
  `default_action.command`, so an author was told the reference was
  valid; at run time, if the producing state had not run yet, the
  literal `{{KEY}}` reached the shell and the command exited 0. A
  command that echoed the token failed loudly on the value allowlist,
  which is what made this look narrower than it was — one that consumed
  it, the `koto context add {{TOKEN}} key` shape, did the wrong thing
  quietly. Both `command` and `working_dir` are now checked before
  either is substituted, so nothing is spawned and no
  `default_action_executed` event is written; the run stops with
  `capture_unset` (exit 3), naming the state, which of the two fields
  read the name, the name itself, and the state that would have
  delivered it. This is the same typed stop a directive reading the
  same name already got. It is deliberately not an action failure: the
  author's `fallback` prose describes a command that ran and failed,
  and an `__action__` condition is routable, so a template could have
  carried the run past the defect with the value still unset. A
  delivered capture resolves exactly as before, whether it was
  delivered earlier in the same tick or on an earlier one, and a
  `working_dir` naming an undelivered capture — which used to fail as a
  bare spawn failure that never mentioned the capture — now reports the
  same refusal as the command. One further behaviour changes: an action
  whose command reads the very name that action delivers is refused on
  entry, where it used to hand the raw token to the shell. Its message
  says so in its own terms rather than reporting a state the run has not
  entered, because the run is standing in that state and the fix is not
  a routing one.
  Closes koto#221.

- **A context gate's `key` and `pattern` now resolve `{{KEY}}`
  references.** Substitution rewrote a gate's `command` and nothing else,
  so a state whose action stored `{{SESSION_NAME}}-note` and whose gate
  read `key: "{{SESSION_NAME}}-note"` disagreed about what that reference
  meant: the store held `kprobe1-note` and the gate asked for a key
  spelled with the raw token, reporting the real one absent. Nothing said
  so — the compiler validated references in directives, gate commands and
  a `default_action`, but never in these two fields, so an author got no
  signal either way and the symptom was a gate that would not pass.
  Scoping a context key by session name works now, and both fields join
  the compiler's validation, so an undeclared reference in either is a
  compile error naming the gate and the field rather than a token handed
  to the context store.

  A value substituted into `pattern` is escaped and matches itself. Of
  the characters the value allowlist admits, only `.` is
  regex-significant at top level; `-` and `:` become significant inside a
  character class the author opened, and whitespace under `(?x)`. So
  escaping costs almost nothing an author could have reached for, and a
  dot is a version number or a session name far more often than it is a
  wildcard. `regex::escape` leaves `:` and whitespace alone, so both are
  escaped explicitly — the second matters because free-spacing mode
  would otherwise make a value stop matching itself and start matching
  something wider. One behaviour
  changes for an existing template: a pattern containing a `{{KEY}}`
  reference used to be rejected at compile time as an invalid regex,
  because a raw `{{KEY}}` is not one. It now compiles, with references
  stood in for while the pattern is checked — an authored regex that is
  genuinely malformed is still refused.

  Because the value does not exist at compile time, two run-time cases
  are reported as a gate error with the reason rather than as a plain
  mismatch: a `key` that resolves to something the context store will not
  accept, and a `pattern` that resolves to empty. The second matters most
  — an empty regex matches every input, so without the guard a gate whose
  pattern was a single reference to an unset variable would pass on
  content it was written to reject. That is the opposite of the symptom
  this issue reports, and the more dangerous direction.

  A `children-complete` gate's `name_filter` remains unsubstituted; that
  is koto#224. Whether the value allowlist and the context-key rules
  should converge is koto#227.
  Closes koto#222.

- **`{{SESSION_NAME}}` and `{{SESSION_DIR}}` now resolve inside a
  `default_action` command.** Both reached `sh -c` as literal text while
  the same references in a gate command resolved, and the template
  compiler accepts either name in `default_action.command` and
  `default_action.working_dir` — so an author was told the reference was
  valid in a position where it did not resolve. The failure was silent:
  `koto context add {{SESSION_NAME}} key` wrote into a session directory
  named with the literal token and exited 0, and the state's own
  `context-matches` gate then reported the real key as absent, so it
  looked like a gate that would not pass rather than a command that did
  the wrong thing. The runtime-name pass now runs on the action command,
  the action's `working_dir`, and the gate commands a polling action
  re-evaluates from inside its own loop. One behaviour changes for an
  existing template: `working_dir: "{{SESSION_DIR}}"` used to stay
  literal and fail with a bare "No such file or directory"; it now
  resolves to an absolute path and is refused with a message saying a
  `working_dir` must be relative. Separately, the command reported on an
  `action_requires_confirmation` response is now the string the action
  ran, carried out of the advancement loop rather than substituted a
  second time against an overlay that has since gained the state's own
  capture.
  Closes koto#220.

- **A nested `koto next` no longer leaves the outer tick reporting a
  state the session has left.** A `koto next` run from inside a command
  koto itself was executing — a state's `default_action` or a command
  gate — performed a real transition, in the reported case advancing the
  session all the way to its terminal state. The tick that spawned it
  then finished against the snapshot it started with and answered
  `advanced: false` on the original state, so the caller was told the
  workflow was still waiting on a session that had already ended. The
  answer was wrong rather than missing, and nothing surfaced an error.
  A tick now exports `KOTO_TICK_SESSION` naming the session it is
  advancing before it runs anything, and a `koto next` that finds the
  marker set refuses with the new `nested_invocation` error code (exit
  2), naming the tick in flight and the call to remove. The refusal is
  scoped to the process tree rather than to a session name, so a tick on
  a second workflow from inside a command is refused too — a chain that
  ticks back into the outer session through another one lands on the
  same defect. It covers `koto next` only: `koto context` reads and
  writes from inside a command are a supported pattern and keep working.
  The marker is inherited and carries no liveness — a command that
  detaches survives the process-group kill at timeout and keeps it — so
  the refusal message names the escape hatch, `KOTO_TICK_SESSION= koto
  next <name>`, for a process that outlived its tick.
  Closes koto#208.

- **`details` suppression now keys on delivery, not visit count.** koto
  previously decided whether a `koto next` response carried a phase's
  long-form `details` by counting entries into the phase's state, which
  came apart from the thing that actually mattered in both directions: a
  non-advancing tick (e.g. re-evaluating the same failing gate) re-sent
  `details` forever, while a `koto rewind` back into a phase the agent
  was told to redo withheld them because rewind counts as a re-entry, not
  a fresh visit. The directed-transition path (`koto next --to`) applied
  no suppression rule at all, so it could disagree with the
  natural-advancement path on the same phase. The new rule records the
  fact of delivery directly: an `InstructionsDelivered` event is
  appended whenever a response carries a phase's `details`, and the
  suppression predicate
  (`instructions_delivered_this_window`) asks whether a delivery has
  happened since the most recent arrival at the phase. A shared
  combinator (`NextResponse::with_details_suppressed_unless_full`) now
  applies that one rule at both response-construction sites, so the
  directed path and the natural-advancement path can no longer disagree.
  `--full` still forces `details` through, and now also records a
  delivery, so the next plain tick doesn't re-deliver.

- **A self-loop no longer re-sends a phase's `details`.** A phase
  transitioning to itself, and a `koto next --to <phase>` issued while
  the workflow already occupies that phase, are laps around a loop the
  agent is already in rather than arrivals at it — the agent still holds
  the procedure, so it is not re-sent. Only arrival from a different
  phase delivers, along with any `koto rewind` into the phase, which
  means redo this rather than continue. This is koto#90's acceptance
  criterion 3, which the previous rule overrode without citing it. On a
  long loop the per-lap cost is now the directive alone; an agent that
  loses the procedure mid-loop recovers it with `koto status <name>`,
  which every response for a phase that declares instructions names in its
  `directive`, whether or not that response carried them.
  The boundary that decides delivery is now separate from the epoch the
  dashboard's blocked classification reads, so that badge is unchanged.

### Added

- `koto status <name>` now returns the current phase's `directive`,
  `details`, and `expects` when the workflow is not at a terminal state —
  a read-only retrieval, substituted through the same pipeline `koto
  next` uses, that returns the phase's full instructions regardless of
  the delivery rule above and appends nothing (no delivery record, no
  lock). This is the recovery path for an agent that has lost track of a
  phase's instructions, or that never received them because they were
  suppressed. `directive`, `details`, and `expects` are absent together
  at a terminal phase; `details` is additionally absent when the phase
  declares none.
- `koto status <name>` gains a `template_hash_mismatch` key
  (`{"recorded", "actual"}`) when the compiled template read from disk no
  longer matches the hash recorded in the session header. Unlike `koto
  next`, which fails closed on the same mismatch, `koto status` reports
  it instead of failing, since this command is often the only recovery
  path an agent has left.
- Every `koto next` response whose current phase declares instructions
  now carries a short koto-authored pointer to `koto status` in its
  `directive`, so an agent that has lost everything else still learns
  the retrieval exists. The pointer appears whether or not `details` was
  actually included on that particular response — that's the case it
  matters most for — and is spliced in before any leg-abandonment
  notice.

## [0.10.0] - 2026-05-24

### Request-store substrate + first stability lockdown

This release ships the request-store dispatch protocol — a
coordinated set of engine modules that let a coordinator session
discover unassigned child sessions, atomically claim them, dispatch
them to a substrate, wake their requester when they reach terminal
state, and respawn requesters whose substrate transcripts have
expired. It also freezes the first crate surface that external
substrates may import.

The changes span the request-store header fields on
`StateFileHeader`, the discovery scan with per-coordinator cursor,
the claim sidecar, the terminal-index, the audit-event family,
idempotency hashing with three-point fsync discipline, the
wake-candidates pass, F1 cold-restart re-priming, recursion caps,
and the public-surface lockdown.

See `docs/STABILITY.md` (added in this release) for the bump
protocol, the four frozen `SessionBackend` methods, and the
additive-evolution rules that apply to every public type re-exported
under `koto::engine::types::*`.

#### Operator-facing behavior change — auto-cleanup removed (load-bearing)

**koto v0.9.x auto-cleans terminal sessions; this release removes
that default.** Operators must invoke `koto workspace prune` to
reclaim disk space from completed or abandoned workflows. Without
periodic prunes, `~/.koto/sessions/` grows unbounded.

The intentional behavior change is required by the dispatch
protocol itself: the discovery scan and the terminal-index reader
both depend on terminal sessions remaining on disk long enough for
the per-coordinator cursor to advance correctly. The 7-day TTL on
coordinator cursors (`request_store.coord_cursor_ttl_days`) bounds the
horizon during which a terminal session needs to remain visible.

koto's dashboard surfaces stale-tree indicators so operators see at
a glance when prune is needed.

**Operators upgrading from 0.9.x should add `koto workspace prune` to
their periodic-maintenance script.** See the verb's documentation in
`docs/guides/cli-usage.md` for the full flag set.

#### Downstream consumer contract

The crate-surface lockdown in this release establishes the first
durable contract for downstream consumers that import from
`koto::engine::types`. The eight types frozen here — plus the four
`SessionBackend` methods marked `# Stability: Stage 1 — Frozen` —
form the import contract documented in `docs/STABILITY.md`.

External-consumer compile verification ships in this release as the
`koto-stability-tests` crate (workspace-internal, not published).
CI runs `cargo test -p koto-stability-tests` on every PR to catch
accidental breaking changes before release.

### Added

- `koto-stability-tests/` external-consumer fixture crate. Imports
  every promised export from the frozen surface and exercises the
  four frozen `SessionBackend` methods via a trait-object smoke
  test.
- `docs/STABILITY.md` — public stability contract, bump protocol,
  and additive-evolution rules.
- `docs/workspace-layout.md` — workspace dir/file layout
  reference.
- `koto::engine::types::*` re-exports for the eight frozen types:
  `StateFileHeader`, `Event`, `EventPayload`, `SpawnEntrySnapshot`,
  `ChildSnapshot`, `AssignmentClaim`, `derive_state_from_log`,
  `CURRENT_SCHEMA_VERSION`.
- `koto::error::Error` — re-exported `EngineError` alias.
- `StateFileHeader` request-store fields: `needs_agent`, `role`,
  `inputs`, `coordinator_of_record`, `requested_by`,
  `assignment_claim`, `dispatch_epoch`, `respawn_generation`, plus
  four forward-compat reserved fields.
- `Event.idempotency_hash` for retry-safe append discipline.
- `koto workspace prune --root <session> [--dry-run] [--yes] [--force]`
  CLI verb. Reclaims terminal workflow trees with a symlink-refusal
  safety gate and an interactive confirmation prompt.
- `koto next` directive return: `unassigned_children` array
  populated by the per-tick discovery scan.
- `koto next` directive return: every variant (including Terminal
  and Error) carries `unassigned_children` for uniform
  coordinator-side consumer branching.
- Discovery scan with mtime-cursor + tied-boundary seen-set rule
  + 7-day cursor TTL + cursor GC.
- Terminal-index JSONL writer + skip-malformed reader +
  compaction-lease O_EXCL sidecar with stale-recovery.
- Claim sidecar: O_EXCL + happy-path dispatch orchestration +
  four-case drift recovery.
- Audit-event family with reserved `kind` discriminator on
  `EvidenceSubmitted`: `ChildDispatched`, `ChildRedelegated`,
  `RequesterWoken`, `RequesterRespawn`. The `request_store.` prefix is
  reserved for future audit kinds.
- Idempotency-hash short-circuit + 3-point fsync discipline before
  substrate wake-delivery.
- Wake-candidates pass + age-and-activity recovery.
- F1 cold-restart re-priming + F3 fallback +
  `respawn_generation_cap`. The resume-context prompt is a
  fixed-form committed template.
- Epoch-fence validation on child-log writes.
- Recursion-cap enforcement + recursion_caps bench harness.
- Discovery scan bench harness with soft-by-default reporting at
  100/1k/10k/26k workspace sizes.
- `RequestStoreConfig` 5-level precedence cascade + reserved
  `[request_store.recursion]` warn. Eight operator-tunable dimensions:
  `stale_claim_timeout_seconds`,
  `stale_dispatch_timeout_seconds`, `redelegation_cap`,
  `coord_cursor_ttl_days`, `terminal_index_compact_lines`,
  `compact_lock_timeout_seconds`, `directive_batch_size`,
  `respawn_generation_cap`.
- `ValidatedSessionId` / `ValidatedCoordId` newtypes for security
  hardening at every public boundary.
- New typed errors: `EpochFenceViolation`,
  `RedelegationCapExceeded`, `ConcurrentSubmissionConflict`,
  `RecursionCapExceeded`, `ReservedKindCollision`,
  `InvalidSessionId`, `InvalidCoordId`.

### Changed

- **Removed auto-cleanup default** (see "Operator-facing behavior
  change" above). This is the load-bearing operator-facing change
  in this release.
- `StateFileHeader` extended with the request-store fields listed
  above (additive — pre-existing state files round-trip unchanged).
- `Event` extended with `idempotency_hash: Option<String>`
  (additive).
- `NextResponse::Terminal` and `NextResponse::Error` now carry
  `unassigned_children: Vec<UnassignedChild>`. Adds a new key in
  the JSON output; consumers that ignore unknown keys continue to
  work.
- `koto next` startup runs cursor GC, terminal-index compaction
  threshold check, and wake-candidates pass before the per-tick
  advance loop.
- `cargo workspace` layout: koto crate sits alongside
  `koto-stability-tests/` as workspace members.
- Crate version bumped 0.9.1-dev → 0.10.0 per the pre-1.0 semver
  discipline. Breaking changes to the locked surface require a
  6-week deprecation window per `docs/STABILITY.md`; additive
  evolution is permitted in minor releases.

### Stability

- **Stage 1 freeze.** Eight types under `koto::engine::types::*`
  plus `koto::error::Error` and four `SessionBackend` methods
  (`create`, `list`, `read_events`, `init_state_file`) are
  documented as the load-bearing public surface. The
  `# Stability: Stage 1 — Frozen` doc-comment marker identifies
  each. Renames, removals, and signature changes follow the
  deprecation protocol in `docs/STABILITY.md`. Adding new fields
  (to structs), new variants (to enums whose serde uses
  `#[serde(other)]` or accepts unknown keys), and new error
  variants is permitted in minor releases.
