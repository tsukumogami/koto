# Workspace Layout

This document catalogs what koto writes under `~/.koto/` and the
derivability / safe-deletion semantics of each entry. Most of it is
derived: operators can prune any file in the "Derived files" section
below when troubleshooting without risk of data loss, because every
one of those entries is rebuildable from the authoritative session
state (headers + event logs).

Two trees and one file are authoritative and rebuild from nothing:
`~/.koto/sessions/`, `~/.koto/requests/`, and
`~/.koto/_decider_ledger.jsonl`. Deleting any of them destroys history.

`~/.koto` is the default koto root. When `KOTO_HOME` is set, everything
below lives under that directory instead, along with the compiled-template
cache (`cache/`), and `koto session dir` with no name prints the root in
effect.

Cross-references: `docs/STABILITY.md` for the public crate stability
contract; `docs/designs/current/DESIGN-request-store-converge.md` for the full
request-store design (Consequences > Mitigations, line 2223, is the source
of authority for this document).

## Directory tree

```
~/.koto/
├── sessions/                                  # AUTHORITATIVE state
│   ├── <session-id>/
│   │   ├── koto-<session-id>.state.jsonl      # header + event log
│   │   ├── run-journal.json                   # derived (run journal cache: run id, last driver)
│   │   ├── claim.lock                         # derived (request-store sidecar)
│   │   ├── .continued-by-owed                 # derived (a successor pointer still to write, see below)
│   │   ├── .copies-unchecked                  # AUTHORITATIVE (decision copies not checked yet, see below)
│   │   └── ctx/koto/continued-by/<prefix>/<successor>  # AUTHORITATIVE (successor pointer, see below)
│   ├── .continued-by-since                    # AUTHORITATIVE (successor stamp, see below)
│   ├── .migration-conflicts/                  # AUTHORITATIVE state (see below)
│   │   └── <repo-id>/<session-id>/
│   ├── .prune-plans/                          # derived (koto session prune previews)
│   │   ├── <token>.json                       # a finished-sessions plan
│   │   └── markers-<prefix>-<token>.json      # a migration-marker plan (--migrated-from)
│   └── .finished/                             # derived (finished records, see below)
│       └── <name>.json
├── requests/                                  # AUTHORITATIVE state
│   └── <request_id>/
│       ├── request.jsonl                      # header + event log
│       └── request.lock                       # flock target for the write path
├── coordinators/                              # derived (request-store cursor state)
│   └── <coord_id>/
│       └── scan_cursor.toml
├── wakes/                                     # derived (per-session wake signal)
│   └── <session-id>                           # one opaque line per wake
├── _decider_ledger.jsonl                      # AUTHORITATIVE state (decider consultations and answers)
├── _run_journal.jsonl                         # host-local record for external readers (see below)
├── _run_journal.NNNNNNNNNN.jsonl              # rotated journal files (rotation is on by default)
├── _run_journal.readers/                      # reader positions, written by readers (see below)
├── _changes.jsonl                             # host-local hint for programs following the store (see below)
├── _old_forms.jsonl                           # host-local record of old command forms run (see below)
├── _terminal_index.jsonl                      # derived (request-store skip-list)
└── _terminal_index.compact.lock               # derived (request-store compaction lease)
```

Sessions under `~/.koto/sessions/` ARE the authoritative state and
must not be deleted manually except via `koto session cleanup` or
`koto session prune`.

### How long a session directory lives

koto removes a session's directory on the tick that lands it in a
terminal state, with three exceptions that keep it: a terminal declared
`failure: true` is always kept; a session with a link or lineage (a
dispatcher, a koto parent or child, a `chain/parent`, or another session
naming it) is kept with its hierarchy, with or without the flag; and any
other terminal is kept when that tick passes `koto next --no-cleanup`.
The terminal response's `retention` field says which applied. A kept session's log and `ctx/`
stay exactly where they were, so `koto status`, `koto context get`,
`koto rewind` and a parent's `retry_failed` all still work on it.

A kept session is removed later by:

- reaching a success terminal without `--no-cleanup` after a retry or
  rewind, when it has no link or lineage;
- its parent being replaced with `koto init --attach-live
  --replace-terminal` once the retention rule releases their hierarchy,
  which first removes the parent's terminal descendants (never a running
  one, one with anything running under it, one it can't read, or one
  whose request leg still waits for its result); while the rule keeps
  the hierarchy, the replace moves the old run and its subtree aside to
  `<name>_r<N>` instead;
- `koto workspace prune --root <root>` on the finished root above it,
  once the retention rule releases it;
- `koto session prune`, which removes finished sessions as a previewed
  set and keeps any whose hierarchy has a live member or is still
  inside `retention.keep`, and the other protected cases its guide entry
  lists;
- `koto session cleanup <name>`, which removes it whatever the rule says
  and names the live members of its hierarchy it leaves behind.

`sessions/.prune-plans/` holds the would-remove list of each `koto
session prune` preview, one `<token>.json` per plan, so that `koto
session prune --apply --plan <token>` can say what changed since the
preview. The directory is created mode 0700 and each plan 0600. It is
derived and safe to delete: a missing plan only makes `--apply --plan`
refuse with `prune_plan_unknown`, and a preview removes plans older
than a day.

`sessions/.finished/` holds one record per session koto removed itself:
at its success terminal, or with its parent. Each `<name>.json` keeps
what `koto status` needs to answer for the removed session (its final
state, result, finish time, session id and execution directory), and is
written just before the removal. The directory is created mode 0700 and
each record 0600. A record keeps the session's whole result, including
any payload its result map carries, until the name is reused or the
prune removes it. It is derived and safe to delete: a missing record
only makes `koto status` answer `not found` for a name koto removed.
Creating a session deletes its name's record, as does a rewind that
moves a child session to a new name, and so does a person's removal
(`koto session cleanup`, `koto cancel --cleanup`) of a session a crash
left a record beside. `koto session prune` lists and removes records,
and nothing that lists sessions shows them.
A redirected store keeps its own records, and the cloud backend keeps
them in its local store; they never sync.

Storage cost: one session directory per kept session, the size it
already had at its terminal. On one developer workstation on
2026-09-27, `du -sk` over 160 session directories measured a median of
28 KB and a maximum of 104 KB. Retrying a session reuses its directory.
Kept sessions accumulate only under a root that is itself kept (a root
at a failure terminal, or one driven with `--no-cleanup` on every
tick), until that root is pruned.

A session started with `--continues <P>` under the local
backend leaves a pointer beside its predecessor,
`<P>/ctx/koto/continued-by/<prefix>/<successor>`, where `<prefix>` is the
successor's workspace prefix. Its body is
`{"v":1,"holder_session_id":"<successor's id>"}`, written mode 0600
through a temporary file and a rename. `koto session chain` follows it
forward from `<P>`. The pointer goes with its successor: removing the
successor (`koto session cleanup`, `koto session prune`, its own
terminal cleanup) removes it, and moving the successor aside renames it.
The first pointer koto writes in a sessions directory also creates
`sessions/.continued-by-since`, `{"v":1,"at":"<successor's created_at>"}`,
which is never rewritten; a chain whose newest member is older than it
reads `pointers_predate_record`, since koto may not have recorded that
member's successor. Neither file should be edited or deleted by hand:
a deleted pointer makes its predecessor read as the newest member of its
chain, and a deleted stamp makes every chain stop at
`pointers_predate_record`. The cloud backend keeps its successor
pointers in the bucket and writes neither file into its local mirror.

`<session dir>/.continued-by-owed` is an empty file, mode 0600, that
marks a pointer koto still owes. It is created before the pointer is
written and removed once the write succeeds, so a write that failed (a
permissions error beside the predecessor, say) leaves it, and the
successor's next tick tries again. It is derived and safe to delete:
without it a failed pointer is never retried, and the chain reads as it
would with the pointer deleted.

`<session dir>/.copies-unchecked` is an empty file, mode 0600, that
`koto session ensure` leaves in a session holding decisions until it has
checked that each one's copy is in its receiving session or spooled under
`~/.koto/fleet/owed-copies/`. A copy the receiving session refuses leaves it
too, whichever command sent it. A run that stopped early leaves it, `koto
session needed` keeps the path for it, and the next run that finishes
removes it. If no session up the chain can be reached by then, no run
removes it, and the path stays until a person forces the removal. The
same goes for a path that also holds another store's session: `ensure`
refuses it (exit 3) and leaves the mark in this store's sessions that
hold decisions. Don't delete it by hand: without it the path can be
removed while a settled decision has no copy.

`<session dir>/ctx/koto/child-links/<prefix>/<child>/<session id>` is a
delivery link: koto's record that this session accepts decision copies from
that child session, for a child its children pointer
(`ctx/koto/dispatched/<prefix>/<child>`) doesn't name. The body is the
pointer's, `{"v":1,"holder_session_id","machine","at"}`, written once and
never replaced. Under the cloud backend it is written to the bucket. Don't
delete one by hand: the copies it vouches for stop counting, and the session
can then be removed with their questions open.

`sessions/.migration-conflicts/` is session state too, not a cache: it
holds sessions the layout migration could not place because their name
was already taken at the flat level. They are whole sessions with their
event logs intact, and deleting the directory destroys them. Run `koto
session recover` to see what is in there; it reports only, and moves
nothing.

Request records under `~/.koto/requests/` are authoritative too and
have no cleanup verb at all, and so is the decider ledger. The four
derived files described further down are safe to delete; nothing else
here is.

### What programs outside koto may read

Programs other than koto read the sessions directory through the
`koto-session-reader` crate. The "Session store read surface" section of
`docs/STABILITY.md` promises what that reader reads: each session's
directory and state log, its `ctx/<key>` values, its `request-leg.toml`
pointer, the template its log names, the four events that set a context
key, and the layout marker. Its "Reading a succession chain and a
session's reports" section adds the records those two reads follow: the
continues and dispatched-by links, the supersede marker and fence, the
successor and dispatched pointers, and the successor stamp. Nothing else
in the sessions directory is promised.

The layout marker is `<sessions dir>/.koto-store-layout`. It names the
store's layout as a number, in at most 64 bytes of ASCII digits. A
missing marker means layout 1, and nothing writes one yet: the first koto
to write it will be the migration of a breaking layout change, released
after a crate release that reads both layouts. A reader, `koto dashboard`
included, refuses a store whose marker names a layout above its own, or
a marker it can't read as a number, with an error naming the marker's
path. Don't create the file by hand, since any number above 1 makes every
current reader refuse the store. Don't delete one a future koto wrote
either: an older reader would then read the newer layout as layout 1.

These files sit beside the promised ones, and their names and shapes can
change in any release:

- the context manifest, `<session dir>/ctx/manifest.json`, koto's own
  index of a session's values;
- lock files: `<session dir>/ctx/manifest.lock`,
  `<session dir>/claim.lock` and any other lock koto takes;
- the run journal: `<session dir>/run-journal.json` and the root's
  `_run_journal.jsonl`, whose own reader rules are in
  `docs/reference/run-journal.md`;
- the read spool, `<session dir>/context-reads.jsonl`, one line per
  `koto context get` or `koto context exists` read of the session, nearly all of
  its own scripts' included, kept on this host. The end of a visit takes its
  lines out, and past 8 MB they are summed in place;
- finished records, `<sessions dir>/.finished/<name>.json`;
- the owed mark, `<session dir>/.continued-by-owed`;
- the unchecked mark, `<session dir>/.copies-unchecked`.

## Authoritative state: `~/.koto/requests/`

`koto request create` mints an opaque lowercase identifier and writes
one directory per request:

```
~/.koto/requests/<request_id>/
├── request.jsonl     header line + every event for this request
└── request.lock      flock target for the validate-and-append critical section
```

`request.jsonl` is the whole record. The header line carries the
request's own `schema_version`, its id, creation timestamp,
`requested_by`, and `coordinator_of_record`; every line after it is an
event in the `request.` family — creation, leg binds, progress
appends, results, abandonments, and the close. A request's current
shape is a projection of that log, not a stored snapshot, and the
`revision` on every CLI response is the sequence number of the last
line.

Creation is a single atomic write. The header and the creation event
are buffered together, fsynced into a tempfile in the target
directory, then renamed into place with no-replace semantics — so a
crash can never leave a request whose header parses and whose log is
empty, and a colliding identifier is refused by the rename rather than
by a check that could race.

`request.lock` is a separate file from the log so acquiring the lock
never truncates or extends it. Every write takes it. That is not
politeness: the log's sequence numbers are derived from a read of the
last one, and the reader hard-errors on a gap, so two unlocked
concurrent appends computing the same next sequence would make the
request permanently unreadable. Acquisition is non-blocking plus retry
against a five-second deadline; a writer that loses the race that long
gets `lock_contention`, which is transient and retryable. Reads take
no lock at all and write nothing, so `get`, `list`, and `wait` never
contend with a writer.

**Permissions.** `requests/` and each `<request_id>/` directory are
created mode 0700, and both `request.jsonl` and `request.lock` are
opened mode 0600, rather than relying on the home directory's mode
having been set correctly once. Both paths refuse to follow a symlink
— the log through an explicit check before it is opened, the lock
through `O_NOFOLLOW` — so a planted link can't redirect an append into
a file the operator never meant to write.

### Why this outlives the sessions it references

A request names the child sessions bound to its legs, and those
sessions are usually deleted on their terminal tick (one at a failure
terminal is kept until something removes it). The request record
survives that by construction, not by every deletion site remembering
to spare it: nothing in koto walks `~/.koto/` outside `sessions/` and
`coordinators/`, so neither `koto session cleanup` nor `koto workspace
prune` touches `requests/`. A coordinator that restarts after its
children are gone still reads the full history — which legs resolved,
with what result, which were abandoned and why.

The flip side is that nothing deletes a request either. The store
grows monotonically for the life of the workspace, and `koto request
list` parses every record's header, so listing gets slower as records
accumulate. There is no prune verb for it yet. Operators who need the
space back can remove a `<request_id>/` directory by hand, accepting
that the history goes with it; do it only when no writer holds the
lock, since unlinking a lock file out from under a writer would leave
two writers locking different inodes.

### Two limitations

**Request records do not replicate under the cloud backend.** They
live on the local filesystem only. A workspace whose sessions
replicate will still have request records visible on one host.

**The store requires a local filesystem.** The write path's mutual
exclusion is flock, which is host-local. Two hosts appending to the
same record over a network filesystem would not see each other's lock,
would compute the same next sequence number, and would leave a log
whose sequence gap the reader refuses — the record becomes unreadable
rather than merely stale. Point `~/.koto/` at local storage.

Both are documented limitations rather than silent gaps.

## Derived state: `~/.koto/wakes/`

One file per session name, rung whenever a leg that session may be
waiting on changes, and read by `koto request watch` or any file
watcher. Each wake appends one opaque line; the file is never renamed,
is truncated in place once it reaches 32 KiB, and carries no state, so
deleting it loses nothing but a pending wake. A native file watcher
registered on a deleted file goes quiet, though: re-register it after a
delete. The directory is 0700
and each file 0600. See "Leg wakes and request watch" in
`docs/guides/cli-usage.md`.

## Authoritative state: `~/.koto/_decider_ledger.jsonl`

When a user opts in to a decider, koto records each consultation, and
each agent answer to a consultation it didn't apply, as one line in
this file. It's the evidence a template author reads, through `koto
decider report`, to decide whether an answer is reliable enough to let
koto apply it on its own.

Each line is a JSON object tagged by `kind`:

- `consulted`: written the moment a consultation is recorded in the
  session log. It carries everything the `decider_consulted` event
  does (state, `visit_seq`, provider, model, `input_sha256`, outcome,
  `error_class`, latency, `directive_bytes`, `endpoint_origin`, and
  per-field declaration hash, modes, probabilities, winner,
  confidence, threshold, `at_threshold`, and outcome).
- `answered`: written when the agent submits evidence on a visit whose
  consultation wasn't applied. It carries the submitted values of the
  declared fields only.
- `directed_exit`: written when the agent leaves such a visit with
  `koto next --to` instead of answering. It carries the state left,
  `visit_seq`, and the `target` state.
- `checked`: one consultation of one decider-check criterion. It
  carries everything the `decider_checked` event does, and, like
  `consulted`, drops its probabilities (marked `trimmed`) to fit the
  line cap.
- `check_overridden`: written by `koto overrides record` for each
  failed criterion an override of a blocking decider check moved past. It
  carries the state, `visit_seq`, the gate, `rule_id`,
  `declaration_hash`, and `override_kind` (`candidate_false_fail`; lines
  from older builds may also say `overridden_unanswered`, for an
  unanswered criterion; koto writes neither for a criterion waiting on the
  agent or one the agent answered `fail`, and a fallback to the agent
  writes no ledger line, its record being the session's `decider_fallback`
  event).

Every kind also carries `v` (always 1), `at` (RFC 3339 UTC), `session`
(the session name), and `session_id` (the session header's UUID, or
`null` for a header without one). A consultation and its answer (or
directed exit) pair on `session_id` plus `visit_seq`; session names are reused across
runs, so the name is never the join key. No line carries input
content, the API key, a response body, or error text.

Lines are capped at 4096 bytes and written with the same single
`O_APPEND` write and fsync as the terminal index, so concurrent
sessions never interleave. A `consulted` line over the cap is written
without its probability maps and with `"trimmed": true`; one still
over it is skipped with a warning.

- **Derivability:** none. The session logs the records came from are
  deleted when a session is cleaned up, and most sessions are cleaned up
  on their terminal tick; one kept at a failure terminal or with
  `--no-cleanup` is removed later, by its parent's removal, prune or
  `koto session cleanup`. The ledger can't be rebuilt.
- **Deletion:** nothing in koto deletes it. `koto session cleanup` and
  `koto workspace prune` remove session directories only, so the
  ledger outlives every session it describes. Deleting it by hand
  throws away every consultation and answer recorded so far.
- **Growth:** it isn't compacted or rotated in this version. It grows
  by a few hundred bytes per consultation and only for users who opted
  in.
- **Permissions:** koto creates it mode 0600. An existing file's mode
  is left alone.
- **Failure:** a ledger that can't be written (read-only, or a
  `~/.koto` that can't be created) costs one warning on stderr per
  record. The `koto next` response and exit code don't change.

## Home wake file: `~/.koto/_changes.jsonl`

One line after each change to a step, a session or a question on this host, for
a program that follows many sessions. With `KOTO_SESSIONS_BASE` set on the
local backend the file is in that directory instead; `koto session dir --json`
prints its path. koto never reads it back and cuts it in place at 256 KiB, so
deleting it loses nothing but the hints in it. The file is 0600. "Home wake file" in
[`docs/STABILITY.md`](STABILITY.md#home-wake-file) says what a reader may
rely on.

## Run journal: `~/.koto/_run_journal.jsonl`

A host-local record of session identity and progress for tooling outside
koto: one JSON line when a session starts, enters a state, reaches a
terminal or is cancelled, or is driven by a different Claude Code session
than the last one recorded. It sits beside the decider ledger and the
terminal index and, like them, stays on this host: cloud sync never
carries it. It's derived, written from what sessions commit, and isn't
session state: `koto session import` doesn't carry it, nothing resumes
from it, and koto never reads its records back, so deleting it changes
nothing koto does. Unlike the terminal index it can't be rebuilt, though:
its lines outlive the sessions they describe.

The journal lives with the store it describes: `~/.koto/_run_journal.jsonl`
for the default store (and the cloud store, which keeps its local copies
there), and `<base>/_run_journal.jsonl` for a store redirected with
`KOTO_SESSIONS_BASE=<base>`, never the real home's file. Each session's
`run-journal.json` caches its run id and the driver it last recorded; it's
derived too, goes with the session directory, and is rebuilt from the
header when missing.

No session-lifecycle command deletes or rewrites the journal. Rotation is
on by default: the write that would take the journal past 64 MiB moves it to
`_run_journal.NNNNNNNNNN.jsonl` (ten digits, numbered in rotation order) and
starts a fresh journal. Rotated files older than the retention bound (30
days by default) are removed at a later rotation unless a reader's position
in `_run_journal.readers/` still needs them, and at each rotation the oldest
rotated files are removed, reader or not, so the journal and its rotated
files together stay within 256 MiB. Setting the size bound to 0 in user
config turns rotation, and with it the cap, off. The rotated files are as derived as the journal itself; the
readers directory holds files readers write, which koto only reads.
`docs/reference/run-journal.md` documents the record format, the rotation
and reader rules, the settings and how to remove the journal by hand.

## Old forms record: `~/.koto/_old_forms.jsonl`

One JSON line for each run of a command form that still works but is due
to be removed once nothing runs it (`koto init --continues --supersede`
with its `--carry` and `--expect-state`, `koto session import`,
`koto session link --adopted-by`, `koto session anchor correct`,
`koto session chain` and `koto session rebind`). A line names the forms, the time, the koto
version, the directory, and what ran koto: the parent process's command
line, a guess at whether that was a script, an agent or a person, and
`KOTO_ANCHOR` when set. `koto old-forms` reads it back; the
[CLI usage guide](guides/cli-usage.md#old-forms) gives the line format.

- **Derivability:** none, but nothing koto does depends on it: no
  command other than `koto old-forms` reads it, and deleting it only
  forgets the runs recorded so far.
- **Permissions:** koto creates it mode 0600.
- **Failure:** the append is best effort. A file that can't be written
  never fails the command it records.
- **Cloud sync:** it stays on this host.

## Derived files introduced by the request-store

### 1. `~/.koto/_terminal_index.jsonl`

The workspace-wide skip-list of terminal sessions (Issue 8). Each
line is one JSONL entry: `{session_id, terminal_at, header_mtime_ns,
terminal_state}`. The discovery scan consults the file to avoid
re-walking terminal sessions on every tick.

- **Derivability:** every entry is recoverable by walking session
  headers under `~/.koto/sessions/` and reading their `terminal_state`
  fields (or replaying the event log to derive `current_state` and
  the template's `terminal: true` flag).
- **Safe to delete:** yes. The next discovery scan rebuilds the
  in-memory dedup map; the writer re-populates the file as new
  sessions reach terminal.
- **Recovery cost:** at year-2 workspace scale (~26k sessions, ~25.9k
  terminal), the first scan after deletion walks every header on
  disk. This is the cold-cursor / full-rescan path measured by
  `benches/discovery_scan.rs` — typically ~150 ms at 26k on the
  reference hardware.

### 2. `~/.koto/coordinators/<coord_id>/scan_cursor.toml`

Per-coordinator scan cursor (Issue 7). Records the last
`(scan_time, max_header_mtime, seen_at_boundary)` triple so the next
tick can resume incremental walks instead of redoing the full
workspace.

- **Derivability:** the cursor IS derived state. A fresh-rescan
  produces a new cursor on the next tick that captures the current
  scan boundary.
- **Safe to delete:** yes. Deleting the cursor (or letting the 7-day
  TTL fire automatically) triggers a full-rescan fallback on the
  next tick.
- **Recovery cost:** ~150 ms one-time at 26k sessions on the
  reference hardware. The discipline is the same as the
  `_terminal_index.jsonl` cold-cursor path; subsequent ticks are
  back to ~30 ms steady-state.

### 3. `~/.koto/_terminal_index.compact.lock`

Single-writer lease for the terminal-index compaction routine
(Issue 9). Created via `O_CREAT | O_EXCL` so two coordinators
racing on compaction never both run the rewrite. The lock body is
TOML: `{coord_id, started_at, started_at_unix_seconds}`.

- **Derivability:** the lock IS derived state. It encodes "a
  compaction is in progress"; the underlying `_terminal_index.jsonl`
  carries the authoritative skip-list, and the `.jsonl.tmp` (if
  present alongside) is a partial rewrite.
- **Safe to delete:** yes, but with caveats. Deleting an active
  lock while a coordinator is mid-compaction lets a second
  coordinator race the rewrite; both will then overwrite each other
  via `rename(2)`. Use `koto workspace prune` to remove stale
  locks safely (the prune verb checks the `started_at` timestamp
  against the configured timeout).
- **Recovery cost:** the stale-lock recovery walk inside
  `recover_stale_compact_lock` cleans up automatically on the next
  compaction tick when the lock's `started_at` exceeds
  `request_store.compact_lock_timeout_seconds` (default 3600 s) AND the
  recorded `coord_id` is foreign. No operator action required for
  typical crashed-coordinator cases.

### 4. `~/.koto/sessions/<session-id>/claim.lock` (per-session)

Per-session O_EXCL claim sidecar (Issue 11). Created when a
coordinator picks up a request-store dispatched child; carries the
claiming `coord_id` + `claimed_at` timestamp. Unlinked when the
dispatched agent completes the child's terminal write.

- **Derivability:** the sidecar IS derived state. The header's
  `assignment_claim` field carries the authoritative claim record;
  the sidecar is the O_EXCL semaphore that prevents two coordinators
  from claiming the same child.
- **Safe to delete:** yes, but only after the dispatched agent has
  reached terminal. Deleting a sidecar while a dispatch is in flight
  allows a second coordinator to re-claim the same child. Use
  `koto workspace prune` to remove sidecars whose owning coordinator
  is older than the configured `request_store.stale_claim_timeout_seconds`
  (default 600 s).
- **Recovery cost:** the stale-claim recovery walk inside Issue 11's
  `recover_orphaned_sidecar` cleans up dead-coord sidecars on the
  next coordinator's tick. No operator action required for typical
  crashed-coordinator cases.

## Recommended prune cadence

Per the design's Consequences > Mitigations (line 2223), operators
should run `koto workspace prune` on a **weekly to monthly**
cadence. The verb is idempotent and tolerates a missing workspace.

```bash
# Manual prune (dry-run first if you want a preview)
koto workspace prune --root <session-id> --dry-run
koto workspace prune --root <session-id>

# Cron the prune to fire every Sunday at 02:00
0 2 * * 0 /usr/local/bin/koto workspace prune --root <session-id> --yes >/dev/null 2>&1
```

`koto workspace prune` reclaims:

- Stale scan cursors whose `last_scan_at` exceeds the 7-day TTL.
- Stale compaction locks whose `started_at` exceeds
  `request_store.compact_lock_timeout_seconds`.
- Stale claim sidecars whose `claimed_at` exceeds
  `request_store.stale_claim_timeout_seconds`.

Of the session directories under `~/.koto/sessions/`, the verb removes
only members of the named root's subtree that the retention rule
releases, and lists the rest with their reasons. Otherwise session
cleanup is the operator-driven `koto session cleanup <session-id>` path
for one session, and `koto session prune` for finished sessions as a
set:

```bash
# Preview, then remove only what the preview listed
koto session prune --older-than 30d
koto session prune --apply --plan <token>

# Unattended: remove what is finished and unprotected at run time, in one
# step with no preview (the rules still apply)
0 3 * * 0 /usr/local/bin/koto session prune --apply --older-than 30d >/dev/null 2>&1
```

Under the cloud backend, `koto session import` leaves a `migrated.json`
marker in the bucket beside the session it moved, and the prune above
leaves those markers alone. They can now be removed too, with
`koto session prune --migrated-from <old workspace>`: a marker goes,
together with the old copy beside it, only when the session it points
at is present at its target, with a log that reads cleanly and begins
with every event of the old copy's log, and the copy (or any session
continuing it) is no longer running, pinned or within retention.
`session.cloud.marker_retain_days` is accepted but no longer decides. That mode works on the bucket only and never touches
`$HOME/.koto/sessions/` beyond its stored plan; see
`docs/guides/cloud-sync-setup.md` for the rule.

### Sizing your prune cadence

Concrete per-session on-disk costs (measurements taken on the
reference Linux/ext4 setup, average-case workloads):

- **State-file header line:** ~500 bytes (varies with `requested_by`,
  `coordinator_of_record`, `assignment_claim` populated).
- **Event log:** typically 5-50 KB per session depending on workflow
  depth. A 5-state linear workflow with one `evidence_submitted` per
  state lands around 5 KB; a /shirabe:design workflow with parallel
  dispatch and per-state confirmations lands around 30-50 KB.
- **Claim sidecar (`claim.lock`):** ~150 bytes (request-store dispatched
  children only; plain children carry no sidecar).
- **Per-coordinator scan cursor (`scan_cursor.toml`):** ~200 bytes.

We use a 10 KB per-session estimate below as the typical median when
mixing /work-on, /design, and /decision workflows.

**Worked example — 100 workflows/day at typical depth:**

- 100 × 10 KB = ~1 MB/day = ~7 MB/week = ~30 MB/month.
- Weekly prune cadence keeps the workspace under ~7 MB steady-state.
- Monthly prune cadence keeps it under ~30 MB.

**Worked example — 1000 workflows/day at typical depth:**

- 1000 × 10 KB = ~10 MB/day = ~70 MB/week = ~300 MB/month.
- Weekly prune cadence keeps the workspace under ~70 MB steady-state.
- Daily prune cadence keeps it under ~10 MB.

**Recommended cadence by workload tier:**

| Workload | Typical workflows/day | Recommended cadence |
|----------|----------------------|---------------------|
| Low (solo, occasional) | 1-10 | Monthly |
| Medium (active solo / small team) | 10-200 | Weekly |
| High (team or CI-driven) | 200-2000 | Daily |
| Very high (LLM agents at scale) | > 2000 | Twice-daily or hourly |

The cron snippet above runs once a week. For higher cadences, switch
the cron expression to `0 2 * * *` (daily) or `0 */6 * * *`
(every 6 hours).

### Sizing the stale-claim timeout

The `request_store.stale_claim_timeout_seconds` config dimension
(default 600s / 10 min) controls when Issue 11's recovery walk
treats a still-held claim as stale and unlinks the sidecar so a
fresh coordinator can re-claim. Set this too low and you'll
false-positive on legitimate long-running work; set it too high and
a crashed coordinator's sidecar lingers, blocking the affected
children indefinitely.

**Typical claim-to-terminal durations by workload type:**

- **Short tool runs (lints, formatters, status checks):** 30-60s.
- **Medium reviews (/work-on, /design subroutines):** 2-5 min.
- **Long /decision phases (multi-agent bake-offs, peer review):**
  5-30 min.
- **Respawn-heavy workloads (LLM-driven loops with retries):**
  can legitimately exceed 30 min.

**Cost of a false-redelegation** (timeout fires while the original
agent is still working): both the original AND the re-dispatched
agent burn LLM tokens; the audit log records spurious
`ChildRedelegated` events; idempotency-hash collisions can surface
on the next event-write attempt; in extreme cases the original's
terminal write races the re-dispatch's claim. None corrupt state —
the request-store contract handles the race — but the operational
noise is high.

**Recommendation:** set the timeout to your **typical claim duration
plus a 3-5x safety multiplier**.

- Medium-depth review workloads → keep the default 600s (10 min).
- Long-decision workloads → bump to **3600s (60 min) or higher**.
- Respawn-heavy LLM workloads → bump to **7200s+ (2 hours)** and
  rely on the substrate's own crash-detection rather than the
  request-store timeout.

```bash
# Set the timeout to 1 hour for long-decision workloads
koto config set request_store.stale_claim_timeout_seconds 3600 --user
```

## When to delete manually

The supported flow is `koto workspace prune`. Manual deletion is a
diagnostic shortcut for an operator investigating an unusual state —
e.g., a coordinator stuck behind a stale lock that the prune verb
should but hasn't cleared. The four derivability rules above keep
manual deletion of those four files safe: every one rebuilds on the
next tick.

The exceptions are `~/.koto/sessions/<session-id>/`,
`~/.koto/requests/<request_id>/`, and `~/.koto/_decider_ledger.jsonl`:
they're NOT derived and hold the authoritative state. Deleting any of
them permanently destroys the history it holds.

## Cross-references

- `docs/STABILITY.md` — public crate surface lockdown (Issue 19,
  Decision 5).
- `docs/designs/current/DESIGN-request-store-converge.md` — full request-store design.
  Consequences > Mitigations (line 2223) is the source of
  authority for this document.
- `docs/designs/current/DESIGN-request-lifecycle.md` — Decision 1, the source
  of authority for the `~/.koto/requests/` layout.
- `docs/reference/error-codes.md` — the `koto request` code set,
  including the bounds and their config keys.
- `docs/reference/run-journal.md` — the run journal's format and
  reader rules.
- `koto workspace prune --help` — the operator-driven cleanup verb.
