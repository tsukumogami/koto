---
schema: design/v1
status: Draft
problem: |
  `koto session replace`, as designed for a session that stands alone,
  refuses any session with a running child, a parent, an open request leg,
  an open question, waiters, dispatched sessions, or an agent-session
  anchor that other work is addressed to. Those are exactly the sessions
  whose driver most often has to change: a coordinator with workers, a
  batch parent, a batch child, a run bound to a request. Today the only way
  to change their driver is `init --supersede`, which moves none of the
  ties: superseding a parent leaves its running child reporting to a fenced
  log, and superseding a child leaves its parent's batch waiting on a slot
  that never finishes (both reproduced on 0.57.2). koto needs replace to
  carry every live tie to the new session, with no result and no answer
  lost, on one host and, where it can be made safe, between two.
upstream: docs/briefs/BRIEF-session-replace-live-tree.md
---

# DESIGN: Replacing a session inside a live tree

## Status

Draft

## Context and Problem Statement

`docs/designs/DESIGN-session-replace.md` (koto#1043) gives koto a
`koto session replace` for a session that stands alone. It copies the
session's whole past into a successor with a new id, keeps the name by
default, puts the successor at a bucket prefix hashed from its own id, and
seals the old session with one conditional write: a `session_superseded`
fence marked `replaced: true`, appended at exactly the log version the
copy was cut from. The successor's header carries `absorbed`, a cumulative
list of every earlier id it stands for, so signed answers stay valid with
nothing rewritten. That design refuses every live tie by name
(`replace_not_alone`), because moving ties was left to a later design. This
is that design.

`docs/designs/DESIGN-parent-child-list.md` (koto#1034) is the other half
it builds on. A parent records each child in its own log
(`ChildRegistered`, with a session id the parent mints), reads its
uncollected children by name on each advance, checks each one's header id
against the registration, and appends its own `ChildCompleted`. A child's
terminal tick stops writing into its parent.

Neither design is implemented on `main` at `c664d5ac` (koto 0.57.2): there
is no `src/session/replace/` and no `child_registered` event anywhere in
`src/` or `koto-session-reader/src/` (read). This design is written against
both designs as merged, and its implementation waits for theirs.

Evidence labels used throughout: **reproduced** means run against koto
0.57.2 in a throwaway `HOME`, `KOTO_HOME` and `KOTO_WORKFLOWS_DIR`, on the
local backend, with every `KOTO_*` and `CLAUDE_*` variable removed from the
command's environment; **read** means seen in code at `c664d5ac` or in an
issue or pull request; **inferred** means concluded from those.

### What happens today

The only way to change a tied session's driver today is
`koto init NEW --supersede --continues OLD`. It fences OLD, creates NEW as
a root session, and copies only the `--carry` prefixes, never a `koto/`
key (read: `src/cli/init_supersede.rs:447-668`, `:465-475`, `:600-615`).
It moves no tie:

- **Superseding a parent with a running child** (reproduced). With `par`
  and `par.kid` created by `koto init --parent`, `koto init par2
  --supersede --continues par` reports `outcome: superseded` and says
  nothing about the child. When the child finishes, its terminal tick
  prints `failed to notify parent of child completion; deferring child
  cleanup ... session 'par' was superseded by 'par2'`, and
  `koto workflows --children par2` is empty. The child's notice is
  addressed to the parent by name, every log append refuses a fenced log,
  and the child is kept and retries on every later tick (read:
  `append_child_completed_to_parent`, `src/cli/mod.rs:5779-5825`;
  `refuse_if_fenced`, `src/engine/persistence/append.rs:193-207`;
  `parent_lacks_notice`, `src/cli/mod.rs:6139-6169`).
- **Superseding a running child** (reproduced). `koto init q.kid2
  --supersede --continues q.kid` succeeds, and `q.kid2` has no
  `parent_workflow`. Finishing `q.kid2` leaves the parent's children list
  showing only the fenced `q.kid` in state `work`, so the batch can never
  complete. `--supersede` can't be combined with `--parent` at all
  (read: `src/cli/mod.rs:2992-2998`), which is koto#676.
- **A bound request leg** is stranded. The leg pointer is a host-local
  sidecar `request-leg.toml` in the session directory, the request record
  lives under `<koto home>/requests/` and doesn't replicate, and `bind_leg`
  refuses a different child, with no verb to re-bind (read:
  `koto-session-reader/src/engine/leg_pointer.rs:56`,
  `src/engine/request_store/mod.rs:48-54`, `:1635-1640`). The
  `bound_superseded` flag (koto#932) only reports it.
- **Questions** follow supersede hops through read-time rules.
  `addressed_to` matches names from the holder's run predecessors, and
  koto#1009's `taken_over` works out again on every read whether a lane's
  successor stands for the anchor it took over (read:
  `koto-session-reader/src/decisions/questions.rs:372-400`;
  `src/decisions/chain.rs:569-666`). While reviewing koto#1023, the commit
  `57ed153de4` and its test
  `an_answer_from_the_successor_keeps_counting_after_another_hand_over`
  record an answer that stopped counting once its answerer was itself
  handed over, because "the rules are judged again on every read" (read).

### How each tie is recorded

Every tie a session has is recorded in one of three ways (read; the full
list is under Solution Architecture):

- **In the session itself**, so the copy carries it: its parent link
  (`parent_workflow`, `parent_session_id` in the header), its dispatched-by
  and held-by links and its pin (`koto/links/*` keys), its own waits (a
  `wait_recorded` event), the questions it raised (`koto/decisions/`), and
  its child registrations (in its log, once koto#1034's design is built).
- **In another session, by the replaced session's name**: a child's
  `parent_workflow`, a dispatched session's
  `koto/links/dispatched-by/<name>`, a waiter's wait items and the
  `koto/links/waited-by/<waiter>` link, a question's `session:<name>` or
  `anchor:<name>` recipient, an anchor's dispatcher record, pool holder
  and queue records, wake files (read: `src/session/links.rs:227-302`;
  `src/cli/wait.rs:780-908`;
  `koto-session-reader/src/decisions/body.rs:323-345`;
  `src/pool/store.rs:112-126`). Links also carry the peer's `session_id`
  as a hint, which retention turns into an edge to whatever session holds
  that id (read: `src/session/hierarchy/graph.rs:438-450`).
- **In another session or index, by the replaced session's id or bucket
  place**: answers and pass-ups under `koto/aimed/<raiser id>/`, the
  bucket's `koto-aimed/<id>/` index, an anchor's holds pointer
  (`ctx/koto/holds/<prefix>/<name>` with `holder_session_id`), a
  dispatcher's `koto/dispatched/` pointers, a `--needs-agent` child's
  `requested_by` and default `coordinator_of_record`, and telemetry's
  `parent_session_id` and `root_session_id` (read:
  `src/session/cloud.rs:197-236`; `src/session/anchor.rs:2080-2200`;
  the fleet read in `src/decisions/`, lines 736-805;
  `src/cli/session.rs:213-240`).

Some records also live only on one host: request records, the leg
pointer, wake files, pool records, the terminal index, background-run
locks and tick locks (read: `src/engine/request_store/mod.rs:48-54`;
`src/engine/wake_signal.rs:127-134`; `src/session/tick_lock.rs`;
`src/engine/background.rs:861-872`). Nothing in the bucket says a session
is running on another host: there is no lease and no "running" field, only
`summary.json`'s last pushing machine and `last_event_at` (read:
`src/session/summary.rs:63-86`).

### The gap

Replace keeps the name and changes the id and the bucket place. Records
keyed by name follow the name; records keyed by id or place don't, and
records on one host can't be reached from another. A live-tree replace has
to say, for each tie, which of those it is, what the successor has to hold
before the seal so the tie works the moment the seal lands, and what has
to happen afterwards. It has to keep every answer counting across any
number of replaces without judging an answerer's standing again on every
read. It has to stop a stale driver that still types the kept name. And it
has to refuse, by name, what it can't move between hosts.

### Scope

In: replacing a session that has running or finished children, a parent,
an open request leg it is bound to or a request it opened, questions it
raised or that are addressed to it or to the anchor holding it, waiters,
sessions it dispatched, a dispatcher, a pin, or an agent-session anchor
holding it; the order of writes around the seal; the reads that resolve an
old id or name to the live session; retention of the sealed source and the
successor; the case of a parent replaced from another host.

Out: replacing an anchor itself (`replace_source_is_anchor` stays); moving
running children to another host; delivering a leg's result across hosts
(koto#970); the version floor (koto#669); fork; deleting tombstones.

## Decision Drivers

1. **Nothing is lost.** Every child result, leg result and answer that
   would have reached the old session reaches the new one, and every
   answer that counted keeps counting after any number of later replaces.
2. **A session writes only its own records.** Replace writes the source's
   log once (the seal) and the successor's records. It doesn't rewrite a
   child's header, a dispatched session's links or another session's
   answers, which may be running, on another host, or under another
   agent's control.
3. **One commit point.** The seal stays the single conditional write that
   decides a replace. Ties don't add a second commit or a lock that spans
   hosts.
4. **Standing is fixed when it's written.** Whether a session may answer,
   pass up or carry a question is decided from records that don't change
   later, not from whichever run happens to be newest at read time.
5. **Readers resolve, never guess.** Any read that meets an old id or the
   old place resolves it to the live session through a record the seal
   vouches for, at a bounded cost.
6. **Refuse what can't move.** A tie that lives only on another host, or
   that the chosen options can't carry, refuses the replace with the tie
   named and nothing written.
7. **A sealed session neither keeps nor is kept.** The sealed source holds
   no tree alive and isn't held by one, a pin stays only on the successor,
   and a successor nobody holds still has a retention clock.
8. **Same command, same result** on one host and between two, wherever
   the tie allows it.
9. **Cost follows what moves.** A tie adds requests in proportion to the
   records it has, not to the size of the store; a replace of a session
   with thousands of keys can finish while its tree keeps working.
10. **No compatibility period.** koto commands are used only by this
    workspace; the version floor (koto#669) keeps older builds off a
    sealed store.

## Considered Options

Not written yet: a later /design phase replaces this line.

## Decision Outcome

Not written yet: a later /design phase replaces this line.

## Solution Architecture

Not written yet: a later /design phase replaces this line.

## Implementation Approach

Not written yet: a later /design phase replaces this line.

## Security Considerations

Not written yet: a later /design phase replaces this line.

## Consequences

Not written yet: a later /design phase replaces this line.
