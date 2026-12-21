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
cleanup. The cloud verb reaches users only in the release that carries all
three, as the design says: no code switch holds it back before then.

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
`src/session/inventory.rs`, `src/session/id_check.rs`,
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

**Goal**: Under the cloud backend, `koto session replace N` reads every
part of N from the bucket, places the successor at its synthetic prefix P'
under the same name with its log pending, seals N with one If-Match PUT on
the log it read, writes the packs marker, carries late decision records,
checks for an import, and releases the successor. A replace interrupted at
any point finishes when it's run again on the same machine. The run reads
the bucket's version floor last, before the seal, and refuses below it.
Step 2 showed that the package, the ties and the refusals can be shared
with the local verb. What's new here is placing the package in the bucket
and arbitrating the seal there. A second host following the name is step 4.

**Acceptance Criteria**:

- [ ] Against an in-process fake bucket whose floor is in effect, replacing
  a half-finished session prints `{"replaced": true, ...}` with the
  successor's new id and `successor.place` naming P' (the first 16 hex
  characters of the SHA-256 of the successor's id) and exits 0. The bucket
  then holds N's log sealed with a `session_superseded` line carrying
  `replaced: true`, `place`, `root`, `attempt` and `package`, plus
  `<P>/N/ctx/koto/packs/replaced`, the successor's log at `<P'>/N/` with
  `schema_version` 1 and a header naming `root` and the absorbed id, and
  `koto-names/N/<P'>`. No attempt record is left. On the same host,
  `koto next N` continues from the same state and every earlier key and
  decision reads.
- [ ] Every part is read from the bucket and hashed against the log's last
  add and the package index, and never from this host's mirror. A key whose
  bucket object is missing or whose hash differs refuses
  `replace_unreadable` naming the key, with nothing sealed.
- [ ] The run's first write is a create-only `<P>/N/replace/<sid>.json`
  naming the machine, the cut and the options digest. Killed after that
  record, during the copy, after the pending log, and after the seal (through
  the test fault seam), running the same command again on the same machine
  finishes and exits 0. A run killed after the seal reports `resumed: true`.
  The fake bucket's request record shows the re-run PUTs only the parts
  that were missing.
- [ ] The seal is one PUT with If-Match on the ETag of the log the run read.
  If the seal's response is lost, the run re-reads the log, finds its own
  fence and finishes. If an event lands on N between the cut and the seal,
  the seal is refused, and the run reports that nothing was sealed. A bucket
  that answers 501 to the conditional PUT refuses, and nothing is written
  unconditionally.
- [ ] Two hosts (two temp `KOTO_HOME`s with different machine ids on one
  fake bucket) replace N at once, and exactly one seal lands. At an equal
  cut the loser exits 0 and names the winner in `winner`. At different cuts
  it refuses `replace_source_sealed` naming the successor. Either way the
  loser's place at its own P' is deleted.
- [ ] Replace and `init --supersede` race on N both ways, and exactly one
  commits. A supersede that loses reports `session_replaced`, and a replace
  that loses refuses `replace_source_superseded`.
- [ ] A `migrated.json`, a `continued-by` back-reference with no marker and
  no fence, or a `.takeover-<N>` directory refuses `replace_source_migrated`
  with `"import": "unfinished"` before anything is written. A
  `migrated.json` that lands between the seal and the release (planted by
  the fake bucket after the seal's PUT) makes the run append `seal_revoked`
  naming its attempt with If-Match on the sealed ETag, delete its
  successor, and refuse.
- [ ] A decision record written into N's decision area after the cut and
  before the seal is carried verbatim into the successor by the re-listing
  after the packs marker.
- [ ] `--as NEW` writes a create-only `<P>/NEW/replace-target.json` before
  placing anything, puts the successor at `(P, NEW)` with no synthetic
  prefix, and a claim held by another attempt refuses `replace_name_taken`.
  `--from WORKSPACE_PATH` replaces N from that workspace's prefix and puts
  the successor at `(cwd prefix, N)`, refusing `replace_name_taken` when a
  session is already there. `--trust-template` takes the compiled template
  from the bucket.
- [ ] The run's last bucket read before the seal is the floor check
  (`floor_effect`), after which only the children `--child-gone` named are
  read. A floor that is missing, below the first release that reads a
  replace, not yet in effect, or unreadable refuses
  `replace_floor_unmet` with N unsealed. Once the floor is raised and in
  effect, running the command again resumes the same attempt.
- [ ] A child N's log registers that the bucket shows running refuses
  `replace_not_alone` naming it, whether or not this host has a copy, and so
  does a child that child registered. A registered child that can't be read
  refuses `replace_unreadable` naming it, or is listed beside the other
  ties. One whose log shows it finished or was cancelled doesn't refuse. An
  imported N's children are also looked for under the workspace it was
  imported from. Nothing is written by a refusal.
- [ ] A registered child the bucket has no log for, whose result the parent
  never recorded, refuses `replace_not_alone` as `child_missing`, including
  one whose upload was refused while it runs on another host and one removed
  while running. Every session registered at a name is looked for, so one
  that is missing refuses even when the name was given out again and the later
  session finished. `--child-gone NAME` speaks for every missing session of
  that name and lets the replace go on, and the name is
  in the output and on `session_absorbed`. A name that is running, finished,
  unreadable or not registered refuses and nothing is written, and a named
  child that reaches the bucket before the seal refuses with nothing sealed.
  An attempt kept by an unmet floor doesn't hold the `--as` name against a
  run whose `--child-gone` differs. `next` is the command with every option
  it was given.
  The local backend refuses the flag and lets a removed child be.
- [ ] Replace refuses `--offline` and `--allow-store-mismatch`.
- [ ] A steady `koto next` tick on the successor at P' makes the same
  requests in the same order as one on a session at its own prefix, and the
  first tick after `koto init` still makes the pinned nine.
- [ ] Every test sets `KOTO_HOME` and `KOTO_WORKFLOWS_DIR` to temp
  directories and points at the fake bucket. No test touches a real bucket
  or this host's koto home. `docs/reference/error-codes.md`, the cli guide,
  and the `koto-user` and `koto-adhoc` skills describe the cloud verb and
  `replace_floor_unmet`, and `cargo test --test doc_names` passes.

**Check**: Run `cargo test --test session_replace_cloud_test` and see each
scenario above pass against the fake bucket, with every home and workflows
directory a temp one. Then run `cargo test --test session_replace_local_test`
and `cargo test --test replace_readers_test` and see them still pass, and
`cargo clippy --all-targets -- -D warnings` clean.

**Dependencies**: Step 2

**Files**: `src/session/replace/cloud.rs`, `src/session/replace/mod.rs`,
`src/session/replace/package.rs`, `src/cli/session_replace.rs`,
`src/cli/init_supersede.rs`, `src/session/cloud.rs`,
`src/session/cloud_supersede.rs`, `docs/reference/error-codes.md`,
`plugins/koto-skills/skills/koto-user/`, `plugins/koto-skills/skills/koto-adhoc/`

### Step 4: a second host follows a replaced name to the live session

**Goal**: Under the cloud backend, a command that names N reaches the live
session from any host in N's workspace, however many times N was replaced and
whatever that host holds: no copy, a copy of a sealed session, or a copy of an
older successor. Step 3 showed that a replace places the successor and seals
the source, and that the replacing host goes on from it. Any other host still
stops at the seal. What's new here is reading the seal's `place` as the way
forward, one check on a place before it's taken, a `name_forwarded` line on
the name's first log that saves the hops between, and a second replace of the
same name, which step 3 never ran.

**Acceptance Criteria**:

- [ ] Replacing N again on the same host puts the new successor at its own
  synthetic prefix, not at the workspace's, where the first log's tombstone
  is. Its header keeps the first `root`, and `absorbed` lists both earlier
  sessions in order. `--as NEW` on a successor puts NEW at `(P, NEW)`, under
  the name's workspace and not under the successor's synthetic prefix.
- [ ] From the second replace on, the root's sealed log gains one
  `name_forwarded` line naming the newest place, its session id and its
  package digest, PUT with If-Match on the root's ETag before the release. A
  root that moved is read again. Killed after that line and run again, the
  replace finishes and the line isn't repeated. The first replace writes
  none.
- [ ] With no copy, a second host in N's workspace runs `koto next N` and
  `koto status N` on the live session, after one replace and after three. The
  fake bucket's request record shows at most two requests more than the same
  command on a session never replaced, and none more from the next command on.
- [ ] A host whose copy is the root's, the last source's or an older
  successor's reaches the live session too, whether its copy already shows
  the seal or the bucket's does. The first two pay at most two extra requests
  and the last at most four. Its old copy's context isn't left beside the
  live session's log.
- [ ] With the root's `name_forwarded` lines removed, the same hosts follow
  each seal's `place` in turn and reach the same session. A chain that loops
  or is longer than the hop limit refuses, and no copy is changed.
- [ ] A command that read N before another host replaced it, and then writes,
  writes nothing to the sealed log or to the successor. It refuses with
  `session_superseded`, naming the successor's id and its place. The next
  command on that host runs on the live session. Events this host never
  pushed aren't dropped without a word: the command refuses and keeps them.
- [ ] While the successor is pending, a second host's command refuses, says a
  replace is in progress and names the command that finishes it. It adopts
  nothing. A pending header planted again after the release is refused the
  same way, and running the replace again on the machine that made it
  releases the successor again.
- [ ] A place is taken only when it checks out: a synthetic prefix is the
  hash of the session id the seal or forward names; the header there carries
  that id, and a `root` equal to the name's first place; its last `absorbed`
  entry carries the same package digest and names the session the seal was
  read from; and it isn't pending. A forward is read from the root, which is
  the last entry only after one replace, so for it the root's id has to be
  somewhere in `absorbed`. One test for each condition plants a place that
  breaks only that one, and sees the command refuse, name the place and leave
  the host's copy as it was.
- [ ] With the root's log deleted by hand, a host with no copy finds the live
  session through the name index, by a copy at a synthetic prefix whose
  `root` is this workspace's. A sealed copy found that way is followed on. A
  name with no such copy reads as it did before.
- [ ] From another workspace the command still refuses `session_unlocated`,
  and the message and `locations` name the live session's place.
- [ ] A fleet walk from a seat shows a replaced session it started or holds
  as the live one, and `koto decisions answer` delivered to a replaced asker
  reaches the live one. A read that only reports on another session still
  shows a sealed log as replaced.
- [ ] A steady tick, a local-backend command and a lookup of a name never
  replaced make the requests they made before this step. The existing request
  pins pass unedited.
- [ ] `docs/reference/error-codes.md`, the cli guide and the `koto-user` and
  `koto-adhoc` skills say how a name is followed and what each refusal means,
  and the design's adoption rule states the check for a forward.
  `cargo test --test doc_names` passes.

**Check**: Run `cargo test --test session_replace_follow_test` and see each
scenario above pass with two or more hosts on one fake bucket, every home and
workflows directory a temp one. Then run `session_replace_cloud_test`,
`session_replace_local_test` and `replace_readers_test` and see them still
pass, and `cargo clippy --all-targets -- -D warnings` clean.

**Dependencies**: Step 3

**Files**: `src/session/cloud.rs`, `src/session/cloud_follow.rs`,
`src/session/cloud_replace.rs`, `src/session/cloud_supersede.rs`,
`src/session/replace/cloud.rs`, `src/session/mod.rs`, `src/cli/mod.rs`,
`src/cli/decisions.rs`, `src/decisions/fleet.rs`,
`tests/session_replace_follow_test.rs`, `docs/reference/error-codes.md`,
`plugins/koto-skills/skills/koto-user/`, `plugins/koto-skills/skills/koto-adhoc/`

### Step 5: prune and cleanup remove what a replace leaves behind

**Goal**: Everything a replace leaves in the store is removed by prune or
cleanup by a rule, never on age, and the tombstone stays for good. Steps 2 to 4
leave these behind: attempt records under `<P>/N/replace/`, the place each
unsealed attempt wrote, `--as` claims, name-index entries, local
`.replace-<N>-<sid>/` staging directories, and the bulk at every sealed place.
Today none of them goes. Prune and cleanup skip records and staging. Cloud
prune deletes a sealed source's whole prefix, tombstone included. A sealed
place no host holds a copy of, which after step 4 is every older successor,
is never judged at all. The deletion rule, the replace sweep's
`through_seq` check, and the attempt removal that goes parts, log, index
entry, claim, record all exist in `src/session/replace/`. What's new is prune
and cleanup applying them, and prune reaching absorbed places through the live
session.

**Acceptance Criteria**:

- [ ] Cloud prune of a replaced source past `retention.keep` leaves exactly
  its tombstone at its place: the sealed log and `ctx/koto/packs/replaced`.
  Everything else at that prefix goes, as local prune already does. The
  name's index entry stays. The host's local copy is stripped the same way,
  as today.
- [ ] Whenever prune considers the live session, it also removes the bulk at
  each place its `absorbed` list names, once `retention.keep` has passed
  since that session was cut, so a sealed older successor that no host holds
  a copy of is stripped to its tombstone too. That sweep runs when prune
  keeps the live session (inside retention or still active) as well as when
  it deletes it, so a long-lived successor doesn't hold every older place's
  bulk for as long as it lives. A scenario pins it: the live session is
  inside retention, its absorbed places are past it, and after one prune
  those places hold only tombstones. A place is touched only when its prefix is
  the hash of that entry's session id or the name's workspace prefix, and
  its log carries that id and a replace seal by this name. A place that
  fails is skipped and reported, with nothing deleted there. A place already
  stripped costs one LIST and nothing more.
- [ ] While a successor is pending, prune and cleanup delete nothing at its
  sealed source's place or at the successor's place, past retention or not,
  and the replace run again finishes from them.
- [ ] Prune and cleanup delete an unsealed attempt in only the deletion
  rule's two cases: its cut's `through_seq` is strictly below the last seq
  of a source log just read unsealed, or its own run has released (the
  source's seal carries its attempt id and the successor is released). An
  attempt at the source's current cut, one whose record changed, and an old
  one all stay. Removal goes parts, log, index entry, claim, record and
  stops at the first thing it can't read or delete, so the next run deletes
  the rest.
- [ ] A planted record can't steer a deletion. A record is read only when its
  key ends in `<uuid>.json`. P' is computed from that `sid`, never read from
  the body. Objects at P' are deleted only when P' holds no log, or a
  pending log whose header names that `sid` and `root = (P, N)`. A claim is
  deleted only when it holds that `sid`. Tests plant a record naming another
  session's prefix, one with a body that disagrees with its key, and a claim
  held by another `sid`, and each is left as it was along with what it names.
- [ ] `koto session cleanup N` removes each of N's unsealed attempts by the
  same checks before N's own objects, because once N's log is gone none of
  them can seal. A pending successor and the source sealed for it stay, as
  they do today, and cleanup still deletes the bucket's copy only when it is
  the session this host held.
- [ ] On the local backend, prune and cleanup remove a `.replace-<N>-<sid>/`
  staging directory whose attempt can't seal, by the same two cases. One
  whose `sid` N's fence names holds the successor's only copy and stays.
  Neither command ever removes `.kept-follow`, a `.swap.json`, or a
  directory that isn't an attempt's.
- [ ] A prune or cleanup of a session never replaced makes the requests it
  made before this step. Records are read only when the prefix listing
  prune and cleanup already make shows one, and the existing request pins
  pass unedited.
- [ ] The cli guide's prune and cleanup sections, `docs/guides/session-retention.md`
  and the `koto-user` skill (its command reference included) say what each command removes after a replace
  and what it keeps: the tombstone, a pending pair, `.kept-follow`.
  `cargo test --test doc_names` passes.

**Check**: Run `cargo test --test session_replace_prune_test` and see each
scenario above pass on fake S3 with two hosts and on the local backend, every
home and workflows directory a temp one. That includes a chain of three
replaces whose older places hold only tombstones after one prune past
retention. Then run `session_replace_cloud_test`, `session_replace_follow_test`,
`session_replace_local_test`, `replace_readers_test`, `session_prune_test`
and `cloud_read_cost_test`, see them still pass, and see
`cargo clippy --all-targets -- -D warnings` clean.

**Dependencies**: Step 4

**Files**: `src/cli/session_prune.rs`, `src/cli/session.rs`,
`src/session/cloud.rs`, `src/session/local.rs`, `src/session/tombstone.rs`,
`src/session/replace/cloud.rs`, `src/session/replace/local.rs`,
`tests/session_replace_prune_test.rs`, `docs/guides/cli-usage.md`,
`docs/guides/session-retention.md`, `plugins/koto-skills/skills/koto-user/`

## Implementation Sequence

Step 1 opens alone and has to ship in a koto release before step 2 merges,
because the floor replace checks names that release. Steps 2 to 5 follow in
order, each stacked on the one before. Steps 3, 4 and 5 ship in one release,
and the cloud verb reaches users only in that release.
