# koto Error Handling

This file covers exit codes, error shapes, and how to respond to each category of error.

---

## Exit codes

| Code | Meaning | Agent response |
|---|---|---|
| 0 | Success | Parse and act on the JSON output |
| 1 | Transient — retry when the condition resolves | Wait, then retry; or report to user if externally blocked |
| 2 | Caller error — the agent must change behavior | Fix the request; do not retry without changing input |
| 3 | Infrastructure error — corrupted or misconfigured, or the session bucket couldn't be read or didn't confirm a write | Report to user; do not retry automatically. `session_lookup_failed` and `removal_unconfirmed` are the ones to run again once the bucket answers (after `koto session flush <name>` for a removal refused with `reason: owed`); `push_owed` is settled with `koto session flush <name>`, then `koto next <name>` with no evidence (see [push_owed and session_conflict](#push_owed-and-session_conflict)) |

Some subcommands also return sysexits values (64, 65, 66, 75) — see the `NextErrorCode` table below. The `koto request` group never does: it uses 0, 1, 2, and 3 and nothing else, so a wrapper can treat any status above 3 from a request command as coming from somewhere other than koto.

---

## Two distinct error shapes

koto uses different JSON shapes depending on which command failed.

### Shape 1: structured, nested (`koto next` and `koto request`)

`koto next` writes structured error JSON to **stdout** when a domain error occurs. The whole `koto request` group uses the same shape, on stdout, for every rejection:

```json
{
  "error": {
    "code": "invalid_submission",
    "message": "evidence failed validation",
    "details": [
      {"field": "status", "reason": "value 'unknown' is not in allowed values"}
    ]
  }
}
```

Fields:
- `error.code` — snake_case error code string (see table below)
- `error.message` — human-readable explanation
- `error.details` — array of per-field errors; always present but may be empty `[]`. On
  `koto next` it is populated only for `invalid_submission`; on `koto request` it names
  the flag or the bound whenever the rejection is tied to one.

Batch-scoped ticks add a typed `error.batch` sibling to this shape (see below). `koto request` envelopes carry no `command` field — the code identifies the condition, so there's nothing to string-match.

### Shape 2: the remaining subcommands (flat)

Every command other than `koto next` and `koto request` writes a flat error JSON to **stderr** on failure:

```json
{"error": "workflow 'my-workflow' already exists", "command": "init"}
```

Fields:
- `error` — human-readable error string
- `command` — the subcommand name that failed

`koto init` adds a machine-readable `code` when it refuses a `--var` (exit 2, no session created), so branch on the code rather than the message:

- `invalid_var` — the value fails the variable's declared `values:` or `pattern:`, or the character allowlist. Carries `var`, `value`, and `constraint` (`values:[a,b]`, `pattern:<re>`, or `allowlist`). Pass a value the constraint accepts; don't retry the same one.
- `duplicate_var` — the same key was passed twice. Carries `var`.
- `unknown_var` — the template doesn't declare the key. Carries `var`.

`koto init --replace-terminal` adds three codes of its own when it can't replace a finished session:

- `holds_question` (exit 2) — the finished session raised an open question, holds the answer in effect for one, holds a pass-up an open question rests on, holds a person's answer that reads `verified` on this host (`held: "person_answer"`), is a superseded run a later session of its run counts an answer or pass-up through (`held: "continued_answer"` or `"continued_pass_up"`, with `by` naming the run member whose entry the hold rests on; answering or passing the question again doesn't lift it, removing the raiser does, and for a pass-up so does the raiser withdrawing the question), holds the only copy of a removed child's open item (`orphaned_copies`), owes its parent a copy (`owed_copies`, or `copies_unchecked`), or has decisions or copies koto couldn't read. Carries `questions` and `force_command`, as `koto session cleanup` does. Nothing moved or changed. For `orphaned_copies`, take each item over with `koto decisions inherit <identity> --in <name>` or close it with `koto decisions dismiss <identity> --in <name>` rather than forcing. For `owed_copies` or `copies_unchecked`, run the `ensure_command` the error gives and try again. Run `koto session cleanup <name> --force` and init again only when orphaning the question or item, or discarding the person's answer as precedent, is intended.

- `replace_held_live` (exit 2) — the finished session is still kept by the retention rule, so it would be moved aside, but a session under it is still running, waits to promote its result to a request leg, or can't be read. Carries `live`, naming them. Nothing changed; finish or cancel those first.
- `replace_failed` (exit 1) — removing or moving aside the finished session failed partway. koto undid the move, so nothing was replaced; when even the undo failed, `stranded` lists the renames left in place, which stay readable under their new names.

`koto init --attach-live` refuses a running session it can't confirm as the caller's with `origin_mismatch` (exit 2). Nothing changes, and the way forward never takes the session away from the run that owns it:

- The session was started in another worktree or session store. `recorded` names where it was started and `requested` where this invocation runs. Use another session name, or run the command from the directory the message names, where the session belongs. When only the store differs, run it against the session store the session was started in.
- The session has no origin record, because a koto release older than the record started it. Finish it with the koto version that started it, or use another session name.

---

## NextErrorCode table

All `koto next` error codes, their exit codes, and what to do:

| `error.code` | Exit | Retryable | Meaning | Agent action |
|---|---|---|---|---|
| `gate_blocked` | 1 | Yes | One or more gates failed; state has no `accepts` block. Also returned by `koto next --to` when the edge to the target depends on an `overridable: false` gate whose result doesn't satisfy that edge; nothing was recorded | Wait for the external condition to change, then retry. For a refused `--to`, satisfy the named gate or pick another target; don't try to force it |
| `integration_unavailable` | 1 | Yes | Integration runner is not configured | Report to user; cannot be resolved by the agent alone |
| `concurrent_access` | 1 | Yes | Another koto command (a move or an import of the session) held the session's `tick.lock` for the whole of the tick's 30-second wait. Nothing was written. Two `koto next` calls on one session share the lock and don't refuse each other | Wait briefly, then retry |
| `invalid_submission` | 2 | No | Evidence failed schema validation | Check `error.details` for per-field reasons; fix the `--with-data` payload |
| `precondition_failed` | 2 | No | Caller violated a precondition, or the session's recorded execution directory, its environment, or a variable's value in a gate's or action's command points inside a folder koto keeps session data or compiled templates in, or the parent or a registered child its log names isn't a session name | Read the error message; the workflow state must change before retrying. For the recorded directory, run the `koto session update <name> --execution-dir <dir>` the message gives only if you chose that folder, and otherwise start a new session; for the environment or a variable, nothing ran: start a new session, and give it a file outside those folders if you passed one with `--var` |
| `terminal_state` | 2 | No | Workflow is already in a terminal state (done or cancelled) | Stop; start a new workflow if needed |
| `workflow_not_initialized` | 2 | No | Named workflow does not exist | Run `koto init` first, or check the workflow name |
| `execution_anchor_mismatch` | 2 | No | The tick ran from a directory that is neither the session's execution anchor nor beneath it. The message names the bound directory | `cd` to that directory (or a subdirectory of it) and re-run. Nothing ran on the refused tick |
| `template_error` | 3 | No | Template parse failure, hash mismatch, cycle detected, or a compiled template recorded at a path that is neither in the template cache nor the session's own copy | Report to user; this requires human intervention |
| `persistence_error` | 3 | No | State file I/O failure or corruption | Report to user; this is an infrastructure problem |
| `execution_anchor_unresolvable` | 3 | No | The session's recorded execution anchor names nothing on this machine — the checkout was deleted, or the session moved machines | If the checkout was deleted, restore it at the path the message names. If the session belongs on this machine now, it has to come over by `koto session import` from its source workspace, not by changing the directory of the copy here; see the cloud sync guide's "Moving a session to another host". Otherwise escalate |
| `capture_unset` | 3 | No | A state reads a `capture_stdout_as` name that no state delivered on this run — in its instruction text, in its `default_action`'s `command` or `working_dir`, or in any field of one of its gates. The message names which, the gate where one is involved, the value, and the state that produces it. Nothing is spawned, read or compiled on either path | A template routing problem: the run never entered the producing state. Report it; re-ticking won't help |
| `import_source_running`, `import_source_unpushed`, `import_source_has_children` | 2 | No | A same-host `koto session import` (no `--as`, run on the host that created the session) found the source still held by another process (a `koto next` on it in flight, which holds its `tick.lock`, counts), ahead of the bucket, or with a local child. `import_source_unpushed` also refuses from any host while a `koto next` on the source stopped before pushing what its commands wrote, or a write window on it isn't closed yet (the bucket holds the source's `batch-open.json`). Nothing was written | Stop the source, run `koto session resolve <name> --keep local` in its workspace, or deal with the child, as the code says. For a stopped `koto next`, run any koto command on the session in the source workspace on its host, such as `koto status <name>`, which pushes the writes. Then run the same import again. See `command-reference.md`, "koto session import" |
| `relation_conflict` | 2 | No | A re-run of `koto session import` found the copy already holds a continues relation naming a different session. The copy is unchanged | Continue the existing copy, or import under another name with `--as`. A copy built without a relation isn't a conflict: the re-run adds the relation and exits 0 |
| `session_migrated` | 2 | No | Under the cloud backend, the session was imported into another workspace with `koto session import`, and this copy carries the marker the import left. The commands that would change it refuse; reads still exit 0. The message names the session and workspace it went to | Continue the session where the message says; don't advance this copy. See [session_migrated](#session_migrated) |
| `session_superseded` | 2 | No | The session was superseded with `koto init <succ> --continues <it> --supersede`: its log holds the fence, and koto writes nothing more to it. The message names the newest session in the chain; the body carries `superseded_by`, `superseded_by_session_id`, `newest` and `actor` | Continue in the session the message names. Reads of this session still work. See [session_superseded](#session_superseded) |
| `session_replaced` | 2 | No | `koto init --supersede` named a predecessor an older koto closed as replaced by another run (its log holds a fence marked `replaced`), or `koto init --replace-terminal` named such a session. Nothing was written. The body carries `replaced_by` and `newest` (and `actor` on a supersede), plus `replaced_by_session_id` when the fence records the successor's id | Continue in the session `newest` names. See [session_superseded](#session_superseded) |
| `session_unlocated` | 2 | No | Under the cloud backend, koto can't tell which bucket copy is the named session's own: no copy on this host and none under this directory's prefix, but one under another directory's (`no_local_copy`; a session the bucket holds nowhere reads as absent, and on a bucket carrying `koto-names/_complete` so does a session only older koto releases have touched, until the next `koto session index audit` revokes that declaration), a recorded copy that is missing or another session's (`recorded_copy_mismatch`), a home pointer under this directory's prefix naming a copy that is missing or another session's (`pointer_mismatch`), or a session with no recorded prefix, named from outside its own directory, whose two candidate prefixes don't give one copy carrying its `session_id` (`no_candidate_copy`, `ambiguous_copies`, `candidate_copy_mismatch`, `candidate_unreadable`). A session that records its prefix, and one located by its candidates, is read and written there from any directory | Act on the `reason`; for the four candidate reasons, run from the directory the message names. See [session_unlocated](#session_unlocated) |
| `session_lookup_failed` | 3 | Yes, once the bucket answers | Under the cloud backend, a command named a session with no copy on this host, or `koto init` or `koto session start` was about to create one, and koto couldn't finish asking the bucket whether it holds it: the bucket couldn't be reached, a listing still failed after its retries, or the lookup's 6-second deadline passed with prefixes left unasked. The name may be in use, so this is never the not-found reply | Don't treat the name as absent and don't create a session under it on the strength of this reply. Run the command again once the bucket answers; report to the user if it keeps failing. See [session_lookup_failed](#session_lookup_failed) |
| `removal_unconfirmed` | 3 | Yes, once the bucket answers | Under the cloud backend, `koto session cleanup` or `koto session prune` couldn't confirm the session's removal from the bucket, so this host's copy is kept (`applied: false`). `reason` is `owed`, `delete_failed`, `listing_failed` or `copy_unreadable`. See [removal_unconfirmed](#removal_unconfirmed) | With `reason: owed`, run `koto session flush <name>`, then the removal again. Otherwise run the removal again once the bucket answers |
| `cloud_bucket_unset` | 3 | No | The cloud backend is selected but no bucket is set; the command refused before any request and changed nothing. This one is a top-level object (`{"code":"cloud_bucket_unset",...}`), not the `error` envelope (`applied: false`, `setting: session.cloud.bucket`) | Report to the user: set `session.cloud.bucket` or `KOTO_SESSION_CLOUD_BUCKET`, or select the local backend. Running it again without that changes nothing |
| `store_mismatch` | 3 | No | The command would change a cloud session, but this process resolved another store: the local backend (cloud settings unset, a project file selecting `local`, or `KOTO_HOME`) or a cloud backend on another bucket. Refused before any write or request; a top-level object (`{"code":"store_mismatch",...}`) with `applied: false`, `session`, `recorded` and `resolved`. A session whose header records the local store, or no store, is never refused. Reads still work, and `koto status` adds `store: {"local_only": true, "recorded", "resolved"}` | Report to the user: the session needs the backend settings it was created with. Running it again without them changes nothing |
| `version_floor_unmet` | 3 | No | The cloud bucket has a minimum koto version (`koto-floor.v1.<X.Y.Z>` keys) and this koto is older. Refused before any write: a top-level object with `running`, `floor`, `bucket` and `upgrade` (the install command). `applied: true` instead means the floor rose while the command ran: this host kept its writes and the bucket got none. Reads still work | Report to the user that koto needs upgrading, with the `upgrade` command. Running it again with the same koto meets the same refusal |
| `version_floor_unreadable` | 3 | No | The bucket holds a key under `koto-floor.` this koto can't read, so it writes nothing there (`key`, `bucket`) | Report to the user; a newer koto may read the key, or the bucket's operator removes it |
| `version_floor_denied` | 3 | No | The bucket refused these credentials the listing of `koto-floor.`, so koto can't tell whether it may write and writes nothing there (`bucket`) | Report to the user: the credentials need ListBucket on `koto-floor.` and GetObject on its keys |
| `push_owed` | 3 | For `unreachable`/`credentials_rejected`, after `koto session flush`; never for `refused` | Under the cloud backend, the bucket didn't confirm a write (`reason`: `unreachable`, `credentials_rejected` or `refused`). A top-level object, not the `error` envelope. See [push_owed and session_conflict](#push_owed-and-session_conflict) | Don't resubmit the evidence when `applied` is true. Run `push_command`, then `koto next <name>` with no evidence. For `refused`, `push_command` is null and a flush can't help: leave the session and start a new one |
| `session_conflict` | 3 | No | Under the cloud backend, this host's copy can't be pushed over the bucket's: the two logs diverged, or the bucket's version record has moved past the one this host last synced. This host's copy stays here. A top-level object | Escalate: `resolve_command` (`koto session resolve <name> --keep local` or `--keep remote`) decides which history stays |
| `session conflict` | non-zero | No | Under the cloud backend, this host's state log and the bucket's copy each hold an event the other lacks, so a pull or a push refused instead of overwriting either. The message gives both sides' event counts, byte lengths and last seqs. A refused push leaves the write in this host's log | Escalate: someone decides which history to keep with `koto session resolve <name> --keep local` or `--keep remote`. Don't resolve it yourself unless you were told to |
| `background_run_in_flight` | 2 | Yes, once the run ends | `koto session update --execution-dir`, `koto session import` or a relocation found a `background: true` run of the session still in flight on this machine; changing its directory or moving it would leave the run behind. Nothing was written | Keep ticking the session until the run's result is delivered, or `koto cancel` it if the run should stop, then run the command again. See the koto-user skill's "When a pool or a background run holds the tick" |
| `nested_invocation` | 2 | No | The tick was started from inside a command koto is running. The message names the session whose tick is in flight | Don't tick koto from a template's command. Take the `koto next` call out and let the enclosing tick advance the session |
| `needs_agent_not_dispatched` | 66 | No | `koto next` was called against a `--needs-agent` child that the coordinator has not yet claimed/dispatched | Stop ticking the child directly; route through the coordinator's `koto next` on the parent root instead |
| `recursion_cap_exceeded` | 64 | No | `koto session start --needs-agent` would push the workflow tree past one of the three recursion caps (`depth`, `fanout`, or `total_unassigned`) | Surface the cap dimension and threshold to the user; restructure the dispatch fanout (collapse a level, batch siblings, or split into separate trees) before retrying |

Note: `gate_blocked` and `integration_unavailable` appear both as `error.code` values
(when `koto next` produces an error response) and as `action` values (when `koto next`
produces a successful response). The successful response shape includes `blocking_conditions`
detail; the error shape does not. Check the exit code to distinguish them.

Exit code 66 corresponds to `EX_NOINPUT` from sysexits.h — the session
has no usable input (no template path yet) because it is awaiting
dispatch. This is distinct from `persistence_error` (exit 3, infra
issue) because the fix is an operator-routing one: tick the parent,
not the child.

Exit code 64 corresponds to `EX_USAGE` from sysexits.h — the caller's
spawn request would violate a hard recursion cap and no retry will
help until the dispatch shape changes. The three dimensions are
`depth` (parent chain length), `fanout` (per-parent unclaimed children),
and `total_unassigned` (workspace-wide unclaimed children). The
thresholds are hard-coded constants at V1 — operators cannot raise
them via config. The reserved `[request_store.recursion]` namespace
exists for a future V1.1 promotion to operator-configurable caps, but
at V1 the fix is always structural: restructure the workflow rather
than chase a config override.

---

## Execution anchor refusals

Both anchor codes are checked before the template is read and before any gate or action
closure exists. A refusal therefore means nothing ran, nothing was evaluated, and nothing
moved — you can retry from the right directory without worrying about a half-applied tick.

```json
{"error":{"code":"execution_anchor_mismatch","message":"workflow 'my-workflow' is bound to \"/home/dev/repo\"; `koto next` must run from that directory or one beneath it, not /tmp/elsewhere. Run `koto session update my-workflow --execution-dir <dir>` if the checkout moved","details":[]}}
```

```json
{"error":{"code":"execution_anchor_unresolvable","message":"workflow 'my-workflow' is bound to \"/home/dev/repo\", which does not resolve on this machine (host-7); run `koto session update my-workflow --execution-dir <dir>` if the checkout moved","details":[]}}
```

The two codes differ because the repair differs: change directory for the first, put the
checkout back or point the session at its new location for the second.

`koto session update <session> --execution-dir <dir>` sets the directory the session runs
in. It works from any directory, and the old one needn't exist; it records the change as an `execution_dir_changed` event. Use it
when the checkout genuinely moved; for a mismatch on a checkout that did not move, changing
directory is the right repair, not changing the session. Route on `error.code`, not on the
message text.

Paths are compared in canonical form, which resolves `.`, `..`, and symlinks and strips
trailing slashes. Comparison never case-folds, on any platform, and containment is
compared component-wise, so `/home/dev/repo-2` is not beneath `/home/dev/repo`. A working
directory that can't be canonicalized at all is compared as given, which fails closed.

A session with no recorded anchor — written before anchoring existed, or created through
`koto session start` — is not refused. Its first tick adopts the directory it's ticked
from and prefixes the `directive` with a one-time notice naming the directory it bound.
Check that the directory is the one you meant.

---

## session_migrated

`koto session import` moves a cloud-backed session to another workspace, usually on another host, and leaves a `migrated.json` marker beside the old copy in the bucket. The cloud backend checks for it before reading a session, so the old copy refuses writes instead of forking. Nothing is read or written on the refused call. On the host that created the session, a same-host import keeps the session's name without `--as`, and the old workspace's commands refuse from the local copy too, so the refusal doesn't depend on reaching the bucket.

These commands refuse with this code: `koto next`, `koto context add` and `remove`, `koto rewind`, `koto cancel`, `koto decisions record`, `koto overrides record`, `koto session link`, `resolve`, `update`, `pin` and `unpin`. Each writes the error to **stdout**, not stderr, and exits 2. The source is a read-only predecessor of the copy, so `koto status`, `koto context get`, `exists` and `list`, `koto decisions list` and `koto overrides list` (and their `--workspace` forms) still exit 0 and answer from the source's last pushed bucket copy, changing nothing. `koto next` uses the nested shape:

```json
{"error":{"code":"session_migrated","message":"session_migrated: session 'review' was migrated to 'review' in /srv/ws-b; continue it there","details":[]}}
```

When the import lands while a write is in flight, the write reaches this host's copy but its push is refused: `koto next` prints this envelope in place of its answer and exits 2, and the other writing commands exit 2 with the message on stderr. The write never reaches the bucket; continue in the copy the message names.

The other commands use the flat shape, with the code leading the message. This refusal is an exception to Shape 2's stderr rule: it goes to stdout like `koto next`'s.

```json
{"error":"session_migrated: session 'review' was migrated to 'review' in /srv/ws-b; continue it there","command":"status"}
```

The remedy is to continue the session where the message says, from that workspace's directory. Don't change the directory of, re-init or resolve this copy to get past the refusal; advancing both copies would fork the session. If this copy is no longer wanted, `koto session cleanup <name>` in this workspace removes the local copy and the source's objects in the bucket, but keeps the marker. A migrated source's pin is inert, since the import carried it to the moved copy: it doesn't refuse the cleanup, and `koto session unpin` refuses it as a migrated source (if an older release ran the import, check the moved copy is pinned first); any other pinned session refuses cleanup with `pinned` until `koto session unpin <name>` releases it. When the import itself is what you're running, its own codes are in `command-reference.md`, "koto session import".

## session_superseded

`koto init <succ> --template <path> --continues <pred> --supersede` appends a `session_superseded` event to `<pred>`'s own log. From then on koto refuses every write to `<pred>`: `koto next`, `koto context add` and `remove`, `koto decisions record`, `koto overrides record`, `koto rewind` and `koto cancel` exit 2 with code `session_superseded` and write nothing (a refused `koto context add` doesn't store the value). The message names the newest session, found by following each fence forward. `koto next` uses the nested shape:

```json
{"error":{"code":"session_superseded","message":"session 'coord-1' was superseded by 'coord-2' (session_superseded), so nothing was written; continue in 'coord-2'","details":[]},"superseded_by":"coord-2","newest":"coord-2","actor":{"host":"build-1","user":"dev"}}
```

The other commands use the flat shape with `"code": "session_superseded"` beside `error` and `command`. Reads keep working: `koto context get`, `exists` and `list`, `koto status` and `koto session hierarchy` answer for the superseded session as before, which is how the successor or an operator inspects what it left.

The remedy is to continue in the session the message names. Don't try to get around the refusal; two sessions advancing one run is what the fence exists to stop. A second `--supersede` of the same predecessor is refused by `koto init` itself with `superseded_by` (`superseded_by=<name>` in the message).

**A replaced run.** An older koto could close a run `<old>` in favour of a fresh run `<new>` that restarted its work, with a cancel naming `<new>` and the same fence, marked `replaced: true`. Such a run's writes are refused exactly as above, with code `session_superseded` and the same fields; the message says `<old>` was replaced rather than superseded and names the session to continue in. `koto status` on it reports `replaced_by`. Two more commands refuse it with `session_replaced`, exit 2, nothing written:

- `koto init <succ> --continues <old> --supersede`, whichever session the fence names, `<new>` included: the run was closed, not continued. The body carries `replaced_by`, `newest` and `actor`.
- `koto init <old> --replace-terminal`: a replaced run reads finished, but a fresh run under its name would stand beside its replacement. The body carries `replaced_by` and `newest`.

The remedy is the same: continue in the session `newest` names.

## koto session replace refusals

`koto session replace` prints every refusal on stdout as `{"error":{"code","message","sealed","stage",...},"command":"session replace"}` and writes nothing a later run depends on. Branch on `code`:

- `replace_not_alone` (exit 2): `ties` lists every tie, each `{kind, session?, detail}`. Settle them and run the replace again; never remove a tied session to get past it. Under the cloud backend a `child` tie can name a child running on another host, with no copy here: let it finish there. A `child_missing` tie is a child the bucket has no log for, so koto can't tell whether it still runs on the host that started it. Its `detail` lists the missing session ids when several sessions had that name: each may have run on a different host, and the flag speaks for all of them. Check every such host, and anything the child started. If you can't reach it, tell the user and stop. Only once you know the child has stopped, add `--child-gone <name>` for it, with the name as the tie prints it; never pass the flag just to clear the refusal. A `copies` tie names, in `area`, decision copies or start-copy state the session holds that a replace doesn't carry yet. There's no way round it: waiting or running the replace again doesn't clear the children's copies or the completion marker, and deleting them loses decisions. Keep using the session as it is and tell the user it can't be replaced yet. With `stage: "sealing"` a copy arrived during the replace; nothing was sealed.
- `replace_child_not_missing` (exit 2): a `--child-gone` name isn't a missing child. `children` gives each one's `status`: `running` (let it finish; an earlier session of the same name may be missing too), `finished` (drop the flag), `unreadable`, or `not_registered` (check the name). With `stage: "sealing"` the child reached the bucket during the copy, so it may be running; nothing was sealed.
- `replace_source_sealed` (exit 2): already replaced; continue in `successor`. With `next`, an earlier replace into `successor` hasn't finished and this run named another `--as`: run `next`, then the original command again. `replace_source_superseded` (exit 2): superseded with `koto init --supersede`; continue in `successor`. `replace_source_migrated` (exit 2): imported elsewhere, or an import is half done (`import: "unfinished"` under the cloud backend); an import that landed after the seal also ends here, with the seal withdrawn and the successor deleted, so continue in the imported copy.
- `stale_state` (exit 2): `--expect-state` didn't match. `replace_name_taken` (exit 2): the `--as` name is in use, or another replace holds its claim in the bucket; pick another name. With `sealed: true`, the source is already sealed and another session took the successor's name: that session is untouched and the successor is kept. Don't pick another name. Finish or save that session, free the name, then run the command in `next` to finish the replace. `replace_source_is_anchor` (exit 2): anchors aren't replaced.
- `session_busy` (exit 1): something held the session past `--wait`; nothing was sealed. Run it again.
- `replace_unreadable` (exit 3): a part doesn't match what the log says, such as a key file edited or deleted behind koto's back; the message names it. Tell the user; don't repair the file yourself. The exception is a message that names `koto session flush <name>`: the log ends in an unfinished line, which that flush cuts off; then run the replace again. Under the cloud backend koto reads the bucket's copy of the log, which a flush doesn't put right, and the message names no command. It says that the log `can't be read from the bucket`, then `the bucket's log of '<name>' event <N> doesn't parse: ...` or `the bucket's log of '<name>' the state file is not UTF-8`. An unfinished last line and a damaged finished one both give these messages, and they don't show which it is: tell the user. Under that backend it can also name a child whose log couldn't be read from the bucket, so koto can't tell whether the child still runs. With exit 1 the bucket couldn't be reached: run the same command again, and tell the user if it repeats.
- `persistence_error` (exit 3): with `sealed: true`, run the same `koto session replace` again and it finishes (`resumed: true`).
- `replace_unsupported` (exit 2): `--from`, `--trust-template` or `--child-gone` under the local backend, or a bucket without conditional writes.
- `replace_floor_unmet` (exit 2, cloud backend): the bucket's version floor is missing or below the release whose readers honour a replace, so nothing was sealed. The attempt is kept: once someone with authority over the bucket raises the floor (`koto session floor raise`), run `next`. Don't raise the floor yourself unless you were told to.

### A replaced session on another host

Under the cloud backend you can keep using a session's name after another host replaced it: the first command that names it follows the name to the live session and runs there, so nothing changes for you. Three refusals can come out of that, each exit 2 with nothing changed on this host:

- `session_replace_pending`: the replace that made the successor hasn't released it. `next` is `koto session replace <name>`, to run on the host the message names, which started it. If that isn't you, tell the user and wait; then run your command again.
- `session_follow_refused`: a place the replaces lead to doesn't check out, holds no log, or the chain loops; `place` says where it stopped. If the message says a log couldn't be read, run the command again. Otherwise tell the user: something in the bucket wasn't written by a replace of this name. Don't edit the bucket to get past it.
- `session_superseded` naming a successor and its `place`: your command read the session before the replace landed. Nothing was written. Run the next command and it runs on the live session; re-submit what the refused write carried only after reading that session's state.

When this host's copy held writes the bucket never took, koto keeps that copy whole under `.kept-follow/<name>-<session id>` (or `<name>-unknown-<time>`) in the sessions directory, says so on stderr, and runs on the live session. Tell the user where it is; don't delete it.

## session_unlocated

Under the cloud backend a session records the prefix it was created under (`origin.store.prefix`), and koto reads and writes a named session at that prefix from any directory: `koto status`, the `koto context` commands, `koto decisions`, `koto overrides`, `koto rewind`, `koto cancel` and `koto session resolve` all work on the session's own copy wherever they run. Run from anywhere but the session's own workspace, the copy is read strictly: a bucket that can't answer fails the command rather than answer from this host's copy.

A session an older koto created records no prefix. From the directory it is bound to it works exactly as before. From any other directory koto locates it among two candidate prefixes, its execution anchor's and the one this host's last sync of it ran under, with one listing per distinct candidate, and uses the one candidate that holds its state, strictly, once that copy carries the local header's `session_id`.

When koto can't tell which copy is the session's own, those commands refuse first, before anything is read or written. The error goes to **stdout**, flat, exit 2:

```json
{"error":"session_unlocated: session 'review' records no prefix for its own copy, and the bucket holds a copy of it under both 3f2a9c0d4b1e7a65 and 9e1d22b07c4a5f38, and koto can't tell which is its own, so nothing was read or written; run the command from /srv/ws-a, where it reads as before","code":"session_unlocated","command":"context get","session":"review","reason":"ambiguous_copies","locations":["3f2a9c0d4b1e7a65","9e1d22b07c4a5f38"]}
```

`reason` says why, and `locations` lists the bucket prefixes it concerns:

| `reason` | When | Fix |
|----------|------|-----|
| `no_local_copy` | This host has no copy of the session and the bucket holds none under the current directory's prefix, but another directory's prefix holds one (a session held nowhere reads as absent). Exception: on a bucket carrying `koto-names/_complete` (a declared bucket), a session that only older koto releases have touched reads as absent from other directories instead, until the next `koto session index audit` revokes the declaration | Run from the directory the session was started in, or read it with `--workspace` |
| `recorded_copy_mismatch` | The bucket's copy at the recorded prefix is missing, or carries another `session_id` (another session of the same name) | Nothing was read or written; check which session you meant |
| `pointer_mismatch` | This host has no copy of the session, and the home pointer `koto session update --execution-dir` left under the current directory's prefix names a copy that is missing or carries another `session_id` | Nothing was read or written; run from the directory the session was started in |
| `no_candidate_copy` | The session records no prefix (or the value isn't 16 lowercase hex), the command runs outside the directory it is bound to, and neither candidate prefix holds a copy of it | Run from the directory the message names, where it works as before |
| `ambiguous_copies` | As above, and both candidates hold a copy, so neither can be taken as its own; `locations` names both | Run from the directory the message names |
| `candidate_copy_mismatch` | As above, and the one candidate's copy carries another `session_id` (another session of the same name), or one side carries none to confirm it by | Nothing was read or written; run from the directory the message names |
| `candidate_unreadable` | As above, and a candidate's listing failed | Run the command again once the bucket answers, or from the directory the message names |

`koto session update --execution-dir` of a session that records no prefix and that its candidates don't locate refuses the same way. A session that records its prefix, or that its candidates locate, has its directory changed from any directory. The local backend never refuses.

A session set to run in another directory is found by name from that directory on a host with no copy of it: the update leaves a home pointer under the new directory's prefix, and the command reads and writes the session's one copy through it. A third directory still gets `no_local_copy`.

## session_lookup_failed

A session with no copy on this host has to be looked for in the bucket before those same commands can answer: under the current directory's prefix first, then under every other workspace's prefix. When that lookup can't finish, koto can't tell a name no session has from one another workspace holds, so the command refuses instead of answering it absent. The error goes to **stdout**, flat, exit 3:

```json
{"error":"session 'review' has no copy on this host and the bucket holds none under this directory's prefix 3f2a9c0d4b1e7a65, and koto can't tell whether another directory's prefix holds it: ...; nothing was read, and the bucket didn't answer within the lookup's deadline, so asking again can succeed. This bucket's name index isn't declared complete, ...","command":"status","code":"session_lookup_failed","session":"review","reason":"timed_out","index":"undeclared"}
```

Two fields say what to do next. `reason` is `timed_out` (a read got no answer before the deadline, or the deadline passed with prefixes unasked: the bucket may only be slow, and running the command again can succeed), `unreachable` (the bucket couldn't be reached) or `listing_failed` (the bucket answered a listing with a failure that persisted after koto asked again). `index` is `declared`, `undeclared` or `unknown`, as the lookup read the bucket's name index. With `index: undeclared`, a name no session has costs a listing of every workspace prefix, and on a bucket of many prefixes that can't fit inside the deadline however often it's asked: the message names `koto session index audit` and `koto session index declare`, operator commands after which the lookup reads the index instead. Tell the user rather than retrying in a loop.

It happens when the bucket can't be reached at all or gives no answer in time (the message says which), when a listing the lookup needed still failed after koto asked it again, or when the lookup's 6-second deadline passed before every prefix was asked (the message counts the prefixes left unasked). That deadline bounds the whole lookup, so the refusal comes within about 6 seconds of it starting. A session found under another prefix before then still refuses with `session_unlocated`. On an undeclared bucket of a few thousand workspace prefixes, a name used nowhere can get this reply on every lookup until an operator declares the bucket with `koto session index audit`. Nothing was read or written. A missing name answered by a bucket that did answer is still the not-found reply (`workflow '<name>' not found`, exit 2, no `code`; `koto context exists` exits 1), and so is any missing name under the local backend, which makes no request.

Branch on the `code`, not the message. Don't read `session_lookup_failed` as "the session doesn't exist": a workflow that creates a session when a name is absent would make a duplicate of one another workspace holds. Run the command again once the bucket answers, and tell the user if it keeps failing.

Creating a session checks the bucket too. `koto init` and `koto session start` ask whether the bucket already holds a session under the name before they create one; when that check can't finish they refuse with the same code, exit 3, with `applied: false` and nothing created, since the name may be in use. `reason` is `timed_out` or `unreachable` as above, or `check_failed` when the bucket answered the check with an error (a 5xx or a 403, say); `index` is `unknown`. Run the command again once the bucket answers; don't pick another name to get past it unless the user wants a different session.

---

## removal_unconfirmed

Under the cloud backend `koto session cleanup` and `koto session prune` remove a session from the bucket first and from this host second. When the bucket doesn't confirm the removal, this host's copy is kept and the command prints one top-level object on **stdout**, exit 3:

```json
{"error":"the bucket couldn't list the objects of session 'review', so nothing was deleted and its copy here was kept; run the removal again once the bucket answers","command":"session cleanup","code":"removal_unconfirmed","applied":false,"session":"review","reason":"listing_failed","owed":[],"remaining":[]}
```

`reason` is `owed` (this host's copy still owes the bucket a required object, so it is the only whole copy: nothing was deleted), `delete_failed` (a delete failed; `remaining` lists the bucket's keys still there) `listing_failed` (the bucket's copy couldn't be listed; nothing was deleted) or `copy_unreadable` (the header of the bucket's copy couldn't be read to confirm it is this session; nothing was deleted). With `owed`, run `koto session flush <name>` first, then the removal again; otherwise run the removal again once the bucket answers. `koto session prune` keeps its usual report and adds `code`, `applied: false` and `unconfirmed`, one entry per session it kept (`name`, `reason`, `owed`, `remaining`); the other sessions of the run were removed as listed.

A last `koto next` that would remove its session doesn't fail when that removal can't be confirmed: its own write is in the bucket, it exits 0, and its answer says the session was kept, `"retention": {"retained": true, "reason": "removal_unconfirmed"}`. Run `koto session cleanup <name>` later if the session isn't wanted. A last tick a person ran with `--offline` or `--allow-store-mismatch` keeps its session the same way, since it sent no request: the bucket's copy is still there and the tick's transition is owed.

---

## push_owed and session_conflict

Under the cloud backend every command that writes a session pushes the write before it prints its answer. When the bucket doesn't confirm a required object (the state log, the template, a context key, the context manifest or the version record), the command prints one top-level object on **stdout** in place of its answer and exits 3:

```json
{"error":"the write to session 'review' is kept on this host, but the bucket didn't confirm it; run push_command to push what is owed","code":"push_owed","reason":"unreachable","applied":true,"session":"review","state":"implement","owed":[{"object":"state_log"},{"object":"version_record"}],"push_command":"koto session flush review"}
```

`reason` is `unreachable` (no answer, a timeout, a TLS or name failure, a 5xx, or a bucket whose copy of the state log kept changing while koto pushed, which another flush usually clears) or `credentials_rejected` (a 401 or 403). The cause goes to stderr, except that `koto next` prints none when only the push it makes just before its answer fails; the object's text is fixed and carries no endpoint or credential. `owed` lists the objects not confirmed; a context key appears as `{"object": "context", "key": "<key>"}`. A third `reason`, `refused`, is not the bucket being out of reach: the compiled template the log names on this host doesn't match the session's record, so koto sent nothing, `push_command` is null and a flush can't clear it.

`koto session flush` has two more reasons, both for a cause on this host. `concurrent_access`: another koto process held the session's log or its version record past the wait. It's a `reason` with exit 3 here, and an error code with exit 1 from `koto next`. `local_failure`: the log's unfinished last line couldn't be cut off, because the disk is full or the log can't be written; the `error` names the file.

What to do:

1. When `applied` is `true`, the write happened on this host. Don't send the same evidence again: koto doesn't deduplicate it, and a resubmission would be evaluated against `state`.
2. Run `koto session flush <name>` once the bucket answers. Exit 0 means nothing is owed any more. It exits 3 with the same object while anything is still owed, an optional object (the summary, the name-index entry, a pin record) included, so a flush that keeps failing on one of those still leaves `koto next` free to run.
3. Run `koto next <name>` with no evidence to get the directive of `state`, and carry on.
4. When `applied` is `false`, this command wrote nothing it was run for: every writing command first pushes what an earlier command left owed, and that push failed again. Flush, then run the command again; repeat evidence only if `koto next` still asks for it. When the `error` says that the command only cut an unfinished line off the log, that cut stands and evidence it was given wasn't written: submit the evidence again if `koto next` still asks for it.
5. If the flush keeps failing, tell the user (`credentials_rejected` needs new credentials, not a retry).
6. When `reason` is `refused`, none of the above applies: don't flush and don't retry. The template the log names doesn't match the record, so nothing was sent and nothing on this host can fix it. Leave the session as it is, start a new one for the work, and check who can write to the store.
7. When `reason` is `concurrent_access`, run the flush again once the other koto process has ended. When it is `local_failure`, tell the user what the `error` names, and run the flush again once that is put right.

A command that failed for a reason of its own and wrote nothing prints that error, not `push_owed`, even while another command's write is still owed. One stderr line then says so: `koto: session '<name>' still owes its bucket a push; run koto session flush <name>`. Act on the error first; the line is no sign that your own write is on this host. Then run the flush it names. If the line names no command, a flush can't send that push: treat the session as under `refused` above.

`koto context add` has such an error for an add that is half done: the content is stored and its `context_added` event couldn't be written to this host's log. It exits 3 with `error` and `command` only, on either backend. See [koto context add](command-reference.md#koto-context-add) for its texts; run the add again only when the text, or its row there, says to. When it says the log ends in an unfinished line, run `koto session flush <name>` first, which cuts that line off, then the add again. For the two texts whose row says not to flush, don't run the flush a stderr line names either: the log may hold a finished line koto can't read, and the flush would send it to the bucket.

Any of these objects from `koto next` can carry `tail_cut`, and `tail_cuts`: the tick had a missing piece of the log to show, and the next `koto next` won't show it again, unless this one was stopped before it could record that it showed it. Look into it as [tail_cut](response-shapes.md#tail_cut-the-log-is-missing-a-piece) says, besides the steps above.

A `push_owed` object from `koto session flush` can carry `tail_cut`, with an `error` saying that the command only cut an unfinished line off the log. The cut stands; run the flush again once the bucket answers, and see [tail_cut](response-shapes.md#tail_cut-the-log-is-missing-a-piece).

A command refused with `the log <path> ends in an unfinished line, ... which koto cuts off before it writes; ...` wrote nothing. The end of the message says why the line couldn't be cut and what to do.

`code: "session_conflict"` means this host's copy of the session can't be pushed over the bucket's: the two logs diverged, or the bucket's version record has moved past the one this host last synced. Same fields, with `resolve_command` in place of `push_command`. Don't flush or resubmit; escalate so a person runs `koto session resolve <name> --keep local` or `--keep remote`. A conflict found before the write landed comes with `applied: false`: nothing of the command happened.

A `push_owed` can also come from a write whose check of the bucket couldn't be answered (its version record or migration marker unreadable): the write is on this host (`applied: true`) and nothing was sent. Handle it as above.

A move the bucket only half took is reported, not read as done. `koto rewind` moves no child any more (it opens a new epoch instead), so it has no half-taken move; an older koto's rewind that renamed a rewound state's children exited 3 with `push_owed`, `applied: true`, naming the objects in `owed`, and is handled as above. `koto session resolve <name> --keep remote` fetches every object first: when one fetch fails it exits 3 with `applied: false` and `objects` naming the keys, and this host's copy is left as it was. Run it again once the bucket answers.

A command that fails saying the session's version record is locked waited more than ten seconds for another koto process on this host to finish updating it, and wrote nothing. Run it again.

The summary, the name-index entry and pin records are optional: failing to push them never fails a command. `koto status <name>` lists them, with anything else owed, under `owed`, and sends no write.

Neither object ever names `--offline` or `--allow-store-mismatch`, and you shouldn't reach for them. They are a person's decision to write without the bucket; a response carrying `"store": {"local_only": true, "exception": ...}` came from one, and its write stays owed until a command without the flag pushes it. Either flag on a verb that doesn't take it exits 2 with `invalid_usage`.

## pointer_owed

This is the refusal with `"code":"pointer_owed"`. The field `pointer_owed` in the answer of `koto init` is about another pointer, the new session's holds pointer: init succeeded, koto writes the pointer later, and there's nothing to run for it.

Under the cloud backend, an anchor created with a dispatcher writes a children pointer under that dispatcher so the dispatcher's fleet read (`koto decisions open --person <handle> --at <position>`) can reach it. When that write fails, the anchor's open still succeeds and the pointer is left owed. While it is owed and the bucket answers, a raise (`koto decisions record --kind escalate`) or a pass-up (`koto decisions readdress`) recorded in the anchor, or in a workflow it holds, is refused so the question isn't raised where nobody above can see it. Flat shape, exit 2, nothing written:

```json
{"error":"the dispatched pointer <key> for anchor 'anchor-x' is owed: its write to the bucket failed, so the fleet tree can't reach this session's questions yet. The next koto command run in this session writes it, unless it only reads (such as `koto decisions list`); then run this one again","code":"pointer_owed","command":"decisions record"}
```

Run a koto command in the session that isn't on the list below (`koto status <session>` will do): every cloud command writes the owed pointers first, except a raise, a pass-up, a `session anchor` verb and the reads (`koto decisions open`, `list`, `show` and the other decisions reads, `koto session chain`, `identity` and `origin`, and the `koto context` reads). Then run the raise again. If it keeps coming back, the bucket is refusing that write; tell the user. When the bucket doesn't answer at all, the raise isn't refused for this.

---

## Routing refusals: no_live_owner, recipient_outside_tree, recipient_unknown, routing_unreadable

A raise (`koto decisions record --kind escalate`) with no `recipient`, or a pass-up (`koto decisions readdress`) with no `--to`, is routed to the live owner of the recording session's place on the fleet tree; a named session or anchor recipient is checked against that tree when an anchor holds the recorder. Each refusal is flat, writes nothing, and carries `field` (`subject.recipient` for a raise, `to` for a pass-up) and `recipient` (what was named, empty when none was):

```json
{"error":"no live session owns 'anchor-worker': every dispatcher above it has ended with no live successor (anchor-mid, anchor-top), ...","code":"no_live_owner","command":"decisions record","field":"subject.recipient","recipient":"","climbed":["anchor-mid","anchor-top"]}
```

| Code | Exit | Cause | What to do |
|------|------|-------|------------|
| `no_live_owner` | 2 | Every dispatcher above the recorder has ended (closed or cancelled) with no live successor, or the recorder has no dispatcher. `climbed` lists the ended sessions passed. | Name a recipient, usually `person:owner`, and raise again |
| `recipient_outside_tree` | 2 | The named session or anchor's dispatcher chain doesn't reach the recorder's root | Name a session or anchor of your own tree, or `person:owner`; don't retry the same name |
| `recipient_unknown` | 2 | The named session or anchor resolves to nothing, here or in the bucket | Check the name (`koto session origin` shows your dispatcher); leave the recipient out to go to your live owner |
| `routing_unreadable` | 3 | A session routing had to read couldn't be read (bucket unreachable, a state file that doesn't parse) | Run it again once the bucket answers; tell the user if it persists |

`person:` recipients are never refused by the tree; the limit of twenty still applies to them.

---

## An answer given in another koto home: session_elsewhere, session_place_unread

Under the cloud backend a person's answer (`koto decisions answer --by person:<handle>`, by prompt, typed or through a program) is recorded only where the asking session runs: in the koto home that wrote its last step. Its start, an import, `koto session replace`, what `koto next` or `koto rewind` adds, and `koto session anchor open` for an anchor are steps. koto looks this up before it checks anything else. Both refusals mean that nothing was recorded, so the question is as open as before.

| Code | `reason` | Exit | Cause | What to do |
|------|----------|------|-------|------------|
| `session_elsewhere` | none | 2 | The session named in `session` runs in another koto home, on `machine` (`null` when it isn't known) | Tell the user to answer on that machine. Don't run `koto next` here to get round it: that carries the session on here. Only when the message says this koto home may have got a new id, and the user confirms the session runs here, run `koto next <session>` once and answer again |
| `session_place_unread` | `unreachable`, `timeout`, `throttled` | 3 | The store can't be reached, took too long (the refusal comes within 6 seconds) or turns requests away | Try again once it answers, or have the user answer on the machine where the session runs |
| `session_place_unread` | `denied` | 3 | The store refused this machine | Tell the user to check this machine's access; don't retry |
| `session_place_unread` | `unreadable` | 3 | koto can't read what says where the session runs, or it contradicts itself; the message says which | Waiting doesn't help. Pass the message on. When it names the session's folder, the user can answer from that folder on the machine where the session runs. When it names `koto session flush`, run that here once and answer again; if the flush is refused with `session_conflict`, stop and tell the user. When it says the store holds another session of that name, or that the store's log may be another session's, run no command that writes to that name from this machine, for example `koto next`, `koto session flush`, `koto session resolve` or a withdrawal of the old question: each can replace the new session's log in the store. Raise the question again in another session, say in its text that it takes the old one's place, and leave the old one as it is. Do the same when it says the store held the session's log and no longer does: a write to that name can put a removed session back into the store. When it says the session replaced another one and nothing says in which koto home yet, `koto next <session>` has to run once on the machine where the session runs; the user then answers there. If that session has ended, raise the question again in another session. When it says another session took this one's place or replaced it and koto didn't find that one, raise the question again in another session; if `koto init` broke off while it started the newer session, run the same command again on the machine where it was started, then have the user answer again. A `koto session resolve` it names drops one copy's changes, and is right only on the machine where the session runs, so the user decides |
| `session_place_unread` | `copied_home` | 3 | This koto home was copied from another, or this machine's identifier changed | Tell the user: `koto session new-home-id`, run on the copy, is for a person |

`--offline` and `--allow-store-mismatch` don't skip the lookup. An answer to a session of a shared store needs that store's settings; with others the command exits 3 with `store_mismatch`. Never record the owner's reply as a session's own answer to get past any of these. A session's own answer, a settle and a withdrawal aren't checked.

---

## Answering a replaced question: replacement_answered, question_replaced, replacement_unreadable

A person's prompt or typed answer (`koto decisions answer`) to a question that `koto decisions inherit` or `koto decisions moot --superseded-by` replaced is refused, with nothing written, when it can't count for the replacement. Unless its row says otherwise, the refusal carries `question` and `replacement`, both identities. An answer to a withdrawn question is refused too. Every `invalid_decision` here is on field `id`. koto learns of a replacement from the session that made it. When that session isn't on this machine, koto can't tell that the question was replaced.

When more than one row holds, koto follows the replacements from the oldest to the newest, and the first that has the owner's answer (`replacement_answered`) or can't be read (`replacement_unreadable`) decides. When there is none, a replacement that was withdrawn, reversed or closed by a session's answer as described below comes before `question_replaced`.

| Code | `reason` | Exit | Cause | What to do |
|------|----------|------|-------|------------|
| `invalid_decision` | `replacement_answered` | 2 | A replacement has the owner's answer, named in `answer` by `session` and `id`, also when that replacement was reversed later | Read that answer; don't ask again. If `koto decisions history <replacement>` says it was reversed since, raise a new question if one is still needed |
| `invalid_decision` | `question_replaced` | 2 | No replacement has the owner's answer, and one asks something else or doesn't link back to the question it replaced (`koto decisions inherit` writes that link); `replacement` names the newest | Look first whether the question `replacement` names is still open: `koto decisions history <replacement>` says so in `open`. If it is, put it to the owner. If it isn't, the history says what closed it; raise a new question only if one is still needed |
| `invalid_decision` | none | 2 | No replacement has the owner's answer, and one was withdrawn or reversed, or a session's answer with outcome `answered` or `settled` closed it and it doesn't take this one; the message names it, and the refusal has no `question` or `replacement` | Run `koto decisions history` on the question the message names: when it was replaced too, `closed_by.superseded_by` is the newer question. If the newest one is still open, put that one to the owner. If a session's `answered` or `settled` answer closed the replacement, the replacement has no options and only a typed reply was refused, a pick at a prompt that shows the replacement still counts. Otherwise raise a new question if one is still needed |
| `invalid_decision` | none | 2 | The question itself was withdrawn, whether or not it has options on its record; the refusal has no `question` or `replacement` | Raise a new question if one is still needed |
| `replacement_unreadable` | none | 3 | A session on this machine names a replacement that isn't here, the replacement's answer can't be verified here, or the replacements lead back to one another (the message says which) | Answer on the machine that holds the replacement; if no machine holds it any more, run `koto decisions list <session> --format v1 --kind answer --decider person` for the session that recorded the owner's answers, and look for one whose `decision.target` is the replacement (its `id` and `decision` are the two parts of `replacement`). If one with outcome `answered` is there, the owner has answered: don't ask again. It can read `counted: false`, because its question is gone. Only if you know the replacement was reversed, or there is no such answer, raise the question anew; read an answer that can't be verified here on the machine that recorded it; when the replacements lead back to one another, raise the question anew |

---

## Asking a person: attempt_required, ask_incomplete

A raise to `person:<handle>`, or a pass-up with `--to person:<handle>`, is refused before anything is written when the question skipped the attempt or arrived half-formed (command-reference.md, "Asking a person").

| Code | Exit | Cause | What to do |
|------|------|-------|------------|
| `attempt_required` | 2 | Field `basis`: no `--basis` names an undecided attempt of your own run, recorded before the raise and not reversed (on a pass-up, your own attempt tied to the question) | Record your attempt (`koto decisions record <s> --kind judgment --outcome settled --subject what=<q> --subject result=undecided`), then raise again citing it with `--basis <s>:<id>` |
| `ask_incomplete` | 2 | The field names the part missing, empty or longer than one paragraph: `context`, `problem`, `question`, `options` (fewer than two), `options[<i>].reason`, or `subject.packet` (an untyped ask with no packet) | Add the part to the need file or the content and run the same command again; `koto decisions content write` refuses the same way and stores nothing |

A `session:` or `anchor:` recipient is never refused by either check.

---

## store_lock_held

A decision write (`koto decisions record`, and the other decision commands that write into a session) takes the session's manifest lock, `ctx/manifest.lock` in the session directory, which every decision and context write in that session also takes. When another koto command holds it, the writer waits. After one second it prints a line on stderr naming the lock and its holder, and after six seconds in all it refuses. Flat shape, exit 3, nothing written:

```json
{"error":"nothing was written in 'w': another koto command (pid 4242, `koto context add`, holding it for 7 seconds) holds /home/u/.koto/sessions/w/ctx/manifest.lock, and it was still held after 6.0 seconds. Every decision and context write in a session takes this lock; run the command again once that one ends","code":"store_lock_held","command":"decisions record"}
```

The holder's pid, the koto subcommand it was running and how long it has held the lock come from a stamp the holder writes into the lock file; a holder that left no stamp is named by the lock alone. Run the command again once the holder ends. If the same pid keeps holding the lock, that command is stuck: tell the user which pid and command it is.

The same wait ends the same way in the other commands that write a decision, always with exit 3 and nothing written, so running the same command again is the remedy there too. `koto decider answer` refuses with `store_lock_held` in its own error shape. `koto next --to` past a gate it records a pass for refuses with `persistence_error`, its message the one above.

Two commands write their own event first and the decision after it: `koto decisions record --with-data` (the choice) and `koto disputes record` (the dispute). When the lock is still held at the decision, the command still succeeds and prints a warning on stderr that the choice or dispute was recorded and the decision wasn't. Don't run that command again: it would record the choice or dispute a second time. The warning says how to add the decision on its own.

---

## Session configuration refusals

koto can take its session backend, cloud location and bucket credentials from `KOTO_SESSION_*` environment variables (`KOTO_SESSION_BACKEND`, `KOTO_SESSION_CLOUD_ENDPOINT`, `KOTO_SESSION_CLOUD_BUCKET`, `KOTO_SESSION_CLOUD_REGION`, `KOTO_SESSION_CLOUD_PATH_STYLE`, `KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS`, `KOTO_SESSION_CLOUD_ACCESS_KEY`, `KOTO_SESSION_CLOUD_SECRET_KEY`), which win over the config files. When their values can't be used, every command that opens a session (`koto init`, `koto next`, `koto status`, the `koto context` and `koto session` commands) fails before it touches a session or the bucket, with a plain error on stderr and a non-zero exit:

| Message starts with | Cause | What to do |
|---------------------|-------|------------|
| `KOTO_SESSION_BACKEND is "<value>"` | The variable isn't `local` or `cloud` (case matters) | Report it; the user's environment is wrong |
| `KOTO_SESSION_CLOUD_PATH_STYLE is "<value>"` | The variable isn't `true` or `false` | Report it |
| `KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS is "<value>"` | The variable isn't a whole number of seconds | Report it |
| `KOTO_SESSION_CLOUD_ACCESS_KEY is set but KOTO_SESSION_CLOUD_SECRET_KEY is not` (or the reverse) | Only half of koto's credential pair is set; koto never mixes it with the `AWS_*` pair | Report it; both or neither must be set |
| `session.cloud.endpoint comes from the project file` (or `session.cloud.bucket`) | The koto credential pair is in use and the project's `.koto/config.toml` names the endpoint or bucket, which may not choose where those credentials go | Report it; the user sets `KOTO_SESSION_CLOUD_ENDPOINT` / `KOTO_SESSION_CLOUD_BUCKET` or the user config instead |
| `note: .koto/config.toml in this directory isn't trusted` (or `changed since it was trusted`) | The project's config isn't applied: the user hasn't trusted it, or it changed since they did | Carry on with the user's own config. If the project's settings matter, tell the user; trusting the file with `koto config trust` is their call, not yours |
| `koto config set` refusing with `isn't trusted` or `changed since it was trusted` | koto won't edit a project file the user hasn't trusted as it stands | Report it; don't trust the file yourself to get past it |

None of these is something an agent fixes by editing files or setting variables on its own: stop and tell the user. `koto config list` still runs and shows each setting's value and where it came from (the `# origin:` lines, or `origins` under `--json`), which is the quickest way to see what's wrong.

---

## koto session mode errors

Every `koto session mode` verb prints its error on **stdout** in the nested shape, `{"error":{"code":"…","message":"…"}}`, and changes nothing:

| Code | Exit | Meaning | Agent response |
|---|---|---|---|
| `no_anchor` | 2 | koto holds no anchor for the runner id (a `get` with `--caller-*` values answers from them instead) | Check the id; a session with the koto-skills start hook has `anchor-<id>` |
| `invalid_value` | 2 | a value outside its range or grammar: a mode, setter, origin, label, time, `--window`, `--for`, a seventeenth lease holder, `--release` with `--for`, or caller flags given only in part | Fix the value; don't retry the same one |
| `other_session` | 2 | from inside an agent session: a `set` aimed off the session's own chain, any `launch`, `lease` or `activity`, or a `get` with `--caller-*` flags; also any write when `CLAUDE_CODE_SESSION_ID` and `KOTO_ANCHOR` name different sessions | Don't work around it. These writes belong to a launcher, a program or a person outside the session; an agent may only `set --by agent --mode auto` on its own session |
| `person_turn_required` | 2 | a `set --by person` from inside the session when its latest input isn't the person's own fresh typing; the message names the failed check (`record`, `unreadable`, `size`, `format`, `no_input`, `sidechain`, `meta`, `compact`, `session`, `time`, `stale`, `not_person`) | Never retry as the agent. Ask the person to type the command themselves as their next input, or to run it from a shell outside the session |
| `store_unreadable` | 3 | the mode file or the anchor chain can't be read or written, or the anchor's lock wasn't taken within 5 seconds | Report to the user; a lock timeout may clear on a later try |

---

## Nested tick refusals

`koto next` runs a state's `default_action` and its command gates as child processes, and
sets `KOTO_TICK_SESSION`, naming the session it is advancing, in the environment of each one. A `koto next` that finds that
variable already set was started from inside one of those commands, and refuses:

```json
{"error":{"code":"nested_invocation","message":"koto next cannot run inside a command koto is running: the tick on session 'my-workflow' spawned this process and has not finished. ...","details":[]}}
```

Exit 2, and nothing ran — no gate evaluated, no action executed, no event appended.

The refusal exists because a nested tick is not merely redundant. It appends to the same
event log the outer tick is halfway through processing, so it really does advance the
session; the outer tick then finishes against the snapshot it started with and reports a
state the workflow has already left. The caller's view is wrong rather than absent, which
is why koto refuses rather than letting it through.

Two things it does not cover. It refuses `koto next` only — `koto context`, `koto status`,
`koto request`, and the rest all work from inside a command as before. And it keys on the
process tree, not the session name, so a tick on some *other* workflow from inside a
command is refused too.

If you hit this, the fix is usually in the template: take the `koto next` out of the
command. The enclosing tick is what advances the session.

### When the tick named in the message is already gone

The marker is a plain environment variable, and anything the command starts gets it from
the command. Nothing behind it checks whether the tick still exists, and the message does not
claim it does.

That matters for one case. koto kills a timed-out command by its process group, and a
command that detached itself first — `setsid`, or a backgrounded subshell — is no longer in
that group, so it survives. It also still carries `KOTO_TICK_SESSION`. A `koto next` such a
process runs minutes later is refused in the name of a tick that exited long ago.

Tell the two apart with `koto status` on the session the message names. If a tick really is
in flight, the refusal is doing its job and the command is what has to change. If nothing is
running, clear the marker for the one invocation:

```sh
KOTO_TICK_SESSION= koto next <name>
```

A blank value counts as absent, which is why this works. Clear it only after checking —
inside a command that genuinely is running under a tick, clearing it re-opens the defect the
refusal exists to stop.

---

## `not found` from koto status

`koto status <name>` exits 2 with `workflow '<name>' not found` only when no session has the name and koto kept no finished record for it. A session koto removed itself (at its success terminal, or with its parent) answers exit 0 from its record instead, with `removed: true`, `current_state`, `is_terminal: true`, `result`, `finished_at`, `session_id` and `execution_dir`; read `result` there as you would for a kept terminal session. So `not found` means the name never existed, a person removed it (`koto session cleanup`, `koto cancel --cleanup`), or its record was pruned: don't retry it, and don't read it as a failed run.

---

## Command failure kinds

`failure_kind` is **not** an error code. When a command koto runs fails — a state's
`default_action` or a `command` gate — the tick answers with an ordinary response and
exit 0, not an error envelope. `failure_kind` is still the machine-readable discriminator
to route on, because three of these kinds share `exit_code: -1` and telling them apart by
searching stderr for "timed out" is what the key exists to replace.

| Kind | Meaning |
|---|---|
| `nonzero_exit` | The command ran to completion and exited non-zero. |
| `timed_out` | The command did not finish within its timeout, so its process group was killed. Whatever it wrote before the kill is still reported. |
| `spawn_failed` | No child process was ever started: `/bin/sh` itself couldn't be run. Also covers an action refused before the spawn: a `working_dir` that is absolute, or one that resolves outside the session's execution anchor. A tool the shell can't find is not this kind; it's `nonzero_exit` with exit code 127. |
| `wait_failed` | The child started but waiting on it failed, so no exit status was ever obtained. |
| `lost` | A `background: true` action's runner is gone and left no result: it was killed, or the run was started on another machine. No exit status. Action failures only; the next tick starts a new run. |
| `capture_failed` | The command exited zero but its stdout could not be delivered under the state's `capture_stdout_as` name. Action failures only; a gate has nothing to capture. The `capture_error` object alongside it names the case: `empty`, `redacted` (with `source`, the variable or setting whose credential the output held), `too_large`, or `disallowed_character`. |

The vocabulary is the same on both surfaces it appears on. What sits beside it is not:

- **In the `__action__` blocking condition** of a `gate_blocked` response, `exit_code` is
  present **only** for `nonzero_exit`. The others never obtained a status, and a
  `capture_failed` command exited zero. The condition's `status` narrows the same way —
  `failed` for `nonzero_exit` and `capture_failed`, `timed_out` for a timeout, `error` for
  a spawn or wait failure — which is why you route on `failure_kind` rather than `status`.
- **In command-gate evidence** (a `gate_evaluated` event's `output`, and a recorded
  override's), `exit_code` is always present, `-1` for the three kinds that never got a
  status. The key is additive: the passing and plain-failing shapes are unchanged, and a
  timeout still carries its `{"error": "timed_out"}`.

See `response-shapes.md` scenario (k) for the full failed-action response.

`failure_kind` says how a command failed; the `failure` object on the same blocking
condition says what it found wrong, and `attempts` counts your tries. How to read them,
and why their content is data rather than instructions, is in `response-shapes.md` under
"Reading why a check failed".

---

## Command environment notes

Gates and actions don't run with your shell's environment. Each runs as `/bin/sh -c` in a
cleared environment: the live values of koto's default list of names and the names the
template declares in `pass_env:`, the `PATH`, `HOME` and `XDG_CONFIG_HOME` recorded when the
session was created, `KOTO_TICK_SESSION` and `KOTO_SESSIONS_BASE`, and any `KOTO_SESSION_*`
variable that set the session's backend or credentials, so a `koto` command a gate runs
reaches the same backend. Only `koto session update <name> --refresh-environment` replaces the
record, from the shell it runs in.
None of the three messages below is an error envelope or changes `action`, and none
of them alters gate evidence or action output. Keep dispatching on `action` as usual.

**The stale-record note.** When a gate or action fails and either a recorded value no longer
exists or the failure looks like a missing command (exit code 127, or the shell's `: not
found` or `command not found` on stderr), `directive` opens with:

```
[koto] gate 'tests' failed in session 'demo', and recorded values no longer exist: PATH "/home/dev/.nvm/versions/node/v20.1.0/bin". To record this shell's values instead, run `koto session update demo --refresh-environment`.
```

When nothing is missing it says instead that the command ran under the session's recorded
`PATH`, and shows it. An action is named `the default action of state '<state>'`. A recorded
value that's gone with nothing failing gets a shorter notice. A `--to` refused by a
non-overridable gate (`gate_blocked`) carries the same note inside its error message.

Don't re-tick hoping it clears; it won't. Exporting a different `PATH` in your shell doesn't
help on its own either, since commands use the recorded one. Either put the tool back where the
note says, or run `koto session update <name> --refresh-environment` from a shell where the
tool is on `PATH`: it records that shell's `PATH`, `HOME` and `XDG_CONFIG_HOME`, keeps the
session's state and context, and the next tick runs with them. A session created with
`--legacy-environment` has no record; it's refused, and its commands already use your shell's
environment.

**The adoption notice.** A session created by an earlier koto has no record. Its first
`koto next` records one from your process and opens `directive` once with `[koto] Session
'<name>' had no recorded command environment; its commands now run with PATH=..., HOME=...,
XDG_CONFIG_HOME=...`, plus any dropped `PATH` entries. Read the values: they're what every
later tick's commands use. If they're wrong (you ticked from an unusual shell), the remedy is
the same new session.

**`environment_drift` on attach.** `koto init --attach-live` from a shell whose `PATH`,
`HOME` or `XDG_CONFIG_HOME` differs from the record still attaches. It prints one `warning:`
line on stderr and adds `"environment_drift": ["PATH", ...]` to the output, naming variables
and never values. It's informational: the session's commands keep using the recorded values.
Act on it only if a gate later fails with the stale-record note.

**A variable a command needs is missing.** A gate that reads a variable outside the default
list finds it unset, which usually shows up as an ordinary gate failure with nothing from koto
explaining it. That's a template fix: the author declares the name in `pass_env:`. Report it
rather than working around it.

---

## Request command errors

Every subcommand under `koto request` reports failure through the nested envelope, with a code from a closed set. Each code binds to exactly one exit class, so you never have to read `message` to decide what to do.

```json
{
  "error": {
    "code": "epoch_fence_violation",
    "message": "leg 'review' was bound at dispatch epoch 3; this writer presented 2",
    "details": [{"field": "--dispatch-epoch", "reason": "expected 3, got 2"}]
  }
}
```

`details` is empty when the rejection isn't tied to a specific flag or bound.

| `error.code` | Exit | Meaning | Agent action |
|---|---|---|---|
| `wait_timeout` | 1 | `wait` hit `--timeout-secs` with the predicate still unsatisfied | Retry the wait, or go do something else and come back |
| `wait_interrupted` | 1 | A signal arrived while `wait` or `watch` was polling | Retry if you still want the answer |
| `lock_contention` | 1 | The per-request write lock wasn't acquired within five seconds | Back off and retry the same call |
| `request_not_found` | 2 | No request record at that identifier | Check the id; `koto request list` if you've lost it |
| `leg_not_found` | 2 | The request has no leg by that name | Read the leg names from `koto request get` |
| `invalid_identifier` | 2 | A request id, leg name, session id, or coordinator id failed its grammar | Fix the identifier; never worth retrying |
| `invalid_submission` | 2 | A flag payload was malformed, or the combination was — `--with-data` together with the flat triple, a creation payload with no legs, a duplicate leg name, a value that isn't a JSON object | Fix the payload |
| `contract_mismatch` | 2 | `--cli-contract` named a contract this build doesn't serve | Drop the pin or match the build. Checked before any I/O, so nothing happened |
| `request_closed` | 2 | A leg mutation, or a second `close`, on a closed request | Stop writing to it |
| `leg_already_resolved` | 2 | A second result, or any mutation, on a leg that already answered | Read the existing result instead |
| `leg_abandoned` | 2 | A mutation on a leg the requester stopped waiting on | Wind down; see the abandonment notice |
| `leg_bound_to_different_child` | 2 | A rebind that would point an already-bound leg at a different child | Rebinding to the *same* child is an idempotent success, not this |
| `child_not_found` | 2 | `bind` named a child whose session couldn't be read | Start the child first, or fix the session id |
| `child_not_fenceable` | 2 | `bind` named a child that isn't a `--needs-agent` child of a parent | Start it with `koto session start --parent <parent> --needs-agent ...` |
| `child_bound_to_different_leg` | 2 | That child already fulfils another leg | A child fulfils at most one leg. Start another child |
| `explicit_resolve_on_bound_leg` | 2 | `resolve` on a bound leg | Don't. The child's terminal tick promotes the result |
| `request_id_collision` | 2 | The generated id already had a record on disk | Retry `create`; a fresh id is minted |
| `idempotency_conflict` | 2 | A retry presented a known hash with a different payload | Decide which write you meant; this isn't the same logical write |
| `bound_exceeded` | 2 | One of the bounds below rejected the call; `details` names the dimension | Send less |
| `epoch_fence_violation` | 2 | The presented `--dispatch-epoch` isn't the epoch recorded on the leg's bind event, or was omitted on a bound leg | Present the epoch baked into your spawn. Equality is strict, so a future epoch fails alongside a stale one |
| `template_mismatch` | 2 | `attach` named a root session built from a template file the leg doesn't name | Attach a session started from one of the leg's templates |
| `input_mismatch` | 2 | `attach` named a root session whose recorded variable differs from one of the leg's `inputs`, or that doesn't declare it; `details` names the key | Don't attach this session; the leg was asked for different values |
| `session_terminal` | 2 | `attach` named a finished or cancelled session | A finished session can't answer a leg; start a fresh one |
| `self_attached_leg` | 2 | `progress`, `resolve`, or `abandon` on a leg a root session attached itself to | Don't. The result arrives from that session's terminal tick, or from `koto cancel`; use `abandon-request` to give up on the whole request |
| `predicate_impossible` | 2 | The `wait` predicate could never hold, caught before polling | Ask for something reachable |
| `predicate_became_impossible` | 2 | The predicate stopped being reachable while waiting, through abandonment or close | Distinct from a timeout on purpose: this is "never", not "not yet" |
| `persistence_error` | 3 | The filesystem refused, or the log disagrees with itself | Report to the user; retrying won't help |

An unsatisfiable predicate is a caller error rather than a transient one on purpose — telling a shell loop to retry forever on a condition that can never become true is worse than failing it.

### Bounds behind `bound_exceeded`

Rejecting is chosen over truncating, since truncation silently drops the newest information.

| Dimension | Limit | Reported in `details` as |
|---|---|---|
| Progress appends per leg | 256 (operator-tunable) | `progress_appends_per_leg` |
| Bytes per progress append | 16 KiB | `append_bytes` |
| Legs per request, at `create` | 256 (operator-tunable) | `legs_per_request` |
| Bytes in any JSON flag value | 1 MiB | the flag name, e.g. `--with-data` |
| Nesting depth in any JSON flag value | 128 | the flag name, or `json_depth` |
| Bytes in a stored leg or request `inputs` | 1 MiB | `leg_inputs_bytes`, `request_inputs_bytes` |
| Bytes in `--rationale` | 4 KiB | `rationale_bytes` |

The rationale cap is much tighter than koto's 1 MiB rationale precedent elsewhere because that text reaches a delegate's response on every tick until it terminates. Every bound is checked inside the per-request lock, so none can be raced past, and a rejected `create` leaves no directory behind.

---

## Handling agent_actionable: false

When `koto next` returns `action: "gate_blocked"` or `action: "evidence_required"` with
a non-empty `blocking_conditions`, check each item's `agent_actionable` field.

**When `agent_actionable: true`:**
The gate has a configured `override_default` value or a built-in default for its type.
The agent can call `koto overrides record` to record an override and unblock the gate:

```
koto overrides record my-workflow --gate ci_check --rationale "verified manually"
```

After recording the override, the next `koto next` call treats that gate as passed.

**When `agent_actionable: false`:**
The gate has no override default, or the template declares it `overridable: false`
(recording an override then exits 2 with `error.code: "gate_not_overridable"`). The agent
cannot resolve this condition. The right
response is to surface the blocking condition to the user with enough context for them
to act:

- Quote the gate name and its `output` field from `blocking_conditions`, plus the error
  findings from its `failure` object when it has one
- Explain what the gate checks (from the `directive` text and gate `type`)
- Wait for the user to resolve the external condition before calling `koto next` again

Do not poll `koto next` in a loop when `agent_actionable: false`. The condition is
externally controlled and will not change without user action.

---

## invalid_submission — reading per-field errors

When `error.code` is `invalid_submission` (exit 2), the `error.details` array contains
one entry per field that failed validation:

```json
{
  "error": {
    "code": "invalid_submission",
    "message": "evidence failed validation",
    "details": [
      {"field": "status", "reason": "value 'done' is not in allowed values [completed, override]"},
      {"field": "priority", "reason": "unknown field"}
    ]
  }
}
```

Fix each field according to its `reason`, then resubmit with `koto next --with-data`.
The `expects.fields` from the previous successful `koto next` call shows the schema.
If you no longer have that output, call `koto next <name>` without `--with-data` to
get the current state's `expects` schema again.

---

## terminal_state after cancel

After `koto cancel`, all subsequent `koto next` calls return exit 2 with
`error.code = "terminal_state"`. This is expected and not a bug. Use `koto workflows`
to confirm the workflow is no longer listed as active (it will not appear after cleanup).

---

## Checking for errors in shell

Since exit code 0 means success across all subcommands, the simplest check is:

```sh
output=$(koto next my-workflow)
if [ $? -ne 0 ]; then
  echo "koto next failed: $output" >&2
  exit 1
fi
action=$(echo "$output" | jq -r '.action')
```

For `koto next`, parse both the exit code and the `action` field. Exit 0 with
`action: "gate_blocked"` is a successful response indicating a blocked state — it is
not an error. Exit 1 from `koto next` means the `error.code` field explains why.

---

## A missing, lost or unreadable batch child

A batch parent keeps the list of its children in its own log: it registers each
child before creating it and, on each advance, reads its registered children that
it hasn't collected yet, by name. Three per-child flags on a `children-complete`
gate entry say a read didn't find what the parent registered. None of them is an
error code and none fails the tick; each sets the gate's `needs_attention`.

| Flag | Meaning | What to do |
|------|---------|------------|
| `child_missing: true` | The registered name holds no session, or holds a session with another id than the one registered. The child is reported pending and stays in `outstanding`, so the gate doesn't pass over it, and the scheduler does not spawn it again | It doesn't come back by itself, and `retry_failed` doesn't take it (its outcome is `pending`). Find out what removed or replaced it (`koto status <name>`, `koto workflows --children <parent>`), then escalate, or override the gate with a rationale when the run can go on without that child. Don't recreate it by hand under that name: a session the parent didn't register there is still not its child |
| `result_lost: true` (with `child_missing`) | The child finished and was removed with `koto session cleanup` while the parent's log could not be written, so the parent never recorded its result | Same as a missing child; the result can't be read back. `koto session cleanup` warned on stderr, naming the parent, when this happened |
| `unreadable: true` | A session exists at the name but couldn't be read on this advance (a bucket read that failed, a log that didn't parse) | Reported pending and read again on the next advance. Tick the parent again later; if it persists, read the child with `koto status <name>` to see why |

Collection is the parent's own work: a child's terminal tick writes only the
child's log, and the parent appends a `child_completed` for each finished child
on its next advance. A child that finished but whose result isn't in yet is in
`outstanding` until the parent ticks. `koto session cleanup` on a finished,
uncollected child collects it into the parent first, so removing it loses
nothing as long as the parent can be written. A cancelled child isn't collected: the
parent reads it on each advance and counts it as failed, so removing it before the
batch has ended, or before a `retry_failed` opens the batch again, leaves it missing.

## Typed error envelope (batch tick errors)

Batch-scoped ticks (a parent state with `materialize_children`, or a `retry_failed` submission) can fail with a structured envelope that sits alongside the six domain codes above. The wire shape uses a dedicated `action: "error"` variant with a sibling `error.batch` field:

```json
{
  "action": "error",
  "error": {
    "code": "invalid_submission",
    "message": "...",
    "batch": {
      "kind": "invalid_batch_definition",
      "reason": {"reason": "duplicate_names", "duplicates": ["task-1"]}
    }
  }
}
```

`error.batch` carries a typed `BatchError` variant — agents can dispatch on `batch.kind` instead of string-matching on `message`. All variants use snake_case discriminators.

### Top-level enum families

| Family | Shape | Purpose |
|---|---|---|
| `BatchError` | `{kind, ...}` under `error.batch` | Top-level variant — one of `concurrent_tick`, `invalid_batch_definition`, `limit_exceeded`, `template_not_found`, `template_compile_failed`, `backend_error`, `spawn_failed`, `invalid_retry_request` |
| `InvalidBatchReason` | nested under `invalid_batch_definition.reason` | Structural rejection: `empty_task_list`, `cycle`, `dangling_refs`, `duplicate_names`, `spawned_task_mutated`, `invalid_name`, `reserved_name_collision` |
| `InvalidRetryReason` | nested under `invalid_retry_request.reason` | Retry-submission rejection: `no_batch_materialized`, `empty_child_list`, `child_not_eligible`, `unknown_children`, `child_is_batch_parent`, `child_cancelled`, `retry_already_in_progress`, `mixed_with_other_evidence`, `multiple_reasons` |
| `LimitKind` | under `limit_exceeded.which` | Hard limit that tripped: `tasks`, `waits_on`, `depth`, `payload_bytes` |
| `SpawnErrorKind` | under `spawn_failed.spawn_kind` | Per-task scheduler spawn error classification |
| `CompileErrorKind` | under `template_compile_failed.compile_error` | Typed child-template compile failure |
| `ChildOutcome` | under `child_not_eligible.children[*].current_outcome` | Retryability classification — `failure`, `skipped`, `spawn_failed`, `pending`, `success`, `blocked` |

### InvalidRetryReason precedence

When a `retry_failed` submission violates more than one rule, the engine aggregates them into `multiple_reasons` ordered by this pinned precedence:

1. `unknown_children`
2. `child_is_batch_parent`
3. `child_cancelled`
4. `child_not_eligible`
5. `mixed_with_other_evidence`
6. `retry_already_in_progress`

`no_batch_materialized` and `empty_child_list` short-circuit before aggregation. The precedence is stable across releases so agents can dispatch on the first reason.

### R0-R9 pre-append validation (summary)

The scheduler runs ten runtime rules on every task-list submission **before** appending any event — rejected submissions leave zero state on the parent's event log. A one-line summary per rule:

| Rule | Summary |
|---|---|
| R0 | Task list is non-empty. |
| R1 | Per-task: child template resolvable and compilable (failures become `spawn_failed`). |
| R2 | Per-task: `vars` resolve against the child template (failures become `spawn_failed`). |
| R3 | `waits_on` graph is a DAG — no cycles. Rejects the whole submission. |
| R4 | No dangling `waits_on` references to names absent from the submission. |
| R5 | Task names are unique within the submission. |
| R6 | Hard limits: `tasks.len() <= 1000`, `waits_on.len() <= 10` per task, DAG depth `<= 50`, payload `<= 1 MB`. |
| R7 | No collision with existing sibling children (enforced at init via `renameat2`). A batch child whose `<parent>.<task>` is held by a session that isn't that task's child takes the first free `-<N>` name instead. |
| R8 | Spawn-time immutability: for already-spawned tasks, submitted `template` / `vars` / `waits_on` must match the recorded `spawn_entry`. |
| R9 | Task name matches `^[A-Za-z0-9_-]+$`, 1-64 chars, not in the reserved set (`retry_failed`, `cancel_tasks`). |

See [batch-workflows.md](batch-workflows.md) for how the runner dispatches on each rejection, and `docs/designs/current/DESIGN-batch-child-spawning.md` in the koto repository for the full rule definitions and rationale.

---

For the complete error taxonomy and exit code reference, see `docs/guides/cli-usage.md`.
