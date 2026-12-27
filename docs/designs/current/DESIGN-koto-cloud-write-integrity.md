---
schema: design/v1
status: Current
problem: |
  koto's cloud backend writes to this host first and pushes to the bucket
  afterwards, and a push that fails is a stderr warning with exit 0. The
  backend is also chosen per process from configuration, never from the
  session, so a process without the cloud settings appends to a cloud
  session's local copy as if it were a local session. Scripts and agents that
  read only the exit status can't tell either case from success.
decision: |
  Every writing command on a cloud session passes a store guard in the
  storage layer, pushes whatever an earlier command left owed, applies its
  write, and pushes in the command path before printing, so the push result
  decides stdout and the exit status. A per-session owed record makes the
  owed list exact. The version record keeps its format and gains a lock and a
  real failure path, removal waits for the bucket, and two top-level flags,
  `--offline` and `--allow-store-mismatch`, are the only ways to get exit 0
  from a write the bucket didn't confirm.
rationale: |
  Each rule sits where every path already goes: the guard beside the fence
  checks in the append path, the push result on the call chain the write
  took, the owed record in the code that applies a write. New verbs inherit
  all three, and a tick that succeeds makes no additional request because
  the checks read local files and confirmation is the response to a PUT koto
  already sends. Choosing the backend from the session, reporting from an
  exit hook, and dropping the version record were each rejected for failing
  one of those tests.
upstream: docs/prds/PRD-koto-cloud-write-integrity.md
decision_provenance: inline-resolved
---

# DESIGN: koto cloud write integrity

## Status

Current

## Context and Problem Statement

The cloud backend (`src/session/cloud.rs`) is a local store with a mirror. A
writing command changes the session directory under koto's root, then pushes
the changed objects to an S3-compatible bucket. Three structural facts make a
failed or misdirected write invisible to a caller that reads stdout and the
exit status.

The first is where the push runs. A tick opens a write window, applies its
changes locally, prints its JSON answer, and flushes the window on the way
out. The flush result can't reach stdout or the exit status, so a push that
fails becomes a `warning: cloud sync` line on stderr. Commands that push per
write swallow the error in the same way: the function that pushes the state
log after an append prints the error and returns success. `koto context add`
is the one command that was changed to wait for confirmation and exit 3.

The second is where the backend is chosen. `build_backend()` in
`src/cli/mod.rs` resolves local or cloud once per process from configuration
and environment. The session's header records the store it was created in,
and only `koto init` reads that record when attaching. The local backend and
the cloud backend's local copy share one directory, so a process that
resolved the local backend finds a cloud session, appends to it, and at the
last state removes it. Nothing is pushed and nothing is warned about. Three
ordinary conditions produce such a process: a hook whose environment lacks
the `KOTO_SESSION_*` settings, a launch policy that strips them, and a
project configuration file whose `[session]` table has no `backend` key,
which resets a user-level `cloud` to local.

The third is how the code reads a request that didn't finish. Existence
probes collapse "couldn't ask" into "absent" and go on to create. The version
record, `version.json`, is read, incremented and saved without a lock and
marked synced before its upload is confirmed. Removal deletes the local copy
before the bucket's side is known.

The requirements this design answers come from the upstream document and are
restated where each decision meets them. In short: a writing command on a
cloud session exits 0 only when every object a second host needs is confirmed
in the session's bucket, or when the caller asked on that command to work
without the bucket; every other outcome is exit 3 with one JSON object on
stdout that carries a stable `code` and says whether the write was applied
here; a process that resolved a different store is refused before it changes
anything; a check that couldn't finish is never read as "no"; and a tick that
succeeds makes no more bucket requests than it does at v0.50.0.

## Decision Drivers

- **Callers read stdout and the exit status only.** Every outcome that
  matters must be distinguishable there; stderr carries nothing a script
  needs.
- **Nothing is lost.** A write the agent made is kept on this host and
  reported as owed; it is never rolled back.
- **No request added to a successful tick.** Confirmation comes from the
  responses to the writes koto already sends, and the store check reads only
  local data.
- **No retries added.** A failing command makes at most the requests the
  succeeding one makes, plus the one retry the client library already does.
  The exceptions are the uploads that go up on a condition, the state log and
  the version record: when another host was faster, each reads again and tries
  up to four times.
- **One place, not thirty.** koto has many writing verbs. A check or a
  failure path that each verb must remember to call will be forgotten by the
  next verb added.
- **Local sessions don't change.** A session whose record names no bucket
  produces the same stdout and exit status as at v0.50.0.
- **Explicit choices can't be set once and forgotten.** Offline work and the
  wrong-store override are options on the command; no configuration file,
  environment variable or default turns them on.
- **Other hosts run older releases.** The bucket layout and `version.json`
  stay readable by koto versions already in the field.
- **Tests run on every pull request.** Each behaviour is testable against the
  in-process bucket in `tests/support/fake_s3.rs`, with no feature flag.
- **Callers in other repositories change first.** The workspace hooks and
  shirabe's launch policy must carry the backend settings before a koto
  release refuses wrong-store writes.

## Considered Options

### Decision 1: Where the store check sits

Resolved inline.

A writing command must not change a cloud session from a process that
resolved a different store. "Cloud session" means the session's header names
a bucket in `origin.store`; "different store" means the process resolved the
local backend, or a cloud backend with another bucket. The refusal has to
come before anything changes, exit 3, and print one JSON object that names
both stores. It has to hold whatever produced the other store, including
`KOTO_HOME`, which forces the local backend.

koto has no single entry point for writes. `build_backend()` is called from
twenty places, and each verb arm runs its own pre-checks; `koto next`,
`koto session update`, `koto session link`, the pin verbs, the anchor verbs
and the request verbs skip the one shared pre-check there is
(`refuse_if_unlocated`). Below the CLI, every log append ends in
`append_under_lock` in `src/engine/persistence/append.rs`, which already
reads the header line to refuse a fenced or rebound session. Context writes,
header rewrites and removal go through the `SessionBackend` trait instead.

Key assumptions:

- The header's `origin.store` is trustworthy for sessions created at or after
  the release that started recording it. A header with kind `cloud` and no
  bucket is treated as matching any cloud process, as `koto init` attach does
  today.
- A session whose header says `local` is never refused, whichever backend the
  process resolved. Sessions that never belonged to a bucket keep today's
  behaviour.

#### Chosen: one guard in the storage layer, with a CLI pre-check for the message

`build_backend()` records the resolved store identity (kind and bucket) in a
process-wide cell, next to the fence state that `append_under_lock` already
consults. Two places compare it with the header:

- `append_under_lock`, beside `refuse_if_fenced` and `refuse_if_rebound`,
  which covers every verb that appends to the log, present and future.
- The mutating methods of `impl SessionBackend for Backend` in
  `src/session/mod.rs` that don't append: context store and remove, header
  rewrite, cleanup and relocate.

Both return a typed `StoreMismatch { recorded, resolved }` error. The header
read is the first line of the content the append path has already loaded
(`prepare_append`'s tail), so the
check costs no request and no extra file read on the append path.

The CLI adds `refuse_if_store_mismatch(name)` at the top of `run()`'s
dispatch for every verb classified as writing, so the refusal is printed
before a verb does anything else (evaluating gates, running a command,
opening a write window). The storage guard is what makes the rule hold; the
CLI call is what makes the refusal early and well formed, and that is its
only purpose. A verb added later
without the CLI call is still refused at its first write, through the same
typed error and the same printer.

#### Alternatives Considered

**A CLI pre-check only.** Add the refusal next to `refuse_if_unlocated` in
each writing verb's arm. Rejected because that helper's own coverage shows
the weakness: six verb families don't call it today, and nothing fails when
a new verb forgets.

**Choose the backend from the session.** Have `build_backend()` read the
session's header and construct the cloud backend the header names. Rejected
because the processes at issue lack credentials, so the write would fail one
step later as an unreachable bucket, with a message about credentials where
the real cause is a missing setting; it also makes backend choice depend on a
file read before configuration is known to be coherent.

**Refuse in `build_backend()` when configuration looks trimmed.** Detect a
cloud root with a local process and stop every command. Rejected because it
would stop read-only commands and local sessions that live beside cloud ones.

### Decision 2: The shape of the two explicit options

Resolved inline.

Two per-invocation choices are required. One works without the bucket on
purpose: no request is made even if the bucket is reachable, the write is
kept here, the command exits 0 and its output lists what is owed. The other
lets a write through from a process that resolved a different store; such a
write also stays on this host and makes no request. They are separate: the
first doesn't lift the store refusal. Neither may be turned on by a
configuration file, an environment variable or a default.

Key assumptions:

- A caller that wants either behaviour for a whole run can pass the flag on
  each command; nothing in koto needs to remember it.
- A tick's child commands run inside the tick's write window and don't push
  on their own, so an offline tick needs no flag on them.

#### Chosen: two flags on the top-level command, before the verb

`koto --offline <verb> ...` and `koto --allow-store-mismatch <verb> ...`,
declared as plain fields on `App` in `src/cli/mod.rs` the way `--workspace`
is, with no `env` attribute and no configuration key. `run()` reads them
once, records them in the same process-wide cell as the store identity, and
refuses them with a usage error (exit 2) on verbs where they have no
meaning: read-only verbs, the verbs that remove a session, and
`koto session flush` and `koto session resolve`, whose whole purpose is to
talk to the bucket. A removal has nothing to keep owed, so it accepts
neither flag.

Each flagged write is preceded by one log event, `store_exception_recorded`,
with `kind` `offline` or `store_mismatch` and the two store identities. The
name avoids "override", which `gate_override_recorded` and the
`koto overrides` verb already use for something else. Releases already in
the field read an unknown event type as `Unknown` and carry on.

#### Alternatives Considered

**Environment variables.** `KOTO_OFFLINE=1` and a second variable. Rejected
because an exported variable is ambient: it outlives the command it was
meant for, which is the set-once-and-forget failure the requirement rules
out.

**A flag on each writing verb.** `koto next --offline`, and so on. Rejected
because it touches every writing variant in the clap tree, and a verb added
later has no offline mode until someone remembers to add it.

**One flag for both.** A single `--local-only`. Rejected because the two
situations differ in what the caller is asserting: "I know the bucket is
away" versus "I know this process isn't configured for this session's
store". Merging them would let a routine offline flag silence a
misconfigured hook.

### Decision 3: How a failed push reaches stdout and the exit status

Resolved inline.

A writing command that applied its write here but couldn't confirm every
required object in the bucket must exit 3 and print one JSON object: a
push-owed `code`, a `reason` (bucket unreachable, or credentials rejected),
a flag saying the write was applied, the state the session is now in, the
exact list of owed objects and the command that pushes them. A push the
bucket rejected because another host wrote first gets a different `code`.
The required objects are the state log, the template, context content and
its manifest, and the version record.

Today the tick's flush runs in an exit hook registered at
`src/cli/mod.rs:3189`, after `handle_next` has printed its answer. A hook is
`FnOnce()` and `exit::exit` leaves with the code it was given, so the flush
can't change either output. After the print, the tick still appends events
(rule deliveries, `InstructionsDelivered`, the terminal-tick bookkeeping).
Commands outside a tick push per write through `push_state_after_write`,
which prints the error and returns `Ok`.

Key assumptions:

- Appending the tick's bookkeeping events before printing doesn't change
  what a caller observes on success: the same events land in the same order
  relative to each other.
- Bucket errors can be classified from the `S3Error` in the error chain;
  `remote_feed::failure_class` already maps 401 and 403 to `Denied`.

#### Chosen: flush in the command path before printing, and return a typed error

`handle_next` moves its post-print appends ahead of the print, then calls
the flush, then prints. The flush and every per-write push return
`Result<(), PushFailure>`, where `PushFailure` is `Owed { reason, owed }` or
`Conflict { owed }`. `push_state_after_write` returns the error it used to
print. `reason` comes from `failure_class`: `Denied` is
`credentials_rejected`, everything else (`Unreachable`, `Timeout`,
`Throttled`, a 5xx) is `unreachable`. A 412 on the conditional state PUT
that survives the existing fetch-compare-retry, and a version check that
finds the bucket ahead, become `Conflict`; the string match on
`"session conflict:"` goes away.

One printer, `exit_with_push_failure`, emits a flat object in the shape
`session_lookup_failed` already uses, through `exit_with_error_code`, with
exit 3:

```json
{"error": "...", "code": "push_owed", "reason": "unreachable",
 "applied": true, "session": "<name>", "state": "<state>",
 "owed": [{"object": "state_log"}, {"object": "version_record"}],
 "push_command": "koto session flush <name>"}
```

The conflict object has `code` `session_conflict`, the same `applied`,
`state` and `owed` fields, and names `koto session resolve <name>` as the
next command. On a failed tick the error object replaces the directive: the
caller pushes, then asks `koto next` with no evidence for the directive of
the state it reached. koto doesn't deduplicate evidence submitted twice; the
`applied` flag and `state` are what the caller uses to avoid that.

The exit hook stays registered as a last resort for paths that leave early.
It no longer reports: whatever it can't push is already in the owed record
(Decision 4), so the next command sees it.

Confirmation uses the responses to the PUTs koto already sends. No HEAD or
read-back is added, so a successful tick makes the requests it makes today,
and a failing one stops at the first failed class without retrying.

#### Alternatives Considered

**Let exit hooks set the exit code and print a second object.** Change
`exit.rs` so a hook can return a status, and have the flush hook print the
push-owed object after the directive. Rejected because stdout would then
hold two JSON documents, which breaks every caller that parses it, and the
caller would already have a directive it shouldn't act on.

**Push each write as it is made, with no window.** Make the tick push after
every append like the commands outside a tick. Rejected because a tick
appends several events; pushing each one multiplies the conditional PUTs and
breaks the rule that a successful tick costs no more requests than today.

**Keep exit 0 and add an `owed` field to the success output.** Rejected by
the owner's decision that a failed push fails the command: callers check the
exit status, and a field in a success object is as unread as stderr.

### Decision 4: What records an owed write, and who pushes it

Resolved inline.

What is owed must survive the process. Every later writing command on the
session pushes the owed required objects before applying its own write; if
it can't, it applies nothing and fails with the applied flag false.
`koto session flush` exits 0 only when nothing is owed, required or
optional, and `koto status` lists what is owed without contacting the
bucket. Optional objects (the summary, name-index entries, pointers, pins)
may stay owed without failing a command.

On disk today only context keys have a strict owed record,
`cloud-ctx-owed.json`, written before the local apply and drained on a
confirmed push. The summary has a flag file. The state log's owed status is
inferred from a best-effort stamp, the template's and the version record's
aren't recorded at all, and a later command that finds an open batch treats
a failed flush as a warning and proceeds.

Key assumptions:

- Writing one small local file before each apply is acceptable; the context
  path already does it.
- With nothing owed, the pre-write step reads local files only.

#### Chosen: one strict owed record per session, settled before every write

A new file in the session directory, `cloud-owed.json`, holds the owed
classes other than context keys: `state_log`, `template`, `context_manifest`,
`version_record`, and the optional `name_index` and `pointers`. It
is written under the same lock discipline as `cloud-ctx-owed.json`, marked
before the local apply (as `mark_owed_before_write` does for keys) and
cleared class by class when the bucket's response confirms the object.
Context keys stay in their existing file. One function,
`owed(session) -> Vec<OwedObject>`, unions the two files and the summary
flag, which stays where it is and is reported as the `summary` class; it is the only source for the error object's `owed` list, for
`koto status`, and for the removal check in Decision 6. The version record
is marked owed whenever any other required class is, because it describes
them.

`settle_owed` runs at the start of every writing command on a cloud session,
after the store check. With nothing owed it returns at once. Otherwise it
pushes the required classes in the flush's existing order. A failure returns
`PushFailure` and the command stops before applying anything, printing the
same object as Decision 3 with `applied` false. Optional classes are
attempted and their failure ignored. `settle_batch` and `strict_push_state`
stop treating a failed push as a warning.

`koto session flush` becomes `settle_owed` plus the optional classes, and
exits 3 with the remaining list when any class is still owed. Its
`{"flushed": false}` answer with exit 0 remains for the case where nothing
was owed.

With `--offline` or `--allow-store-mismatch`, `settle_owed` is skipped, the
write is marked owed and not pushed, and the success output gains the same
`store` and `owed` fields `koto status` shows.

`cloud-owed.json` is local bookkeeping. It is never uploaded, pulled or
imported; it moves with the session directory on a rename and goes when the
directory goes. Its classes are a closed set, and a file that can't be
parsed is read as "every required class owed", so damage to it can make
koto push or refuse but never skip.

When the bucket's version can't be read at the start of a write (Decision
5), the command applies its write here, marks everything owed, sends no
write, and fails as push-owed with reason `unreachable`.

#### Alternatives Considered

**Derive what is owed from the sync stamps.** Compare `cloud-sync.json` with
the local bytes at the start of each command. Rejected because the stamp is
written best-effort and says nothing about the template or the version
record; a list built from it couldn't be called exact.

**Fold context keys into the new file.** One record for every class.
Rejected because `cloud-ctx-owed.json` is strict, tested and read by
releases in the field on shared hosts; moving it buys a tidier layout at the
cost of a migration.

**Push owed objects in a background retry.** Rejected because koto has no
daemon, and a command that exits while a retry is pending is the silent
state this work removes.

### Decision 5: The version record

Resolved inline.

`version.json` holds `{version, last_sync_base, machine_id}` locally and in
the bucket. A failed write of it must count as a failed push. The local copy
must be marked synced only after the bucket confirmed the objects that
version describes. Two commands on one host must never conflict with each
other. A bucket version that can't be read is unknown, not absent.

Today `check_and_increment_version` reads, increments and saves without a
lock on some paths; `fetch_remote_version` turns any error into `None`;
`finalize_version_after_push` runs after a failed key push and saves
`last_sync_base` before its unconditional PUT; `version_guard` swallows
every error that isn't a conflict. The state log has its own protection, a
conditional PUT on the stamped ETag, which doesn't cover `version.json`.

Key assumptions:

- Hosts on older releases keep reading and writing `version.json` in its
  current shape.
- The per-log append lock isn't reentrant, and `koto context add` already
  holds it when it bumps the version.

#### Chosen: keep `version.json`, serialize it with its own lock, confirm before marking synced

A dedicated lock file beside the local `version.json` is taken around the
whole sequence: read local, read remote, increment, push the objects, PUT
the version, save `last_sync_base`. Each request inside it is bounded by the
client's existing request timeout, and a second process waits for the lock
with the bounded wait the session lock already uses, then fails as locked;
no unbounded wait is introduced. Lock order is append lock, manifest
lock, version lock, so the paths that already hold the first two take the
third last. `fetch_remote_version` returns
`Result<Option<SessionVersion>>`: `Ok(None)` is a bucket with no record,
`Err` is unknown and stops the push (Decision 4's last paragraph).
`finalize_version_after_push` runs only when the objects it describes were
confirmed, PUTs first, and saves `last_sync_base` on the PUT's success; a
failed PUT returns `PushFailure::Owed` with `version_record` in the list.
`version_guard` propagates. The `RemoteNewer` case left as a TODO becomes
`PushFailure::Conflict`.

#### Alternatives Considered

**Drop `version.json` and rely on the conditional log PUT.** The log's ETag
already detects another writer. Rejected because the batch flush's conflict
check, the rebind fence, prune's remote-copy check and older releases all
read `version.json`, and context-only writes don't touch the log.

**Reuse the append lock.** Rejected because it isn't reentrant and one of
the main callers already holds it; passing the guard through every signature
on the path is a larger change than one more lock file.

**Make the version PUT conditional.** Send `If-Match` on `version.json` as
the log does. Rejected for this work because it needs an ETag stamp for a
second object and a fallback for stores that answer 501; the lock removes
the same-host race, and cross-host races still surface through the log's
conditional PUT.

*Since then (koto#1374):* the PUT is conditional after all. A write that was
held back, offline or by an unreachable bucket, went up with the number this
host had counted before other hosts wrote, so the bucket's version stayed or
fell and the next host wrote over it without a conflict. `confirm_version`
now reads the bucket's record, sends the number after it when that is higher
than this host's own, and does so on `If-Match`. No stamp of the record is
kept: an online write passes on the ETag its version check read, and a late
one reads the record itself. A refused PUT counts anew, four times in all, and
then the record stays owed. A store that answers 501 or names no ETag gets a
plain PUT and a warning, and so does a record the bucket lists and answers 404
for. A record that doesn't parse is left alone by every push;
`koto session resolve` replaces it.

Five more things differ from the text above. This host's own record in the
bucket is raised too, since a write window counts only its first write and two
writes could share a number. The raised number is saved here, with the base it
had, before the PUT, so a lost answer leaves a number that this host's next add
or remove can recognize. The flush of an open window recognizes no record of
its own: it would send the window's keys again, over whatever another host put
there meanwhile, so it ends in a `session conflict` as before.

A refused PUT can have arrived: the S3 client repeats a failed request, and the
repeat meets the record the first one stored. So a bucket record that is
exactly what the refused try sent, number, base and machine, counts as sent.
No other own record is recognized after a refusal. Saving a raised base for a
PUT that then fails would let a window's next flush send its keys again.

And the number sent becomes the base only when no other host's write turned
up. Another host's record above the base, or any that turned up during a try,
is one this host may not have read. The number goes up over it all the same,
so the other host sees this write. The base stays below, and this host's
`version.json` says `unread`, a field that never goes into the bucket and that
an older koto drops. While it stands, every check of the version against a
record in the bucket is a `session conflict`, whatever the two numbers say:
the bucket's record can be this host's own by then. Only a `koto session
resolve` that got its record up clears it.

The state log can't take the place of that field. An add sends its key, then
the record, then the log; a window's flush sends its keys, then the log, then
the record. So another host's key and record can be in the bucket while the log
there is still this host's, and a log that did arrive says nothing about a key
sent without one. The price is a conflict for a host that did read the other's
write before its own late one went up. A write sent at once meets the same
conflict.

All this is about a host that had the other's log when it wrote. One that
hadn't has an event the bucket's log lacks, and the other way round, so its
flush ends in the `session conflict` about the diverged logs and no version
record goes up. An owed context key is still sent before any check, and the key
list with it. So the other host's value of that key is replaced by then and its
other keys can be off the list, and neither side of `koto session resolve`
undoes that. It was so before this change.

### Decision 6: Removal order and checks that couldn't finish

Resolved inline.

koto must remove this host's copy of a cloud session only after the bucket's
side is confirmed. What each command does to the bucket's copy doesn't
change: the cleanup after a last tick, `koto session cleanup` and
`koto session prune` all delete it, as they do today. Confirmed means that
nothing required was owed, so the bucket held the whole record, and that the
bucket's delete then succeeded. An existence check that can't finish must
never be read as "absent" by a command that creates a session.

`CloudBackend::cleanup` removes the local copy first and treats a failed
bucket delete as a warning. The terminal tick takes the same path, through
`remove_by_rule`. Prune's
`remove_member` is already remote-first but skips `local_guard`, the check
that protects a same-host imported copy. `s3_session_exists` is
`.is_ok()`, and `koto init` and `koto session start` create when it says no.

Key assumptions:

- After a flush that confirmed every required class, an empty owed record is
  sufficient proof that the bucket holds this host's version; no extra
  request is needed before the terminal cleanup.

#### Chosen: nothing owed, then the bucket's delete, then the local copy

`CloudBackend::cleanup` refuses when `owed()` lists a required class, then
calls `delete_remote_session_checked`, then `local.cleanup`, returning the
first error; the two callers that discard cleanup errors
(`src/cli/batch.rs`, `src/cli/init_entry.rs`) stop discarding them. All
three removal routes go through it.

`koto session cleanup` and `koto session prune` report a failure as exit 3
with `code` `removal_unconfirmed`, `applied` false and the objects that
remain. The terminal tick differs in one respect: its own write was
confirmed by the flush before removal is attempted, so a failed delete
doesn't fail the tick. It exits 0, keeps both copies, and reports
`retention.retained: true` with a reason in its usual output. If the flush
failed, the tick has already exited 3 as push-owed and removal isn't
attempted.

`remove_member` calls `local_guard` before its bucket delete. The prefix it
deletes under is the one the configured backend computes for that session's
home; the header is used only to check that the copy is the session's own,
as `check_copy_to_delete` does today, and a copy that fails the check is
refused.

A new `exists_checked` on the cloud backend returns `Result<bool>` and
raises the existing `LookupFailed` error; `koto init` and
`koto session start` call it and refuse through the existing
`refuse_if_lookup_failed` printer, with code `session_lookup_failed` and its
reason, creating nothing. A failed migration-marker listing in a writing
command is handled the same way as an unreadable version: unknown, so no
write is sent and the command fails as push-owed.

`sync_pull_state_held` creates the session directory before taking the lock,
so a pull onto a host with no copy succeeds. `force_pull_session` and
`relocate` collect the objects that failed, as `force_push_session` already
does, and return them; `koto session resolve` stops before saving the new
version when the list is non-empty, and the rewind path stops dropping
`relocate`'s result.

#### Alternatives Considered

**A local tombstone and a deferred delete.** Remove the local copy, leave a
marker, and delete from the bucket later. Rejected because the marker needs
a home outside the directory being removed and something to sweep it;
neither exists, and until the sweep runs the command has reported a removal
that didn't happen.

**Fail the last tick when the delete fails.** Exit 3 from the terminal tick
whenever its cleanup can't finish. Rejected because the tick's write is
confirmed in the bucket at that point; failing it would tell the caller to
recover from something that isn't broken. The kept session is reported and a
later `koto session cleanup` removes it.

**Confirm with a HEAD before the terminal cleanup.** Ask the bucket for each
required object before removing the local copy. Rejected because it adds
requests to every successful last tick, and the PUT responses already say
the same thing.

**A new tri-state type for probes.** Introduce `Presence { Yes, No,
Unknown }` across the backend. Rejected because the
`anyhow::Result<Option<T>>` convention and the `LookupFailed` error already
express it; a new type would have to be threaded through call sites that
don't create anything.

## Decision Outcome

**Chosen: a storage-layer store guard, two top-level flags, a flush that runs before the answer is printed, one owed record, a locked version record, and removal that waits for the bucket**

### Summary

A cloud session's writes pass through three steps that don't exist today,
in this order. First the store guard: the process's resolved store is
compared with the one the session's header names, and a mismatch refuses the
command before anything changes. Second, settling: anything a previous
command left owed is pushed, and if that fails the command applies nothing.
Third, after the command's own write is applied locally, the push runs in
the command path and its result decides what is printed and the exit status.
Exit 0 means every required object was confirmed by the bucket's own
responses; exit 3 comes with one JSON object whose `code` is
`store_mismatch`, `cloud_bucket_unset`, `push_owed`, `session_conflict`,
`removal_unconfirmed` or `session_lookup_failed`, and whose `applied` flag says whether this host's
copy changed.

The owed record makes the middle step possible and gives `koto status` and
`koto session flush` something exact to report. The version record keeps its
format and gains a lock and an honest failure path. Removal waits for the
bucket. The two flags, `--offline` and `--allow-store-mismatch`, are the
only ways to get exit 0 from a write the bucket didn't confirm, and each
leaves an event in the log.

Two configuration fixes close the unasked routes to the wrong store: a
project `[session]` table that doesn't name a backend no longer resets it,
and a cloud backend with no bucket is a configuration error
(`cloud_bucket_unset`, exit 3, no request) where it used to target a bucket
named `koto-sessions`.

### Rationale

The decisions share one idea: put each rule where every path already goes.
The store guard sits beside the fence checks in the append path, so a new
verb inherits it. The push result is returned up the call chain the write
already took, so no verb can print success before knowing. The owed record
is written by the same code that applies a write, so the list is exact by
construction. Nothing here adds a request to a tick that succeeds: the guard
and the owed check read local files, and confirmation is the response to a
PUT koto already sends.

The cost is that commands which used to finish during a bucket outage now
stop. That is the behaviour the owner chose; the flags exist so a person who
wants the old behaviour can ask for it one command at a time.

## Solution Architecture

### Overview

Every writing command on a cloud session runs the same sequence:

```text
resolve backend -> store guard -> settle owed -> apply locally (mark owed first)
                -> push (in the command path) -> print -> exit
```

A refusal at the guard or at settling leaves this host's copy untouched and
reports `applied: false`. A failure at the push leaves the write in place,
recorded as owed, and reports `applied: true`. Read-only commands skip all
of it.

### Components

**Process store context** (`src/session/store_context.rs`, new). A
process-wide cell set once by `build_backend()`: the resolved
`SessionStoreIdentity` (kind and bucket), and the two flags. It is the only
state the storage layer consults that the CLI sets.

**Store guard.** `refuse_if_store_mismatch(header)` in
`src/engine/persistence/append.rs`, called from `append_under_lock` beside
`refuse_if_fenced` and `refuse_if_rebound`, and from the non-appending
mutators of `impl SessionBackend for Backend` (`src/session/mod.rs`). It
compares `header.origin.store` with the process store context:

| Header says | Process resolved | Result |
|---|---|---|
| `local`, or no origin | anything | allowed |
| `cloud`, bucket B | `cloud`, bucket B | allowed |
| `cloud`, no bucket recorded | `cloud`, any bucket | allowed |
| `cloud`, bucket B | `local` | `StoreMismatch` |
| `cloud`, bucket B | `cloud`, bucket C | `StoreMismatch` |

With `--allow-store-mismatch`, the last two rows are allowed, the write is
treated as offline, and a `store_exception_recorded` event is appended
first. A process that never set the store context (library use, unit tests
that call the append path directly) is not checked; every CLI path sets it
in `build_backend()`. Verbs that name no existing session have no header to
compare: `koto init` creating a new session passes, and attaching to an
existing one keeps its `origin_mismatch` check. The CLI's `refuse_if_store_mismatch(name)` in `src/cli/mod.rs` runs
the same comparison at dispatch for writing verbs and prints:

```json
{"error": "...", "code": "store_mismatch", "applied": false,
 "session": "<name>",
 "recorded": {"kind": "cloud", "bucket": "B"},
 "resolved": {"kind": "local"}}
```

**Owed record** (`src/session/owed.rs`, new; file `cloud-owed.json` in the
session directory). `mark(class)`, `clear(class)`, and
`owed(session) -> Vec<OwedObject>`, which also reads `cloud-ctx-owed.json`
and the summary flag. `OwedObject` serializes as
`{"object": "<class>"}` or `{"object": "context", "key": "<key>"}`. Classes:
`state_log`, `template`, `context`, `context_manifest`, `version_record`
(required); `summary`, `name_index`, `pointers` (optional).

**Push result.** `PushFailure` in `src/session/cloud.rs`:

```rust
pub enum PushFailure {
    Owed { reason: PushReason, owed: Vec<OwedObject> },
    Conflict { owed: Vec<OwedObject> },
}
pub enum PushReason { Unreachable, CredentialsRejected }
```

Returned by `flush_batch`, `push_state_after_write`, `init_state_file`,
`push_template`, `finalize_version_after_push` and `settle_owed`.
`PushReason` is derived from `remote_feed::failure_class`.

**Settling.** `CloudBackend::settle_owed(id)`, called by the CLI for writing
verbs after the store guard and by `koto session flush`.

**Printers** (`src/cli/mod.rs`). `exit_with_push_failure(name, state,
applied, failure)` and `exit_with_store_mismatch(...)`, both through the
existing `exit_with_error_code` with `EXIT_INFRASTRUCTURE` (3).

**Version lock.** A lock file beside the local `version.json`, taken by
`check_and_increment_version`, `finalize_version_after_push`, `flush_batch`,
`resolve_conflict`, `force_push_session` and `push_moved_version`.

**Configuration** (`src/config/resolve.rs`, `src/config/session_env.rs`).
The project-layer merge copies `session.backend` only when the layer's
`session_keys` contains it. `session_env::check` fails when the backend is
`cloud` and no bucket is set, and `create_bucket` returns an error where it
used to fall back to `koto-sessions`. The error object has `code`
`cloud_bucket_unset`, `applied` false and the setting's name.
`KOTO_HOME` still forces the local backend; a write to a cloud session from
such a process is then a store mismatch.

### Key Interfaces

Codes added to `docs/reference/error-codes.md`, each with its meaning and
the caller's next step:

| `code` | Exit | `applied` | Next step for the caller |
|---|---|---|---|
| `store_mismatch` | 3 | false | Give the process the session's backend settings |
| `cloud_bucket_unset` | 3 | false | Set the bucket |
| `push_owed` (`reason`: `unreachable`, `credentials_rejected`) | 3 | true, or false when raised while settling | `koto session flush`, then `koto next` with no evidence |
| `session_conflict` | 3 | as above | `koto session resolve` |
| `removal_unconfirmed` | 3 | false | Retry the removal when the bucket answers |
| `session_lookup_failed` (existing) | 3 | false | Retry when the bucket answers |

`koto status` gains two fields in its JSON object, both read from local
files: `owed`, the list from `owed()`, present when non-empty; and
`store`, `{"local_only": true, "recorded": {...}, "resolved": {...}}`,
present when the process resolved a different store from the one the
session names. `koto context get` and `koto context list` print stored
content and a bare array, so their stdout is unchanged.

A successful command run with `--offline` or `--allow-store-mismatch` adds
the same two fields, `store` and `owed`, in the same shape, to its usual
JSON output. No error object names either flag as a next step.

The new log event:

```json
{"type": "store_exception_recorded",
 "payload": {"kind": "offline" | "store_mismatch",
             "recorded": {...}, "resolved": {...}}}
```

It is added to `EventPayload` in `koto-session-reader/src/engine/types.rs`
with its `type_name` and deserialize arm, and documented in
`docs/reference/session-feed.md`.

### Data Flow

A tick with the bucket down, then recovery:

1. `koto next s --with-data ...`: guard passes; nothing owed; the batch
   opens. The version read fails, so the batch is withheld: the tick applies
   locally, marks `state_log` and `version_record` owed, sends no write.
   The flush returns `Owed { Unreachable, [...] }`. Output: `push_owed`,
   `applied: true`, `state: <new state>`. Exit 3.
2. `koto next s --with-data ...` again, bucket still down: guard passes;
   `settle_owed` fails. Output: `push_owed`, `applied: false`. The local log
   is unchanged. Exit 3.
3. Bucket back. `koto session flush s`: `settle_owed` pushes the log with
   its conditional PUT, then the version record; clears the classes. Exit 0.
4. `koto next s`: returns the directive for the state step 1 reached.

Step 3 is optional: any writing command in step 4's place settles first and
then applies its own write.

A hook without cloud settings: `koto session anchor close` resolves the
local backend; the CLI pre-check finds the header's bucket; output
`store_mismatch`, exit 3, nothing written. The hook's non-zero exit is what
tells its owner that the settings are missing.

A last tick: the flush confirms every required class; `owed()` is empty; the
bucket's copy is deleted and then the local one, both as today but in that
order. If the flush failed, the tick has already exited 3 and nothing is
removed. If the delete failed, the tick exits 0 and reports the session as
kept.

## Implementation Approach

Every phase after the first changes what a running koto does, so each lands
with its tests and with the tests that pinned the old behaviour flipped in
the same change. Phases 3 to 7 may merge one at a time, but the first koto
release that contains phase 3 contains all of them: a release with the
failing tick and without the removal order would still be able to remove a
local copy the bucket doesn't match. The fake bucket in `tests/support/fake_s3.rs`
already fails chosen requests by method, key and status, counts requests,
answers 412 on conditional PUTs and can answer 403, so no new test
infrastructure is needed.

### Phase 1: Callers carry the backend settings

Changes outside koto that must merge before any koto release that refuses:
the workspace's reclaim and before-remove hooks receive the
`KOTO_SESSION_*` settings; shirabe's launch policy and its test guard either
pass those settings unchanged or give the child its own koto home; the two
shirabe call sites that match koto's message text read the `code` field.
These are safe against today's koto and remove the known sources of
wrong-store processes.

Deliverables:
- `dot-niwa`: hook environment for the two hooks, with a test
- `shirabe`: launch policy, test guard and the two call sites, with tests

### Phase 2: Configuration fixes and small corrections

The project `[session]` merge, the missing-bucket error (printed through
the existing `exit_with_error_code`, with its row in the error code
reference), the fresh-host directory creation in `sync_pull_state_held`, and
the stale help text that says the cloud backend can't continue a session.

Deliverables:
- `src/config/resolve.rs`, `src/config/session_env.rs`,
  `create_bucket` in `src/session/cloud.rs`
- `src/session/cloud.rs` (`sync_pull_state_held`), test in
  `tests/cloud_bound_dir_test.rs`
- `src/cli/mod.rs` help text; `docs/guides/cloud-sync-setup.md`,
  `docs/guides/cli-usage.md`, `docs/reference/error-codes.md`

### Phase 3: Store context and store guard

The process store context, the guard in `append_under_lock` and the backend
mutators, the CLI pre-check and printer, and the `store` field in
`koto status`. The override flag waits for phase 5, because an overridden
write is an owed write.

Deliverables:
- `src/session/store_context.rs`, `src/engine/persistence/append.rs`,
  `src/session/mod.rs`, `src/cli/mod.rs`
- `docs/reference/error-codes.md`
- `tests/store_mismatch_test.rs`

### Phase 4: Owed record and typed push failures

`src/session/owed.rs`, `PushFailure`, and the conversion of
`push_state_after_write`, `init_state_file`, `push_template`,
`finalize_version_after_push` and `flush_batch` to return it. No change to exit statuses yet except where a
caller already propagated; this phase makes the information exist.

Deliverables:
- `src/session/owed.rs`, `src/session/cloud.rs`, `src/session/sync.rs`
- unit tests beside each converted function

### Phase 5: Fail the command, settle first, and the two flags

The flush moves ahead of the print in `handle_next`; every writing verb
propagates `PushFailure` to `exit_with_push_failure`; `settle_owed` runs
before each write; `koto session flush` and `koto status` report from the
owed record; `--offline`, `--allow-store-mismatch` and the
`store_exception_recorded` event; and the terminal tick removes nothing
while a required class is owed. The tests that assert exit 0 with a warning
flip here. Until phase 6, an unreadable bucket version is still read as
absent, so a tick in that situation sends its writes and fails on their
responses.

Deliverables:
- `src/cli/mod.rs`, `src/cli/context.rs`, `src/cli/session.rs`,
  `src/cli/request.rs`, `koto-session-reader/src/engine/types.rs`,
  `docs/reference/session-feed.md`
- `tests/push_owed_test.rs`; changes to `tests/cloud_context_batch_test.rs`,
  `tests/cloud_name_index_test.rs`, `tests/session_migration_test.rs` and
  the `*_non_fatal_*` and `*_tolerates_*` unit tests in
  `src/session/cloud.rs`
- a request-count test pinning the successful tick

### Phase 6: Version record

The version lock, the fallible remote read, finalize-after-confirm, and the
withheld batch when the bucket's version is unknown.

Deliverables:
- `src/session/cloud.rs`, `src/session/version.rs`
- `tests/version_record_test.rs`, including twenty concurrent
  `koto context add`

### Phase 7: Checks, removal, resolve and relocate

`exists_checked` and its use in `koto init` and `koto session start`;
`CloudBackend::cleanup` in its new order with `removal_unconfirmed`;
`local_guard` in prune; failure lists from `force_pull_session` and
`relocate`.

Deliverables:
- `src/session/cloud.rs`, `src/cli/session.rs`,
  `src/cli/session_prune.rs`, `src/cli/batch.rs`, `src/cli/init_entry.rs`
- `tests/cloud_removal_test.rs`, additions to the prune and resolve tests

### Phase 8: Skills, reference and release

The three koto skills name each code, both flags and the flush-then-next
recovery; their evals are run; a test finds every code in
`docs/reference/error-codes.md`. The release that contains phases 3 to 7 is
tagged only after phase 1's pull requests are merged.

Deliverables:
- `plugins/koto-skills/skills/{koto-user,koto-author,koto-adhoc}/`
- `docs/reference/error-codes.md`, `docs/guides/cloud-sync-setup.md`
- a test that reads the code table

## Security Considerations

This design changes when koto talks to a bucket and what it prints when it
can't. It adds no dependency, no new network destination and no new
credential.

**Which bucket koto contacts.** The store guard compares the bucket a
session's header names with the bucket the process resolved; it never uses
the header's value to make a request. Every request still goes to the bucket
in the process's own configuration, with the process's own credentials. A
header altered on disk, or pulled from a bucket another party can write to,
can therefore cause a refusal but can't redirect a write, a delete or a
credential to a bucket of its choosing. The removal changes keep this
property: `delete_remote_session_checked` deletes under the home prefix the
configured backend computes for the session, in the configured bucket; the
header is read only for the existing ownership check, and a copy that fails
it is refused. A header with kind `cloud` and no bucket, written by an older
release, matches any cloud process, so such a session is pushed to whichever
bucket the process resolved. That is what happens today, and it is left as
it is.

**The default bucket name.** Removing the fallback to a bucket named
`koto-sessions` closes an exposure that exists today: a process with cloud
credentials and no bucket setting would write session logs, which hold
evidence and context an agent submitted, to a globally named bucket that
someone else may own on a shared endpoint. After this change that process
makes no request.

**What the error objects disclose.** The new objects print bucket names,
session names, state names and context keys on stdout, where callers log
them. All of these already appear in koto's output and stderr warnings. The
`error` text must be composed by koto and must not embed the client
library's raw error, which can contain request URLs and header values; the
`reason` field carries one of two fixed words. The implementation checks
this with a test that fails a request with a 403 and asserts the object
holds no credential-shaped string and no query string, repeated for a
timeout, a name-resolution failure, a TLS failure and an endpoint URL that
contains credentials.

The same objects are read by agents, and they carry strings koto didn't
write: a bucket name from a header, a context key, a state name. They are
emitted as JSON string values, never as prose in `error`, so a caller that
parses the object gets them as data. Session names and context keys already
pass koto's name grammar; the header's bucket name is printed as found.

**The override flag.** `--allow-store-mismatch` lets a process write to a
cloud session's local copy with no bucket involved, which is the behaviour
this work otherwise removes. The risks are habit (an agent or script adding
it to every command, or adding it because some text it read said to) and
concealment. The same applies to `--offline`. koto's main callers are
agents, so the mitigations don't rely on a person noticing: no error object
names either flag as a way out of an exit 3, and the koto skills present
them as choices a person makes, not as recovery steps. The log event is
written by the process that used the flag, so it is a trace for honest
callers and not an audit control. It can't be set by environment or
configuration, so it has to appear in the command line that a hook, a skill
or a shell history shows; each use appends a `store_exception_recorded`
event that other hosts see once the log is pushed; and the write is listed
as owed until a correctly configured process pushes it. It grants nothing a
user with write access to the session directory doesn't already have. It
isn't accepted by removal commands, so it can't be used to delete the only
confirmed-local copy while skipping the bucket.

**Local files as trust anchors.** The owed record, the version lock and the
header are files in the session directory. Someone who can write there can
clear the owed record and make koto believe a push happened, or edit the
header to defeat the guard. That is the same access that lets them edit the
log itself, so no boundary is crossed; the files are created with the mode
of their sibling files and under the existing lock discipline. koto doesn't
treat the owed record as evidence about the bucket for any purpose other
than deciding whether to push and whether to remove the local copy, and an
emptied record at worst reproduces today's behaviour. The record is parsed
strictly into a closed set of classes, is never uploaded or pulled, and
reads as "everything owed" when it can't be parsed.

**Availability.** A bucket that is down or rejecting credentials now stops
every writing command on its sessions. Anyone able to degrade the bucket or
revoke a credential can halt runs that depend on it, where today those runs
would continue locally and diverge. Stopping is the intended trade: a halted
run is visible and recoverable, a diverged one isn't. `--offline` is the
way through for a person who accepts the divergence. No retry is added, so
a failing bucket doesn't receive more traffic than a working one. The
version lock is held across requests, so a bucket that answers slowly delays
other writers on the same session on this host; each request keeps the
client's existing timeout and the wait for the lock is bounded, so the delay
has a ceiling and ends in a reported failure.

**What the bucket can make a host do.** koto pulls templates from the
bucket, and a template can define gates that run commands. Write access to
the bucket is therefore the ability to run commands on every host that
attaches to its sessions. This design doesn't change that, and doesn't
widen it: it pulls the same objects on the same occasions, plus the session
directory it now creates on a fresh host. It is stated here because the pull
paths are touched. The same trust covers `version.json`: its PUT is
conditional since koto#1374, but that guards against another host's push, not
against a party that can write to the bucket, which can still set it back. The
parsers this design adds are one event type, read by the existing event
deserializer, and the local owed record.

**Not applicable.** No dependency is added, and no permission koto doesn't
already use: the same directory and the same bucket operations (list, get,
put, delete).

**Residual risk.** Whatever local history is ahead of the bucket is pushed
by the first correctly configured writing command, without review: writes
made with either flag, a log written by a wrong-store process before this
ships, and a copy someone edited by hand. koto doesn't quarantine them. A
caller that wants to discard local history instead runs
`koto session resolve --keep remote`, which is the existing way to take the
bucket's side; the conflict path applies if another host advanced meanwhile.
Two properties are accepted as they stand and named above: bucket write
access implies command execution through templates, and `version.json` isn't
protected against a writer with bucket access.

## Consequences

### Positive

- Exit 0 from a writing command on a cloud session means the bucket has the
  write, or the caller asked for local-only on that command.
- A hook or child process without the session's settings fails at once with
  a message naming both stores, where it used to corrupt the session's
  history quietly.
- The record-loss path, a cloud session ticked to its end by a local process
  and then cleaned up, is closed twice over: the guard refuses the tick, and
  removal waits for the bucket.
- `koto status` can say exactly what a host still owes without a network
  call.
- New verbs inherit the guard and the failure path from the storage layer.

### Negative

- Scripts that ran through a degraded bucket now stop at the first write.
  Workers on flaky networks will fail more often than they do today.
- A failed tick returns no directive. The caller needs two more commands
  (flush, then `koto next`) to continue.
- About a dozen tests that pin exit 0 with a warning must change, and
  callers outside this workspace that parse koto's stderr warnings lose
  them.
- A cloud session written to by a wrong-store process before this ships has
  a local log ahead of the bucket. The first correct command settles it, or
  reports a conflict if another host advanced the bucket in between.
- One more lock and one more file per cloud session; one more event type
  that older releases show as unknown.
- The top-level flags sit before the verb, which is unusual for koto's users
  and easy to misplace.
- A worker that exits after a failed push still leaves the bucket short.
  What changes is that its exit says so.

### Mitigations

- The caller changes ship first, so the known wrong-store processes are
  fixed before koto starts refusing them.
- The error object carries the exact next command, and the koto skills teach
  the flush-then-next sequence.
- `--offline` gives a person the old behaviour one command at a time, with a
  log event and an owed list.
- A flag placed after the verb is rejected by clap with a usage error that
  names the right position.
- Every koto phase is behaviour-changing and merges with its tests; the
  phases are ordered so that information (the owed record, typed failures)
  exists one phase before anything fails because of it, and they are
  released together.
