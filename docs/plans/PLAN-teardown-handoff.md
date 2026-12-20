---
schema: plan/v1
status: Active
execution_mode: multi-pr
split_mode_source: intent
split_rationale: |
  Incremental Value. Each issue lands one observable behaviour a reader can use or test alone: copies
  written and readable in the parent, the reader with its membership check, the resolver, the inherit
  and dismiss verbs, the removal check's item rule, the ensure command, the orphaned-copy keeper, the
  successor start-copy, carry-up and the docs. Ten such changes in one pull request would be beyond
  review, and the niwa removal hook that depends on the ensure command lands in another repository.
tracking_level: issues
upstream: docs/designs/DESIGN-teardown-handoff.md
milestone: "Teardown hands a child's decisions to its parent"
issue_count: 10
---

# PLAN: Teardown hands a child's decisions to its parent

## Status

Active

## Scope Summary

Every decision record a child writes is copied, create-only, into a reserved area in its parent (or the
nearest reachable session up the chain), and removal keeps any path with an undecided item or an owed
copy until a responsible session inherits or dismisses it. The area outlives its holder through the
coordinator line, an orphaned-copy keeper and carry-up.

Outside this plan: the workspace manager's removal gate runs `koto session ensure` before
`koto session needed` (tracked in tsukumogami/niwa#1267, after Issue 6 ships in a release), and the
decision-record design's one-writer rule gains its four-part exception in Issue 10.

## Decomposition Strategy

Horizontal decomposition. The design already cuts the work into layered phases, each with its own
interface and test list, and every later phase builds on the ones before it. A stubbed end-to-end slice
would cross the writer, reader, resolver, verbs, removal rules and retention at once and duplicate that
sequencing.

The design's eleven phases become ten issues. Phase 1, the local-backend children pointer, folds into
the copy writer: on its own it changes nothing a reader can see, and the copy writer's local tests need
it. Every later issue follows its design phase one to one.

Several of the design's decisions fix where an issue sits:

- **Copies are written at record time, not at teardown.** The design rejected a teardown-time sweep
  because a child that dies never runs one. So the copy writer comes first (Issue 1), and everything
  else reads what it wrote. The spool-then-event-then-put order is what makes a failed put an owed
  copy rather than a lost one, and that order lives in the same issue as the writer.
- **Trust comes from the dispatch pointer, not from the copy.** A copy carries content under another
  session's prefix, so the reader only accepts one whose child the pointer names as dispatched from
  the holder. The membership check is therefore part of the reader (Issue 2), and no later issue reads
  a copy any other way.
- **One resolver decides who is responsible.** Copies, the removal check, the keeper and ensure must all
  agree on which session holds a child's items, so the resolver lands once (Issue 3) and its callers
  follow. It reads the owner-chain record the copy writer keeps and writes nothing.
- **Removal is refused while anything is undecided, and nothing is dropped by default.** The item rule
  (Issue 5) needs the inherit and dismiss verbs (Issue 4) to exist first, or a path could never be
  released. `ensure` (Issue 6) runs before the removal check and lands owed copies, so it follows the
  rule it feeds.
- **The area outlives its holder.** The keeper (Issue 7), the successor start-copy (Issue 8) and
  carry-up (Issue 9) each move or keep copies when the holder itself goes away; they come after the
  removal rules they extend. The carried-envelope format they share is defined once, in Issue 1.

Docs coverage: Issue 10 (`**Type**: docs`) carries the user-facing command docs and the change to the
decision-record design.

## Implementation Issues

The outlines below keep the plan's own numbering: Issue N is filed as #(1044 + N), so Issue 1 is #1045
and Issue 10 is #1054. The filed issues carry the same goal and acceptance criteria.

| Issue | Dependencies | Complexity |
|-------|--------------|------------|
| [#1045: feat(decisions): copy each child decision into its parent's reserved area](https://github.com/tsukumogami/koto/issues/1045) | None | critical |
| _Every decision record is also written, create-only, as a copy bundle under `koto/children/` in the receiving session, spooled before the record commits so a failed put leaves the copy owed. It also writes the local children pointer, the owner-chain record and the carried-envelope format later issues reuse._ | | |
| [#1046: feat(decisions): list a child's copied decisions with a membership check](https://github.com/tsukumogami/koto/issues/1046) | [#1045](https://github.com/tsukumogami/koto/issues/1045) | testable |
| _`koto decisions copies` reads the area and accepts a copy only when the holder's children pointer names its child as dispatched from there; unlinked and unread groups are listed apart._ | | |
| [#1047: feat(decisions): send copies to the nearest reachable session](https://github.com/tsukumogami/koto/issues/1047) | [#1045](https://github.com/tsukumogami/koto/issues/1045) | testable |
| _`responsible_for` replaces `live_owner` at the copy writer and the spool re-aim, climbing to the nearest reachable session or reporting `Unreached`. It reads the owner-chain record and writes nothing._ | | |
| [#1048: feat(decisions): inherit or dismiss a child's open item](https://github.com/tsukumogami/koto/issues/1048) | [#1046](https://github.com/tsukumogami/koto/issues/1046), [#1047](https://github.com/tsukumogami/koto/issues/1047) | testable |
| _`koto decisions inherit` and `dismiss` let only the responsible session take an item on or close it with a disposition and reason, and refuse while the raiser is live._ | | |
| [#1049: feat(session): keep a path while any session under it has an undecided item](https://github.com/tsukumogami/koto/issues/1049) | [#1046](https://github.com/tsukumogami/koto/issues/1046), [#1047](https://github.com/tsukumogami/koto/issues/1047), [#1048](https://github.com/tsukumogami/koto/issues/1048) | testable |
| _`koto session needed` gains the item rule: a path is kept while an open item or owed copy sits under it, with a kept line naming the responsible session._ | | |
| [#1050: feat(session): land owed copies with koto session ensure](https://github.com/tsukumogami/koto/issues/1050) | [#1045](https://github.com/tsukumogami/koto/issues/1045), [#1049](https://github.com/tsukumogami/koto/issues/1049) | testable |
| _`koto session ensure` writes owed and missing copies before the removal check runs, and `backfill-copies` fills in records written before the feature existed._ | | |
| [#1051: feat(session): keep a holder while a removed child's copies are undecided](https://github.com/tsukumogami/koto/issues/1051) | [#1046](https://github.com/tsukumogami/koto/issues/1046), [#1048](https://github.com/tsukumogami/koto/issues/1048), [#1049](https://github.com/tsukumogami/koto/issues/1049) | testable |
| _The orphaned-copy keeper holds a session while it still holds accepted open copies whose child is gone, at all five removal sites._ | | |
| [#1052: feat(decisions): carry copies to a successor coordinator](https://github.com/tsukumogami/koto/issues/1052) | [#1045](https://github.com/tsukumogami/koto/issues/1045), [#1050](https://github.com/tsukumogami/koto/issues/1050) | testable |
| _A successor coordinator gets its predecessor's area through a start-copy that `ensure` retries, and the predecessor is kept until it lands._ | | |
| [#1053: feat(session): carry a sub-coordinator's copies up at teardown](https://github.com/tsukumogami/koto/issues/1053) | [#1045](https://github.com/tsukumogami/koto/issues/1045), [#1050](https://github.com/tsukumogami/koto/issues/1050), [#1051](https://github.com/tsukumogami/koto/issues/1051) | testable |
| _When a holder is torn down, its area is carried up to the next holder in the carried envelope, keeping a flat key at any depth._ | | |
| [#1054: docs(decisions): document the copy area, inherit, dismiss and ensure](https://github.com/tsukumogami/koto/issues/1054) | [#1048](https://github.com/tsukumogami/koto/issues/1048), [#1049](https://github.com/tsukumogami/koto/issues/1049), [#1050](https://github.com/tsukumogami/koto/issues/1050), [#1052](https://github.com/tsukumogami/koto/issues/1052), [#1053](https://github.com/tsukumogami/koto/issues/1053) | simple |
| _The CLI guide documents the new commands and the kept line, and the decision-record design gains the one-writer exception and the new fields._ | | |

## Issue Outlines

### Issue 1: feat(decisions): copy each child decision into its parent's reserved area

**Complexity**: critical

**Goal**: Every decision record a session writes is also written, create-only, as a self-contained copy bundle under `ctx/koto/children/` in the session that receives it, spooled locally before the record commits so a failed put leaves the copy owed instead of lost, with the local backend writing the children pointer the membership check depends on.

**Acceptance Criteria**:

Local-backend pointer:

- [ ] Under the local backend, `fleet::write_pointer` for a dispatched anchor creates the children pointer in the parent's local `ctx/` at the same relative key the cloud backend uses, and returns `PointerWrite::Written { key }`; `PointerWrite::NoBucket` is no longer returned for a local backend that has a dispatcher.
- [ ] The local pointer body passes `parse_pointer_body` and its `holder_session_id` equals the anchor's session id.
- [ ] A second `write_pointer` call returns `PointerWrite::Present` and leaves the file's bytes unchanged (create-only).
- [ ] An anchor with no dispatcher still returns `PointerWrite::NoDispatcher` under the local backend and writes nothing.

Copy bundle and key:

- [ ] For each record kind koto writes (raise, settle, withdraw, answer, moot, carry, need raised, need met), the receiving session's `koto/children/<C-prefix>/<C>/<D-session-id>/<record-id>` holds a bundle whose `record.body` is byte-identical to the stored record, with `packets`, `aimed`, `events`, `position`, `decider`, `first_copy_at` and `koto_version` populated.
- [ ] A second put of the same bundle changes nothing and reports written (412 with equal bytes).
- [ ] When different bytes already hold the plain key, the same bytes are written at `<record-id>~<first 16 hex of sha256(bundle)>`, the plain key is untouched, and the record write succeeds with no copy owed.
- [ ] A bundle over 64 KiB serialized refuses the record before any write: no record, no event, no spool, no partial copy; the error names the cap. A record body over 16 KiB refuses the same way.
- [ ] A bundle containing text for which `typed::holds_secret` is true refuses the record before any write, and the error names the check and the field.
- [ ] A key segment failing `is_workspace_prefix` or `is_session_name`, or a spool whose bundle `position` disagrees with its target key, is refused on first write and on retry, and nothing is put.

Spool and crash ordering:

- [ ] The order in `write_area` is spool, event append, `publish_both`, and the put only after the lock is released. A test with a failing commit step leaves a spool with no record, and the next command discards the spool.
- [ ] A crash after the event and before `publish_both` leaves a record that repair republishes, and the spool is already present.
- [ ] With the bucket unreachable, the record commits, the spool at `<koto root>/fleet/owed-copies/<D>/<record-id>` stays with the exact bundle bytes and target key, and the next record that needs a copy is refused with an owed error naming the key.
- [ ] After the bucket returns, the child's next command retries the spool with the same bytes, puts it, removes the spool, and the refused record can then be written.
- [ ] A session with no receiving session spools nothing and writes no copy.

Carried envelope:

- [ ] An envelope built around a bundle round-trips: parsing it returns the original bundle bytes byte-for-byte, `via` in order and one `pointers` entry per level.
- [ ] An envelope over 72 KiB serialized is refused before any put, and the error names the cap; a 64 KiB bundle wrapped with a two-level `via` fits.
- [ ] The envelope key builder gives the flat `.../carried/<D-session-id>/<record-id>` key; re-wrapping an envelope for a second hop gives the same tail under the new holder's segments, not a second `carried/` level.
- [ ] `put_copy` given an envelope applies the same create-only, equal-bytes 412 and hash-suffixed rules as for a bundle, and the parser rejects an envelope whose `bundle` fails to parse as a bundle.

The child's own records:

- [ ] At each copy write the child's own store holds its owner chain as ordered `{prefix, name, session_id}` entries, nearest first, and the bundle's `decider.owner_chain` equals it. A test adopts the child to a new parent between two writes and checks that the second write's stored chain and bundle both name the new parent.
- [ ] The child's first-copy time is written once at its first copy and every later bundle carries the same `first_copy_at`; a test with two writes a second apart shows the value unchanged.
- [ ] This issue's code is the only writer of the owner chain: no other module writes it.
- [ ] The spool file mode is 0600 and it is opened with `O_NOFOLLOW`; a symlink at the spool path is refused.

Reserved key family:

- [ ] `is_write_once_key("koto/children/x/y/z/000000000001")` is true, case-insensitively, in `koto-session-reader`, and a user `koto context add` or `koto context remove` under `koto/children/` is refused at every context-store entry point. Existing assertions for the decision areas and the supersede marker still hold, and `koto/links/held-by/a` stays false.

Reuse and handoff:

- [ ] `children::put_copy` is `pub(crate)` and is the only function that puts a copy object. The record-time writer calls it, and no other module builds a `koto/children/` key or issues that put.
- [ ] The receiving-session lookup and the spool's re-aim step each go through a single small function that calls `route::live_owner` today, so a later resolver replaces one call site each.
- [ ] `cargo test`, `cargo clippy --all-targets` and `cargo fmt --check` pass.

Downstream deliverables:

- [ ] Must deliver: the area layout, the bundle format and the segment-validating key builder (plain and hash-suffixed), as `src/decisions/children.rs` items other modules can import (required by Issue 2)
- [ ] Must deliver: the local children pointer written under the local backend (required by Issue 2)
- [ ] Must deliver: the owner-chain record in the child's store, with a read function returning its entries in order, so the resolver can follow it past a gone session without writing anything (required by Issue 3)
- [ ] Must deliver: the spool-then-event-then-publish order in `write_area` and a spool layout at `<koto root>/fleet/owed-copies/<D>/<record-id>` with a documented re-aim entry point (required by Issue 3)
- [ ] Must deliver: `children::put_copy`, create-only, with the equal-bytes 412 rule and the hash-suffixed fallback (required by Issue 6, Issue 8, Issue 9)
- [ ] Must deliver: the carried envelope type, its parser, its 72 KiB cap, its flat key builder and `put_copy`'s envelope form, so the reader checks an envelope's outer level and the start-copy and carry-up write the same format (required by Issue 2, Issue 8, Issue 9)
- [ ] Must deliver: a fence re-check hook in `put_copy`, a callback or parameter that a later issue fills, defaulting to no re-check (required by Issue 8)

**Dependencies**: None

### Issue 2: feat(decisions): list a child's copied decisions with a membership check

**Complexity**: testable

**Goal**: Add `koto decisions copies`, a read-only command that lists and searches the copies a session's children wrote into its reserved area, accepts a copy only through a membership check against the session's own children pointer, and shows the child's original in place while the child still exists.

**Acceptance Criteria**:

Membership check:

- [ ] A copy is accepted only when the receiving session's own children pointer at `ctx/koto/dispatched/<C-prefix>/<C>` exists, its `holder_session_id` equals the bundle's `position.session_id`, the bundle's position, decider and record id match the segments of its key, and the bundle parses within its 64 KiB cap. A test that changes any one of those conditions makes the copy fall out of the accepted list.
- [ ] The reader lists `ctx/koto/children/` from the bucket and from this host, groups by `<C-prefix>/<C>`, validates each segment with `is_workspace_prefix` and `is_session_name`, and reads the pointer once per group (through `fleet_get_within` at `MAX_POINTER_BYTES` and `parse_pointer_body`). A test with three copies of one child and a counting backend sees exactly one pointer read for that group.
- [ ] A copy whose segments fail validation is not read and not accepted, and never produces a key built from the unchecked text.
- [ ] A hash-suffixed copy (`<record-id>~<16 hex>`) is accepted only when the suffix equals the first 16 hex of the sha256 of its bytes. A wrong suffix is not accepted.
- [ ] A plain copy and a suffixed copy for the same record whose bytes differ are shown in a separate conflicting group, and the item counts as open for `--open`.

Groups in the output (human text and `--json`):

- [ ] A copy with no children pointer, or a pointer whose `holder_session_id` names another holder, is listed in an unlinked group. It is never counted as an item, never shown as the child's, and never deleted.
- [ ] A pointer that can't be read (a failing or timed-out read, not a missing object) puts the group in an unread group. It is never shown as empty or as unlinked.
- [ ] A copy whose key and bundle disagree is shown as unreadable, not accepted.
- [ ] The accepted, unlinked, unread and conflicting groups are distinct keys in `--json` output, and each copy shows the deciding session, the record id and `koto_version`.
- [ ] Each copy is printed with its decider and the line `child-authored`.

Original in place:

- [ ] While the child's session still exists, the original record is read from the child's store and shown in place of the copy. After the child is removed, the same listing shows the copy. A test removes the child's session and checks that the record id and body are the same before and after.
- [ ] A copy for a child in another workspace prefix lists both before and after the child is removed.

Filters and display:

- [ ] `--child` matches by name or session id; `--decision` by decision name; `--decider` by name or session id; `--grep` by text; `--since` and `--until` by time. Each filter narrows the list and filters combine with AND. The child-name filter reads no bundle (it works from the key segments).
- [ ] `--open` lists only accepted copies of items that are still open (a question or need with no closing entry). `--open --json` prints one entry per item with its identity `<raiser's session id>/<decision id>` and the `koto decisions inherit` and `koto decisions dismiss` command line for it.
- [ ] `--show <key>` prints one copy in full: record, packets, aimed entries and cited events.
- [ ] For a child whose `first_copy_at` is later than its earliest copied record, the output includes `records before <time> may be missing`. For a child where it isn't, the line is absent.
- [ ] A person's answer read from any copy is shown as attested, never as verified.
- [ ] A carried envelope's outer level is checked against the receiving session's pointer, and its inner levels are shown as vouched for by the carrier rather than checked by the reader.

Scope and safety:

- [ ] The command writes nothing: a test hashes the receiving session's store and the child's store before and after a run and finds them unchanged.
- [ ] Reading copies leaves `koto decisions open` and the coordinator's gate counts exactly as they were with no copies present (copies are not in the standing index).

Downstream deliverables:

- [ ] Must deliver: a function in `src/decisions/children.rs` that returns the membership-checked read of one copy together with its identity (`<raiser's session id>/<decision id>`), usable without the command layer (required by Issue 4).
- [ ] Must deliver: an enumeration of a session's reserved-area copies that applies the membership check and reports accepted, unlinked, unread and conflicting copies separately, with an accepted copy's open or closed state (required by Issue 5).
- [ ] Must deliver: a copy read that needs nothing from the child's store, so it returns the same accepted copy after the child is removed (required by Issue 7).

**Dependencies**: Issue 1

### Issue 3: feat(decisions): send copies to the nearest reachable session

**Complexity**: testable

**Goal**: Add a read-only resolver, `responsible_for(child)`, that follows the owner-chain record the copy writer keeps in the child's store, and make the copy writer and the spool re-aim use it, so a copy goes to the nearest reachable session up the chain, even past a gone session, and an unreachable chain reports `Unreached`.

**Acceptance Criteria**:

Resolver behavior (tests use the fake route reader in `src/decisions/route/tests.rs`):

- [ ] `route::responsible_for` exists and returns a result with two variants, `Reached(place)` and `Unreached { climbed }`, where `climbed` lists the names of the sessions passed through, nearest first.
- [ ] With a live direct dispatcher, it returns `Reached` with that dispatcher, the same place `live_owner` returns.
- [ ] With the parent anchor closed, it returns the next reachable session up the chain, not the closed anchor.
- [ ] With the middle session of a three-level chain gone (its state can't be read), it returns the top session by following the child's recorded owner chain. A test fails if the resolver stops at the gone session as `live_owner` does.
- [ ] With every session in the chain gone or closed, it returns `Unreached`, and `climbed` names the sessions it passed.
- [ ] It follows a successor of an ended dispatcher, as `live_owner` does, and stops after `MAX_SUCCESSORS` successors and after `MAX_CLIMB` levels. A cyclic chain terminates with `Unreached` rather than looping.
- [ ] It is read-only: a test over a counting fake reader asserts it performs no write, and a store-hash comparison before and after a call is unchanged.
- [ ] A read that fails (reader returns an error) is reported as an error, never as `Unreached`.
- [ ] When a dispatcher record is changed to name a different live session (an adoption), the next call returns that session.

Reading the owner-chain record:

- [ ] The resolver reads the owner chain through the read function Issue 1 delivers and never writes it; a test writes a chain with the copy writer, removes the middle session, and checks the resolver follows the chain to the top while the store hash is unchanged by the resolver call.
- [ ] A child with no owner-chain record yet (no copy written) resolves exactly as `live_owner` does, and a missing session in that case returns `Unreached`.
- [ ] Each entry's `prefix` and `name` are validated with `is_workspace_prefix` and `is_session_name` before the resolver uses them to build a key or a read. An entry that fails validation is skipped, and a test covers a malformed entry.

Switch of the copy writer and the spool re-aim:

- [ ] The copy writer picks the receiving session with `responsible_for` instead of `live_owner`. A test where the direct parent is gone but a grandparent is reachable shows the copy lands under the grandparent's `koto/children/`.
- [ ] A spool whose receiving session stopped being reachable is re-aimed using `responsible_for` and the same bundle bytes, with the key checked again. A test shows the bytes are unchanged and the target key changes.
- [ ] When `responsible_for` returns `Unreached`, the record is written normally, no spool file is created under `fleet/owed-copies/`, and the child is not refused.
- [ ] Existing tests for `live_owner` and the copy writer still pass.

Downstream deliverables:

- [ ] Must deliver: a public `route::responsible_for(reads, child)` returning `Reached(place)` or `Unreached { climbed }`, callable without a copy write, so `inherit` and `dismiss` can refuse a non-responsible session by name (required by Issue 4).
- [ ] Must deliver: an `Unreached` result whose `climbed` field and a `Reached` place that carries a session name, so the `koto session needed` kept line can print the responsible session or `no reachable session` (required by Issue 5).

**Dependencies**: Issue 1

### Issue 4: feat(decisions): inherit or dismiss a child's open item

**Complexity**: testable

**Goal**: Add `koto decisions inherit` and `koto decisions dismiss`, so the session responsible for a child's open question or need can take it on as its own item or close it with a recorded disposition and reason, with the child's store present or gone.

**Acceptance Criteria**:

Commands and arguments
- [ ] `koto decisions inherit <identity> --in <session> [--owner-ended]` and `koto decisions dismiss <identity> --in <session> --disposition <d> --reason <text> [--owner-ended]` exist as `DecisionsSubcommand::Inherit` and `Dismiss`, dispatched beside `Moot`, and `koto decisions --help` lists both.
- [ ] `<identity>` is parsed with the existing `body::is_identity` check. A value that isn't `<session id>/<decision id>` is refused with an invalid-argument error naming the form, and nothing is written.
- [ ] `dismiss` requires `--disposition` and `--reason`. A missing one, or a disposition outside `obsolete`, `duplicate`, `answered_elsewhere`, `invalid`, is refused before anything is written. There is no default disposition. `inherited` is rejected as a `dismiss` disposition.
- [ ] Both commands act on questions and on needs (a need is a typed `escalate`), and refuse any other record kind by naming it.
- [ ] `--owner-ended` is a command-line flag only. A test sets a plausible environment variable of the same meaning and shows it changes nothing.
- [ ] `Inherit` and `Dismiss` are classified as writers in `store_guard.rs`, and as writing commands wherever `Moot` is listed in `workspace_read.rs`.

What inherit writes
- [ ] Under the recorder's own lock, `inherit` writes two create-only bodies with consecutive ids: first a new `escalate` in the recorder's own `koto/decisions/`, then a `moot` aimed at the original.
- [ ] The new `escalate` has the recorder as its raiser. It copies the original's question, text, label, need kind and options. It waits on the original's current addressee, or on the recorder itself when that addressee is the child or a session under the child's path. It carries `adopted_from: <original identity>` and `adopted_history: sha256:<hex>`.
- [ ] `koto/adopted/<new id>` holds the original's history as printed at that moment, capped at 64 KiB, and is never updated. The hex in `adopted_history` is the sha256 of exactly those bytes. A history over the cap refuses the inherit before anything is written.
- [ ] `koto/adopted/` is added to `is_write_once_key` in `koto-session-reader/src/decisions/mod.rs`, so a `koto context add` or `remove` under it is refused. Matching is case-insensitive, like the other write-once keys.
- [ ] The original's question content is written to `koto/packets/<new id>` byte for byte.
- [ ] The new item passes the same checks a raise passes (size caps and the secret check), and a failing one refuses the whole inherit with nothing written.
- [ ] The `moot` carries `superseded_by` set to the new item's identity, `disposition: inherited`, a reason written by koto, and the audit fields `responsible` (the resolver's answer or the recorder) and `released` (one of `terminal`, `cancelled`, `anchor-closed`, `owner-ended`, `gone`).
- [ ] After an inherit, nothing under the child's store changes: a test hashes the child's session directory before and after.

What dismiss writes
- [ ] `dismiss` writes exactly one `moot` in the recorder's own aimed area with `disposition`, `reason`, `responsible` and `released`, and writes no new item.
- [ ] `moot` written by `koto decisions moot` is unchanged: its fields, its refusals and its existing tests are untouched, and it writes no `disposition`, `responsible` or `released`.

Order of checks, all before any write
- [ ] Check 1, same act already done in the recorder's own store: a repeated `inherit` or `dismiss` with the same arguments prints the earlier result, writes nothing and exits 0. A repeated `inherit` whose new item exists but whose moot doesn't writes only the moot. A `dismiss` with a different disposition than the earlier one is not a repeat and falls through to check 2.
- [ ] Check 2, closed some other way: refused, naming the closing entry and its disposition or kind.
- [ ] Check 3, responsible session: unless the recorder is the answer of the shared resolver (`responsible_for` from the resolver issue) or a confirmed successor of it, refused, naming the responsible session or `no reachable session`.
- [ ] Check 4, not still deciding: allowed when the raiser's run is terminal or cancelled, its anchor is closed, `--owner-ended` is passed, or the raiser is gone. Refused naming the raiser's state when it is live, and refused as unreadable when its state can't be read.
- [ ] The four checks run in that order. A test in which two checks would fail shows the earlier one's message.
- [ ] When the child's store is gone, the original is read from an accepted copy (the membership check from the reader issue). An unlinked or unreadable copy is not used, and the command refuses naming that.

Read rule and late entries
- [ ] `lifecycle_rule` reads the owner chain from the accepted copy when the raiser is gone, so a moot written by a session at or above the raiser's place on its dispatcher chain counts, and one written from outside the chain still reads as an anomaly.
- [ ] A moot written by the session `responsible_for` names is never rejected by the read rule, with the child present or gone.
- [ ] `resolve` stops counting a closing entry ordered after an in-effect inherit or dismissal, including a verified person's answer. History for the original shows such an entry with `late: true` and the successor identity or the disposition.
- [ ] `koto decisions answer` on an inherited original records the answer instead of refusing it, shows it with `late: true` naming the new item, and leaves the new item open. The answer is never moved into the new item.
- [ ] An answer that precedes an inherit or dismissal in order still closes the item, so check 2 refuses the later act.

Races
- [ ] Within one session, two concurrent `inherit` runs on the same identity yield exactly one new item and one moot.
- [ ] Across two sessions both judging themselves responsible, `resolve`'s first-written order decides. Each command re-judges after writing: a losing `dismiss` leaves an inert moot that no reader counts, and a losing `inherit` withdraws its own new item. The loser's entries remain visible in history.

Downstream deliverables
- [ ] Must deliver: a `moot` shape that records `disposition`, `superseded_by` (for `inherited`), `responsible` and `released`, and a read rule under which an item counts as closed only through these moots, in the responsible session's aimed area (required by Issue 5). A test shows an open question counts as closed after an `inherit` and after a `dismiss`, and stays open after an inert or out-of-chain moot.
- [ ] Must deliver: the inherited item's `adopted_from` identity and the `koto/adopted/<new id>` record, so a keeper can tell whether a copy has been taken on (required by Issue 7 and Issue 5).
- [ ] Must deliver: a test that inherits and dismisses an item whose child is gone, using only an accepted copy, so the keeper's tests can release a holder this way (required by Issue 7).
- [ ] Must deliver: final command syntax and these refusal messages, with the responsible session, the closing entry and the raiser's state named in them, stable enough to document (required by Issue 10).

**Dependencies**: Issue 2, Issue 3

### Issue 5: feat(session): keep a path while any session under it has an undecided item

**Complexity**: testable

**Goal**: Make `koto session needed` keep a path while any session anchored under it has an undecided question or need, an owed copy, or an open copy in its reserved area, with or without `--owner-ended`, and name the responsible session in the kept line.

**Acceptance Criteria**:

Keep rule
- [ ] A session anchored under the path with an open question keeps the path: `koto session needed` exits 1, with and without `--owner-ended`.
- [ ] The same holds for an open need (a typed `escalate`), and for a session whose status is terminal or cancelled, or whose anchor is closed: such sessions are now read for items, and an open item in one keeps the path.
- [ ] A non-empty `fleet/owed-copies/<D>/` directory in a session under the path keeps the path (exit 1), whether or not the session has open items.
- [ ] An accepted open copy in a holder's reserved area, and an accepted undecided copy whose child is gone, each keep the path. A copy that fails the membership check (unlinked) does not keep it.
- [ ] After `koto decisions inherit` or `koto decisions dismiss` closes the item (moot in the responsible session's aimed area), `needed` no longer keeps the path for that item. With no other reason to keep it, it exits 0.
- [ ] `--owner-ended` no longer releases a path with an open item: an unfinished run with an open item exits 1, while the same run with no open item is still released by `--owner-ended` as today.
- [ ] The item reason comes ahead of the run reasons: a path with both a running session and an open item prints the item line.
- [ ] A read the item rule needed but could not make (an unreadable decision area or reserved area) exits 2 when nothing else keeps the path, and exits 1 when something does.

Kept line
- [ ] The line has the form `needed[ (<n> items)]: session <child> has undecided <question|need> <identity> for <responsible>`. `<identity>` is `<raiser's session id>/<decision id>`, and `(<n> items)` appears only when more than one item is open.
- [ ] `<responsible>` is the answer of `responsible_for` for the child. When it returns `Unreached`, the line ends `for no reachable session`.
- [ ] The line is at most `MAX_LINE_BYTES` (200) bytes. When it has to be cut, names are truncated from the end and the `(<n> items)` count is never cut. A test with long session and prefix names asserts this, for both a normal and a `no reachable session` line.
- [ ] A question and a need render as `question` and `need`.

No reachable session
- [ ] A child whose chain resolves to `Unreached` is kept (exit 1) with a line ending `for no reachable session`, with and without `--owner-ended`.
- [ ] After a live session adopts that child with `koto session link --adopted-by`, the next call names the adopter in the line instead.
- [ ] `needed` writes nothing for an unreached child: no marker, no listing, no note on disk.

Read-only and read-once
- [ ] The store hash (the `store_hash` helper in `tests/session_needed_test.rs`) is unchanged around `needed` for a store holding open items, owed spools, reserved-area copies and an unreached child.
- [ ] This issue adds a test-only store read counter. A test asserts that each session under the path is read at most once per call, and that each responsible session's aimed entries are read at most once per call, on a fixture where several children share one responsible session.

Index
- [ ] The path index (`src/session/path_index.rs`) gains a `waits` row type, written best-effort when a raise names a session recipient, and added to `ROW_TYPES` so `status` counts it. A failed write of the row doesn't fail the raise.
- [ ] A cross-host question whose named recipient is under the path but isn't the copy target keeps the path through the `waits` row. With the row missing, the exact scan finds it.

Regression and wiring
- [ ] The existing `session_needed_test`, `session_needed_index_test` and `session_needed_cloud_test` suites still pass.
- [ ] `Needed` stays classified as `ReadOnly` in `src/cli/store_guard.rs`.

Downstream
- [ ] Must deliver: the enumeration of sessions under a path and of their owed spools and reserved-area copies as a function the ensure command can call, so ensure walks the same sessions the check reads (required by Issue 6).
- [ ] Must deliver: the item rule's exit-1 line and exit-2 behavior stay stable, so ensure can finish by running the check inside a shared 10 s budget (required by Issue 6).

**Dependencies**: Issue 2, Issue 3, Issue 4

### Issue 6: feat(session): land owed copies with koto session ensure

**Complexity**: testable

**Goal**: Add `koto session ensure <PATH> [--owner-ended]`, the one writer on the removal path, which lands owed copies, writes missing copies, redirects items and owed copies away from a gone parent, stops at a run deadline, and reports unreached children without writing for them, and add `koto decisions backfill-copies <session>` that runs the same missing-copy step for one session.

**Acceptance Criteria**:

Command surface:

- [ ] `koto session ensure <PATH>` parses, with an optional `--owner-ended` flag, and is classified as a writer in `src/cli/store_guard.rs`. `koto session needed` stays `ReadOnly`, and a test still asserts the store hash is unchanged around `needed`.
- [ ] `koto decisions backfill-copies <session>` parses and runs the missing-copy step (item 2 above) for that one session only, through `children::put_copy`.
- [ ] `ensure` reuses the enumeration of sessions under the path that `needed` uses, so both visit the same sessions, and visits children before their parents. A test over a three-level fixture records the visit order.

Owed and missing copies:

- [ ] With a spool under `fleet/owed-copies/<D>/<record-id>` whose put failed, `ensure` puts the exact spooled bytes at the spooled key, create-only, and removes the spool. A byte comparison of the key's contents against the spool shows no difference.
- [ ] With a record in the child's store that has no copy at the receiving session (a record from before the feature), `ensure` writes one copy for it, byte-identical to what the record-time writer builds, after one LIST of the receiving session's `koto/children/` area. A test counts LIST calls and asserts one per child per level, not one per record.
- [ ] A second `ensure` run on the same store writes nothing: the object store's put count is zero, the spool directory is unchanged, and the exit status is 0. A test that stubs the put to fail the second time passes only if no put is attempted.
- [ ] A spool whose record never committed (the spool bytes have no matching record) is discarded, not sent.
- [ ] A 412 with equal bytes counts as written; a 412 with different bytes moves to the `<record-id>~<first 16 hex of sha256>` key. Both come from `put_copy`, and a test through `ensure` covers each.
- [ ] `koto decisions backfill-copies <session>` run twice writes nothing the second time, and with a record already copied it writes nothing the first time either.

Redirects:

- [ ] When the child's parent is gone and `responsible_for` returns `Reached(place)` for a different session, `ensure` re-aims an owed spool to that session's `koto/children/<C-prefix>/<C>/<D-session-id>/<record-id>` with the same bytes, and writes any missing copies there. Nothing is written under the gone parent's key. The key segments are checked with `is_workspace_prefix` and `is_session_name` again before the spool is re-aimed.
- [ ] When the parent is reachable, no redirect happens and the copy lands in the parent.

Mark first, deadline, failure:

- [ ] Each write is preceded by a mark that `needed` reads as owed, and the mark is cleared only after the put returns success. A test that kills the put mid-run (a fake store that errors after the mark) leaves the mark, and `koto session needed` then exits 1 for that path.
- [ ] `ensure` stops starting new writes once its run deadline passes. The deadline is a constant below 10 s, chosen to leave `needed` room inside niwa's budget (the constant and its value are named in the code and in the command's help text). A test with a fake clock past the deadline shows no write started after it, the remaining items stay owed, and the exit status is non-zero.
- [ ] With the object store unreachable, `ensure` exits non-zero, writes nothing it can't complete, and a following `koto session needed <PATH>` exits 1 for the path because the copy is still owed.
- [ ] `--owner-ended` is a flag only. A test that sets an environment variable of any name and omits the flag shows `ensure` behaves as it does without it.
- [ ] `ensure` never removes or overwrites an existing object under `koto/children/`; every put is create-only.

No reachable session:

- [ ] When `responsible_for` returns `Unreached { climbed }` for a child, `on_unreached` is called once for that child with `climbed`, and it writes nothing: a store-hash comparison of every session under the path, before and after, is unchanged for that child. It prints one stderr line naming the child and the sessions climbed through.
- [ ] After that run, `koto session needed` still exits 1 for that path with a kept line ending `for no reachable session`.
- [ ] An unreached child does not change `ensure`'s handling of its reachable siblings, whose copies are still written.

Scale:

- [ ] On a fixture of 50 sessions and 500 open items, `koto session ensure` and `koto session needed` each finish within 10 s. The test is marked so it runs under `cargo test` without a real bucket, using the fake store, and it asserts the run deadline isn't what ended `ensure`.

Downstream deliverables:

- [ ] Must deliver: `ensure` is the single entry point that pays owed spools and writes missing copies on the removal path, exposed as a function in `src/session/ensure.rs` that takes the enumeration and a deadline, so later phases add steps without a second walk (required by Issue 8).
- [ ] Must deliver: an owed start-copy mark can be retried from `ensure`'s per-session step list without changing its walk order or deadline handling (required by Issue 8).
- [ ] Must deliver: a per-session step hook that carry-up can call after redirects, with the same mark-first and deadline rules (required by Issue 9).

**Dependencies**: Issue 1, Issue 5

### Issue 7: feat(session): keep a holder while a removed child's copies are undecided

**Complexity**: testable

**Goal**: Keep a session that holds a removed child's undecided copies, by stopping the facts walk at `koto/children/`, recording a `holds_child_copies` flag, adding one shared `orphaned_open` function that every keeper site calls, and judging a child in another prefix by its session id in `bucket_keepers`.

**Acceptance Criteria**:

Facts walk and flag:

- [ ] The facts walk does not descend into `koto/children/`: a test with 1,000 keys under `koto/children/` shows the walk reads none of them, and the session's other facts are unchanged.
- [ ] `SessionFacts` has a `holds_child_copies` field, true when at least one key exists under `koto/children/` and false otherwise. A session with no such keys serializes and compares as before this change.
- [ ] A copy placed under `koto/children/` is not counted among the session's own decisions: `koto decisions open` and the gate counts for the holder are unchanged.

The shared function:

- [ ] `decisions::children::orphaned_open(holder)` exists and returns the accepted open copies whose child session is gone, each with its identity (`<raiser's session id>/<decision id>`), kind and child name.
- [ ] A copy that fails the membership check (no pointer, or a pointer naming another holder) is not returned.
- [ ] A copy whose child session still exists is not returned.
- [ ] A copy closed by `koto decisions inherit` or `koto decisions dismiss` is not returned, and one closed only by a person's answer that isn't a dismiss or inherit still is.
- [ ] It reads the reserved area only when `holds_child_copies` is set. A test with a counting reader shows zero reads of `koto/children/` for a holder without the flag.
- [ ] Within one command the result is cached: a test calling it five times for the same holder shows one read of the area.
- [ ] A read that fails is reported as unreadable and keeps the holder. It is never treated as "no orphaned copies".

Every keeper site uses it:

- [ ] The hierarchy judge returns a `Keeper` for a stopped holder with an orphaned open copy, carrying a new orphaned-copy field with those identities. The keeper's rendered line (`keeper_line`, `keeper_json`) names them.
- [ ] `tick_hold` returns a hold for a holder with an orphaned open copy, even when the holder has no open decision of its own.
- [ ] `sweep_hold` returns a hold for the same case, for every open item kind, including needs that `tick_hold` ignores.
- [ ] Cleanup's `orphans` lists the orphaned copies, and plain `koto session cleanup` refuses the holder, naming each identity. `--force` removes it. A pinned holder is refused even with `--force`.
- [ ] `koto session needed` keeps the path while any session under it holds an orphaned open copy, with and without `--owner-ended`. Under the cloud backend it reads those copies from the bucket when nothing else keeps the path, and exits 2 when it can't.
- [ ] After `koto decisions inherit` or `koto decisions dismiss` closes the last orphaned copy, all five sites release the holder.
- [ ] One test builds a single store with a force-removed worker's undecided copy and asserts the judge, `tick_hold`, `sweep_hold`, cleanup and `needed` all keep the holder, then closes the copy and asserts all five release it. A site that reads a different store, or skips the flag, fails this test.

Cross-prefix judgment:

- [ ] `bucket_keepers` judges a child session in another workspace prefix by its session id before a delete, with one listing of the names it could have and a header read per candidate, and a copy whose child exists there is not orphaned. A test with a counting bucket asserts that each distinct child is looked up once, and that nothing is asked when `holds_child_copies` is false.
- [ ] A failed listing or header read keeps the holder.
- [ ] Under the local backend `bucket_keepers` still makes no request.

Downstream deliverables:

- [ ] Must deliver: `orphaned_open(holder)` and the keeper field on `Keeper` as the single place the open-copy rule lives, so a carry-pending keeper can be added beside the orphaned-copy keeper at the same five sites without another copy of this logic (required by Issue 9).
- [ ] Must deliver: the `holds_child_copies` flag on `SessionFacts`, set from the same stopped walk, so carry-up can ask whether a stopped holder has an area (required by Issue 9).

**Dependencies**: Issue 2, Issue 4, Issue 5

### Issue 8: feat(decisions): carry copies to a successor coordinator

**Complexity**: testable

**Goal**: When a coordinator is superseded, copy its predecessors' child decision copies into the successor at init, send late copies to the successor, and keep the predecessor on the removal check until that start-copy completes.

**Acceptance Criteria**:

Start-copy in `init_supersede::run`:
- [ ] After the fence and the create, `init_supersede::run` writes an owed mark at `<koto root>/fleet/owed-start-copy/<S>` (S is the successor's session name) before it lists or writes any copy.
- [ ] It lists the predecessor position's `koto/children/` area and the areas of every earlier member returned by `family_members`, and writes each accepted entry create-only into the successor at `koto/children/<pred-prefix>/<pred>/<pred-session-id>/carried/<D-session-id>/<record-id>`, as an envelope whose `via` names the predecessor and whose `bundle` bytes equal the original unchanged.
- [ ] Entries that fail the membership check (the parent's children pointer doesn't name their holder) aren't copied.
- [ ] After every entry is written it writes `koto/children-start-complete/<P-session-id>` in the successor, then removes the owed mark. The completion marker is never written while an entry is still missing.
- [ ] A test with a three-run line shows that a `-s3` coordinator's area lists copies originally written into `-s1` and `-s2`, each nested under its predecessor's name.
- [ ] The successor writes only into itself; a test asserts no object under the predecessor's prefix changes during the start-copy except the `superseded-by` marker the fence already wrote.
- [ ] Re-running init after a crash at any point between the owed mark and the completion marker puts only the missing entries (create-only; existing keys are left byte-identical) and finishes with the marker written and the owed mark gone.
- [ ] If the successor's area would exceed 100,000 entries across the whole line, the start-copy is refused with an error naming the cap, the completion marker is not written, and the owed mark remains so the failure stays visible.

Tick retry:
- [ ] On the successor's next tick, after `ensure_backref`, a present `fleet/owed-start-copy/<S>` mark causes the start-copy to run again to completion. A test simulates a crash by leaving the mark with half the entries written, runs one tick, and sees every entry, the completion marker, and no mark.
- [ ] A tick with no owed mark does no listing of the predecessor's area (asserted with a counting fake bucket).

Fenced-run rule in `live_owner`:
- [ ] `route::live_owner` treats a dispatcher that carries a `koto/superseded-by` marker whose named successor exists as ended, so the climb continues to the successor (through `live_successor`) instead of returning the fenced run.
- [ ] A fenced run whose marker names a successor that does not exist is still returned as the live owner (unchanged behavior), covered by a test.
- [ ] Existing `route` tests pass unchanged.

Fence re-check in `put_copy`:
- [ ] After a put into a workflow position, `put_copy` does one GET of that run's `koto/superseded-by` marker. If the marker exists, it puts the same bytes at the same relative key into the successor named by the marker.
- [ ] When the marker is absent, exactly one extra GET is issued per copy and no extra put (counting fake bucket).
- [ ] A copy written for a predecessor after the start-copy has completed ends up in the successor (a test writes one after the completion marker and finds it at the successor).
- [ ] A copy written between the fence and the start-copy's listing ends up in the successor exactly once, whichever of the listing or the re-check sees it (two interleavings tested; the second put is a create-only no-op).
- [ ] If the successor put fails, the copy is left owed in the existing spool (not dropped) and the next record from that child is refused, the same as any failed put.

Keeping the predecessor:
- [ ] `koto session needed` for the predecessor's path reports it needed while `koto/children-start-complete/<P-session-id>` is absent in its successor, and stops keeping it for that reason once the marker exists. A test covers both sides, and that a predecessor with no successor is unaffected.
- [ ] An unreadable successor makes `needed` keep the path (exit 2 undecided), never report "not needed".

Other:
- [ ] `koto session ensure` also finishes an unfinished start-copy for a successor it is run on (using the same routine, writing only what is missing).
- [ ] `cargo test` and `cargo clippy` pass.

**Dependencies**: Issue 1, Issue 6

### Issue 9: feat(session): carry a sub-coordinator's copies up at teardown

**Complexity**: testable

**Goal**: Carry a stopped sub-coordinator's accepted copy area up to its own responsible session, from `koto session ensure`, the holder's terminal tick and anchor close, recording a `koto/children-carried` mark that a new carry-pending keeper and `koto session cleanup` honor, so tearing down a sub-coordinator leaves its workers' records at the coordinator above it.

**Acceptance Criteria**:

Carry-up writers
- [ ] `koto session ensure <PATH>` carries a stopped holder's accepted area to its responsible session: after the run, each accepted entry (a direct worker copy, and an envelope the holder received from a deeper level) exists at `koto/children/<holder-prefix>/<holder>/<holder-session-id>/carried/<decider-session-id>/<record-id>` in the responsible session.
- [ ] The holder's terminal tick carries its area the same way, with no `ensure` call.
- [ ] `koto session anchor close` carries a closing holder's area the same way, with no `ensure` call.
- [ ] All three callers write through `children::put_copy`: a test that makes the target already hold the same bytes at the key sees a 412 with equal bytes counted as written, and a test where different bytes hold the key sees the write move to the `<record-id>~<16 hex>` suffixed key rather than overwrite.
- [ ] A carried envelope's `bundle` is byte-for-byte the original bundle, and the envelope's `via` lists the holder and each session it passed through.
- [ ] Carry-up is create-only: a second carry of an unchanged area writes nothing and leaves the target store's hash unchanged.
- [ ] Carry-up skips a copy that failed the membership check (unlinked). It is neither carried nor counted toward the mark.

Flat keys
- [ ] Carrying a worker's record up through two sub-coordinators to a top coordinator leaves it at `.../<sub-1-session-id>/carried/<worker-session-id>/<record-id>` and, after the second hop, at the key shape `koto/children/<sub-2 segments>/<sub-2-session-id>/carried/<worker-session-id>/<record-id>` in the top coordinator. In both cases the key has exactly one `carried` segment, and a test asserts the segment count is the same at one, two and three levels of nesting.
- [ ] The envelope at the top lists both sub-coordinators in `via` and holds the pointer body accepted at each level in `pointers`.
- [ ] A carried record at three levels of nesting is still read by `koto decisions copies --in <top>` and is listed under the original worker.

The mark
- [ ] After a successful carry the holder holds `koto/children-carried` with the target session and the entry count carried. After a partial carry (the target store fails midway) the mark records only the count of entries actually written, never the full count.
- [ ] A re-run after a partial carry writes only the missing entries and then advances the mark to the full count.
- [ ] A holder that has no responsible session (`Unreached`) writes no mark and writes nothing.

Carry-pending keeper
- [ ] A stopped holder whose area has more entries than the `koto/children-carried` count, with a reachable responsible session, is kept: `koto session hierarchy` judges it as held by the carry-pending keeper, `tick_hold` and `sweep_hold` hold it, cleanup's `orphans` lists it, and `bucket_keepers` holds it under the cloud backend. A test asserts all five agree on one store.
- [ ] Once the mark's count equals the area's count and its target is the current responsible session, the keeper no longer holds the holder, and the holder is released if nothing else keeps it.
- [ ] If the responsible session changes after a carry (for example the holder is adopted by another session with `koto session link --adopted-by`), the mark's target no longer matches, the keeper holds the holder again, and the next carry writes the area to the new target.
- [ ] The keeper reads only. A test asserts the store hash is unchanged around `koto session hierarchy` and around `koto session needed` on a store with a carry pending.
- [ ] A new entry that lands in the holder's area after a carry raises the area count above the mark and the keeper holds the holder again until it is carried.

Cleanup
- [ ] `koto session cleanup <name>` without `--force` carries the holder's area first. When the carry succeeds the holder is removed. When it fails (target unreachable), cleanup refuses, exits non-zero, and removes nothing.
- [ ] `koto session cleanup <name> --force` tries the carry once, removes the holder whatever happens, and names on stderr each entry it could not carry.
- [ ] A pin still refuses `cleanup --force`, as today.

Top-level line
- [ ] A session with no responsible session (a top-level manager or a hand-dispatched worker with no reachable parent) is not carried: ensure, the terminal tick and anchor close write no `koto/children-carried` mark and no envelope, and the carry-pending keeper never holds it, even with entries in its area.
- [ ] Such a session's area is deleted with it once nothing else keeps it. `deletable_keys` output is unchanged by this issue (an existing test or a new one pins its current result).

Regression and wiring
- [ ] `koto session needed` stays `ReadOnly` in `src/cli/store_guard.rs` and `Ensure` stays classified as a writer.
- [ ] The existing `session_needed_test`, `session_needed_index_test`, `session_needed_cloud_test`, `session_anchor_test` and `session_continues_test` suites still pass.

**Dependencies**: Issue 1, Issue 6, Issue 7

### Issue 10: docs(decisions): document the copy area, inherit, dismiss and ensure

**Complexity**: simple

**Goal**: Document the child-copy area and the commands that act on it (`koto session ensure`, the item rule in `koto session needed`, `koto decisions inherit`, `dismiss`, `copies` and `backfill-copies`), and state the four-part exception to the one-writer rule in the decision-record design.

**Acceptance Criteria**:

- [ ] The "One writer per session" driver in `docs/designs/DESIGN-decision-record.md` states the exception in full, in four parts: who (koto only, acting for a child session or for a parent being torn down, writing into that child's parent or responsible session; no agent, skill or user command), what (copy bundles and carried envelopes, nothing else), where (only under the receiving session's `koto/children/`, never its decision areas, its log or any other key), and how (create-only: never replaces an entry, never appends to the receiving session's log, never changes anything that session wrote).
- [ ] The exception text says a user context write into `koto/children/` is refused, as it is for the decision areas.
- [ ] The write sequence in Decision 1 and the data flow in `docs/designs/DESIGN-decision-record.md` include the bundle build, the bundle cap check and the spool before the commit, so the stated order is spool, event, publish, then the put after the lock.
- [ ] The command table in Decision 4 of `docs/designs/DESIGN-decision-record.md` lists `inherit`, `dismiss`, `copies` and `backfill-copies`, and says `inherit` is the verb for importing a child's item, distinct from the reserved `koto decisions import <session> <file>`.
- [ ] The lifecycle rules in `docs/designs/DESIGN-decision-record.md` name the moot fields `disposition`, `responsible` and `released`, the escalate fields `adopted_from` and `adopted_history`, the late-entry rule after an in-effect inherit or dismissal, and the narrowing of person-outranks-session for that case.
- [ ] The list of write-once keys in `docs/designs/DESIGN-decision-record.md` includes `koto/children/` and `koto/adopted/`.
- [ ] `docs/guides/cli-usage.md` documents `koto session ensure <PATH> [--owner-ended]`: what it does as the removal path's writer, its exit codes and its output, in the same table style `session needed` uses.
- [ ] The `session needed` section of `docs/guides/cli-usage.md` describes the item rule: a path is needed while a session under it has undecided questions or needs for a responsible session, with the kept-line format `needed[ (<n> items)]: session <child> has undecided <question|need> <identity> for <responsible>` (at most 200 bytes) and the `no reachable session` case.
- [ ] `docs/guides/cli-usage.md` documents `koto decisions inherit <identity> --in <session> [--owner-ended]` and `koto decisions dismiss <identity> --in <session> --disposition <obsolete|duplicate|answered_elsewhere|invalid> --reason <text> [--owner-ended]`, including that `<identity>` is `<raiser's session id>/<decision id>` and the refusals: a non-responsible session (naming the responsible one), a live raiser (naming its state), an unreadable raiser, and an item closed some other way (naming the closing entry).
- [ ] `docs/guides/cli-usage.md` documents `koto decisions copies` with every flag in the design (`--in`, `--child`, `--decision`, `--grep`, `--since`, `--until`, `--decider`, `--open`, `--show`, `--json`), including that it shows the child's original in place of a copy while the child exists, lists unlinked and unread groups separately, and prints "records before <time> may be missing" where the design says it does.
- [ ] `docs/guides/cli-usage.md` documents `koto decisions backfill-copies <session>` and says a second run writes nothing.
- [ ] The documented flags, argument names and error text match the behavior of the merged commands (check against `koto <command> --help` output from a build of the branch).
- [ ] No new text mentions repositories other than koto, niwa and shirabe, and `grep -rn "wip/" docs/guides/cli-usage.md docs/designs/DESIGN-decision-record.md` finds nothing new.
- [ ] CI passes.

**Dependencies**: Issue 4, Issue 5, Issue 6, Issue 8, Issue 9

## Dependency Graph

```mermaid
graph TD
    I1045["#1045: copy writer and spool"]
    I1046["#1046: reader with membership check"]
    I1047["#1047: nearest reachable session"]
    I1048["#1048: inherit and dismiss"]
    I1049["#1049: removal keeps undecided items"]
    I1050["#1050: koto session ensure"]
    I1051["#1051: orphaned-copy keeper"]
    I1052["#1052: successor start-copy"]
    I1053["#1053: carry-up at teardown"]
    I1054["#1054: docs"]

    I1045 --> I1046
    I1045 --> I1047
    I1046 --> I1048
    I1047 --> I1048
    I1046 --> I1049
    I1047 --> I1049
    I1048 --> I1049
    I1045 --> I1050
    I1049 --> I1050
    I1046 --> I1051
    I1048 --> I1051
    I1049 --> I1051
    I1045 --> I1052
    I1050 --> I1052
    I1045 --> I1053
    I1050 --> I1053
    I1051 --> I1053
    I1048 --> I1054
    I1049 --> I1054
    I1050 --> I1054
    I1052 --> I1054
    I1053 --> I1054

    classDef done fill:#c8e6c9
    classDef ready fill:#bbdefb
    classDef blocked fill:#fff9c4

    class I1045 ready
    class I1046,I1047,I1048,I1049,I1050,I1051,I1052,I1053,I1054 blocked
```

**Legend**: Green = done, Blue = ready, Yellow = blocked

## Implementation Sequence

**Critical path:** Issue 1, then 2, then 4, then 5, then 6, then 9, then 10: seven issues long.

**Start immediately:** Issue 1.

**After Issue 1:** Issues 2 and 3 in parallel. Issue 2 only reads; Issue 3 owns the resolver and the
spool re-aim, so they touch no shared state the other needs.

**After Issues 2 and 3:** Issue 4, then Issue 5.

**After Issue 5:** Issues 6 and 7 in parallel.

**After Issue 6:** Issue 8. Issue 9 waits on both 6 and 7. Issues 8 and 9 can run in parallel; both add a
step to `ensure`'s per-session list through the hook Issue 6 delivers, so whichever lands second only
rebases.

**Last:** Issue 10, once Issues 4, 5, 6, 8 and 9 have landed.

**External dependency:** the workspace manager's removal gate (tsukumogami/niwa#1267) needs a koto
release carrying Issue 6.
