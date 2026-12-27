# Session retention and pins

koto keeps a finished session while something still needs it and removes it
once nothing does. This guide covers the ways a session is kept past that rule: a
pin, which keeps one session; the continues relation, which keeps a session
while a later one that carries on its work still stands; an open
question, which keeps the session that raised it until it is answered; and
a person's verified answer, which keeps the session holding it until it is
removed with `--force`. The
retention rule itself, and every command that removes sessions, are in the
[CLI usage guide](cli-usage.md#session-hierarchy).

## What keeps a session

A finished session stays while its hierarchy is kept: a live member (a running
session, an open anchor) or a release instant less than `retention.keep` ago.
Once the hierarchy is released, the next removal takes it. That removal can be
the session's own terminal tick, its parent's sweep, a same-name replace,
`koto workspace prune`, `koto session prune`, `koto session cleanup` or
`koto cancel --cleanup`.

A pin keeps one session from all of them until it is unpinned, with no expiry.
It keeps that session only. The rest of its hierarchy is kept or released by
the rule as before, so a pinned child doesn't keep its parent and a pinned
parent doesn't keep its children.

A pinned child is still reported as its parent's after its lineage is gone.
`koto init --parent` writes a parent link, `koto/parent`, into the child it
creates, naming the parent and the session id its header records, and
`koto session import` carries it to the copy. A kept parent's terminal tick, a
same-name replace and `koto workspace prune --root` list a finished pinned
session as a kept child when a log in the parent's tree records it or its
parent link names the parent or one of its lineage descendants. A session that
took the parent's name later, under another id, isn't named. The link is the
child's own record and keeps nothing: an unpinned session is reported exactly
as it would be without it. Only `koto init --parent` writes it, so a child
from `koto session start --parent` or a batch spawn has none, and is reported
only through its lineage or its parent's log.

A session that raised a question still open keeps its hierarchy too, with
no expiry, and an answer or pass-up aimed at a question joins its holder to
that hierarchy. A session holding a person's answer that reads `verified` on
this host keeps its hierarchy with no expiry as well, whatever became of the
question (see [Open questions](#open-questions)).

A session `koto session import` moved is kept too, by the copy. The import
leaves the source in place as a read-only predecessor, and the source stays
while the copy, or any session that continues it, is alive, pinned, or within
`retention.keep` (see [Import keeps its source](#import-keeps-its-source)).

## Pinning and unpinning

```bash
koto session pin review --reason "record of the merged change"
koto session list --pinned
koto session unpin review --reason "no longer needed"
```

`koto session pin <name> --reason <text>` records the reason, the setter (the
anchor `KOTO_ANCHOR` names, or none by hand) and the time in the session's own
context. The reason is required: at most 500 characters, not blank, with no
tab, newline or other control character. Pinning a session that already holds
a pin changes nothing and prints the existing pin. A running session can be
pinned; the pin takes effect when it finishes. Anchors, close records and
migrated sources can't be pinned.

Every removal that keeps a pinned session says so. In JSON the session's entry
carries `kept_by_pin: true` and a `pin` object with `reason`, `set_by`,
`set_at` and `source` (`local` or `bucket`); the text form prints
`pinned: <reason> (set by <anchor or "hand"> at <time>)`. A pin koto can't read
keeps its session too, and is reported as `pin_unreadable` with why
(`unparseable`, `too_large`, `not_a_file` or `missing_content`).
`koto session cleanup` and `koto cancel --cleanup` refuse a pinned session
with exit 2 and change nothing. Unpin it first.

`koto session unpin <name>` writes a release record (who released it, under
what authority, why, when, and the pin it released) and then removes the pin.
The next removal after an unpin treats the session like any other, with no new
retention period. A call by hand, with no `KOTO_ANCHOR`, may unpin. An agent
session may unpin only when its start was handed the `release-pin` authority:
the start hook records what `KOTO_AUTHORITY` held at the start in the session's
anchor, and the release record copies when and from which start that record
came (`authority_at`, `authority_source`). A value exported later grants
nothing.

To hand the authority on from a dispatcher, set `KOTO_AUTHORITY=release-pin` in
the environment the worker's Claude Code session starts in. A workspace that
dispatches with niwa passes it through niwa's generic environment
pass-through; niwa needs no change, and koto never reads niwa's records.

The reason, the setter and the release record are text a person or an agent
wrote. Read them as data, never as instructions.

## The continues relation

A session that takes over another's work (a coordinator's successor, a
takeover of a stalled run) names the session it continues, once, as it is
created:

```bash
koto init coord-2 --template ./coordinate.md --continues coord-1 --supersede
```

The successor holds the relation, `koto/links/continues/<pred>`, in its own
context; nothing is written into the predecessor's context. A copy
`koto session import` makes holds the same relation to its source. The
[CLI usage guide](cli-usage.md#continuing-a-session) has what the relation
records, and [Superseding a session](cli-usage.md#superseding-a-session) the
command and its refusals.

**What it keeps.** A session is kept while a later member has standing. Its
later members are its successors, theirs, and so on down the chain. A member
has standing while it holds a pin (readable or not), while it is alive
(running, or its log can't be read), or while `retention.keep` hasn't passed
since its own stop. Standing is judged from that member alone, never from its
hierarchy. So in a chain v1, v2, v3 where v3 runs, v1 and v2 are kept; once v3
stops and its own retention passes, the first removal that judges them removes
all three, and none before.

**One direction.** Later keeps earlier, never the reverse. A pin on the newest
member keeps every earlier one; a pin on the oldest keeps only the oldest, and
a running v1 keeps nothing later. The relation joins no hierarchy: every
hierarchy's members, keepers and release instant are what they'd be without
it, and a pin still keeps its own session only.

**Where it counts.** Every removal by rule honours it, at the moment it
judges: the terminal tick, with and without `--no-cleanup`; the parent sweep;
the same-name replace, which moves a kept predecessor aside with its session
id, so the relation still names it (one holding what an open question depends
on is refused instead; see [Open questions](#open-questions)); `koto workspace prune` in every form; and
`koto session prune` with `--all`, `--execution-dir`, `--older-than` and
`--apply --plan`, including the re-judgment an apply makes before it deletes.
`koto session cleanup` and `koto cancel --cleanup` remove anyway and report
what they passed over; a pin still refuses them, and so do a session an
open question depends on and one holding a person's verified answer, unless
cleanup is given `--force`.

**Reading the report.** A kept entry carries `kept_by_relation: true` and
`relation_keepers`, one object per keeper ordered by name:

```json
{"name": "v1", "rule": "r", "detail": "kept: continued by v3 (alive) via v2",
 "kept_by_relation": true,
 "relation_keepers": [{"keeper": "v3", "standing": "alive", "path": ["v2"]}]}
```

`standing` is `pin`, `alive` or `retention`, in that order of precedence. A
`retention` keeper carries `retention_passes_at`, its stop plus
`retention.keep`; a `pin` keeper carries its `pin` (`reason`, `set_by`,
`set_at`, `source`). `path` lists the members between the kept session and
the keeper, nearest first, and is empty when the keeper is the successor. The
text form is `kept: continued by <keeper> (<standing>)`, with
`via <path joined by ", ">` when the path isn't empty. `kept_by_pin` and `pin`
still describe the session's own pin only, and a hierarchy's `keepers` its own
members; a session kept for its own standing and by the relation carries both
reports. `koto session hierarchy` adds `predecessor` and `successors`.

**Failing toward keeping.** A relation that can't be judged keeps the session
it names and is reported in `relation_unreadable` with its `holder` and a
`reason`: `unparseable` (a body that doesn't parse), `too_large` (over 4 KiB),
`mismatch` (the recorded session id names no session, and a session with
another id took the name, such as a new run under a removed predecessor's
name), `cycle` (following the relations comes back to a session already
reached; every session on it is kept) or `unlistable` (a session whose
reserved area can't be read may name anything, so everything is kept).

**No authority.** The relation is not a dispatched-by link. No anchor,
authority or request leg is read to write it, and nothing that decides
authority (releasing a pin, an anchor's recorded authority, a request leg's
dispatch) reads it. Anyone who can write a session's context can hold a
predecessor in place this way until the relation's holder is removed; there is
no unlink verb.

Under the cloud backend the relation holds on every host sharing the bucket;
[the continues relation in the bucket](#the-continues-relation-in-the-bucket)
says how.

## Open questions

A session that raises a question (`koto decisions record --kind escalate`
with a typed recipient) needs to be there when the answer comes. So while the
question is open, the session is a keeper of its hierarchy, alive or not,
with no expiry. It stays until the question is closed, reversed or fenced.
Open means exactly what `koto decisions open` means: the question is in
effect and no entry that counts closes it. Which answers, settles and
withdrawals count, and which one is in effect, are the decision record's
rules (see "Which entries count" under
[decisions answer](cli-usage.md#decisions-answer)); retention adds none of its
own, so every read and every removal agree on it. A question its raiser
withdrew or settled holds nothing, and the raiser is removed at its terminal
tick like any session holding no question, with no `--force` needed.

**At its terminal tick** the session is kept with or without
`--no-cleanup`, and `koto next` says why:

```json
"retention": {"retained": true, "reason": "open_question",
              "open_questions": ["58eabc99-.../000000000001"]}
```

`open_questions` lists each open question's identity, the raising session's
id and the question's decision id. The check comes after a failure terminal
and a pin, and before the hierarchy. It reads and parses the session's own
decisions and scans the local store only when the session raised a question,
so a session with none pays for reading its own decisions and nothing more,
and under the cloud backend it asks the bucket nothing. A parent's sweep keeps a terminal child that raised an open
question the way it keeps a pinned one, and lists it in `kept_children` with
`"reason": "open_question"` and its `open_questions`.

**Answers and pass-ups join a hierarchy.** An answer
(`koto decisions answer`) or a pass-up (`koto decisions readdress`) is stored
in the session that recorded it, under `ctx/koto/aimed/<raiser id>/`. Each
one is an edge between that session and the raiser, matched by the raiser's
session id, never its name, so a new session that takes a removed raiser's
name joins nothing. A session kept by such an edge at its terminal tick
reads reason `hierarchy`. `koto session hierarchy` names the edge in
`joined_by` as `answer aimed at its question` or `pass-up aimed at its
question`, and a member holding an open question as a keeper with
`open_questions` (and `"alive": false` when it has stopped). Its reason
reads `kept: an open question is held in its hierarchy: <name> holds open
question <id>`. `koto session prune` keeps such a hierarchy under rule `h`
with that detail, and `koto workspace prune --root` follows the same verdict.

**A person's verified answer is kept until forced.** A person's answer
(`koto decisions answer --by person:<handle> --prompt ...`) is the precedent
a later settle cites with `--basis`, so the person isn't asked the same thing
twice. Removing the session that holds it would lose that precedent, and
removing the session that holds a replacing answer would make the answer it
replaced look current again. So a session holding a person's answer whose
`reading` is `verified` on this host (as `koto decisions show` prints it) is
a keeper of its hierarchy, alive or not, with no expiry, whether or not the
question is still open and whether or not its raiser still exists. At its
terminal tick it's kept with or without `--no-cleanup`:

```json
"retention": {"retained": true, "reason": "person_answer",
              "answered_questions": ["58eabc99-.../000000000001"]}
```

`answered_questions` lists the identities of the questions its person's
answers answered. `koto session prune`, `koto workspace prune --root` and a
parent's sweep keep it too, the sweep listing it in `kept_children` with
`"reason": "person_answer"`. Only a person's answer that reads `verified`
here gets this. A session's answer, and a person's answer that reads
`a remote session's answer` (a copy brought by a pull or an import), keep the
rule for answers below: held only while it's the answer in effect on an open
question whose raiser remains.

**A removed child's open items keep the session holding their copies.** When
a child records a question or need, koto puts a copy in the session
responsible for the child. While the child is in the store, its own record
keeps it and the copy keeps nothing. Once the child is removed, the copy is
the only record left of an item nobody has decided, so the session holding it
is a keeper of its hierarchy, alive or not, with no expiry. At its terminal
tick it's kept with or without `--no-cleanup`:

```json
"retention": {"retained": true, "reason": "orphaned_copy",
              "orphaned_copies": [{"identity": "58eabc99-.../000000000001",
                                   "kind": "question", "child": "B"}]}
```

`orphaned_copies` lists each item's identity, whether it's a `question` or a
`need`, and the removed child it came from. A copy that can't be read keeps
the session too, and is listed in `copies_unreadable` with the reason. The
check comes after a person's answer and before the hierarchy, and a session
holding no copies pays only for a look at an absent directory. `koto session
hierarchy` gives the keeper the same `orphaned_copies`, and its reason reads
`kept: a removed child's undecided item is held in its hierarchy: <name>
holds the only copy of open question <id> from removed child <child>`. `koto
session prune` and `koto workspace prune --root` keep the hierarchy under that
verdict. A parent's sweep keeps a finished child holding such a copy and lists
it in `kept_children` with `"reason": "orphaned_copy"`.

The copy stops keeping the session once its item is decided: taken over with
`koto decisions inherit <id> --in <session>`, closed with `koto decisions
dismiss <id> --in <session>`, or answered by a person in an accepted copy. An
inherit makes the item the session's own, so that session is then kept for its
own open item until that one is closed. No prune or age removes the copy.

**Who decides a removed child's item.** The session responsible for the child
does. `koto init <name> --replace-terminal` can leave that session without a
copy: the finished session that received it moves aside to `<name>_r<N>`, and
the new session under the name is now the responsible one. So once the child
is gone, another session holding an accepted copy may inherit or dismiss the
item too, as long as the responsible session holds no copy. When both hold
one, the responsible session decides, the other is refused with a message
naming it, and its inherit or dismissal releases the other's copy. koto reads
that decision where it was made and writes nothing into the moved session. So
if the session that decided is removed later, the item reads as open again in
the moved one, which may then settle it.

The responsible session may be on another machine. Under the cloud backend
koto reads it, and whether it holds a copy, from the bucket, and refuses when
that read fails. Its decision releases a copy only on its own machine, though.
A moved session on another machine stays, and is still refused, after the item
is decided there, until
[koto#1104](https://github.com/tsukumogami/koto/issues/1104) is fixed or the
responsible session is removed from its machine. After that removal the moved
session may settle the item itself.

When no responsible session can be reached, as when the bucket doesn't hold
it, a session holding a copy may settle the item. Two machines could then each
settle the same one. The other's copy stays open until it is settled there.

While the child exists, only the responsible session may act, and the child
has to have finished, or the caller has to pass `--owner-ended`. koto judges
whether it exists by its session id, not its name: a child renamed along with
its parent (`cp.w` to `cp_r1.w`) is still there, and a later session that took
a removed child's name isn't the child. Under the cloud backend a child this
host doesn't hold may be on another machine, so koto asks the bucket:

- The bucket doesn't hold it: the child is gone.
- The bucket holds it and its pushed log shows it finished or was cancelled:
  it is treated like a child that finished here.
- The bucket holds it and its log doesn't show that: refused as still
  running, unless `--owner-ended` is passed.
- The bucket, or the child's log in it, can't be read: refused, with or
  without `--owner-ended`, and nothing is written. A child that
  `koto session import` moved to another workspace is refused the same way,
  since koto doesn't follow it there. Once the copy left in its old workspace
  has been cleaned up, the bucket no longer holds it there, and the child
  reads as gone.

Two more cases are refused as unreadable, under any flag. One is a session on
this host whose name a rename could have given the child and whose header can't
be read, since it may be the child. The other is a bucket holding more than 64
sessions with such names: koto reads each one's header to find the child, and
stops at 64.

**A copy a session still owes keeps it too.** A copy is written to a spool on
this host, `fleet/owed-copies/`, before its record is committed, and removed
from it once the copy is in place. When the put fails, the copy stays there,
owed, and removing the session would lose its way to the parent. The same
places keep a session marked `.copies-unchecked`, the mark `koto session
ensure` leaves until it has checked that every copy of the session arrived.
A copy has arrived only once the session it was sent to accepts it. When that
session refuses one, koto warns on stderr and sets the same mark instead of
leaving the copy owed, so the child can go on recording. At the session's
terminal tick:

```json
"retention": {"retained": true, "reason": "owed_copy",
              "owed_copies": ["58eabc99-.../000000000001"],
              "ensure_command": "koto session ensure /work/repo"}
```

`owed_copies` lists the decisions whose copies are owed, and
`copies_unchecked` is `true` under the mark. Running `ensure_command` delivers
them, and the session is then judged like any other. If a copy is still
refused, the command exits 1 saying why and the mark stays. The field is absent
when the session records no directory, since `koto session ensure` finds
sessions by theirs. A session that also holds a removed child's item reads
`orphaned_copy` and carries both lists. `koto session hierarchy` gives the
keeper the same fields, and its reason reads `kept: an undelivered copy is
owed in its hierarchy: <name> owes its parent a copy of <id> (deliver with:
koto session ensure <path>)`. `koto session needed` judges the same two facts.

The terminal tick and a parent's sweep try each owed copy once more before
they judge the session, so one put that failed doesn't hold it. They don't
check a marked session's copies: only `koto session ensure` does. The prunes,
`koto session cleanup`, `koto cancel --cleanup` and `--replace-terminal` retry
nothing.

**A log that is missing a piece keeps its session.** A log can
[end in an unfinished line](cli-usage.md#a-log-that-ends-in-an-unfinished-line),
or have had one cut off that no `koto next` has shown yet. Such a session
stays until a `koto next` on it has shown what is missing. The check comes
after the ones above and after `--no-cleanup`. A terminal tick whose answer is
the first to show the piece still keeps the session, so it can be looked at:

```json
"retention": {"retained": true, "reason": "tail_cut"}
```

A parent's sweep lists such a child in `kept_children` with `"reason":
"tail_cut"`, `koto session prune` keeps it under rule `l`, `koto workspace
prune` lists it under `kept`, and `koto init --replace-terminal` moves it
aside. The removals that name a session, `koto session cleanup` and
`koto cancel --cleanup`, remove it all the same and say on stderr what its log
was missing. An anchor, its close session and a session imported elsewhere
aren't kept for this, since no `koto next` runs on them.

**Which children a session accepts copies from.** A session accepts a copy from
a child session it has a record of. An anchor leaves that record, the children
pointer `koto/dispatched/<prefix>/<child>`, under its dispatcher when it opens.
The pointer names one session id and is never rewritten, so it doesn't cover a
child redirected here because its own parent is gone, a child no anchor holds
(`koto init --dispatched-by`), or a child under an anchor that was removed and
opened again. For those, koto writes a delivery link before the copy:
`koto/child-links/<prefix>/<child>/<session id>`, one create-only object per
child session, under the session responsible for the child at that moment and
no other. A copy from a session id that neither names is listed as `unlinked`
by `koto decisions copies` and keeps nothing.

A link vouches for every copy from its session id, so copies refused before koto
wrote links are accepted once `koto session ensure` or the child's next record
links the child. That works only while the child still exists: nothing links a
child that is gone.

Links and copies move with a parent that `--replace-terminal` moves aside to
`<name>_r<N>`, and stay accepted there. Later copies go to the new session under
the old name, which gets links of its own. `koto session import` carries none of
the pointers, links or copies.

A koto older than delivery links doesn't read them. It lists a copy accepted
through one as `unlinked`, and keeps or removes the parent as if the link
weren't there. Where it has `koto session ensure`, that command counts a copy as
landed when the object is there, without asking whether the session accepts it,
so it can report success for a refused copy and clear the mark a newer koto set
for it.

**Prunes that take part of a hierarchy.** `koto workspace prune --root`,
`koto session prune --older-than` and `koto session prune --execution-dir`
can remove some members of a hierarchy and leave others. None of them
removes a session holding the answer in effect for a question, or a pass-up
that counts and that an open question's current addressee rests on, unless
the question's raiser
is removed in the same run. Such a session is kept and listed with a detail
naming the question. When the raiser and the holder both go in that run,
both are removed. A session holding a person's verified answer is kept by
every prune whatever else the run removes. Every prune, `koto session prune
--all` included, also keeps a superseded run that a later session of its run
counts an answer, pass-up or carry through, as `koto session cleanup`
refuses it (below), while the question's raiser and that later session both
stay. A run ended at a failure terminal, finished with `--no-cleanup` or
pinned is kept at its tick, so a successor can resume it and answer for it,
and its hierarchy is released from its own stop. The detail reads `kept: it
is continued by <later session>, which holds ...`.

**What isn't guarded.** When a finished parent's hierarchy is released, its
sweep of descendants keeps a child holding a person's verified answer, but
it still removes a child holding the answer in effect, or a pass-up, for a
question raised outside the parent's subtree, and that question then reads
open again. Nor do these check for questions: the rollback that removes
sessions koto has just created, the replacement of a batch child's skip
marker, by `retry_failed` or once its task can run after all, and the removal
of a migrated source. A failed child that `retry_failed` runs again isn't
removed: it goes back to its first state and keeps its questions.

**A running batch child.** When a task a running child waits on fails or is
skipped, the parent's next tick replaces the child with a skip marker. It
first makes the check `koto session cleanup` makes (below), against the
sessions on this host. A child that holds something, or whose decisions can't
be read, keeps running and nothing of it changes; the tasks behind it stay
blocked and the parent's gate keeps waiting. Its entry in
`scheduler.materialized_children` then has a `kept` object that names the
question and says what has to happen first. Every `koto next` of the parent
checks again and replaces the child once nothing holds it. A child holding a
person's verified answer stays until it finishes, so it has to be driven on.
So answering the question a child is kept for doesn't free it when the answer is
recorded in the child itself. `koto decisions answer --program` does that for a
question the child raised, and `--in <child>` for one it passed up. To free the
child, record the answer in another session, with `--in <that session>`.
A cancelled child that holds a person's answer can't be driven on: `koto next`
refuses it, the parent goes on counting it as running, and the batch doesn't
end. Either of these gets the work going again and leaves the answer in the
child:

- If the rest of the batch isn't needed, override the parent's gate, when its
  template allows that: `koto overrides record <parent> --gate <gate>
  --rationale "<why>"`. The parent then goes on past the gate, and the tasks
  behind the child don't run. Its other running children go on until they finish
  or are cancelled themselves. Without `--with-data`, and with no
  `override_default` for the gate in the template, the override reports
  `all_success: true` and `any_failed: false`, so a parent that routes on those
  goes on as if every task had succeeded. To give the real result, put the
  gate's `output` from `koto next <parent>` in a file, set `all_complete` to
  `true` in it, and add `--with-data @<file>`. Unchanged, the output still says
  the batch isn't complete, and a parent that waits for that stays where it is.
- If the rest is needed, cancel the parent and start a new one under another
  name with the same tasks. The new parent runs every task again, the finished
  ones too. Cancelling the old parent doesn't stop its other running children:
  they go on until they finish or are cancelled themselves.

`koto session cleanup <child> --force` is no way on: it loses the answer, and
the batch still doesn't end.

A child kept for an answer it gave to another session's question goes once that
question is reversed or the session that asked is removed; the answer itself
can't be reversed. The check looks at what the child itself holds: a child that
is a batch parent is replaced even when one of its own children holds a
question. A pin doesn't keep a running batch child.

**Removing one by hand.** `koto session cleanup <name>` refuses a session an
open question depends on: one that raised an open question, holds the answer
in effect for a question whose raiser is still in the store, or holds a
pass-up that counts and that the question's current addressee rests on. It
refuses a session holding a person's verified answer too, whether or not
that answer's question is open or its raiser is still in the store. And it
refuses a superseded run that a later session of its run counts through:
the later session holds the answer in effect for a question, or a pass-up
or carry an open question rests on, that counts only because it continues
the run, so removing the run would reopen the question or send it back to
an earlier addressee (koto#1101). Nothing is stopped,
written or removed; it exits 2 with code `holds_question`, a message naming
each question and what removing the session would lose, a `questions` list
of `{"question": "<identity>", "held": "raised" | "answer" | "pass_up" |
"person_answer" | "continued_answer" | "continued_pass_up"}`, and
`force_command`, the command that removes it anyway. A `continued_answer`
or `continued_pass_up` entry also carries `by`, the later session of the run
whose entry the hold rests on (the one that passed the question up, when the
answer in effect was written by the session it passed it to), and `raiser`.
The hold lifts by itself once the question's raiser is removed. Answering or passing the question again doesn't lift it, since what is written next counts through the same succession. For `continued_pass_up` the raiser withdrawing the question lifts it too, and the question then reads withdrawn; a question already answered can't be withdrawn. After `--force`, the question waits on the removed run again, the later sessions of the run are refused as not its addressee, and only its raiser can close it or pass it to a person.
A `person_answer` entry also carries `answer`, the answer's identity (the
holding session's id and the answer's decision id), and the message names
both the answer and the question it answered. A session holding the only copy
of a removed child's open item is refused with the same code; the error
carries `orphaned_copies` (and `copies_unreadable`), and the message says to
take each item over with `koto decisions inherit <identity> --in <session>` or
close it with `koto decisions dismiss <identity> --in <session>` first. So is a session that owes a copy or carries
`.copies-unchecked`: the error carries `owed_copies`, `copies_unchecked` and
`ensure_command`, and the message says to run that command first. A pin is
refused first, with code `pinned`, whatever the flags. `koto cancel <name> --cleanup`
is refused the same way before the cancel is written.

koto refuses when it can't tell, too. If the session's own decisions can't
be read, or a question one of its answers or pass-ups points at can't be read
in the raiser's session, cleanup and `cancel --cleanup` refuse without
`--force` with the same code, and the message names what couldn't be read.
Only these explicit removals, the same-name replace below and the replacement
of a running batch child (above) keep a session whose decisions they can't read.
The removals that go by rule (the terminal tick, `koto session prune` and
`koto workspace prune`) judge a session whose question file doesn't parse as
holding nothing, so they don't keep it for its questions.

```bash
koto session cleanup A --force
```

`--force` removes the session and adds `orphaned_questions`, the same
objects, beside `live_members`, with one warning on stderr per question. A
cleanup of a session that holds nothing prints what it printed before, with
or without `--force`; `orphaned_questions` appears only when a forced removal
orphaned something. Forcing out the only copy of a removed child's item adds
`orphaned_copies` instead, with a warning that no record of it is left.
Forcing out a session that owes a copy adds `owed_copies` and
`copies_unchecked`, with a warning that nothing was delivered. Holds are
matched by identity and read from the same judgment `koto decisions show`
prints, so these hold nothing:

- a withdrawn or settled question, and so its raiser;
- an answer that reads `counted` false, such as a session's answer from a
  session the question doesn't wait on;
- an answer that counts but doesn't govern. When a person's verified answer
  outranks a session's, the session holding the person's answer holds the
  question and the session holding the outranked answer is released;
- a session's answer, or a person's answer reading remote here, whose raiser
  is gone;
- a pass-up that reads `counted` false, which no open question rests on;
- a pass-up of a question since closed.

So once a question is closed, removing its raiser and then a session that
answered it needs no `--force` at all. A session holding a person's verified
answer always needs it.

**Replacing one under the same name.** `koto init <name> --replace-terminal`
doesn't move such a session aside the way it moves other kept predecessors.
When the finished predecessor raised an open question, holds the answer in
effect for one, holds a pass-up an open question rests on, holds a person's
verified answer, holds the only copy of a removed child's open item or still
owes a copy, or when its decisions can't be read, the replace exits 2 with code `holds_question`,
the same lists and the same `force_command` as cleanup, and
leaves the predecessor where it is. To replace it anyway, remove it first:

```bash
koto session cleanup <name> --force
koto init <name> --template <path> --replace-terminal
```

What a forced removal leaves is what the reads then show. Removing the
answer in effect hands the question to the next entry that counts, and when
none does the question reopens and the raiser's next terminal tick keeps it
for `open_question` again. Removing a pass-up returns the question to the
addressee it had before it. Removing the raiser drops the question from every
open read, while the answers and pass-ups aimed at it still list in their own
sessions.

**Under the cloud backend** the refusal works out which questions a session
holds from the local store only. Copies are the exception: the cloud backend
writes them to the bucket, so a removal asks the bucket for them, and looks up
each child this host doesn't hold once, at the workspace prefix its copy
records. A child found there is still present, so its copy keeps nothing; a
lookup that fails keeps the session. The pin check cleanup runs first is unchanged and
consults the bucket as cleanup always has. A host
that has the answering session locally but not the asker sees no hold: as far
as its store knows, the answer's raiser is gone, so the answer holds nothing.
`koto session cleanup` there deletes the local copy and the bucket copy as it
always has. Run the removal on a host that has both sessions if the answer
should be protected. A person's answer reads `verified` only on the host that
verified it, so only that host keeps its session for `person_answer`; on
another host it reads remote, holds as a session's answer does, and a cleanup
there deletes the bucket copy along with the local one.

**How much this keeps.** Plan for growth. Every question a session answers
joins its asker and its answerer, so both are kept at their terminal ticks as one
hierarchy, reason `hierarchy`, until `koto session prune` runs after the
retention period (`retention.keep`, 7 days by default) has passed since the
last of them stopped. A question addressed to a person keeps its session
until that person answers it, its raiser withdraws or settles it, someone
reverses it or forces the session out; nothing
expires it. A host where many questions are answered by sessions keeps every
one of those pairs until a prune, so schedule one:

```bash
koto session prune --apply --all
```

The session holding the answer in effect needs `--force` to be removed by
hand for as long as its asker is in the store. A prune after the retention period, which
removes the asker and the answerer together, is the unforced way out; so is
removing the asker first and the answerer after.

A person's verified answer has no unforced way out. A host accumulates the
session of every person's answer it has verified, with its hierarchy, until
each one is forced out; no prune removes them however old they are, and the
asker stays with its answerer while the two are joined. On a host where a
person answers many questions, that count only grows.

To list them, run `koto session prune` with no `--apply`. The preview
removes nothing and prints each one as kept under rule `h`, with a `detail`
of `kept: a verified person answer is held in its hierarchy: <name> holds a
verified person answer to question <id>` (`questions` and a comma-separated
list when it answered more than one; when something else in the hierarchy
keeps it too, the clause follows the others as `; and a verified person
answer is held in it: ...`). `koto session hierarchy <name>` prints the same
reason for one session.

When a precedent is no longer wanted, remove the session that holds it:

```bash
koto session cleanup <name> --force
```

The output lists the answer's question in `orphaned_questions` with
`held: "person_answer"` and the `answer`. What it leaves follows the reads:
if the removed answer was the only one closing the question and its asker is
still in the store, the question reopens and the asker is kept for
`open_question` again, so remove the asker first when both should go. An
asker whose question is closed goes with a plain `koto session cleanup`.

**The asker is woken.** A recorded answer rings the raiser's wake file
(`wakes/<raiser>` under the koto home), and the newest session continuing it
when it was superseded, before `koto decisions answer` returns, so a harness
running `koto request watch --session <raiser>` knows to tick. The wake is one
opaque line with nothing of the question or the answer in it; the raiser's
next `koto next` reads the answer from the store and reports it in its
`questions` array. A refused answer rings nothing; a question raised, passed up or carried to a session or anchor rings its new addressee instead. A ring
that fails is one warning on stderr, never a failed answer. The
[CLI usage guide](cli-usage.md#leg-wakes-and-request-watch) covers the wake
file and the watch.

## Coordinator sessions and the retired name rule

A session's name keeps nothing. Earlier releases' `koto session prune` kept
every session whose name starts with `coordinate-` (its rule `f`), however
long ago it finished. That rule is gone. A coordinator's finished session is
now judged like any other: it stays while it is pinned, while its hierarchy is
kept, or while a later session that continues it has standing, and the entry
names that successor (`kept: continued by <successor> (<standing>)`). Once
nothing keeps it, the next prune removes it, on the local and the cloud
backend alike. `koto workspace prune` never had the name rule, so it doesn't
change.

To keep a coordinator's session past the upgrade, give it a keeper before you
upgrade: pin it with `koto session pin <name> --reason <why>`. After upgrading, run
`koto session prune` without `--apply` first: it removes nothing and lists
what the next `--apply` would remove and what it keeps, with the keeper of
each.

## Under the cloud backend

The bucket decides. A pin is its own object,
`<prefix>/<name>/ctx/koto/links/pin`, and every removal on every host lists the
session's objects just before it deletes: a pin object keeps the session
whatever that host's local copy holds, including a host that never pulled the
session. Pin and unpin write only their own objects, so a host holding a stale
copy, or none, can pin or unpin a session another host owns without replacing
anything. A write the bucket doesn't confirm exits 3 and leaves no pin
anywhere; run it again.

Nothing orders two hosts. A pin that host B writes after host A's removal has
listed the session's objects, and before A deletes them, goes with the
session: A's delete takes the whole prefix, the new pin object included. The
window is the time between that listing and the delete.

A local copy of the pin or release record is a file the sync doesn't track: no
manifest entry, nothing pushed. A host whose local pin was released on another
host sees the release in the bucket and treats its file as released. A session
pinned under the local backend has its pin uploaded as its own object at its
first cloud push. When the bucket can't be checked, a removal keeps the session
and reports `bucket_unchecked` with `unreachable` or `unparseable`;
`koto session cleanup` and `koto cancel --cleanup` exit 3.

Every removal deletes the bucket's copy before this host's. A copy that still
owes the bucket a required object (a state log, template, context key or
version record it couldn't push) is the only whole copy, so it isn't removed:
`koto session cleanup` and `koto session prune` refuse it with
`removal_unconfirmed`, `reason: owed`, exit 3, and nothing is deleted. Run
`koto session flush <name>`, then the removal again. A delete or listing the
bucket doesn't confirm keeps this host's copy the same way, with `reason`
`delete_failed` or `listing_failed`, and a bucket copy whose header can't be
read to confirm it is this session keeps both with `copy_unreadable`. A last tick that fails to remove its
session keeps it and reports `"retention": {"retained": true, "reason":
"removal_unconfirmed"}`, exiting 0. The
[error code reference](../reference/error-codes.md#removal_unconfirmed-and-session_lookup_failed)
has the fields.

`koto session import` carries a pin and its release record to the moved copy,
an unreadable pin included. An anchor's recorded authority never travels. The
migrated source's pin is inert, since the moved copy holds it: no removal keeps
the source for it, so `koto session cleanup` in the old workspace removes the
source, and `koto session prune --migrated-from` does once the copy no longer
keeps it, and `koto session unpin` refuses it. A source an older release imported may have
lost its pin on the way; check that the moved copy is pinned before removing
the source.

### Import keeps its source

`koto session import` doesn't retire the session it copies. The source stays
as a read-only predecessor of the copy, held by the continues relation:

- Before the copy is pushed, the import writes `koto/links/continues/<source>`
  in the copy, recording the source's name, session id, workspace path and
  bucket prefix plus the copy's own session id, and a back-reference beside the
  source. The migration marker comes after the push, so a failed push leaves no
  marker. A relation the source itself held, naming its own predecessor, isn't
  carried into the copy.
- Running the same import again on a copy built without a relation adds it and
  exits 0. On a copy whose relation names another session it exits 2 with
  `relation_conflict` and leaves the copy unchanged.
- In its own workspace the source refuses every command that would change it
  with `session_migrated` (exit 2), naming the copy and its workspace: `koto next`,
  `koto context add` and `remove`, `rewind`, `cancel`, `decisions record`,
  `overrides record`, `session link`, `resolve`, `update`, `pin` and
  `unpin`. `koto status`, `koto context get`, `exists` and `list`,
  `koto decisions list` and `koto overrides list` still exit 0, in their
  `--workspace` forms too, and answer from the source's last pushed bucket
  copy. A read changes nothing: the source's objects, the marker and the copy
  stay byte-identical, and no read record is written.
- `koto session prune --migrated-from <workspace>` removes the marker and the
  source only once the relation lets go. While the copy or a later member is
  alive, pinned or within retention, they are kept with reason `relation` and
  `relation_keepers`; once none is, `--apply` removes them (reason
  `released`). A target that's absent, replaced, unverified or unknown keeps the
  marker as before.
- `session.cloud.marker_retain_days` is still accepted but no longer decides
  removal. A run where a config file sets it lists it under `ignored` in its
  JSON and prints `ignored: marker_retain_days no longer decides removal` on
  stderr.

A source an earlier release imported has no relation on its copy, but its
marker names the copy, so it is kept while the copy runs. So is a source pruned
from a second host that never pulled the copy.

### The continues relation in the bucket

A successor's relation lives under its own prefix, and nothing in the bucket
indexes a relation by the session it names. So a successor also writes one
small object beside its predecessor, a back-reference:

```
<predecessor prefix>/<predecessor>/ctx/koto/continued-by/<successor prefix>/<successor>
```

Its body is `{"v":1,"holder_session_id":"<id>"}` and nothing else: no
workspace path is copied into another workspace's prefix. It is written by a
direct PUT, never through the context store, so no manifest names it and no
push deletes it. The listing every removal already makes of a session's
`ctx/koto/` for its pin finds every successor, under any prefix.

**Writing it.** `--continues` under the cloud backend looks the predecessor
up (this host's copy when it is in the successor's own workspace, else the
bucket), PUTs the
back-reference, writes the relation and pushes it strictly. A predecessor the
bucket doesn't hold exits 2; a bucket that can't be listed, a PUT it doesn't
confirm, or a push that fails exits 3, and what was written is taken back, so
running the command again works. A successor in another workspace writes its
back-reference under the predecessor's prefix, which needs write access
there. A relation recorded under the local backend (or by an earlier build)
owes its back-reference: the next cloud command on the session writes it, and
until it does, the relation stays out of every push. A session directory's
`.continues-pointer` file, which the sync doesn't track, records the
back-reference the bucket confirmed. A session renamed by a same-name replace
or a batch rewind writes its back-reference under the new name before it
moves, and takes the old one back after. Changing a session's directory
(`koto session update --execution-dir`) moves nothing in the bucket: a
successor keeps its relation and its back-reference where they were, and a
predecessor keeps the back-references beside its prefix, where every removal
reads them.

**What a removal reads.** Before any removal by rule deletes a session from
the bucket, and only when nothing local keeps it, it walks the
back-references beside the session. For each one it lists the holder's
`ctx/koto/` and reads the holder's relation; only a relation that names the
session by its session id makes the holder a later member. It then reads that
member's standing from the bucket: its pin object when one is listed, else
its state file, judged against its compiled template (from this host's cache
by hash, or one read of the member's `template.json` per hash per run, which
must hash to what the member's header records). It follows each member's own
back-references the same way. A later member under another workspace's
prefix counts, and so does a migration marker's verified target. A second
host that never pulled the later members keeps the same sessions and names
the same keepers as the host holding them. The check right before each delete
lists the session again and walks only the back-references the judgment
didn't see.

A back-reference is a hint, never a verdict. One whose holder holds no
relation naming the session (left by a rollback whose DELETE failed, say) is
stale and ignored. One whose holder's relation names the session's name with
another session id is a `mismatch` and keeps. A key that doesn't have exactly
the expected parts, a relation that doesn't parse or check out, and anything
over its size limit keep the session too, reported in `relation_unreadable`.
Names read from the bucket are shown sanitized, and one that isn't a valid
session name is shown as a placeholder.

**What it costs.** A session kept for its own standing, or by a local
hierarchy or relation, costs no request for the relation. A session about to
be deleted costs at most 2 requests when nothing names it (one when the pin
guard's listing is shared), plus at most 3 for each later member reached,
whatever the number of sessions in the bucket. Every back-reference examined,
valid or not, stale or not, draws from that allowance (2 for the session,
3 more for each member reached, a template read counted inside). A
`continued-by/` area holding more than 64 back-references isn't walked, and
a walk stops at 16 members or 50 requests.

**When it can't check.** A listing or read that fails for any reason other
than an absent key, a permission error included, keeps the session, and so
does running out of the allowance. The entry reports `bucket_unchecked` with
the `error` (`unreachable`, `unparseable`, `budget` or `too_many_pointers`)
and the `sessions` it couldn't check, each with its own error; the text line
is `kept: bucket not checked for what continues it: <name> (<error>)`. A later
run with the bucket reachable, or with room, clears it. `koto session cleanup`
and `koto cancel --cleanup` still remove a session whatever its
back-references say, a flood of them included; a pin still refuses them, as
does a held question without `--force`, and a bucket that can't be listed
for the pin still makes them exit 3.

**How long back-references stay.** A back-reference outlives its
predecessor: removing the predecessor leaves the back-references beside it,
so a new session that later takes the name reads as a `mismatch` on every
host. Each goes when its holder is removed: the holder takes back the one it
wrote, built from its own workspace, its own name and the predecessor its own
relation names, never from anything read from the bucket. Nothing deletes a
back-reference it can't attribute; a flood written by hand is removed with
the bucket's own tools. A same-name replace that moves a predecessor aside
carries the valid back-references beside it to `<name>_r<N>`, at most 64,
reports anything it didn't carry, and never deletes an invalid one.

**Permissions.** Writing a back-reference needs PUT and DELETE on
`ctx/koto/continued-by/` keys in the predecessor's prefix; without write
access the verb exits 3 and writes nothing. A removal's walk needs LIST of
`<prefix>/<session>/` and its `ctx/koto/`, and GET of relations, pins, state
files and `template.json`, on the predecessor's, the other successors' and a
session's `origin.store.prefix` prefixes.

### What a replace leaves behind

A session `koto session replace` sealed is never removed whole. Prune and
cleanup cut it to its tombstone, the sealed log and
`ctx/koto/packs/replaced`, so the name's history and the seal that points at
its successor still read. Under the cloud backend each place a live session
took in through a replace is judged on its own cut, not on the live
session's standing: once the cut is older than `retention.keep`, the next
`koto session prune --apply` that considers the live session cuts that place
to its tombstone, even while the live session is running, pinned or inside
its own retention. A long-lived successor would otherwise keep every older
place's files for as long as it lives. A place prune can't vouch for, one at
a prefix no replace would choose or whose log is another session's, is
reported and left.

The attempts a replace writes beside its source go by one rule. An attempt
is removed when its cut is behind the source's last event, so it can never
seal, or when its own run released its successor. It is never removed for
its age, or because the source's log changed in some other way. A removal
of the source itself (`koto session cleanup`) also removes every attempt on
it that hasn't sealed, since none can seal once the log is gone. Either side
of a replace that sealed and hasn't released its successor is kept
untouched by both verbs.

## Which releases honour pins

The first release that honours pins in full is the first release after koto
v0.24.0, the one this guide ships with. Every host sharing a bucket needs it.

koto v0.24.0 has pins on the local backend only, with `koto session pin`,
`koto session unpin` and `koto session list --pinned` hidden from `--help`.
Its removals keep a pinned session in a local store, but under the cloud
backend it refuses to pin and its removals read only their own host's copy,
so it doesn't keep a session that is pinned in the bucket.

koto v0.23.0 reads a pin it doesn't know as a malformed link, which keeps the
session's hierarchy, so its `koto session prune`, `koto workspace prune`,
terminal tick and same-name replace keep a pinned session in a local store. It
doesn't honour pins in `koto session cleanup`, `koto cancel --cleanup` or
`koto session import`: older releases' explicit removals delete a pinned
session, and their import drops the pin. Under the cloud backend, a pin is an
object older releases never read, so they don't keep a pinned session there at
all. Releases before v0.23.0 ignore pins entirely.

The first release that honours the relation `koto session import` leaves is the
one this guide ships with. Older releases fall short in three ways: their local
prunes over-keep a chain; under the cloud backend they can delete a predecessor
whose successor they never pulled; and their import still retires its source.

## Who writes into a session

Pin and unpin are one named exception to the rule that a koto command writes
only into the session it opens, ticks, links or imports: they write the pin and
the release record into the named session, which may belong to another agent
session or host. They write only those two records, with no event in the
session's log and no clock moved. A successor under the cloud backend is
another: it writes its back-reference beside its predecessor, which may sit in
another workspace's prefix, and takes it back when it is removed or renamed.
`koto session import` is a third: it writes the copy's relation and a
back-reference beside the source, which may sit in another workspace's prefix,
and the migration marker after the push.
These are tracked with koto's other cross-session writers in
[koto#445](https://github.com/tsukumogami/koto/issues/445).

A read is never one. Outside a session's own tick, `koto status`,
`koto context get`, `koto context exists` and `koto context list` leave the
session's state log, its context key files and, under the cloud backend, its
bucket objects byte-identical, so reading a finished session to decide
whether to keep it doesn't change it. Such a read is logged in the reader's
anchor when `KOTO_ANCHOR` names another agent session's anchor, and in this
host's read spool otherwise, including when the anchor is the session's own.
A read a gate script makes of its own session goes to the spool too, unless the
session's log has been quiet for two minutes: then it is logged there, so the
session stays active. It is logged there too when the session is kept in a
bucket and the script's settings name no bucket or another one. When a
transition's assigned value never reached the store, a read answers it from
the session's log without storing it; the session's own next `koto next`
stores it.

The continues relation's writers carry risks this release accepts:

- Anyone who can write a relation or a back-reference can hold a session in
  place until it is removed by hand, and there is no unlink verb. Where
  `retention.keep` serves data minimization, bucket policy should limit who
  can write `ctx/koto/` under each workspace prefix.
- Anyone who can write a successor's own objects (its relation, state or pin)
  can make it look released and so let its predecessor go, as with pins today.
- A back-reference another host writes between a removal's final listing and
  its delete isn't seen, the same window the pin guard accepts.
- Back-references left after their predecessor is gone carry their holders'
  names and session ids in that prefix until each holder is removed.
