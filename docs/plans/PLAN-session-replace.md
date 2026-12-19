---
schema: plan/v2
status: Active
execution_mode: multi-pr
split_mode_source: default
split_rationale: |
  Hard Constraint. The design's Decision 6 requires the readers (step 1) to
  ship in a koto release before any build writes a seal, an absorbed header
  or a pending sentinel, and the floor replace checks names that release. A
  release sits between step 1 and step 2, so they can't share a pull
  request. Steps 3 to 5 ship in one release, but each one works and is
  tested on its own.
tracking_level: none
upstream: docs/designs/DESIGN-session-replace.md
milestone: "Anyone can replace a session with a whole new one"
step_count: 5
---

# PLAN: Session replace

## Status

Active

## Scope Summary

`koto session replace N` copies a session that stands alone (no running
child, no parent, no open leg, no open question) into a successor with a new
session id. By default the successor keeps the name N. Its header carries
the ids it absorbed, so decisions and signed answers stay readable after the
old sessions are gone. The copy is checked against a package index in the
store that receives it. Then one conditional write seals the source, and
every writing command on every host honours the seal. Running the command
again, on any host, finishes a replace that was interrupted after the seal.

Every build has to read a replace before any build can write one, so the
readers come first and ship in a release of their own. Replace inside a live
tree (moving children, legs and questions) belongs to the later live-tree
design and stays out: this plan refuses those cases and names each tie.
Making import commit conditionally, holder history (koto#664) and atomic
pulls (koto#375) are follow-ups the design names, not steps here.

## Decomposition Strategy

**Walking skeleton, one pull request per step.** Step 1 builds a replaced
pair by hand in a throwaway `KOTO_HOME`, a source whose log ends in a
replaced seal and a successor whose header lists the ids it absorbed, and
shows every reader handling it: writes to the source refused with the
successor's name, the successor reading decisions signed over an absorbed
id, `koto session chain` listing the absorbed ids, retention reading the
source as stopped. Nothing writes a replace yet, so step 1 can ship in a
release by itself, which the design's rollout order requires.

Step 2 makes `koto session replace` produce that pair for real on the local
backend, with its refusals, `--restart` and crash recovery. Steps 3 to 5 take
it to cloud storage, to a second host that follows the name, and to prune and
cleanup. The cloud verb stays behind `replace_floor_unmet` until all three
have landed, as the design says.

Docs and skill changes go with the step whose behaviour they describe. A doc
names `koto session replace` only once the verb exists, so `tests/doc_names`
keeps passing.

Another change in flight, #1057 (a parent holds the list of its children),
touches `koto-session-reader/src/engine/types.rs` and the session code. Each
step's pull request names any open pull request that touches the same files.

## Steps

### Step 1: every koto command reads a replaced session correctly

**Goal**: A hand-built replaced pair in a temp `KOTO_HOME` on the local
backend is read the way the design says by every reader a replace touches:
the event and header types, the writer refusals, the decision readers,
`koto session chain`, retention, `session import` and `init --supersede`.
Nothing in this step writes a seal, an absorbed header or a pending sentinel
outside a test.

**Acceptance Criteria**:

- [ ] A session whose log ends in a `session_superseded` line with
  `replaced: true`, `place`, `root`, `attempt` and `package` parses, and
  `koto next`, `koto context add` and `koto decisions record` on it are
  refused, naming the successor's name and session id.
- [ ] A header with `absorbed` and `root`, and logs holding
  `session_absorbed`, `name_forwarded` and `seal_revoked` lines, parse and
  round-trip through every header rewrite koto makes; an older-shaped
  header without them still parses.
- [ ] A header whose `schema_version` is the pending sentinel (`u32::MAX`)
  is refused by every command with "replace in progress; run replace
  again", not the generic unknown-schema message.
- [ ] On the successor, `koto decisions` shows a decision whose body names
  an absorbed session id as in effect, and so does a decision carried from
  two replaces back; a body naming an id the header neither holds nor
  absorbs still reads as unreadable.
- [ ] An answer copied into `koto/copies/<recorder id>/<record id>` is read
  as an answer to the absorbed id it was aimed at, and a planted entry that
  fails its validator is reported, not read.
- [ ] When two sessions claim the same absorbed id and the original is gone,
  the question index reports both and maps neither; a header id beats an
  absorbed claim to the same id.
- [ ] `koto decisions raised` on the successor lists questions raised under
  absorbed ids without reading any earlier session (the earlier sessions are
  deleted in the test).
- [ ] `koto session chain --json` on the successor prints the absorbed
  entries in order and then the session, with the same JSON shape as today,
  and works with every earlier session deleted.
- [ ] `koto workflows` and the retention inventory read the sealed source as
  closed with kind `Replaced`, stopped at the seal's `at`, and prune keeps
  its sealed log and `ctx/koto/packs/replaced`.
- [ ] A local writer that read one session id and finds another under its
  lock refuses instead of appending, and so does `fence_locally`.
- [ ] `koto decisions` on a source holding `ctx/koto/packs/replaced` says the
  session was replaced and names where to read, instead of a generic
  unreadable-object problem.
- [ ] `koto session import` refuses a log that holds any
  `session_superseded` line, refuses a source with a planted attempt record
  at its current seq (naming the record), and re-checks for a fence just
  before its marker; `init --supersede` reports `session_replaced` when it
  meets a replaced fence.
- [ ] A session whose header absorbed a name counts as standing for that
  name wherever runs are matched by name, and the hierarchy judge reads a
  sealed source as stopped, so a tree whose only open member is a sealed
  source reads as ended.
- [ ] Index audit and the dashboard group a session whose header or summary
  carries `root` under the root's workspace prefix, not under its own.
- [ ] No reproduction touches the real koto home, the real Claude projects
  folder or a real bucket: every test sets `KOTO_HOME` and
  `KOTO_WORKFLOWS_DIR` to temp directories.

**Check**: Run `cargo test --test replace_readers_test` and see every
scenario above pass on the hand-built pair, then `cargo test` and
`cargo clippy --all-targets -- -D warnings` clean. Run `git grep -n
"replaced: true" -- src` and see no non-test code path that writes a
replaced seal.

**Dependencies**: None

**Files**: `koto-session-reader/src/engine/types.rs`,
`koto-session-reader/src/engine/persistence.rs`,
`koto-session-reader/src/decisions/entry.rs`, `src/decisions/read.rs`,
`src/decisions/questions.rs`, `src/cli/session_chain.rs`,
`src/session/inventory.rs`, `src/session/fence_state.rs`,
`src/session/index_audit.rs`, `src/session/remote_feed.rs`,
`src/cli/init_supersede.rs`, `src/session/cloud.rs`

### Step 2: koto session replace works on the local backend

**Goal**: `koto session replace N` on the local backend copies N into a
successor that keeps the name, checks the copy against the package index,
seals N under its locks and swaps the successor into N's directory, leaving
the sealed source at a move-aside name. It refuses every tie by name, and a
kill at any point leaves either a usable source or a re-run that finishes.
A local koto home has no version floor to read (the floor lives in a
bucket), so the local verb relies on the release order alone; the floor
check arrives with the cloud verb in step 3.

**Acceptance Criteria**:

- [ ] Replacing a half-finished session prints `{"replaced": true, ...}`
  with the successor's name, new id and place and exits 0; `koto next N`
  continues from the same state, and every earlier key, decision and owner
  answer reads there.
- [ ] After the replace, any write to the sealed source is refused with the
  successor's name, and a process that was waiting on the old lock is
  refused by session id instead of appending to the successor.
- [ ] After three replaces of one name and deleting every earlier session by
  hand, the last session still reads the first session's decisions, and
  `koto session chain` lists every earlier id in order with its holder and
  its from and until times.
- [ ] A source with a running child, a parent, an open request leg, an open
  question, a waiter or a background run is refused with
  `replace_not_alone` (exit 2) and a `ties` array naming every tie at once,
  with nothing written.
- [ ] Replacing a sealed source is refused `replace_source_sealed` naming
  the successor; a source an import or supersede has half done is refused
  under its own code; `--expect-state` that doesn't match is refused
  `stale_state`; a busy tick lock past `--wait` is refused `session_busy`
  (exit 1).
- [ ] A key whose file is missing or whose hash differs from the log's last
  add refuses the cut and names the key, and a key added then cleared with
  `context_cleared` is not carried.
- [ ] `--as NEW` puts the successor at NEW and leaves N sealed;
  `--restart` starts the successor at the template's first state (or
  `--template PATH`'s) with the old log and template kept as archived parts
  and every key and decision carried.
- [ ] Killed during the copy (through a test fault seam), the source is
  untouched and usable; killed just after the seal, running the same command
  again finishes and exits 0 with `resumed: true`.
- [ ] Two replaces of one name on one host: one succeeds and the other waits
  then refuses `session_busy`, or exits 0 naming the winner when its cut
  matches.
- [ ] stderr shows the successor line and one progress line per stage;
  `docs/reference/error-codes.md`, the cli guide, and the `koto-user` and
  `koto-adhoc` skills describe the verb, its refusals and its JSON, and
  `cargo test --test doc_names` passes.

**Check**: Run `cargo test --test session_replace_local_test` and see each
scenario above pass in a temp `KOTO_HOME` and `KOTO_WORKFLOWS_DIR`; then by
hand, in a temp home, `koto init demo ...`, advance it one state, add a key
and record a decision, run `koto session replace demo`, and see
`koto next demo` continue from the same state while `koto context get demo
<key>` returns the value and `koto session chain demo --json` lists the old
id.

**Dependencies**: Step 1

**Files**: `src/cli/session_replace.rs`, `src/session/replace/package.rs`,
`src/session/replace/local.rs`, `src/engine/atomic_fs.rs`,
`src/session/sync.rs`, `docs/reference/error-codes.md`,
`plugins/koto-skills/skills/koto-user/`, `plugins/koto-skills/skills/koto-adhoc/`

### Step 3: koto session replace works on cloud storage

Replace in a bucket, in one workspace and with `--from` between two, with attempt records, the If-Match seal, the late carry, the `migrated.json` checks and release, refused below the version floor.

### Step 4: a second host follows a replaced name to the live session

A host with no copy, a stale copy or an old successor follows the fence's place and the root forward to the live session, and a stale writer is refused with the successor's name.

### Step 5: prune and cleanup remove what a replace leaves behind

Prune and cleanup delete unsealed attempts by the deletion rule, keep a sealed source's bulk while its successor is pending, and remove the bulk at absorbed places once retention passes; cloud prune keeps a sealed source's `ctx/koto/packs/replaced` out of its deletable keys, as local prune already does.

## Implementation Sequence

Step 1 opens alone and has to ship in a koto release before step 2 merges,
because the floor replace checks names that release. Steps 2 to 5 follow in
order, each stacked on the one before. Steps 3, 4 and 5 ship in one release;
until step 5 lands, the cloud verb stays behind `replace_floor_unmet`.
