# Stability Contract

This document pins the koto crate's public stability surface against
breaking changes. It is the operator- and integrator-facing artifact
referenced by `#[stable]` doc-comment blocks throughout the source.

The contract is the outcome of Decision 5 in
`docs/designs/current/DESIGN-request-store-converge.md` (lines 626-749). External
Rust consumers, such as embedding crates and other substrates, import `koto::engine::types::*` and the
four frozen `SessionBackend` methods listed below; this document is
the durable record of what they can rely on.

## Sections

1. [`CURRENT_SCHEMA_VERSION` bump protocol](#current_schema_version-bump-protocol)
2. [Frozen `SessionBackend` surface](#frozen-sessionbackend-surface)
3. [`StateFileHeader` additive evolution](#statefileheader-additive-evolution)
4. [`EventPayload` additive variants](#eventpayload-additive-variants)
5. [Session store read surface](#session-store-read-surface), with
   [Reading a succession chain and a session's reports](#reading-a-succession-chain-and-a-sessions-reports)
6. [Home wake file](#home-wake-file)

---

## `CURRENT_SCHEMA_VERSION` bump protocol

The constant lives at `koto::engine::types::CURRENT_SCHEMA_VERSION`.
It encodes the maximum wire-format version koto knows how to read; a
state file whose `schema_version` exceeds the constant rejects with
`EngineError::IncompatibleSchemaVersion`. That check runs in
`parse_header`, on line one, before any event is looked at.

The constant is still 1, and has been since the event-log format was
introduced. Its value moves under one of three rules.

### The rule: additive change does NOT bump the constant

An earlier version of this document said an additive change raises the
constant by 1. That was wrong in both directions — it contradicts what
the crate has actually done, and following it would break the very
consumers this contract protects.

Practice first: several additive `EventPayload` variants and several
additive `StateFileHeader` fields have shipped with the constant
unmoved. The worked examples further down this page say so themselves.

The reason is where the version gate sits. Because it fires at the
header line, a bumped constant makes an entire log unreadable to any
older build — including the events it could have read perfectly well,
and including the header fields it would have quietly defaulted to
`None`. So bumping on an additive change would convert the graceful
degradation the additive rules are designed around into a hard error:
instead of an old reader parsing a new log and landing unrecognized
events in `Unknown { type_name, raw_payload }`, it would refuse the
file outright with `IncompatibleSchemaVersion`. The additive rules and
a bump are alternatives, not companions.

The operative test is therefore not "did the wire format change" but
"can a reader that predates the change still make sense of the file":

- **Bump** when it cannot — a new *required* event type the reader must
  dispatch on, a required field removed from an existing event type, or
  a change to the event envelope keys (`seq`, `timestamp`, `type`,
  `payload`).
- **Leave it alone** when it can — any new `EventPayload` variant, any
  new `Option<T>` header field carrying `#[serde(default)]`, any change
  that an older reader either skips or degrades on.

### Patch releases — `CURRENT_SCHEMA_VERSION` rises by **0**

The vast majority of patch-level changes do NOT alter the wire format:
bugfixes, performance improvements, internal refactors, dependency
bumps, and additive doc updates all leave the constant untouched.

### Minor releases — `CURRENT_SCHEMA_VERSION` rises by **0**

Minor releases are permitted to introduce additive evolution to the
wire format under the rules in
[`StateFileHeader` additive evolution](#statefileheader-additive-evolution)
and [`EventPayload` additive variants](#eventpayload-additive-variants).
None of that evolution moves the constant, by the rule above. A minor
release that needed to move it would be carrying a change that isn't
additive, which belongs in a major release instead.

### Major releases — `CURRENT_SCHEMA_VERSION` rises by **1+**, with a 6-week deprecation window

A breaking change to the wire format (field removal, type-shape
change, rename, semantics shift) requires:

1. **6-week deprecation window** before the major release ships.
   During the window the breaking change is announced via release
   notes and the project changelog, so downstream consumers get
   warning of the upcoming break.
2. **Migration tool** ships in the same major release. The tool reads
   state files in the pre-break format and rewrites them in the
   post-break format. Tool is published as `koto migrate` or under a
   similar discoverable subcommand.
3. **`CURRENT_SCHEMA_VERSION` rises by at least 1** so post-break
   files are unambiguously identified.
4. **Pre-break reader retained** for at least one full release cycle
   after the major bump so operators who haven't migrated yet can
   still read their existing files. The retained reader emits a
   warn-level log naming the deprecation status.

Major bumps are explicitly costly under this protocol and are
expected to be rare — once or twice in the crate's lifetime.

---

## Frozen `SessionBackend` surface

Four methods on the `SessionBackend` trait are part of the **Stage 1
frozen surface**. External Rust consumers import these methods by name; signature
changes, removal, or rename require a 6-week deprecation window.

| Method | Why frozen |
|--------|-----------|
| `list` | Surfaces session metadata for the discovery scan and for a consumer's workspace inventory. |
| `read_events` | Single canonical read path for the JSONL event log. |
| `create` | Initializes the session directory; consumers spawn child sessions through this. |
| `init_state_file` | Atomic create-or-fail header + initial events; collision semantics are part of the contract. |

The remaining `SessionBackend` methods (`session_dir`, `exists`,
`cleanup`, `append_header`, `append_event`, `read_header`,
`rewrite_header`, `ensure_pushed`, `relocate`, `lock_state_file`) carry an
**additive-only doc note**. Their signatures may evolve in minor
releases; downstream consumers should not depend on their exact
shape.

**Adding new methods** to the trait is permitted in minor releases.
The additive-only policy applies to the trait as a whole: introducing
a new method is a non-breaking change as long as existing
implementations don't need to provide it (i.e., the new method has a
default implementation or the trait gains the method as part of an
extension trait).

Each frozen method carries a `# Stability: Stage 1 — Frozen` doc
block in `src/session/mod.rs` so `cargo doc --no-deps` readers see
the lockdown status prominently.

---

## `StateFileHeader` additive evolution

The header at `koto::engine::types::StateFileHeader` evolves under a
strict additive-only policy:

### Rules

1. **New fields are `Option<T>` only.** A required field cannot be
   added in a minor release — pre-bump state files lack the field
   and deserialization would fail.
2. **Every new field carries `#[serde(default, skip_serializing_if = "Option::is_none")]`.**
   The `default` attribute lets the deserializer fill `None` when the
   field is absent on disk; the `skip_serializing_if` keeps the
   serialized form bytes-identical for callers that don't use the
   field.
3. **No field is ever renamed in a minor release.** A rename is a
   breaking change and requires the major-bump deprecation window.
4. **No field is ever removed in a minor release.** Field removal
   breaks downstream consumers that read it; removal goes through
   the deprecation window.

### Worked examples

Issue 1 added the request-store fields under these rules:

```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
pub parent_workflow: Option<String>,

#[serde(default, skip_serializing_if = "Option::is_none")]
pub requested_by: Option<String>,

#[serde(default, skip_serializing_if = "Option::is_none")]
pub assignment_claim: Option<AssignmentClaim>,
```

Pre-Issue-1 state files lack these fields; the `default` attribute
fills `None` on read and the `skip_serializing_if` keeps the
on-disk representation unchanged for callers that didn't set them.

Issue 16 added `respawn_generation` under the same discipline:

```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
pub respawn_generation: Option<u32>,
```

Both additions shipped in a minor release without bumping
`CURRENT_SCHEMA_VERSION`.

---

## `EventPayload` additive variants

The enum at `koto::engine::types::EventPayload` admits new variants
in minor releases under these rules:

### Rules

1. **New variants are additive only.** Adding a variant in a minor
   release is permitted; removing or renaming an existing variant is
   not.
2. **The `Unknown` catch-all is the forward-compatibility hook.** Any
   variant the reader doesn't recognize falls into `Unknown { type_name,
   raw_payload }`. The reader preserves the original `type` string and
   raw JSON payload so a future version with the variant defined can
   re-parse the same file losslessly.
3. **No variant ever changes its serialized name.** The `type` field
   on disk pins the variant; renaming the variant breaks all
   pre-rename writers and goes through the major-bump deprecation
   window.

### How the catch-all works

The `EventPayload` enum uses `#[serde(untagged)]` for the body, but
the outer `Event` struct's custom `Deserialize` impl reads the `type`
field FIRST and matches it against the variant names. Any `type` value
not in the match table falls into:

```rust
other => EventPayload::Unknown {
    type_name: other.to_string(),
    raw_payload: payload_val.clone(),
},
```

Round-trip is byte-identical: `Event::Serialize` writes back the
original `type_name` and `raw_payload`. A koto 1.5 reader can parse a
koto 1.6 event log without losing data — the new variants survive
in the `Unknown` form and a future upgrade re-decodes them losslessly.

The `Unknown` arm has existed since v0.9.0. A build at v0.8.4 or
earlier has no catch-all and hard-errors on an unrecognized event
type, so that release is the back-compat floor for this guarantee.

### Worked example: the `request.` family

The six `request.`-prefixed variants shipped as an additive change
with `CURRENT_SCHEMA_VERSION` left at 1, and a test asserts it. An
older build reading a request-lifecycle log lands those events in
`Unknown` and keeps going; had the constant moved, the same build
would have rejected the file at its header line instead.

Request logs carry their own version constant,
`request_store::REQUEST_SCHEMA_VERSION`, deliberately independent of
this one. Coupling them would mean a session-format change made every
request log unreadable to the older build.

---

## Session store read surface

The `koto-session-reader` crate reads koto's session store for programs
other than koto: the dashboard's scan, one session's log
(`read_session_events`) and one context value (`read_context`), all in
`koto_session_reader::source`. This section promises exactly what that
reader reads from disk, so a program pinned to an older crate release
keeps reading a store a newer koto wrote. Everything else in the sessions
directory is koto's own and can change in any release;
`docs/workspace-layout.md` describes those files without promising them.

The crate and koto release together under one version, which the crate
exports as `KOTO_VERSION`. Each name below is defined once in the crate
and koto's writer imports it, and
`koto-stability-tests/tests/store_layout_literals.rs` pins each one as a
literal, so a rename fails CI and points here.

### Finding the store

`sessions_dir(None)` returns the sessions directory koto uses, found by
koto's own rule. The koto root is `$KOTO_HOME` when it is set and not
empty (a relative value is taken against the current directory), else
`~/.koto`. `Some(BackendKind::Cloud)` gives `<root>/sessions`, the cloud
backend's local mirror. `Some(BackendKind::Local)` and `None` give
`KOTO_SESSIONS_BASE` when it is set, else `<root>/sessions`.

`None` is exact inside every koto tick, and outside one except when the
cloud backend is configured and someone exported `KOTO_SESSIONS_BASE`,
a variable koto documents for testing, by hand. A caller that wants
certainty and has koto on `PATH` reads the `sessions` field of
`koto session dir --json`, which comes from the same function. Neither
reads anything but the environment, and neither creates a directory.

`LocalDirSource::new(dir)` opens a sessions directory for reading once
its layout marker passes.

### What is promised

1. **Sessions.** A session is a directory directly under the sessions
   directory, named for its id, that holds `koto-<id>.state.jsonl`, its
   state log. A directory whose name starts with `.koto-staging-` isn't
   a session, and neither is one whose name holds `~`. Any other entry
   without that file is ignored, so koto can add files and dot-directories
   freely.
2. **Context values.** The value of a key is the raw bytes of
   `<session dir>/ctx/<key>`, for any key `validate_context_key` accepts;
   the `/` separators of a hierarchical key are subdirectories.
   `manifest.json` and `manifest.lock` directly under `ctx/` are koto's
   own files and name no key.
3. **The leg pointer.** `<session dir>/request-leg.toml` is a TOML file
   with three string fields: `request_id`, `leg_name` and `bound_at`. A
   session is bound to a request leg exactly when its pointer parses.
4. **The template path rule.** A session's compiled template is the file
   its `workflow_initialized` event's `template_path` names: an absolute
   path as written, a relative one against the session directory. An
   absolute path that doesn't exist, whose file name is 64 lowercase hex
   digits plus `.json`, falls back to the file of that name in the
   session directory when one is there, which is how an imported session
   runs. From the template a reader uses only `states.<name>.terminal`,
   so that is the only part of the template's shape promised here.
5. **The events that set a context key.** Exactly four event types set or
   supersede a key: a `transitioned` event's `context_assignments` set
   keys, and `context_added`, `context_removed` and `context_cleared`
   supersede them. The crate lists them as `CONTEXT_KEY_EVENTS`.
6. **The layout marker.** `<sessions dir>/.koto-store-layout` holds the
   store's layout number as ASCII digits, surrounding whitespace allowed,
   in at most 64 bytes. A missing marker means layout 1, and nothing
   writes one yet. A reader reads layouts up to its
   `STORE_LAYOUT_VERSION`, which is 1.

### The additive rule

The promised surface changes only additively, and additive means an
older reader stays correct, not just that it still parses. A change an
older reader would read without an error and get wrong is breaking: a
fifth event type that sets a key, a second place a context value can
live, a template fallback an older reader would miss, or a terminal flag
that moves out of `states.<name>.terminal`. New files and dot-directories
beside the promised ones, and fields an older reader ignores, are
additive.

### Breaking changes and the marker

A breaking change to the promised surface goes through the major-release
rules of the
[`CURRENT_SCHEMA_VERSION` bump protocol](#current_schema_version-bump-protocol),
in this order:

1. A crate release that reads both the old layout and the new one ships
   first.
2. Only then does a koto release's migration change the store and write
   the marker, naming the new layout number.

A reader checks the marker before it lists anything: `check_layout`,
which `LocalDirSource::new` and the dashboard's scan both call. A marker
naming a layout above the reader's refuses the whole store with an error
that names the marker's path, the layout found and the layout supported,
the way a log with a higher `schema_version` is refused. A marker that is
a symlink, isn't a regular file, is over 64 bytes or doesn't parse as a
number refuses the store the same way rather than being guessed at.

### What a dependent can rely on

A reader built from a given crate release:

- reads every state log whose `schema_version` is at most its
  `CURRENT_SCHEMA_VERSION`;
- reads an event type it doesn't know as `EventPayload::Unknown`, keeping
  its type name and raw payload, and goes on;
- ignores header fields it doesn't know;
- marks a session whose log has a higher `schema_version` unreadable,
  that one session only, while every other session still reads;
- reads only `states.<name>.terminal` from a compiled template and
  ignores every other field, known to it or not, so a newer koto's
  additive template change, such as a new top-level field, state field or
  gate type, leaves terminal detection correct;
- reads a state as not terminal when its template can't be read, isn't
  JSON, has no `states` object or doesn't declare the state.

The scan, `read_session_events` and `read_context` read state logs, leg
pointers, context values and the marker through one hardened read: it
never blocks on a FIFO or device, refuses a symlink at the file and a
path that resolves outside the store, and is capped at 512 MiB for a
state log, 64 KiB for a leg pointer, 16 MiB for a context value and 64
bytes for the marker. A refused state log or context value marks that
one session or value unreadable, and a refused leg pointer reads as no
pointer; the scan goes on. A compiled template goes through the same
hardened read, capped at 32 MiB, except that it follows a symlink and
has no containment check, since `--template` may name a file anywhere.
Where the reader gives a reason, it is a fixed category and the file's
path, never the file's bytes or a parser's message, which can quote them.

### Reading a context value

`read_context(session_dir, key, events)` answers a key as
`koto context get` does, without taking a lock, recording a read or
writing anything. Given the session's events from `read_session_events`,
a key whose latest writer is a transition's assignment answers from the
log, whatever `ctx/` holds; otherwise the value is the file under `ctx/`.
It refuses a symlink at any component of the value's path, where
`koto context get` follows one; koto never writes one.

Two limits are part of the promise:

- A read that races koto writing a value's content can see a torn value,
  since that write takes no lock a reader sees. The next read corrects
  it, and `koto context get` can see the same.
- Under the cloud backend the read returns this host's local mirror of
  the value. That matches the dashboard's local rows, and can trail a
  write made on another host.

### Reading an agent session's workflows

`koto_session_reader::chain::session_workflows(source, id, options)`
answers which workflows the agent session with harness session id `id`
ran, and `koto session workflows --harness-session <id> --json` prints
the same answer. A `LocalDirSource` is a source: `LocalDirSource::new`
for koto's sessions directory (`store: "local"`), `LocalDirSource::mirror`
for the cloud backend's local mirror (`store: "local_mirror"`). The
command reads the store its backend keeps: the sessions directory on the
local backend, and on the cloud backend the bucket itself, under the
workspace prefix of the directory it runs in (`store: "bucket"`), so it
sees what other hosts wrote there and never trails it. On either backend
templates and finished records are this host's own files. The read
follows records by name and lists no directory other than an anchor's
holds; it writes, locks and records nothing.

The records it reads, promised as the items above are:

1. **Anchors.** The anchor for `id` is the session `anchor-<id>`, whose
   header has `kind: "anchor"`. Its successors are `anchor-<id>-s2`,
   `-s3` and on; the family ends at the first name with no session. An
   anchor whose header has `holds_recorded: true` records a pointer for
   every workflow held while it is its family's live anchor. A workflow
   held through it after it closed and a successor opened has its pointer
   under that successor. Under the cloud backend koto can still write a
   pointer under the closed anchor later, for a workflow with a held-by
   link to it whose pointer the bucket lacks there.
2. **Holds pointers.** A file `<anchor dir>/ctx/koto/holds/<W>` says the
   anchor held workflow `<W>`. Its body is a JSON object with `v`,
   `holder_session_id` and `at`, at most 4 KiB. In the bucket the key
   adds a workspace prefix, `<anchor's prefix>/<anchor>/ctx/koto/holds/<Wp>/<W>`.
   `<Wp>` is the prefix `<W>`'s header records, or that of the directory
   the writer ran in when the header records none. The bucket read follows
   only a pointer whose `<Wp>` is its own workspace prefix, and counts any
   other entry in `refused` without reading under it.
3. **Held-by links.** A file
   `<workflow dir>/ctx/koto/links/held-by/<anchor>` whose body's
   `session` names that anchor bears a pointer out. A pointer without one
   isn't counted.
4. **The workflow's own log and template**, read as above, except that
   from the template this read also uses `initial_state`,
   `states.<name>.failure` and `states.<name>.transitions[].target`, to
   tell whether the template is one fixed path. Those fields are
   promised for this read alongside `states.<name>.terminal`. The
   template path the log records is opened only inside koto's template
   cache (`LocalDirSource::with_template_cache` sets it; by default it is
   found the way koto finds it, from `KOTO_HOME`, `XDG_CACHE_HOME` and
   `HOME`), or as the session's own copy of the template,
   `<workflow dir>/<64 hex>.json`, which an inline or imported session
   keeps. A path anywhere else, or with a `..` component, is never opened
   or echoed, and the entry reads `partial` with `template` unreadable.
5. **Finished records.** For a workflow whose state file is gone, the
   host's `<sessions dir>/.finished/<name>.json`, at most 64 KiB, of which
   this read uses `name`, `session_id`, `state` and `finished_at`. A
   record that is there but can't be used (over 64 KiB, not JSON, naming
   another workflow, or reached through a symlink) counts in `refused`;
   a missing one, or one written for another session of the same name,
   leaves the entry's record fields null and counts nothing.

The answer is one JSON object at `"v": 1`, with at least the keys `v`,
`harness_session`, `store`, `complete`, `stop`, `refused`, `anchors`,
`current` and `workflows`; each workflow has at least `name`,
`session_id`, `anchor`, `first_held_at`, `read`, `unreadable`,
`current_state`, `terminal`, `finished_at`, `transitions` and
`position`. A field that doesn't apply is `null`, never left out. A new
field, or a new value of `stop`, `read` or a transition's `kind`, is
additive and leaves `v` at 1; a field that is renamed, removed or
changes meaning raises it. The
[CLI guide](guides/cli-usage.md#session-workflows) describes each field.

The read never claims more than it saw. `complete` is false when the
read stopped (`stop` says why) or refused an entry, and true does not
prove nothing is missing, since a deleted pointer leaves no trace. A
pointer, link or log is read through the same hardened read as above,
so a symlink or an entry outside the store is refused. A workflow that
can't be read fails only its own entry; an anchor of the family that
can't be read fails the read.

`WorkflowsOptions::limits` bounds one read: `hops` (1024 anchors),
`pointers_per_holder` (1000), `requests` (4096 objects opened, found or
not, with a holds listing one object per `LISTING_PAGE` (1000) entries)
and `bytes` (1 GiB, all objects together). Each object's size is
checked against what is left before its body is read. Workflows are read
in the order of their earliest pointer, and the first one the budget
can't take whole is dropped with every one after it, so each entry a
limited read lists is the entry an unlimited read lists for it. A read
cut by `requests`, `bytes` or `pointers_per_holder` stops with
`request_budget`; a read stopped by `hop_cap` or `request_budget` names
no `current`. A
`ChainSource` counts each object it opens against the `Budget` it is
handed; embedding crates that implement the trait take on that duty.
Its method `log_and_tail` also says whether a log ends in a line that
isn't a whole event, which gives the stop `truncated_tail`. A source that
doesn't implement it keeps the default, which never says so.

### Reading a succession chain and a session's reports

`koto_session_reader::chain::holder_chain(source, names, options)`
answers which succession chain each named session belongs to, oldest
first, and `koto session chain <name> --json` prints the same answer for
one name. `koto_session_reader::chain::reports(source, name, options)`
answers which sessions were dispatched from `name`, and
`koto session reports <name> --json` prints it.
`koto_session_reader::chain::names_with_prefix(source, prefix)` lists
the session names that start with `prefix` and opens none of them, so a
caller can ask `holder_chain` about every session of a seat in one read.
Both verbs read this host's sessions directory through a
`LocalDirSource`; under the cloud backend that is the local mirror. Each
read follows records by name, lists only the directories of the sessions
it was asked about or reached, and writes, locks and records nothing,
so its cost grows with the chain or the reports and not with the store.

The records these reads use, promised as the items above are:

1. **Continues links.** `<S>/ctx/koto/links/continues/<P>` says `S`
   continues `P`. Of its JSON body the read uses `v`, `session` (`P`'s
   name) and `session_id` (`P`'s id, when the writer knew it).
2. **Dispatched-by links.** `<C>/ctx/koto/links/dispatched-by/<D>` says
   `C` was dispatched from `D`. The read uses `v`, `session`,
   `session_id`, `at` and `via`.
3. **The supersede marker.** `<P>/ctx/koto/superseded-by`, a JSON object
   at `v: 1` whose `successor` carries the successor's `name` and `id`.
4. **The supersede fence.** The first `session_superseded` event in
   `P`'s log a restart didn't write, of which the read uses `by`,
   `by_session_id`, `at` and `replaced`. It is read only when the marker
   is gone.
5. **Successor pointers.** `<P>/ctx/koto/continued-by/<Sp>/<S>`, written
   beside the predecessor `P` by the successor `S`, where `<Sp>` is `S`'s
   workspace prefix. Its body is a JSON object with `v` and
   `holder_session_id` (`S`'s id), at most 4 KiB. A forward hop through
   it counts only when `holder_session_id` is `S`'s own header id and
   `S`'s continues link names `P`'s id.
6. **Dispatched pointers.** `<D>/ctx/koto/dispatched/<C>`, with the same
   body. A report counts only when `C`'s header carries
   `holder_session_id` and `C` holds a dispatched-by link naming `D`'s
   id. A session whose `ctx/koto/dispatched/` directory doesn't exist
   reads `state: "predates_record"`. The delivery links beside them,
   `<D>/ctx/koto/child-links/<Cp>/<C>/<C's id>`, aren't reports and this
   read ignores them. They only say whose decision copies `D` accepts.
   A koto older than the links doesn't read them, and lists a copy
   accepted through one as unlinked.
7. **The successor stamp.** `<sessions dir>/.continued-by-since`, a JSON
   object with `v: 1` and `at`, the `created_at` of the first successor
   koto recorded beside its predecessor in this store. A stretch whose
   newest member was created before `at`, or in a store with no stamp,
   stops with `pointers_predate_record`, since a successor older than
   the record may have left no pointer.

`holder_chain` answers one JSON object at `"v": 1` with at least `v`,
`store` and `stretches`, and `unread` when the budget left a name
unread. Each stretch has at least `complete`, `stop` and `members`, and
each member at least `name`, `session_id`, `joined_by` (`supersede`,
`continues` or `null`) and `newest`. `reports` answers one object at
`"v": 1` with at least `v`, `store`, `session`, `session_id`, `state`,
`complete`, `unverified` and `reports`, and `stop` when the read was
cut; each report has `name`, `session_id`, `at` and `via`. A new field,
or a new value of `stop`, `state`, `joined_by` or `via`, is additive and
leaves `v` at 1; a field that is renamed, removed or changes meaning
raises it. The [CLI guide](guides/cli-usage.md#session-chain) describes
each field.

Neither read claims more than it saw. A stretch is `complete` only when
it has no `stop`, and a pointer or link that doesn't verify makes a
`broken_hop` or an `unverified` count and is left exactly as it is.
Every record goes through the hardened read above, so a symlink or an
entry outside the store is refused.

`ChainOptions::limits` and `ReportsOptions::limits` bound one read:
`hops` (1024 hops in each stretch, backward and forward together),
`pointers_per_holder` (1000), `requests` (`MAX_CHAIN_REQUESTS`, 8208
objects opened, found or not, shared by every stretch of one read) and
`bytes` (1 GiB). The costliest hop opens eight objects, so a chain koto
wrote stops at `hop_cap` before it runs out of `requests`; a read cut by
the budget stops with `request_budget`.

---

## Home wake file

koto appends one line to `_changes.jsonl` after each change to a step, a
session or a question on this host. A program that follows many sessions can
watch that one file instead of running koto's reads on a timer. A line only
says where to look again: it never says what the change was, and every answer
still comes from koto's own reads.

### Finding the file

The file is `_changes.jsonl` in the koto root, or in the directory
`KOTO_SESSIONS_BASE` names when that moves the store. A program asks koto for
it rather than computing it: `koto session dir --json` has a `changes` object
with the file's `path`, the line format's version in `format`, and in `kinds`
every kind this koto writes. A koto without the file has no `changes`.

koto creates the file with its first line, private to its owner (0600), so a
missing file means nothing was written yet.

### A line

One JSON object, ended by a newline:

```json
{"kind":"session","session":{"name":"child","id":"4f9c..."},"parent":{"name":"lead"},"token":"1766700000000000000.4242.0"}
```

| Field | Meaning |
|-------|---------|
| `kind` | `step`: the session took a step forward, by `--to` or back, or was cancelled. `session`: it was made, linked, unlinked or moved in the tree, or it's an anchor that closed. `question`: a question it raised changed, or a copy of one arrived in it |
| `session` | The session the change happened in, by `name` and `id`. On a `question` line, the session that raised the question or got the copy, whoever acted. No `id` means koto doesn't know it here |
| `parent` | On a `session` line, the session it was linked to or moved under, by `name` |
| `old_parent` | On a `session` line, the session it was unlinked from or moved away from, by `name` |
| `from`, `to` | On a `question` line, the sessions the question was passed from and to, by `name`. On a line for a copy, `from` alone: the session that handed the copy on, which is the one it was carried up from or the one a successor replaced |
| `token` | Makes every line different from every other. It has no other meaning |

`parent`, `old_parent`, `from` and `to` give a name and no `id`, since koto
can't always tell which session of that name is meant: it can be in another
workspace, or a new session can have taken the name.

Any link counts except the ones that record a wait or a close
(`koto/links/waited-by/`, `koto/links/closes/`), and so does the parent that
`koto init --parent` records. A `session` line without a `parent` doesn't mean
the session has none: a child that a batch makes gets a line of its own, but
none that names its parent. One command can write several lines.

A `question` line follows every change to a question, except those listed under
"What a reader may not rely on" below: raised, its content stored, answered,
withdrawn, settled, passed on, carried, or one of these taken back, and each
copy of these that another session gets: the one above the session that recorded
the change, or a successor. The kind is the same for all of them, and only a
pass between two sessions and a copy that one session handed on to another name
more than the one session. So a line never says that a question was answered, or
that a person is asked: a pass to or from a person has no `from` and no `to`.
The names in two lines together, one for a change and one for its copy, can hint
that a session other than the raiser acted; no line says so. Ask koto what is so
now, for example with `koto decisions open --at <session>`.

A line for a change taken back doesn't always mean that the question changed.
Taking back the question itself with `koto decisions reverse` closes it. Taking
back a withdrawal made with `koto decisions moot`, a dismissal, an inherit or a
carry leaves a line too, but changes nothing: the question stays withdrawn,
dismissed, inherited or carried
([koto#1261](https://github.com/tsukumogami/koto/issues/1261)).

`koto decisions open --at <name>` can miss an open question when the session that
raised it was imported under another name or moved aside. After
`koto session import --as`, it doesn't list the question under the new name, the
one a line gives for a change made there. After `koto init --replace-terminal`,
asked under a moved child's new name, it doesn't list that child's open question.
[koto#1241](https://github.com/tsukumogami/koto/issues/1241) covers both.
Nothing in the line or in `koto session list` tells you for certain that this
happened: the line's `name` and `id` can belong to two sessions, but the read can
also miss the question when they belong to one. So an empty answer doesn't prove
that nothing is open.

To be sure, run `koto decisions raised <name>`, first with the line's name and
then with every other name in `koto session list`, until one lists entries whose
`identity` starts with the line's `id`. Read all of those entries: a session can
have raised several questions, and the line doesn't say which one changed. Each
entry's `state` says whether that question is open, except after a move aside, as
described below. This found the question in every case tried, unless the question
itself was taken back. The name that finds it is:

- after an import with `--as`, the new name
- after `koto session replace`, the successor's name. Without `--as` that is the
  name in the line, beside the replaced session's `id`
- after `koto init --replace-terminal`, the name the earlier session was moved to.
  The line can still give its old name, which the new session has now

No entry anywhere can mean that the question itself was taken back, that the line
is for a copy, or that this host doesn't hold the question. On a line for a copy,
any entries found are the receiver's own questions, not the copied one. A line
without an `id` can't be looked up this way.

After `koto init --replace-terminal` moves a run aside, a question that the run or
a session below it raised can read in the wrong state, in both directions
([koto#1405](https://github.com/tsukumogami/koto/issues/1405)):

- A question that a session above had closed with `koto decisions moot`, `dismiss`,
  `inherit` or `settle-on-intent` can read as open again.
- An open question of a child can read as closed, once the new run starts a child
  with the old child's name. A closing entry that didn't count before can count
  then.

So before you start a run again under its old name, run
`koto decisions raised <name>` for the run and for every session below it, and note
each question's `identity` and `state`. An open question still shows as open then.
Afterwards the old names belong to the new sessions, if to any, and
`koto decisions raised` under a moved session's new name can show the wrong state.

`koto decisions history <identity>` shows which closing entries were written, by
which session and when. If it lists one, it can't show after a move aside whether
the question is open. koto works out `counted` again at each read, so an entry
that counted can show `"counted": false`, and one that never counted can show
`"counted": true`. If you have only the history, take a closing entry as a reason
to check with whoever closed the question: before you ask anybody the question
again, and before you treat it as closed.

koto refuses to replace a session while a question it raised is open.
`koto init --replace-terminal` refuses the same for the session it names, but
moves that session's finished children aside with their questions open. A replace
writes no line itself; a full read shows it.

### What a reader may rely on

- The line is written once the change is on this host's disk, before any
  upload to the bucket, and while the command may still be running. A
  `question` line on the cloud backend follows the upload instead: koto puts
  the change in the bucket first, and a copy in another session only there.
- Two commands writing at once leave two whole lines. Read up to the last
  newline. A full disk can leave part of a line, so treat one that isn't valid
  JSON as "look again".
- To start, note the file's end first and then read the sessions in full, so a
  change made in between isn't missed.
- New fields and new kinds can appear without `format` going up. Accept both,
  and treat an unknown kind as "look again". `format` goes up only when a
  reader of the version before would break.
- koto cuts the file to nothing, in place, once it holds 256 KiB. The file can
  grow past a reader's old place before the reader looks, so its size alone
  doesn't show a cut. Keep the last line you read together with its place;
  when that line is no longer exactly there, start again from the beginning
  of the file and read the sessions from koto in full.

### What a reader may not rely on

A line is a hint and can be missing. koto writes it without retrying, a line
that can't be written is one warning on stderr and never changes the command's
result, and a cut drops the lines before it. Keep a slow full read as the
fallback.

These changes write no line:

- a session removed, by cleanup, prune or a finished run
- a session renamed, as when `koto init --replace-terminal` moves an earlier
  run and its children aside
- `koto session replace`
- a session, link or question this host pulled from the bucket or imported
- the copy of a question's change taken back, when this host doesn't hold the
  record that was taken back, or can't read it. koto doesn't look for it in the
  bucket. The change itself still has its line. A program that reads only the
  session that got the copy learns of it at its next full read

Neither does anything that isn't a change to a step, a session or a question: a
judgment or another record that is no question, a context write or read, a
check's result, or koto's own staging folders.

---

## Future Stage 2 surface (informational)

The request-store substrate-orchestration traits (`SubstrateSpawner`,
`SubstrateWaker`, `SubstrateRespawner`) are the swap-in surface an
embedding crate uses for dispatching agents, delivering wakes, and respawning
crashed coordinators. Their APIs are still in flux as Issues 15 and
16 land; **Stage 2 lockdown is deferred** to a future minor release.
External substrates may exercise these traits but should not depend
on their exact shape across minor releases until the Stage 2 lockdown
ships.

---

## Rollback to 0.9.x

The forward path is well-defined: `StateFileHeader` evolves additively
under serde-default `Option<T>` fields, and `EventPayload` accepts new
variants via the `Unknown` catch-all. A 0.9.x reader can parse a
0.10.0 state file without losing data — new fields and variants are
preserved in the on-disk representation and re-decode losslessly when
a newer reader picks them up again.

**Reverse compatibility (0.10.0 → 0.9.x) is NOT officially supported.**
Once a workspace has been touched by 0.10.0 it should remain on
0.10.0. The retained-reader policy in the major-bump protocol above
does not extend to minor-version downgrade.

If a downgrade is unavoidable (e.g., a 0.10.0 regression forces a
roll-back to 0.9.x for an emergency patch), the operator should
first remove the request-store derived files that 0.9.x has no
machinery to understand:

```bash
# Run these BEFORE downgrading the koto binary.
rm -f ~/.koto/_terminal_index.jsonl
rm -f ~/.koto/_terminal_index.compact.lock
rm -rf ~/.koto/coordinators/
find ~/.koto/sessions/ -name claim.lock -delete
```

What 0.9.x will silently ignore on read (additive 0.10.0 header fields
that `serde(default)` to `None` when absent and that 0.9.x doesn't
look at): `parent_workflow`, `requested_by`, `assignment_claim`,
`coordinator_of_record`, `needs_agent`, `role`, `inputs`,
`dispatch_epoch`, `respawn_generation`. These remain on disk after
the downgrade; 0.9.x just doesn't read them. They become live again
on re-upgrade.

**One-way doors** — fields that 0.9.x cannot "undo" even if it ignored
them on read:

- `assignment_claim` on a header — 0.9.x has no claim-honoring
  machinery, so a session whose dispatched agent is mid-flight when
  the downgrade happens loses claim coherence. The sidecar removal
  above masks the disk side of this, but the in-memory coordinator
  state on the 0.9.x process won't know to back off.
- `dispatch_epoch` writes on a `ChildDispatched` event — 0.9.x cannot
  match wake events to specific epochs (Fix 1 in the 0.10.0 polish
  pass), so a re-dispatched child will not surface a second wake on
  the 0.9.x side.
- `respawn_generation` on a header — 0.9.x has no F1 cold-restart
  re-priming machinery (Issue 16); a respawned child carries the
  generation forward but 0.9.x will treat it as a normal session.

If you've made progress on a dispatched child under 0.10.0 and then
downgrade to 0.9.x, the safest path is to manually `koto session
cleanup` the affected children before the downgrade so the parent's
coordinator state on 0.9.x doesn't depend on request-store-specific
fields it can't interpret.

**Recommendation:** pin 0.10.0 once upgraded. If a regression is
discovered, file an issue against the 0.10.0 patch line rather than
attempting a downgrade.

---

## Operator-facing references

- `docs/workspace-layout.md` — operator catalog of request-store derived files
  (`_terminal_index.jsonl`, scan cursors, compaction lock, claim
  sidecars) and their safe-deletion semantics.
- `docs/designs/current/DESIGN-request-store-converge.md` — full request-store design,
  Decision 5 (this contract's source of authority).
