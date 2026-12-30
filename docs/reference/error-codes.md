# Error Code Reference

Every error from the koto CLI is a JSON object with an `error` field and a `command` field:

```json
{"error":"workflow 'my-workflow' not found","command":"next"}
```

The `error` field is a human-readable message. The `command` field identifies which subcommand produced the error. Both fields are always present in this flat shape.

Three surfaces use a structured envelope instead, where `error` is an object carrying a machine-readable `code`: `koto next`'s domain errors, the batch-scoped errors, and the whole `koto request` noun group. Those envelopes carry no `command` field — the code identifies the condition, so there's nothing to string-match.

## Session configuration errors

These come from the commands that open the session store to act on a session (`koto init`, `koto next`, `koto status`, the `koto context` commands and the other session commands that report errors through the common path), before they read or write anything and before any request reaches a bucket. Each prints one JSON object on stdout carrying a `code` and `applied` (always `false`: nothing changed). This is a top-level object, not `koto next`'s `{"error":{"code":...}}` envelope.

A few listing and diagnostic commands catch the same refusal and report it in their own shape: `koto session index audit` exits 2 with its usual `{"command","error"}` object, `koto session list --steps` and `koto session workflows --harness-session` exit 3 with the message on stderr, `koto session needed` prints its undecided answer and exits 2, and the `koto request` commands warn on stderr and go on. None of them sends a request to a bucket. Match the message text, not the `code`, if you need to recognize the condition there.

| Code | Exit | Meaning | Extra fields | Next step |
|------|:----:|---------|--------------|-----------|
| `cloud_bucket_unset` | 3 | The cloud backend is selected (`session.backend = "cloud"` or `KOTO_SESSION_BACKEND=cloud`) but no bucket is set. koto no longer falls back to a default bucket, so the command refuses whatever session it names, including one created under the local backend. | `setting` (`session.cloud.bucket`), `variable` (`KOTO_SESSION_CLOUD_BUCKET`) | Set the bucket with `koto config set session.cloud.bucket <name>` or `KOTO_SESSION_CLOUD_BUCKET`, or select the local backend. |

```json
{"error":"the cloud session backend is selected but no bucket is set; set session.cloud.bucket (or KOTO_SESSION_CLOUD_BUCKET) to the bucket koto should use, or select the local backend","code":"cloud_bucket_unset","applied":false,"setting":"session.cloud.bucket","variable":"KOTO_SESSION_CLOUD_BUCKET"}
```

### store_mismatch

A command that would change an existing session (`koto next`, `koto rewind`, `koto cancel`, the `koto context` writes, `koto request` binds and attaches, and the `koto session` verbs that write: update, cleanup, prune, pin, link, the anchor verbs and the rest) compares the store this process resolved with the one the session's header records. When they differ it prints one JSON object on stdout and exits 3, before it writes a byte or sends a request to any bucket.

| Code | Exit | Meaning | Extra fields | Next step |
|------|:----:|---------|--------------|-----------|
| `store_mismatch` | 3 | The session was created under the cloud backend, and this process resolved the local backend (the cloud settings are unset, a project file selects `local`, or `KOTO_HOME` forces the local root) or a cloud backend on another bucket. Writing would change only this host's copy, which the session's own store would then never see. A session whose header records the local store, or records no store, is never refused; a header that records the cloud backend with no bucket matches any cloud process. | `session`, `recorded` (`kind`, `bucket`), `resolved` (`kind`, and `bucket` for a cloud process) | Run the command with the settings the session was created with (`KOTO_SESSION_*` or `session.backend` and `session.cloud.*`). |

```json
{"error":"store_mismatch: session 'coord' belongs to the cloud store on bucket team-sessions, but this process resolved the local store; nothing was written. Run the command with the session's backend settings (the KOTO_SESSION_* variables or the session.backend configuration it was created with)","code":"store_mismatch","applied":false,"session":"coord","recorded":{"kind":"cloud","bucket":"team-sessions"},"resolved":{"kind":"local"}}
```

Reads still work from such a process. `koto status` then adds a `store` object, `{"local_only": true, "recorded": {...}, "resolved": {...}}`, saying the copy it read is this host's alone and may be behind the session's store; the object is absent when the stores match and for a session whose header records the local store. `koto context get` and `koto context list` print what they always print, and none of the three changes the session's directory.

`koto --allow-store-mismatch <verb> ...` lets one write through on this host's copy (see [The two exception flags](#the-two-exception-flags)). It is for a person who knows why the stores differ, never an automatic next step.

### version_floor_unmet, version_floor_unreadable and version_floor_denied

A cloud bucket can carry a minimum koto version, its floor: keys `koto-floor.v1.<X.Y.Z>` at the bucket's root, the highest of which is the floor (`koto session floor show` prints it). Under the cloud backend every command that can write the bucket checks the floor before it writes anything, here or in the bucket. Reads, and the verbs that write only host-local files (`koto config`, `koto template`, `koto session mode set` and the other mode writes, `koto session path-index rebuild`), never check it. A refused command prints one JSON object on stdout and exits 3.

| Code | Exit | Meaning | Extra fields | Next step |
|------|:----:|---------|--------------|-----------|
| `version_floor_unmet` | 3 | This koto is older than the bucket's floor. | `running`, `floor`, `bucket`, `upgrade` (the install command) | Upgrade koto with the `upgrade` command and run the command again. |
| `version_floor_unreadable` | 3 | The bucket holds a key under `koto-floor.` this koto can't read (another format, or a malformed version), so it can't tell whether it meets the floor and writes nothing there. | `key`, `bucket`, `upgrade` | A newer koto may read it; otherwise an operator removes the key with `koto session floor lower`. |
| `version_floor_denied` | 3 | The bucket refused these credentials the listing of `koto-floor.` (401 or 403), so koto can't read the floor and writes nothing there. | `bucket` | Grant the credentials ListBucket on prefix `koto-floor.` and GetObject on its keys. |

```json
{"error":"version_floor_unmet: this koto is 0.57.2 and bucket team-sessions only accepts writes from 0.58.0 or later; nothing was written. Upgrade koto and run the command again (koto session floor show prints the floor); reads still work","code":"version_floor_unmet","applied":false,"running":"0.57.2","floor":"0.58.0","bucket":"team-sessions","upgrade":"curl -fsSL https://raw.githubusercontent.com/tsukumogami/koto/main/install.sh | bash"}
```

`applied` is `false` when the refusal came before the command wrote anything, which is the usual case. A floor raised while the command ran is caught when the command pushes. If the command had written something by then, `applied` is `true`, this host keeps what it wrote, nothing of it reached the bucket, and a koto at or above the floor pushes it later. If it had written nothing, `applied` is `false`. Running the same koto again only meets the same refusal.

A host reads the floor once per process and remembers it for five minutes in `cloud-floor.json` in the koto home, so a raised floor reaches every host within that window. When the floor listing gets no answer, nothing is refused: the command runs on this host, holds back every bucket write and ends `push_owed`, exit 3, as on an unreachable bucket. A listing cut off only by the few seconds koto gives a [holds pointer](../guides/cli-usage.md#holds-pointers) doesn't count: that pointer isn't sent, and the command's next write lists the floor anew. Under `--offline` only the remembered floor is read; the command is refused only when it says this koto is below the floor.

`koto session floor raise` has one refusal of its own: `floor_above_build`, exit 2, with `running` and `floor`, when this koto doesn't meet the version it was asked to raise the floor to. Run the raise from a koto at that version or later.

### push_owed and session_conflict

Under the cloud backend a write lands on this host first and is pushed to the bucket before the command prints its answer. When the bucket doesn't confirm a required object (the state log, the template, a context key, the context manifest or the version record), the command prints one of these objects on stdout in place of its answer and exits 3. A command that finds writes an earlier command left owed pushes them before it makes its own; if that push fails too, it writes nothing it was run for and prints the same object with `applied: false`. An unfinished line may have been cut off the log all the same, and then the `error` says so.

| Code | Exit | Meaning | Extra fields | Next step |
|------|:----:|---------|--------------|-----------|
| `push_owed` | 3 | The bucket couldn't be reached, or its copy of the state log kept changing under every try of the push (both `reason: unreachable`), or it refused the credentials (`reason: credentials_rejected`). `koto session flush` has two more, for a cause on this host: `concurrent_access` (another koto process held the session's log or its version record past the wait; this is a `reason` with exit 3, while the `concurrent_access` error code of `koto next` exits 1) and `local_failure` (the log's unfinished last line couldn't be cut off, because the disk is full or the log can't be written). With `applied: true` the write is on this host and owed to the bucket; with `applied: false` this command wrote nothing it was run for, because writes an earlier command made are still owed; the `error` says when it did cut an unfinished line off the log. | `reason`, `applied`, `session`, `state` (the state this host's log is in), `owed` (each object still owed: `{"object": "<class>"}`, or `{"object": "context", "key": "<key>"}`), `push_command` | Run `push_command` (`koto session flush <name>`) once the bucket is reachable (for `concurrent_access`, once the other process has ended; for `local_failure`, once the cause the `error` names is put right), then `koto next <name>` with no evidence to read the directive of `state`. Don't resubmit evidence the failed command carried when `applied` is true: it was applied, and the same evidence sent again is evaluated against the state it reached. |
| `session_conflict` | 3 | This host's copy of the session can't be pushed over the bucket's: the two logs diverged, or the bucket's version record has moved past the one this host last synced. `applied` says whether this command's own write is on this host. | `applied`, `session`, `state`, `owed`, `resolve_command` | Choose which copy stands with `koto session resolve <name> --keep local` (push this host's copy over the bucket's) or `--keep remote` (replace this host's copy with the bucket's), then run `koto next <name>` with no evidence. |

```json
{"error":"the write to session 'coord' is kept on this host, but the bucket didn't confirm it; run push_command to push what is owed","code":"push_owed","reason":"unreachable","applied":true,"session":"coord","state":"review","owed":[{"object":"state_log"},{"object":"version_record"}],"push_command":"koto session flush coord"}
```

```json
{"error":"another host wrote the bucket's copy of session 'coord' since this one last read it, so this command changed nothing; run resolve_command to choose which copy stands","code":"session_conflict","applied":false,"session":"coord","state":"review","owed":[{"object":"state_log"},{"object":"version_record"}],"resolve_command":"koto session resolve coord --keep <local|remote>"}
```

When the answer of a `koto next` would have shown a missing piece of the log, the object printed in its place carries the same `tail_cut`, and `tail_cuts` when there is more than one ([the CLI guide](../guides/cli-usage.md#next) says what to do about them). So does the refusal of a push, `session_migrated` for one. The next `koto next` doesn't show them again, unless this one was stopped before it could record that it showed them. When the `error` says that the command only cut an unfinished line off the log, evidence it was given wasn't written.

The `error` text is fixed: nothing the bucket or the endpoint said is in it, so no endpoint URL, key or signature reaches stdout. The cause is printed on stderr, except that `koto next` prints none when only the push it makes just before its answer fails. Optional objects (the summary, the name-index entry and pin records) may be listed in `owed`, but they never fail a command on their own; `koto status` lists them, and `koto session flush` pushes them. `koto session flush` exits 3 with `push_owed` while anything, required or optional, is still owed, and exits 0 with `"flushed": false` when nothing was.

A command that fails with an error of its own prints a `push_owed` object in its place only when it may have written something first; a tick that ran one of the workflow's commands counts as having written. A command that wrote nothing prints its own error with that error's exit code, whatever other commands left owed on the session. If the session still owes a push then, one line on stderr says so: `koto: session '<name>' still owes its bucket a push; run koto session flush <name>`. When `reason` would be `refused`, the line names no command, since a flush can't send that push. The line is left out when the command prints `session_conflict`, when the bucket refuses this koto's version, when a push was refused because the session was imported, rebound or superseded elsewhere, under `--offline`, when `--allow-store-mismatch` let the command write a session of another store, and when a person's answer is refused with `session_elsewhere` or `session_place_unread`. A command that wrote nothing and met another host's write prints `session_conflict` with `applied: false`. A command that succeeded still prints the object whenever a required object is owed at its end, also one another command left.

A `koto context add` that stored its content and then failed on the `context_added` event in this host's log prints an error of its own on either backend: exit 3, `{"error": ..., "command": "context add"}`, with no `applied` and no `push_command`. The `error` starts `context key '<key>' of session '<name>' is stored`, and the rest says what became of the event:

| The `error` says | What is there | Next step |
|------------------|---------------|-----------|
| the event `couldn't be written to the session's log`, ending `Run the same command again to add the event.` | The content; nothing of the event | Clear the cause it names (a full disk, a log that can't be opened), then run the same add again. It stores the same content and adds one event. |
| the event `couldn't be written to the session's log`, without that last sentence | The content; nothing of the event. The log ends in an unfinished line that koto couldn't cut off, or it holds a line koto can't read, so every later append is refused too, or its last line holds two events and koto had no room to split it | When the `error` itself says what to do, do that: when another koto command held the log, run the same add again once that one has ended. When the cause is a full disk, make room and run the same add again: it adds one event. Otherwise don't repeat the add, and don't flush. Report the session and the error. |
| the event `isn't in the session's log, which ends in an unfinished line` | The content, and part of the event in a last line without its end | Clear the cause it names, then run `koto session flush <name>`, which cuts that line off and says so in `tail_cut`. Once it exits 0, run the same add again: it stores the same content and adds one event. |
| the event `is in the session's log, but koto couldn't confirm that the log is on disk` | The content and the event | Don't repeat the add, which would write a second event. Under the cloud backend the log's push is still owed, and `koto session flush <name>` sends it. |
| `koto can't tell whether` the event `is in the session's log` | The content, and perhaps the event | Don't repeat the add, which could write a second event, and don't flush. Report the session and the error. |

The add leaves no push of the log owed for an event that isn't in it, unless it repaired the end of the log before it failed (a missing newline, events written on one line, or an unfinished line it cut off): that repair is a change of the log and stays owed. Whatever is owed, that repair, the content's upload or another command's write, the stderr line above says so and names a flush. Follow it unless the `error` is one of the two for which the table says not to flush: the log may then hold a finished line koto can't read, and a push would send that to the bucket as it is.

**A log that ends in an unfinished line.** A command that writes an event cuts such a line off first and leaves a `log_tail_cut` event in its place ([the CLI guide](../guides/cli-usage.md#a-log-that-ends-in-an-unfinished-line) has the rest). When it can't, its error starts `the log <path> ends in an unfinished line, <n> bytes after the event with seq <s>, which koto cuts off before it writes;` and ends with the reason:

| The `error` ends | Next step |
|------------------|-----------|
| `it can't take the lock <path> for that, so nothing was written. Make that a file koto can write and lock, then run the command again` | Do what it says. |
| `that failed, and the log is as it was: <cause>` | Clear the cause, a full disk for instance, then run the command again. |
| `another koto command, most likely a koto next, holds the log, so nothing was written. Run the command again once that one has ended` (with `koto next` in backticks) | Do what it says. |
| `the koto next that runs this command holds the log, so nothing was written. That tick cuts the line off with its own next write` (with `koto next` in backticks) | Nothing to do in the command; a write the workflow needs has to be made again after the tick. |

**`koto session flush` on such a log.** The flush cuts the line off without writing anything else, on either backend, and its answer has `tail_cut`: `{"bytes", "after_seq"}`. Its failures:

- The bucket couldn't be asked for a longer copy: nothing is cut, exit 3. With nothing else owed it prints `{"error", "command": "session flush"}`, whose `error` says that the log ``ends in an unfinished line, which wasn't cut because the bucket couldn't be asked for a longer copy; the log is as it was, so run `koto session flush <name>` again later``. With something owed it prints the `push_owed` object, whose `error` ends with that sentence.
- The line is cut and the push failed: the `push_owed` object has `tail_cut` beside its other fields, and its `error` says that this command only cut an unfinished line off the log. Run the flush again once the bucket answers.
- The line is cut and the push was refused with nothing left owed (a session imported elsewhere, say): `{"error", "command": "session flush", "tail_cut"}`, with the refusal's own exit code.
- The log can't be opened or read, for want of permission say: nothing is cut, exit 1 with that error, or the `push_owed` object with the error added when something is owed.

A finished line koto can't read, one that has its newline, is no unfinished line. The flush leaves it, and an unfinished line after it, and doesn't report it: the answer is the one for a log that is whole, exit 0. Under the cloud backend a log that is owed then goes to the bucket with that line in it. When an unfinished line follows it, that part isn't sent, the log stays owed, and the flush exits 3 with `push_owed`. The next command that writes an event names the line; report the session and that error.

A flush that fails in any other way has cut nothing either, unless its answer has `tail_cut`.

A last tick whose push failed keeps the session on this host instead of removing it, so nothing owed is lost.

A write checks the bucket's version record and migration marker before it lands. When either can't be read (the request fails, or the version record doesn't parse), the answer is unknown rather than "none": the write is kept on this host, nothing is sent to the bucket, and the command exits 3 with `push_owed`, `reason: unreachable` and `applied: true`. When the bucket's version is ahead of the one this host's copy was last synced at, the write is refused before it lands: `session_conflict` with `applied: false`. When the migration marker appears after the write landed here (another host imported the session in between), the bucket refuses the push: the command exits 2 with `session_migrated` in place of its answer (`koto next` in its error envelope on stdout, other commands with the message on stderr), and the write stays on this host only. Commands on one host update a session's version record one at a time; a command that waits more than ten seconds for another koto process to finish with it fails, saying the session's version record is locked and nothing was written. Run it again.

A command that moves objects in the bucket reports each object it couldn't move rather than reading the move as done. `koto session resolve <name> --keep remote` fetches every object of the bucket's copy before it writes anything here; when one fetch fails it exits 3 with `applied: false` and `objects` naming the keys it couldn't fetch, and this host's copy is left as it was. `koto rewind`, when it renames the children of a rewound state, finishes its move on this host; an object the bucket didn't take under the new name is owed there, and the command exits 3 with `push_owed`, `applied: true`, naming it in `owed`. Run `koto session flush <name>` once the bucket answers.

### session_follow_refused and session_replace_pending

Under the cloud backend a command that names a session another host replaced follows the name to the live session before it reads or writes anything (see [session replace in the CLI guide](../guides/cli-usage.md#session-replace)). When it can't, it changes no copy on this host and prints one of these objects on stdout, exit 2.

| Code | Exit | Meaning | Extra fields | Next step |
|------|:----:|---------|--------------|-----------|
| `session_follow_refused` | 2 | A place the name's replaces lead to doesn't check out (its prefix, session id, `root`, package digest or source don't match what the seal names), holds no log, comes round again, lies more than the hop limit away, or couldn't be read. The message says which. | `session`, `place` (`{prefix, name}`, where the walk stopped) | For a log that couldn't be read, run the command again. Otherwise tell the user: the bucket holds a place that wasn't written by a replace of this name. |
| `session_replace_pending` | 2 | The name's successor hasn't been released by the replace that made it. | `session`, `place`, `next` | Run `next` (`koto session replace <name>`) on the host that started the replace, then this command again. |

```json
{"error":"session_replace_pending: a replace of session 'coord' is in progress: its successor at 5d1c.../coord hasn't been released yet; run `koto session replace coord` again on host 'build-1', which started it, then this command again; nothing on this host was changed","command":"status","code":"session_replace_pending","session":"coord","place":{"prefix":"5d1c...","name":"coord"},"next":"koto session replace coord"}
```

`koto next` prints the code and message inside its error envelope, `{"error":{"code","message","details"},...}`, with `session`, `place` and `next` beside it.

A write refused with `session_superseded` because a replace sealed the session names the successor's place as `place` beside `superseded_by` and `superseded_by_session_id`. `session_unlocated` from another workspace names the live session's place in its message and in `locations`, after the prefix it asked.

### removal_unconfirmed and session_lookup_failed

Under the cloud backend a session is removed from the bucket first and from this host second, and a session is created only once koto knows the name is free. When the bucket doesn't answer, these commands stop instead of guessing, and print one of these objects on stdout, exit 3.

| Code | Exit | Meaning | Extra fields | Next step |
|------|:----:|---------|--------------|-----------|
| `removal_unconfirmed` | 3 | `koto session cleanup` or `koto session prune` couldn't confirm the session's removal from the bucket, so this host's copy is kept (`applied: false`). `reason` says why: `owed` (this host's copy still owes the bucket a required object, so it is the only whole copy and nothing was deleted), `delete_failed` (a delete failed; `remaining` lists the bucket's keys still there) `listing_failed` (the bucket's copy couldn't be listed, so nothing was deleted) or `copy_unreadable` (the header of the bucket's copy couldn't be read to confirm it is this session, so nothing was deleted). | `applied`, `session`, `reason`, `owed`, `remaining`; from `koto session prune`, `unconfirmed` (one entry per session kept, each with `name`, `reason`, `owed` and `remaining`) beside the usual report | With `reason: owed`, run `koto session flush <name>` first. Otherwise run the same removal again once the bucket answers. |
| `session_lookup_failed` | 3 | `koto init` or `koto session start` couldn't finish checking whether the bucket already holds a session under the name: the check timed out (`reason: timed_out`), the bucket couldn't be reached (`unreachable`) or answered the check with an error such as a 5xx or a 403 (`check_failed`). Nothing was created (`applied: false`), since the name may be in use. | `applied`, `session`, `reason`, `index` | Run the command again once the bucket answers. |

```json
{"error":"the bucket couldn't list the objects of session 'coord', so nothing was deleted and its copy here was kept; run the removal again once the bucket answers","command":"session cleanup","code":"removal_unconfirmed","applied":false,"session":"coord","reason":"listing_failed","owed":[],"remaining":[]}
```

A last tick (a `koto next` that reaches a terminal state koto would remove the session after) pushes its own writes first, then removes the session the same way. When that removal fails the tick still exits 0, since its own write is confirmed, and its answer says the session was kept: `"retention": {"retained": true, "reason": "removal_unconfirmed"}`. Run `koto session cleanup <name>` once the bucket answers.

A last tick run with `--offline` or `--allow-store-mismatch` sends no request, so it can't delete the bucket's copy, and its own transition is owed: it keeps the session the same way, exits 0, and reports `"retention": {"retained": true, "reason": "removal_unconfirmed"}` beside its `store` and `owed`. From the session's own store, run `koto session flush <name>`, then `koto session cleanup <name>`.

### The two exception flags

`--offline` and `--allow-store-mismatch` go before the verb (`koto --offline next ...`) and are read from the command line only: a configuration file or an environment variable naming them has no effect. A verb that writes an existing session takes either, and so does `koto init`. Under either, the command sends no request to any bucket (a person's answer still looks up where the asking session runs, see [decisions answer](#decisions-answer)), writes this host's copy only, appends a `store_exception_recorded` event to the session's log, and adds `store` (`local_only`, `exception`, `recorded`, `resolved`) and `owed` to its answer, exiting 0. The next command without the flag pushes what is owed, or fails with `session_conflict` if another host wrote the bucket's copy in the meantime.

`--allow-store-mismatch` lets a write through only on a session whose header records another store; `--offline` alone on such a session is still refused with `store_mismatch`. `koto session prune` takes `--allow-store-mismatch`: it judges a session of another store by the same retention rule as any other and removes this host's copy only, listing each one under `store_exceptions`. It sends no request for such a session to either bucket: its pin, its relations and its removal are read and made from this host's copy.

| Code | Exit | Meaning | Next step |
|------|:----:|---------|-----------|
| `invalid_usage` | 2 | Either flag on a verb that only reads, on `koto session cleanup`, `koto session flush`, `koto session resolve` or `koto workspace prune`, on a verb that names no existing session, with `--workspace`, or `--offline` on `koto session prune`. Nothing was read or changed. | Run the command without the flag. |

## Error conditions by command

### init

**Workflow already exists** — a session for this name already exists under `~/.koto/sessions/<name>/` (its `koto-<name>.state.jsonl` state file is present):

```json
{"error":"workflow 'my-workflow' already exists","command":"init"}
```

Rename the workflow or delete the existing state file.

With `--parent`, another command can take the name after this one registered the child in the parent's log. The message then adds that the parent's log keeps that registration, and names the parent.

**Invalid template** — the template file can't be compiled:

```json
{"error":"failed to parse template: missing required field 'initial_state'","command":"init"}
```

Run `koto template compile <path>` to see the full compilation error.

**Variable refused (exit code 2)** — a `--var` value, a default, or an omitted optional variable's empty value was refused. No session is created. Three refusals carry a machine-readable `code` beside `error` and `command`, so a caller can branch without matching the message:

| Code | Meaning | Extra fields |
|------|---------|--------------|
| `invalid_var` | The value fails the variable's declared `values:` or `pattern:`, or the character allowlist every value must pass. | `var`, `value`, `constraint` (`values:[a,b]`, `pattern:<re>`, or `allowlist`) |
| `duplicate_var` | The same key was passed twice. | `var` |
| `unknown_var` | The key isn't declared in the template. | `var` |

```json
{"error":"variable \"INTENT_FLAG\" value \"maybe\": does not satisfy pattern:^(continue|stop)?$","command":"init","code":"invalid_var","var":"INTENT_FLAG","value":"maybe","constraint":"pattern:^(continue|stop)?$"}
{"error":"duplicate --var key \"MERGE\"","command":"init","code":"duplicate_var","var":"MERGE"}
{"error":"unknown variable \"NOPE\": not declared in template","command":"init","code":"unknown_var","var":"NOPE"}
```

The `error` text for duplicate and unknown keys, and for an allowlist failure, is unchanged from earlier releases. A malformed `--var` (no `=`, or an empty key) and a missing required variable are also exit 2, with no `code`.

**Entry-flag refusals** — `--vars-file`, `--attach-live`, `--replace-terminal` and `--koto-leg` (see the [CLI usage guide](../guides/cli-usage.md#entry-flags)) add these codes, all exit 2 and all with nothing written:

| Code | Meaning | Extra fields |
|------|---------|--------------|
| `invalid_usage` | An unusable flag combination (`--vars-file` with `--var`; an entry flag with `--from-stdin` or `--parent`) or a malformed `--koto-leg`. | |
| `invalid_vars_file` | The vars file is missing, a symlink, not a regular file, over 64 KiB, or not a JSON list of string pairs. | |
| `session_live` | `--replace-terminal` without `--attach-live` found a running session. | `state` |
| `session_terminal` | `--attach-live` without `--replace-terminal` found a finished session. | `state` |
| `template_mismatch` | `--attach-live` found a session built from another template file. | `recorded`, `requested` |
| `origin_mismatch` | `--attach-live` found a session from another worktree, session store or bucket, or one with no origin record. A session the local store started is not refused under the cloud backend from the same anchor and sessions directory: it is uploaded and adopted. Use another session name, or run the command from the directory the session belongs to (against its own session store when only the store differs); a session with no origin record can also be finished with the koto version that started it. | `recorded`, `requested` |
| `var_mismatch` | An explicitly passed non-`rebind` variable differs from the session's recorded value. | `var`, `recorded`, `requested` |
| `replace_held_live` | `--replace-terminal` found a finished session the retention rule keeps, so it would move aside, but a descendant in its subtree is still running, waits to promote its result to a request leg, or can't be read. | `live` |
| `session_replaced` | `--replace-terminal` named a session an older koto closed as replaced by another run (its log holds a fence marked `replaced`). It reads finished, but a fresh run under its name would stand beside its replacement, so nothing is judged, moved or removed. Continue in the session `newest` names. Under `--koto-leg` the leg records `session-replaced`. | `replaced_by`, `newest` |

`--replace-terminal` can also fail after its checks, with exit 1:

| Code | Meaning | Extra fields |
|------|---------|--------------|
| `replace_failed` | The finished session couldn't be replaced: removing a released one failed, or moving a kept one aside failed partway (a rename, a header rewrite, or under the cloud backend a copy, a push or a name check). A failed move is undone first, with the original headers restored, so nothing is replaced. When even the undo fails, `stranded` lists the renames left in place, as `{"from", "to"}`; those sessions stay readable under their new names. | `stranded` (only when an undo failed) |

Under `--koto-leg`, the leg checks `koto request attach` makes refuse with the same codes as that verb (`request_closed`, `leg_abandoned`, `input_mismatch`, and the rest in [Request errors](#request-errors)), in this flat `init` envelope with an optional `details` list; a lost bind race can also end in `lock_contention` (exit 1). On the entry-flag path a template that doesn't resolve or compile carries its kind as a code too (`template_not_found`, `template_compile_failed`, exit 1).

```json
{"error":"variable \"INTENT_FLAG\" is fixed for this session: recorded \"stop\", requested \"continue\"","command":"init","code":"var_mismatch","var":"INTENT_FLAG","recorded":"stop","requested":"continue"}
```

**Superseding a replaced run (exit code 2)** — `koto init <succ> --continues <pred> --supersede` refuses a `<pred>` whose log holds a fence marked `replaced`, written when an older koto closed the run in favour of another, whichever session that fence names, `<succ>` included: the run was closed, not continued, so no supersede can take it over or finish on it. Code `session_replaced`, with `replaced_by`, `newest` and `actor` beside it, and nothing written. A plain supersede fence naming another session still refuses `superseded_by`.

---

### next

The `next` command has two error paths:

1. **Pre-dispatch I/O errors** use the flat format (`{"error": "...", "command": "next"}`). These fire before the dispatcher runs -- corrupt state files, missing templates, hash mismatches.
2. **Domain errors** use a structured format with a code, message, and optional field-level details. These come from the dispatcher and validation logic.

#### Structured domain errors

Domain errors use this shape:

```json
{
  "error": {
    "code": "invalid_submission",
    "message": "evidence validation failed",
    "details": [
      {"field": "decision", "reason": "required field missing"}
    ]
  }
}
```

The `details` array is empty when the error isn't field-specific. The fourteen error codes:

| Code | Exit | Meaning |
|------|:----:|---------|
| `gate_blocked` | 1 | One or more command gates failed or timed out, or `koto next --to` was refused because the edge to its target depends on an `overridable: false` gate whose current result doesn't satisfy that edge (the message and `details` name the gate; nothing is appended). Transient -- may resolve on retry. |
| `integration_unavailable` | 1 | The state declares an integration but no runner is available. Transient. |
| `concurrent_access` | 1 | Another koto command holds the session's `tick.lock` exclusive (a directory change, a move or an import of the session), and still held it when the tick's 30-second wait ran out. Nothing was written. Transient -- wait and retry. Two `koto next` calls on one session share the lock and don't refuse each other. |
| `invalid_submission` | 2 | The `--with-data` payload is malformed, too large, or fails schema validation. Caller must fix the payload. |
| `precondition_failed` | 2 | A logical precondition wasn't met: `--with-data` and `--to` used together, `--to` targets an invalid state, the state has no `accepts` block, or a session's recorded execution directory or recorded `PATH`, `HOME` or `XDG_CONFIG_HOME` points inside a folder koto keeps session data or compiled templates in. No command runs. |
| `terminal_state` | 2 | Evidence was submitted to a terminal state. The workflow is already done. |
| `workflow_not_initialized` | 2 | No state file found for the given workflow name. |
| `template_error` | 3 | A structural template problem: cycle detected, chain limit reached, ambiguous transition, dead-end state, unresolvable transition, or unknown state. Also a session whose log records its compiled template at a path that is neither in the template cache nor the session's own copy; the message names the path. |
| `persistence_error` | 3 | A disk I/O failure while reading or writing the state file. |
| `execution_anchor_mismatch` | 2 | The tick ran from a directory that is neither the session's execution anchor nor beneath it. The message names the bound directory. Run `koto next` from there, or, if the checkout moved, `koto session update <name> --execution-dir <dir>`. |
| `execution_anchor_unresolvable` | 3 | The session's recorded execution anchor names nothing on this machine -- the checkout was deleted or the session moved machines. Point the session at where the tree is now with `koto session update <name> --execution-dir <dir>`. |
| `capture_unset` | 3 | A state's instruction text, or a field of one of its gates, reads a `capture_stdout_as` name that no state delivered on this run. That includes a non-overridable gate `koto next --to` evaluates. The message names the value and the state that produces it. |
| `nested_invocation` | 2 | The tick was started from inside a command koto is running. Take the `koto next` call out of the command. |

Exit code 1 means transient -- the agent can retry without changing its behavior. Exit code 2 means the agent must change something (fix the payload, pick a different target, etc.).

#### Exit code mapping

| Exit code | Category | When |
|:---------:|----------|------|
| 0 | Success | Normal response (any variant) |
| 1 | Transient | `gate_blocked`, `integration_unavailable`, engine I/O errors |
| 2 | Caller error | `invalid_submission`, `precondition_failed`, `terminal_state`, `workflow_not_initialized`, `execution_anchor_mismatch`, `nested_invocation` |
| 3 | Infrastructure | Corrupt state file, template hash mismatch, template parse failure, `execution_anchor_unresolvable`, `capture_unset` |

#### Execution anchoring

A session records the directory it was created in and every tick is checked against it. Both refusals below happen before the template is read and before any gate or action closure exists, so neither runs a command, evaluates a gate, or moves the workflow.

**Wrong tree (exit code 2)** -- the tick ran from a directory that is neither the anchor nor beneath it:

```json
{"error":{"code":"execution_anchor_mismatch","message":"workflow 'my-workflow' is bound to \"/home/dev/repo\"; `koto next` must run from that directory or one beneath it, not /tmp/elsewhere. Run `koto session update my-workflow --execution-dir <dir>` if the checkout moved","details":[]}}
```

Standing in a subdirectory of the anchor is fine -- the tick is accepted and its commands still run at the anchor itself, so a command means the same thing from anywhere in the tree.

**Anchor does not resolve (exit code 3)** -- the recorded directory names nothing on this machine:

```json
{"error":{"code":"execution_anchor_unresolvable","message":"workflow 'my-workflow' is bound to \"/home/dev/repo\", which does not resolve on this machine (host-7); run `koto session update my-workflow --execution-dir <dir>` if the checkout moved","details":[]}}
```

The two codes are separate because the repairs differ: change directory for the first, point the session at the tree's new location for the second.

Both messages name `koto session update <session> --execution-dir <dir>`, which sets the directory the session runs in. It runs from any directory, and it records the change as an `execution_dir_changed` event. The wrong-tree refusal can also be repaired by simply running from the anchor; the unresolvable one cannot, so the update is its only repair short of restoring the tree. Route on the code rather than the message text.

Anchor comparison is byte-exact over `fs::canonicalize` output. That resolves `.`, `..`, and symlinks and strips trailing slashes, so a symlinked path and a trailing-slash variant of the anchor both satisfy it. It does not case-fold: a path differing only in case names a different directory and is refused, on every platform including case-insensitive filesystems.

Anchoring binds where a session's commands *start*. It does not bound what a command reaches once running -- a command can name absolute paths or change directory, and nothing here stops it.

#### An undelivered capture (exit code 3)

A state can declare a name for its command's output with `capture_stdout_as`, and a later state can read that name in its instruction text. The name is not an init-time variable, so nothing materializes it: if the run reaches the reading state without passing through the state that produces it, there is no value.

```json
{"error":{"code":"capture_unset","message":"state 'report' reads {{BRANCH}}, which state 'detect' delivers with capture_stdout_as; this run has not entered that state, so the value is unset","details":[]}}
```

The tick stops rather than rendering an empty string or the raw `{{BRANCH}}` token, either of which would put a placeholder into an agent's instructions. A name no state declares at all is caught earlier, when the template compiles. The fix is usually in the template: route through the producing state, or move the reference to a state that always follows it.

A failed *delivery* is a different thing and does not use this code. When the command runs but its output cannot be delivered -- it is empty, it exceeds 4096 bytes, or it holds a character the value allowlist forbids -- the tick stops at the state that ran the command, through the ordinary blocked response with an `__action__` condition whose `failure_kind` is `capture_failed`.

#### A tick inside a tick (exit code 2)

`koto next` runs a state's `default_action` and its command gates as child processes. Each one runs in the session's recorded command environment, not the tick's, and koto sets `KOTO_TICK_SESSION` in it, naming the session it is advancing (see [What a command's environment is](../guides/default-action-authoring.md#what-a-commands-environment-is)). A `koto next` that finds that variable already set was started from inside one of those commands, and refuses:

```json
{"error":{"code":"nested_invocation","message":"koto next cannot run inside a command koto is running: this process inherited KOTO_TICK_SESSION from a tick on session 'my-workflow'. A nested tick advances the workflow while that tick goes on reporting the state it started with, so the caller is told the session is somewhere it has already left. If this is a template's command, remove the `koto next my-workflow` call -- the enclosing tick is what advances the session. If that tick has already exited and this process outlived it (a command that detaches with setsid or backgrounds itself does), clear the marker: `KOTO_TICK_SESSION= koto next my-workflow`.","details":[]}}
```

The refusal is not about wasted work. A nested tick appends to the same event log the outer tick is halfway through processing: it really does advance the session, and the outer tick then finishes against the snapshot it started with and reports a state the workflow has already left. That is a wrong answer rather than a missing one, so nothing else surfaces it.

Two things this does *not* cover. It refuses `koto next` only -- `koto context`, `koto status`, and the rest run from inside a command as before, and reading or writing context on the loop-back edge of a state stays a supported pattern. And it is scoped to the process tree, not to the session name: a tick on some *other* workflow is refused too, because a chain that ticks back into the outer session through a second one lands on the same defect.

`KOTO_TICK_SESSION` is a marker, not an input. Nothing reads it to decide which session to act on.

It also carries no liveness, and the message deliberately does not claim otherwise. koto kills a timed-out command by its process group, so a command that detached itself first -- `setsid`, or a backgrounded subshell -- survives, and keeps the marker for as long as it lives. A `koto next` that process runs after the tick exits is refused in the name of a tick that is already gone. Adding a pid and a liveness probe would trade that for pid-reuse ambiguity, and no shipped template detaches, so the marker stays a plain inherited flag and the way out is documented instead: a blank value counts as absent, so `KOTO_TICK_SESSION= koto next <name>` clears it for one invocation. The refusal message says so itself, because whoever hits this cannot read this page from inside the failing process. Check `koto status` on the session the message names before reaching for it -- inside a command that really is under a live tick, clearing the marker re-opens the defect.

#### Command failure kinds

A command koto runs -- a state's `default_action` or a command gate -- reports *why* it failed under a `failure_kind` key. This is not a `next` error code: the tick answers with an ordinary blocked response rather than an error envelope. It is still the machine-readable discriminator to read, because three of these kinds share `exit_code: -1` and telling them apart by searching stderr for "timed out" is exactly what the key exists to replace.

| Kind | Meaning |
|------|---------|
| `nonzero_exit` | The command ran to completion and exited non-zero. |
| `timed_out` | The command did not finish within its timeout, so its process group was killed. Whatever it wrote before the kill is still reported. |
| `spawn_failed` | No child process was ever started. Also covers an action refused before the spawn: a `working_dir` that is absolute, or one that resolves outside the session's execution anchor. |
| `wait_failed` | The child started but waiting on it failed, so no exit status was ever obtained. |
| `capture_failed` | The command exited zero but its stdout could not be delivered under the state's `capture_stdout_as` name. Action failures only; a gate has nothing to capture. The `capture_error` object alongside it names the case: `empty`, `redacted`, `too_large`, or `disallowed_character`. `redacted` means the output held a known credential, which koto replaced with a `[REDACTED:<source>]` marker; its `source` names the variable or setting the credential came from, never the value. |

The vocabulary is the same on the two surfaces it appears on. What sits beside it is not.

**On a blocked `koto next` response**, inside the `__action__` blocking condition an action failure produces:

```json
{"name":"__action__","type":"action","status":"failed","category":"corrective","agent_actionable":false,
 "output":{"state":"lint","command":"cargo clippy","failure_kind":"nonzero_exit","exit_code":1,"stdout":"","stderr":"...","truncated":false}}
```

`exit_code` is present here only for `nonzero_exit`. Three of the others never obtained a status at all, and reporting the synthetic `-1` would be the conflation `failure_kind` exists to end; a `capture_failed` command exited zero, so it has no failing status to report either. The condition's `status` narrows the same way: `failed` for `nonzero_exit` and `capture_failed`, `timed_out` for a timeout, `error` for a spawn or wait failure. Route on `failure_kind`, not on `status` -- two kinds share `failed`.

**In command-gate evidence**, on the `output` object of a `gate_evaluated` event and of a recorded override. `exit_code` is always present there, `-1` for the three kinds that never got a status. The key is additive: the passing and plain-failing shapes are unchanged, and the `{"exit_code": -1, "error": "timed_out"}` a timeout has always produced still carries its `error` field, so nothing reading `error` moves.

An action failure that got as far as running writes a `default_action_executed` event before the tick stops. A `working_dir` rejection does not, because no command ran.

#### Pre-dispatch I/O errors

These still use the flat format and aren't domain errors:

**Corrupt state file (exit code 3)** -- the state file exists but can't be parsed. This covers empty files, invalid JSON, and sequence number gaps:

```json
{"error":"state file corrupted: sequence gap at line 4: expected seq 3, got 5","command":"next"}
```

Inspect the file directly. The first line should be a header with `schema_version`, and each subsequent line should be a valid event with a monotonic `seq` number. An unfinished final line (e.g., from a crash) doesn't trigger this error: reads leave it out, and the next command that writes to the session [cuts it off](../guides/cli-usage.md#a-log-that-ends-in-an-unfinished-line). A line that has its end and can't be read does, wherever it stands.

A state file whose first line is an event rather than a header says so:

```json
{"error":"state file corrupted: state log has no header: its first line is a `context_added` event (seq 1). The session was never initialized, or its log was recreated after the session was removed, and nothing in the log can rebuild it","command":"status"}
```

Earlier releases could write such a log when `koto context add` targeted a session that had no log (koto#236). Nothing in it can be recovered, and koto refuses to append to it. To clear it, move the state file (`koto-<name>.state.jsonl`) out of the session directory. Leave the `ctx/` directory in place, so the context already stored there survives. A batch child is then spawned again by its parent's scheduler; any other session can be started again with `koto init`. Under the cloud backend, remove the headerless copy from the remote store too, or the next read pulls it back down.

**Template hash mismatch (exit code 3)** -- the compiled template on disk doesn't match the hash recorded at init time:

```json
{"error":"template hash mismatch: header says abc123 but cached template hashes to def456","command":"next"}
```

Reinitialize the workflow to pick up the new template.

**No events in state file** -- the state file has a header but no event lines:

```json
{"error":"state file has no events","command":"next"}
```

---

### rewind

**Corrupt state file (exit code 3)** -- same as `next` above.

**Already at initial state** -- only one state-changing event exists, so there's nothing to rewind to:

```json
{"error":"already at initial state, cannot rewind","command":"rewind"}
```

**Workflow not found:**

```json
{"error":"workflow 'my-workflow' not found","command":"rewind"}
```

---

### session replace

Every refusal prints on stdout and writes nothing that a later run depends on:

```json
{"error":{"code":"replace_not_alone","message":"...","sealed":false,"stage":"checking","ties":[{"kind":"child","session":"n.c","detail":"..."}]},"command":"session replace"}
```

`sealed` says whether the source carries a seal; `stage` is the stage the refusal came from. `successor` names the session to continue in, and `next` the command to run again, with every option it was given, where they apply. `children` lists each name `--child-gone` couldn't take, as `{name, status, detail}`.

| Code | Exit | When |
|------|------|------|
| `replace_not_alone` | 2 | the source has a tie; `ties` lists every one (`child`, `child_missing`, `dispatched`, `parent`, `request_leg`, `question`, `waiter`, `background`, `copies`). `child_missing`, under the cloud backend only, is a child the source's log registers that the bucket has no log for, so it may still be running on a host that couldn't upload it; `detail` gives the prefixes it was looked for under and, for a name several sessions had, which ids are missing. Check that host; only a child known to have stopped is passed with `--child-gone`. `copies` is one of the areas a replace doesn't carry yet, named in `area`: the children's decision copies, a start-copy's completion marker, or its owed signal. There's no way round it yet: the first two don't clear by waiting or running again ([koto#1155](https://github.com/tsukumogami/koto/issues/1155)). With `stage: "sealing"`, a copy landed while the source was being copied; nothing was sealed and the attempt is gone |
| `replace_child_not_missing` | 2 | `--child-gone` named a child that isn't missing from the bucket, or a name one of whose sessions is running or can't be read: `children` gives each one's `status` (`running`, `finished`, `unreadable` or `not_registered`), and nothing was written. With `stage: "sealing"`, a named child reached the bucket during the copy; nothing was sealed and the attempt is gone |
| `replace_source_sealed` | 2 | the source was already replaced; `successor` names its successor. Also when another run replaced it from a later point while this one waited. With `next`, an earlier replace on this host into `successor` hasn't finished and this run named another `--as`: run `next`, then this command again |
| `replace_source_superseded` | 2 | the source was superseded with `koto init --supersede`; `successor` names the session that took it over |
| `replace_source_migrated` | 2 | the source was imported into another workspace, or an import's takeover of it is half done. Under the cloud backend, `import: "unfinished"` says an import may still be under way or has moved the source; an import that lands after the seal also refuses this way, after the seal is withdrawn and the successor deleted; when some of the successor couldn't be deleted the message says so, and running the same replace again deletes the rest |
| `replace_source_is_anchor` | 2 | the source is an anchor, which is never replaced |
| `replace_name_taken` | 2 | the `--as` name is in use, or names a child or an epoch branch; nothing was sealed. Under the cloud backend, also when another replace holds the name's claim, when the bucket still holds a moved session's marker or the records of a continued one there, or when this machine holds another session at the successor's name, even one the bucket doesn't have yet. With `sealed: true`, another session took the successor's name after the seal: that session is untouched, the successor is kept, and `next` is the command that finishes the replace once the name is free |
| `stale_state` | 2 | `--expect-state` doesn't match the source's state |
| `replace_unsupported` | 2 | `--from`, `--trust-template` or `--child-gone` under the local backend, `--template` without `--restart`, a bucket that doesn't support conditional writes, or a filesystem that can't swap two directories in one step (use `--as`) |
| `replace_floor_unmet` | 2 | under the cloud backend, the bucket's version floor is missing, can't be read, or is below the release whose readers honour a replace. Nothing was sealed and the attempt is kept; `next` is the command that finishes it once the floor is raised with `koto session floor raise` |
| `session_not_found` | 2 | no session has that name |
| `session_busy` | 1 | another replace of the name, a tick, or a command holding the source's state log or context manifest stayed busy past `--wait`; nothing was sealed. Run it again |
| `replace_unreadable` | 3, or 1 | a part of the source can't be read or doesn't match what its log says: a key file that is missing or whose hash or size differs from its last add (the message names the key), an unfinished last log line (the message names `koto session flush <name>`, which cuts it off; then run the replace again), a compiled template whose hash differs from the header's, a copy that reads back different, under the cloud backend a child whose log or compiled template can't be read from the bucket, so whether it still runs isn't known (the message names the child), or a decision record written since the cut that can't be read after the seal (`sealed` is true, and running the same command again carries it). Under the cloud backend koto reads the bucket's copy of the log, which a flush doesn't put right, and the message names no command. It says that the log `can't be read from the bucket`, then `the bucket's log of '<name>' event <N> doesn't parse: ...` or `the bucket's log of '<name>' the state file is not UTF-8`. An unfinished last line and a damaged finished one both give these messages, and they don't show which it is, so a person has to look. Under that backend it exits 1 when the bucket couldn't be reached, throttled the request or answered with a server error; run it again. Refused credentials exit 3 |
| `persistence_error` | 3 | a write failed; with `sealed: true` the next `koto session replace` finishes the run |

A run that finds another replace already finished from the same point of the log exits 0 with `winner` naming the successor, rather than refusing.

---

### session update

The deprecated `koto session rebind` refuses in the same cases with the same exit codes, and its refusals carry `"command": "session rebind"`.

`koto session update` needs `--intent`, `--execution-dir` or both; with neither, clap refuses it as a usage error, exit 2. An unknown session, an `--execution-dir` that names nothing or names a file, or an intent over 1024 characters is refused on stderr with exit 1, and nothing is written.

While a `background: true` run of the session is in flight, `--execution-dir` refuses on stdout, exit 2, with the run's id beside the code; wait for the run to end, or `koto cancel` the session, then run the update again:

```json
{"error":{"code":"background_run_in_flight","message":"...","run_id":"..."},"command":"session update"}
```

A tick in progress is waited for, within the same bound a tick waits for another. Past that bound the update refuses on stdout with `concurrent_access`, exit 1, and nothing is written; run it again once the tick finishes:

```json
{"error":{"code":"concurrent_access","message":"session 'deploy' has a tick in progress, ..."},"command":"session update"}
```

Under the cloud backend, a session an older koto created that koto can't locate refuses with `session_unlocated`, exit 2, before anything is written. A push the bucket doesn't confirm exits 3 with `push_owed`, the update having finished on this host. `--workspace` refuses first, with `workspace_read_only`, and `session_migrated` keeps its flat shape.

---

### session new-home-id

| Code | Exit | Meaning | Extra fields | Next step |
|------|:----:|---------|--------------|-----------|
| `new_home_id_not_needed` | 2 | The koto home has no id yet, or its id file is in order and `--replace` wasn't given. A file in order that the system gives no identifier to check against counts too, as does a file koto can't open; both read `unreadable`. Nothing was changed. | `home_id_state` (`ok`, `no_system_identifier`, `unreadable` or `none`) | Usually nothing. At `unreadable`, bring the system's identifier back or mend the access to the file, whichever the message names. At `none`, the next `koto init`, `koto next`, `koto rewind`, `koto session import` or question raised in the home makes the id. On a home a person knows to be a copy, and never on the original, `--replace` gives a new id. |

When the new file can't be written, the command exits 1 with the flat `error` and `command` shape, and the old file stays as it was.

### context add and context remove

**Workflow not found (exit code 2)** -- the session has no state log, so there is nothing to append the event to. That covers a name that was never initialized, a session removed by terminal cleanup, a child moved by its parent's `koto rewind`, and a batch child that is still `pending` or `blocked`. Nothing is written, not even the context content:

```json
{"error":"workflow 'parent.task-b' not found","command":"context add"}
```

Pick a session that has started. For a batch child, wait until its `outcome` is `running`, or pass the input through the task entry's `vars`.

**Reserved key (exit code 2)** -- the key's first component is `koto`, in any case. That area holds koto's own records about the session, such as dispatched-by links, and only koto writes it. Nothing is written or removed:

```json
{"error":"context key 'koto/links/dispatched-by/a' is under the reserved prefix 'koto/': only koto writes keys there, so `koto context add` and `koto context remove` refuse them","command":"context add"}
```

Pick a key outside `koto/`. To record a dispatcher, run `koto session link`.

**Corrupt state file (exit code 3)** -- same as `next` above, including a log with no header. Nothing is written.

**The content couldn't be stored (exit code 3)** -- `context add` couldn't write the content on this host, because the disk is full for example. The key keeps the value it had, or stays absent, and nothing is sent to the bucket or left owed for this write:

```json
{"error":"failed to write content file: /home/u/.koto/sessions/review/ctx/k.md: No space left on device (os error 28)","command":"context add"}
```

The cause stands at the end of the message. When it's a full disk, make room and run the same `context add` again. In a write window or a tick's command, a full disk can also stop the file that opens the batch, and the message then names that file.

A `context add` that is killed before it stored the content leaves the old value too. Under the cloud backend that value can then be sent to the bucket once more, whole. If this host had only read the session until then, that can replace a newer value from another host.

---

### context exists

**Not a usable context key (exit code 2)** -- the argument does not satisfy the
context-key grammar, so the store was never asked. This is distinct from exit 1,
which means the key is usable and absent, and it is the one case that used to be
indistinguishable from an ordinary absence:

```json
{"error":"context key \"Weekly Planning-note\" is not usable: context key contains invalid character ' ' in component 'Weekly Planning-note'; allowed: letters, digits, '.', '_', '-'\n  remedy: a variable value may hold a space, ':', '@' or '+'; a context key may not. Where the key comes from a {{KEY}} reference, check what that reference resolved to -- an unset optional variable leaves nothing behind","command":"context exists"}
```

Exit 2 is the caller-must-fix-the-input class, the same one `invalid_submission`
and `precondition_failed` use. A context gate reports the same condition through
its own evidence rather than an exit code, with the same message in the `error`
field. Exits 0 and 1 print nothing; only this case produces a body.

---

### overrides record

Most `overrides record` errors use the flat format: an unknown gate, invalid
`--with-data` JSON, a payload over the size limit, or a gate with no default to
apply. One condition carries a typed code.

**`gate_not_overridable` (exit code 2)** -- the gate is declared
`overridable: false` in the template, so no override can force it. The refusal
comes before `--with-data` is read or parsed, so it is the same with no payload,
an inline payload, an `@file.json` payload, or one that wouldn't parse. Nothing is
appended to the state log:

```json
{"error":{"code":"gate_not_overridable","message":"gate 'merge_route' in state 'merge_decide' is declared overridable: false and cannot be overridden; satisfy the gate itself, then run koto next","gate":"merge_route","state":"merge_decide"},"command":"overrides record"}
```

Satisfy the gate's real condition and call `koto next`; the gate is evaluated
for real on every tick. The same gate reports `agent_actionable: false` in
`blocking_conditions`. An override for such a gate that is already in the log
(written by an older koto, or by hand) is ignored at evaluation time.

---

### decider answer

`koto decider answer` records the agent's answer to a decider-check criterion
the decider gave no verdict on. A missing session prints the flat format with
exit 1. A session log that can't be read exits with the code its read error
carries, and an unreadable template exits 3, as `koto overrides record` does.
Six refusals carry a typed code, each with exit code 2 and nothing appended
to the state log. The `error` object names the `gate`, the
`criterion` and, once the session is loaded, the `state`.

**`invalid_answer`** -- `--answer` is not `pass`, `fail` or `unclear`. Checked
before the session is read:

```json
{"error":{"code":"invalid_answer","message":"answer 'yes' is not one of pass, fail or unclear","gate":"comments","criterion":"comment_reason"},"command":"decider answer"}
```

**`unknown_criterion`** -- the current state has no decider check with that
name, or the check declares no such criterion:

```json
{"error":{"code":"unknown_criterion","message":"state 'review' has no decider check 'nope' with a criterion 'comment_reason'","gate":"nope","criterion":"comment_reason","state":"review"},"command":"decider answer"}
```

**`no_fallback`** -- the criterion hasn't fallen back to the agent in this
visit to the state: no `decider_fallback` names it since the session last
arrived there, so there's nothing to answer. Run `koto next` and read the
response; only a criterion listed under the check's `output.awaiting` takes an
answer:

```json
{"error":{"code":"no_fallback","message":"criterion 'comment_reason' of 'comments' has not fallen back to you in this visit to 'review': only a criterion the decider gave no verdict on takes your answer","gate":"comments","criterion":"comment_reason","state":"review"},"command":"decider answer"}
```

For a check that grades units, `no_fallback` also means the `--unit` key was
printed by the check's latest evaluation but has no pending fallback for the
criterion there: the decider gave that unit a verdict.

**`unit_required`** -- the criterion's pending fallbacks in the check's latest
evaluation name units, and no `--unit` was given. Answer one unit at a time,
with the `--unit <key>` the waiting finding's command carries:

```json
{"error":{"code":"unit_required","message":"criterion 'ac_binary' of 'ac_binary' is waiting on your answer for units; name the unit with --unit, as the waiting finding does","gate":"ac_binary","criterion":"ac_binary","state":"review"},"command":"decider answer"}
```

**`unit_not_expected`** -- `--unit` was given, but the check doesn't grade
units, or the criterion's pending fallbacks in its latest evaluation name none
(an extraction that failed, say). Answer without `--unit`:

```json
{"error":{"code":"unit_not_expected","message":"criterion 'comment_reason' of 'comments' isn't waiting on a unit; answer without --unit","gate":"comments","criterion":"comment_reason","state":"review"},"command":"decider answer"}
```

**`unknown_unit`** -- the `--unit` key isn't one the check's latest evaluation
printed, including a unit that has since left the extraction's output:

```json
{"error":{"code":"unknown_unit","message":"the latest evaluation of 'ac_binary' printed no unit 'ac-99'; run koto next and answer a unit its waiting findings name","gate":"ac_binary","criterion":"ac_binary","state":"review"},"command":"decider answer"}
```

### decisions answer

Under the cloud backend a person's answer (`--prompt`, `--typed` or `--program`) is recorded only in the koto home where the asking session runs. koto looks that up before it checks anything else about the question or the answer. When the session runs elsewhere, or koto can't tell, nothing is written, here or in the store, and one of these objects is printed on stdout. See [where a person's answer is recorded](../guides/cli-usage.md#where-a-persons-answer-is-recorded).

| Code | Exit | Meaning | Extra fields | Next step |
|------|:----:|---------|--------------|-----------|
| `session_elsewhere` | 2 | The asking session, or the newest one continuing or replacing it, runs in another koto home. | `session` (the one that was looked up), `machine` (the other machine's name, or `null` when it isn't known) | Give the answer on the machine where the session runs. When the message says so, this koto home may have got a new id since the session's last step: run `koto next <session>` here once, then answer again. |
| `session_place_unread` | 3 | koto can't tell where the session runs. | `session`, `reason` (`unreachable`, `timeout`, `throttled`, `denied`, `unreadable` or `copied_home`) | At `unreachable`, `timeout` and `throttled`, try again later. At `denied`, check this machine's access to the store. At `unreadable` waiting doesn't help: do what the message says. At `copied_home` a person runs `koto session new-home-id` on the copy. |

`unreadable` covers a session whose log is in two places of the store, a name under which the store holds another session than this machine does, a session whose place another one took that koto didn't find, a session whose log the store held and no longer does, and a question whose session's log is neither on this machine nor in the store under the folder the command runs in. `timeout` comes within 6 seconds of the command's start. An answer to a session of a shared store needs that store's settings; without them the command exits 3 with `store_mismatch`. An answer a session gives itself, a settle and a withdrawal never get these codes, and neither does an answer in a local store.

---

### disputes record

`koto disputes record` records that a rule's finding at a gate is wrong,
without changing any outcome. A missing session prints the flat format with
exit 1 and appends nothing, and so does an append that fails. A session log
that can't be read exits with the code its read error carries, and a log
whose current state can't be derived exits 3. Three refusals carry a typed
code, each with exit code 2 and nothing appended to the state log. The
`error` object names the `gate` and, when it is known, the `state`. A `--by`
other than `agent` or `person` is refused by the argument parser, also with
exit code 2.

**`invalid_rule`** -- `--rule` is empty or longer than 128 bytes:

```json
{"error":{"code":"invalid_rule","message":"--rule must be 1 to 128 bytes; got 0","gate":"lint"},"command":"disputes record"}
```

**`invalid_reason`** -- `--reason` is empty or longer than 1,000 bytes:

```json
{"error":{"code":"invalid_reason","message":"--reason must be 1 to 1000 bytes; got 0","gate":"lint"},"command":"disputes record"}
```

**`gate_not_evaluated`** -- the session's log holds no settled evaluation
of the gate in the named state, the current state unless `--state` names
another: no `gate_evaluated` with an outcome other than `pending` (or, for
`__action__`, no `default_action_executed`). A polling gate that has only
answered pending, or a decider check only waiting on the agent, has judged
nothing yet:

```json
{"error":{"code":"gate_not_evaluated","message":"gate 'lint' has no settled evaluation logged in state 'work': only a check koto evaluated to an outcome can be disputed, not one still pending","gate":"lint","state":"work"},"command":"disputes record"}
```

---

### review record

`koto review record` records document review events as telemetry, without
changing any outcome. A missing session prints the flat format with exit 1
and appends nothing, and so does an append that fails. A session log that
can't be read exits with the code its read error carries, and a log whose
current state or template can't be read exits 3. Every other refusal carries
a typed code, exits 2 and appends nothing, so one invalid entry refuses the
whole batch. The `error` object carries `entry`, the 0-based index of the
`--file` entry at fault, and `field`, the flag or key, when they apply. No
message repeats a value the caller gave.

**`session_terminal`** -- the session is at a terminal state or was
cancelled:

```json
{"error":{"code":"session_terminal","message":"workflow 'scope-export' has finished (terminal state 'done'); review events are recorded only on a session in a non-terminal state"},"command":"review record"}
```

**`invalid_value`** -- a flag's or an entry field's value is outside its set
or bounds (a document type, verdict, decision or check outcome outside its
closed set, a round or seat count that isn't a positive integer, a rule id
outside its shape):

```json
{"error":{"code":"invalid_value","message":"entry 3: field verdict must be PASS or FAIL","entry":3,"field":"verdict"},"command":"review record"}
```

**`invalid_entry`** -- a `--file` entry isn't an object, lacks a field, has a
field that isn't one of its keys (named only as "an unknown field"), or has a
field of the wrong type:

```json
{"error":{"code":"invalid_entry","message":"entry 0: field seat is missing","entry":0,"field":"seat"},"command":"review record"}
```

**`invalid_file`** -- the `--file` can't be read, is larger than 1 MiB, isn't
UTF-8, isn't valid JSON (the message gives the line and column) or isn't a
JSON array:

```json
{"error":{"code":"invalid_file","message":"--file is not valid JSON (line 1, column 14)","field":"--file"},"command":"review record"}
```

**`batch_too_large`** -- the `--file` array holds more than 200 entries:

```json
{"error":{"code":"batch_too_large","message":"--file holds 201 entries; a batch holds at most 200","field":"--file"},"command":"review record"}
```

**`cap_reached`** -- the session already holds review events, and recording
these would take it past 2,000:

```json
{"error":{"code":"cap_reached","message":"the session holds 1990 review events; recording 12 more would pass the cap of 2000"},"command":"review record"}
```

---

### template compile

**Compilation failed** — invalid YAML, missing required fields, or unknown gate type:

```json
{"error":"missing required field 'initial_state'","command":"template compile"}
```

#### skip_if diagnostic codes

The `skip_if` field has four compile-time diagnostics. Two are errors (compilation fails) and one is a warning (compilation succeeds with output to stderr).

**E-SKIP-TERMINAL (error)** — `skip_if` is declared on a terminal state. The terminal check fires before `skip_if`, so the auto-advance condition can never match.

```
E-SKIP-TERMINAL: state "done": skip_if cannot be declared on a terminal state; the terminal check fires before skip_if, making it unreachable
  remedy: remove skip_if or make the state non-terminal
```

Fix: remove the `skip_if` field, or remove `terminal: true` from the state.

**E-SKIP-NO-TRANSITIONS (error)** — `skip_if` is declared but the state has no transitions. There's nowhere for the auto-advance to go.

```
E-SKIP-NO-TRANSITIONS: state "check": skip_if requires at least one declared transition
  remedy: add a transition target, or remove skip_if
```

Fix: add at least one transition, or remove `skip_if`.

**E-SKIP-AMBIGUOUS (error)** — When all of a state's transitions are conditional (`when` clauses present on every transition), the `skip_if` values must match exactly one of them. Zero matches or more than one match is an error.

Zero matches:

```
E-SKIP-AMBIGUOUS: state "decide": skip_if values match zero conditional transitions; exactly one must match
  remedy: ensure skip_if values match the when clause of exactly one transition
```

More than one match:

```
E-SKIP-AMBIGUOUS: state "decide": skip_if values match more than one conditional transition ["fast_path", "slow_path"]; exactly one must match
  remedy: refine skip_if values or when clauses so exactly one transition matches
```

Fix: adjust `skip_if` values or the `when` clauses on transitions so exactly one conditional transition matches.

E-SKIP-AMBIGUOUS doesn't apply when the state has a mix of conditional and unconditional transitions. An unconditional transition acts as the fallback, so there's always a valid route.

**W-SKIP-GATE-ABSENT (warning)** — A `skip_if` key of the form `gates.NAME.*` references a gate name that isn't declared on the state. The condition will never match at runtime. Compilation succeeds, but a diagnostic goes to stderr.

```
warning: W-SKIP-GATE-ABSENT: state "check": skip_if key "gates.ci.exit_code" references gate "ci" which is not declared on this state; the condition will be silently unmatchable at runtime
  remedy: declare a gate named "ci" on this state, or correct the key
```

Fix: add the referenced gate name to the state's `gates` block, or correct the `skip_if` key.

#### value routing diagnostic codes

A `vars.NAME: <value>` condition routes on a variable's value, in a `when` clause or a `skip_if` map. Four compile-time errors refuse a value route that could never fire or can't be told apart from another. Each fails compilation and names the state and the variable; the first three also name where the condition sits and the value, and the overlap error names the two transitions. An `{is_set: true|false}` condition is not a value route and keeps its own rules. The examples below are for a `when` clause; for a `skip_if` map the message starts `state "route": skip_if` instead. Every message names the variable by its bare name (`"MODE"`), the same way the `{is_set: ...}` errors do.

**E-VAR-ROUTE-UNDECLARED (error)**: the condition names a variable the template's `variables:` block doesn't declare.

```
E-VAR-ROUTE-UNDECLARED: state "route" transition to "fast": when clause routes on undeclared variable "MDOE"
  remedy: declare "MDOE" in the template's variables block, or correct the name
```

Fix: correct the name, or declare the variable.

**E-VAR-ROUTE-VALUE (error)**: the value is one the variable can never hold, so the route could never fire: it's empty, it isn't a string (an unquoted `true` or `3`), it holds a character `koto init` refuses, or the variable's `values:` or `pattern:` refuses it.

```
E-VAR-ROUTE-VALUE: state "route" transition to "fast": when clause routes on variable "MODE" = "atuo", which koto init would refuse (values:[auto,interactive]); the route could never fire
  remedy: use a value the variable accepts, or widen its constraint
```

Fix: use a value the variable accepts. Quote a value YAML would read as a boolean or a number (`vars.MERGE: "true"`), and test for an empty variable with `{is_set: false}`.

**E-VAR-ROUTE-CAPTURE (error)**: the condition routes on the value of a capture (a `capture_stdout_as` name). A later state can overwrite a capture, so a route can't depend on its value. `{is_set: true}` on a capture is still allowed.

```
E-VAR-ROUTE-CAPTURE: state "route" transition to "fast": when clause routes on the value of "SHA", a capture; a later state can overwrite a capture, so a route can't read its value
  remedy: declare the value as a variable, or test the capture with {"is_set": true}
```

Fix: route on a declared variable, or test the capture's presence instead.

**E-VAR-ROUTE-OVERLAP (error)**: two conditional transitions out of one state share a `vars.*` key that one of them gives a value, and nothing else in the two clauses tells them apart, so one variable value could satisfy both. Two routes naming the same value overlap, and so do a value route and an `{is_set: true}` route on the same variable. A value route and an `{is_set: false}` route don't.

```
E-VAR-ROUTE-OVERLAP: state "route": transitions to "fast" and "slow" can both match one value of variable "MODE"
  remedy: give the two routes different values, or add a key that tells them apart
```

Fix: give the routes different values, or add another key (an evidence field, say) whose values differ between them.

#### decider diagnostic codes

A `decider` block on an `accepts` field has these compile-time errors. Each fails compilation, and each message names the state, the field, and the value where one applies. None of them is relaxed by `--allow-legacy-gates`. A misspelled key inside the block isn't one of these codes: it fails as invalid YAML, and the message names the key (for example ``unknown field `thresold` ``).

**E-DECIDER-FIELD-TYPE (error)**: the block sits on a `string`, `number`, or `tasks` field. Only `enum` and `boolean` fields can be declared.

```
E-DECIDER-FIELD-TYPE: state "review" field "verdict": a decider block is only allowed on enum and boolean fields, not on a string field
  remedy: remove the decider block, or make the field an enum or boolean
```

Fix: remove the block, or change the field's type.

**E-DECIDER-QUESTION (error)**: a declared field has an empty `description`. The description is the question the decider answers.

```
E-DECIDER-QUESTION: state "review" field "verdict": a declared field needs a description; it is the question the decider answers
  remedy: add a description to the field
```

Fix: give the field a `description`.

**E-DECIDER-ANSWERS (error)**: the `answers` keys differ from the field's `values`, or from `true` and `false` on a boolean field, or a value has two entries. The message names the missing or extra key.

```
E-DECIDER-ANSWERS: state "review" field "verdict": missing answers for ["exit"]; answers must have exactly one entry per value (["proceed", "exit"])
  remedy: make the answers keys match the field's values
```

Fix: write exactly one `answers` entry per value.

**E-DECIDER-VALUE-DESCRIPTION (error)**: an answer has an empty or missing `description`.

```
E-DECIDER-VALUE-DESCRIPTION: state "review" field "verdict" value "exit": the answer needs a description
  remedy: say what this value means, for the agent and the decider
```

Fix: describe the value.

**E-DECIDER-ESCAPE (error)**: on an enum field, the escape is missing, its `value` is empty, its `description` is missing, or its value is also in `values`. On a boolean field, any `escape` key is refused.

```
E-DECIDER-ESCAPE: state "review" field "verdict" value "exit": the escape value is also in values; it must not be a value evidence can carry
  remedy: rename the escape, or remove it from values
```

Fix: give an enum field an escape `{value, description}` whose value isn't in `values`, and remove `escape` from a boolean field.

**E-DECIDER-ESCAPE-ROUTED (error)**: a transition's `when` clause tests the field at the escape value. Evidence can never carry the escape, so the route could never fire. This code is reported instead of the general "not in allowed values" routing error.

```
E-DECIDER-ESCAPE-ROUTED: state "review" field "verdict" value "unclear": the transition to "stopped" routes on the escape value, which evidence can never carry
  remedy: remove the transition, or route on a value in values
```

Fix: remove the transition, or route on one of `values`.

**E-DECIDER-MODE (error)**: an answer's `mode` isn't one of `off`, `shadow`, `auto`, or `never`.

```
E-DECIDER-MODE: state "review" field "verdict" value "exit": unknown mode "sometimes"; a mode is one of off, shadow, auto, never
  remedy: use one of those modes, or omit mode for shadow
```

Fix: use one of the four modes, or leave `mode` out.

**E-DECIDER-THRESHOLD (error)**: an answer's `threshold` isn't a finite number from 0.5 to 1.0 inclusive.

```
E-DECIDER-THRESHOLD: state "review" field "verdict" value "proceed": threshold 1.1 is outside [0.5, 1.0]
  remedy: use a threshold from 0.5 to 1.0, or omit it for 0.9
```

Fix: pick a threshold in range, or leave it out.

**E-DECIDER-INPUT (error)**: an input is wrong. The declaration has no inputs, or an input names both or neither of `context` and `var`, or has an empty label, reuses a label within the field, or sets `max_bytes: 0`. A `var` that's neither a declared variable nor a `capture_stdout_as` name is also refused, including runtime names like `SESSION_DIR`. So is a `context` key that isn't a usable key, references an undeclared variable or a runtime name, or isn't checked by any `context-exists` or `context-matches` gate in the template. The last case is two declared fields on one state sharing a label with a different source or budget.

```
E-DECIDER-INPUT: state "review" field "verdict": input "outline_item" names context key "notes.md", which no context-exists or context-matches gate in the template checks
  remedy: gate on the key in the state that produces it, so a run can't reach this state without it
```

Fix: follow the remedy line. For a context key, gate on it with `context-exists` in the state whose `default_action` writes it.

**E-DECIDER-SIBLING-REQUIRED (error)**: the state has a declared field and another `required: true` field with no `decider` block.

```
E-DECIDER-SIBLING-REQUIRED: state "review" field "rationale": the state declares a decider on "verdict", but "rationale" is also required and has no decider, so a decider answer could never be complete
  remedy: declare a decider on "rationale", or make it optional
```

Fix: make the sibling optional, or declare it too.

**E-DECIDER-FLOOR (error)**: an answer that may act, which is one in `auto` or one of a `stable` question that isn't marked `never`, can take a transition that targets a terminal state, targets a state whose `default_action` has `requires_confirmation: true`, or has a `when` clause that also tests a `gates.*` key. Every transition whose `when` tests the field at that value is checked, and on a boolean field `"true"` and `true` count alike. The message names the target state and the rule, and the gate key in the gate case. Answers that can't act aren't checked: those in `off`, `shadow` or `never`, and every answer of an `experimental` question.

```
E-DECIDER-FLOOR: state "review" field "verdict" value "proceed": mode auto is not allowed on the transition to "done": the target is a terminal state
  remedy: set this value's mode to shadow or never; an auto answer can't route to a terminal state, to a state whose default_action requires confirmation, or along a when clause that tests a gate
```

On a stable question the message reads:

```
E-DECIDER-FLOOR: state "review" field "verdict" value "proceed": a stable answer that may act is not allowed on the transition to "done": the target is a terminal state
  remedy: set this value's mode to never, or call the question experimental; an answer that acts can't route to a terminal state, to a state whose default_action requires confirmation, or along a when clause that tests a gate
```

Fix: on a question without a level, set the answer's mode to `shadow` or `never`. On a stable question, set it to `never` or call the question `experimental`. Nothing else in the template suppresses this error.

**E-CLASSIFIER-STABILITY (error)**: a `stability` level is unknown, or stands beside something it can't be combined with. The level is `stable` or `experimental`, on a question's `decider` block or on a criterion of a `decider-check` gate. These are refused:

- a level that is neither of the two
- `mode: off`, `shadow` or `auto` on an answer of a question that has a level, and `mode: shadow` or `veto` on a criterion that has one; `never` is allowed beside either level
- a state that holds a `stable` question and another question that is `experimental` or has no level
- a compiled template whose question carries both a level and modes, which koto never writes; compile the source again

```
E-CLASSIFIER-STABILITY: state "review" field "verdict" value "proceed": mode auto beside a stability; the level decides whether answers act
  remedy: remove the mode; stable lets the answers act and experimental doesn't, and mode never keeps a single answer from acting
```

Fix: write one of the two levels, and remove the mode beside it. To keep one answer of a stable question from acting, set that answer's mode to `never`. For questions on one state, make them all `stable` or none of them.

**E-CLASSIFIER-NEVER-ACTS (error)**: a question is `stable`, but an answer that isn't marked `never` could never act, because no conditional transition accepts it or because each one that does breaks a safety rule. A `when` that names the field is compared by type, as when the workflow runs: on a boolean field `ready: true` accepts the answer `true`, and `ready: "true"` accepts none. A transition without a `when` doesn't count, because an answer never acts through one.

```
E-CLASSIFIER-NEVER-ACTS: state "review" field "verdict" value "exit": the question is stable, but no transition with a when accepts this answer, so it can never act
  remedy: set this value's mode to never, add a transition whose when accepts it, or call the question experimental
```

When a `when` holds the answer's text in another type, the message adds it:

```
E-CLASSIFIER-NEVER-ACTS: state "review" field "ready" value "true": the question is stable, but no transition with a when accepts this answer, so it can never act; the when value "true" is not the boolean true
  remedy: set this value's mode to never, add a transition whose when accepts it, or call the question experimental
```

A transition whose `when` doesn't name the field, `evidence.<field>: present` included, accepts every answer. When each transition that accepts an answer breaks a rule of `E-DECIDER-FLOOR`, the answer can't act either:

```
E-CLASSIFIER-NEVER-ACTS: state "review" field "verdict" value "proceed": the question is stable, but every transition that accepts this answer breaks a safety rule, so it can never act; on the first one, to "done", the target is a terminal state
  remedy: set this value's mode to never, give it a transition that breaks no safety rule, or call the question experimental
```

A stable question whose every answer is `never` is refused too:

```
E-CLASSIFIER-NEVER-ACTS: state "review" field "verdict": the question is stable, but every answer is marked never, so none of them can act
  remedy: call the question experimental
```

Fix: follow the remedy line, but on an enum field look for a misspelled `when` value first: this error comes before the one that says a value isn't among the allowed ones. A question that should only be recorded is `experimental`. If its state holds other stable questions, make those `experimental` too or move the question to another state, since a stable question shares its state only with stable ones.

#### decider-check diagnostic codes

A `decider-check` gate (see `docs/guides/decider-authoring.md`, "Checking the agent's work") has these compile-time errors. Each fails compilation, both when a source template compiles and when a cached compiled template is loaded, and each message names the state, the check and, where there is one, the criterion. None is relaxed by `--allow-legacy-gates`.

**E-DECIDER-CHECK-FIELD (error)**: a required part is missing or of the wrong type: an empty command, no criteria, a criterion without `rule_id`, `rule_ref`, `question`, `pass`, `fail` or `escape` (each non-empty; `rule_id` at most 128 bytes and `rule_ref` at most 512), an unknown key in a criterion, a gate key a decider check doesn't take, or `max_bytes`, `label`, `criteria` or `units` on a gate that isn't a decider check.

```
E-DECIDER-CHECK-FIELD: state "review" check "g" criterion "r1": question must be non-empty; the decider reads it as part of the question
  remedy: write the question
```

**E-DECIDER-CHECK-THRESHOLD (error)**: a criterion's `threshold` isn't a number from 0.5 to 1.0 inclusive.

```
E-DECIDER-CHECK-THRESHOLD: state "review" check "g" criterion "r1": threshold 0.49 is outside [0.5, 1]
  remedy: set a threshold from 0.5 to 1, or omit it for 0.9
```

**E-DECIDER-CHECK-MODE (error)**: a criterion's `mode` isn't `shadow` or `veto`.

```
E-DECIDER-CHECK-MODE: state "review" check "g" criterion "r1": unknown mode "auto"; a mode is one of shadow, veto
  remedy: use shadow or veto, or omit mode for shadow
```

**E-DECIDER-CHECK-BUDGET (error)**: `max_bytes` isn't a whole number from 1 to 8,192.

```
E-DECIDER-CHECK-BUDGET: state "review" check "g": max_bytes 0 is outside 1 to 8192
  remedy: set max_bytes from 1 to 8192, or omit it for 2560
```

**E-DECIDER-CHECK-LABEL (error)**: `label` isn't 1 to 64 bytes of letters, digits, `_` and `-`.

```
E-DECIDER-CHECK-LABEL: state "review" check "g": label "has space" must be 1 to 64 bytes of letters, digits, `_` and `-`
  remedy: rename the label, or omit it for "artifact"
```

**E-DECIDER-CHECK-UNITS (error)**: a check's unit declaration is refused. The cases:

- `units` is set to something other than `jsonl`, the one way a check's extraction can print units.
- `max_units` isn't a whole number of at least 1.
- `max_units`, `unit_document` or `unit_section` is set on a check without `units: jsonl`. The error names the field.
- `unit_document` or `unit_section` isn't a string in koto's name shape: 1 to 128 bytes of letters, digits and `._:/@-`, not starting with `/`, `~` or `-`.
- A state's unit-mode checks declare `max_units` times criteria summing to more than 32, the most unit consultations one `koto next` sends. The error names the state and the sum.
- A unit-mode check without `max_units` is compiled with 32 divided by the criteria across the state's unit-mode checks, rounded down; when some checks declare `max_units`, it divides what they leave. A state whose declared checks leave less than one unit per remaining criterion is refused, naming the state and the checks without `max_units`.

```
E-DECIDER-CHECK-UNITS: state "review" check "g": units must be one of jsonl, found String("csv")
  remedy: set units to jsonl, or omit it to grade the whole output as one slice
```

```
E-DECIDER-CHECK-UNITS: state "review": its unit-mode checks' max_units times criteria sum to 33; a state may declare at most 32
  remedy: lower max_units, or move a check to another state
```

```
E-DECIDER-CHECK-UNITS: state "review" check "g": max_units is only allowed on a check with units: jsonl
  remedy: set units: jsonl, or remove max_units
```

**E-DECIDER-CHECK-RULE (error)**: a criterion's `summary` is empty or over 300 bytes, or its `rule_text` is empty or over 4,096 bytes. Either text is handed back in `koto next` when the criterion fails, so it has to fit a response.

```
E-DECIDER-CHECK-RULE: state "review" check "g" criterion "ac_binary": summary must be 1 to 300 bytes, found 0
  remedy: write the summary within 300 bytes, or omit it
```

**E-DECIDER-CHECK-DUPLICATE (error)**: two criteria on one state, in the same check or different ones, share a `rule_id`.

```
E-DECIDER-CHECK-DUPLICATE: state "review" check "b" criterion "same": the rule_id is already declared on this state (check "a")
  remedy: give each criterion on a state its own rule_id
```

**E-DECIDER-CHECK-LIMIT (error)**: a state declares more than four criteria across its decider checks. Four is the per-call consultation cap, so a state's criteria fit one `koto next`.

```
E-DECIDER-CHECK-LIMIT: state "review": declares 5 criteria across its decider checks; a state may declare at most 4
  remedy: move some criteria to another state
```

**E-DECIDER-CHECK-OVERRIDABLE (error)**: a decider check is declared `overridable: false`. A check that can be wrong must always have a way past.

```
E-DECIDER-CHECK-OVERRIDABLE: state "review" check "g": a decider check can't be overridable: false; a check that can be wrong must always have a way past
  remedy: remove overridable: false
```

**E-DECIDER-CHECK-POLL (error)**: a decider check declares `poll:`.

```
E-DECIDER-CHECK-POLL: state "review" check "g": poll is not allowed on a decider check; each evaluation asks the decider
  remedy: remove poll
```

**E-DECIDER-CHECK-ROUTE (error)**: a `when` clause, a `skip_if` condition or a context assignment reads a decider check's output. A decider verdict never routes: the check can only block.

```
E-DECIDER-CHECK-ROUTE: state "review" check "comments": the when clause on the transition to "done" reads the check's output; a decider check never routes
  remedy: route on something else; the check can only block
```

**E-DECIDER-CHECK-SPEC (error)**: a compiled template has a `decider-check` gate with no `decider_check` spec, so there is nothing to grade. The compiler never writes one (a source check with no criteria is `E-DECIDER-CHECK-FIELD`), but koto reads compiled JSON back from the cache and a session's directory without recompiling it. Every load refuses it: `koto init`, `koto next` on a session already in flight, `koto template validate`, `koto overrides record` and every other command that acts on the compiled template. The session never starts or resumes on it, and it is never read as a check that passed. Readers that only display a session, such as the dashboard and the `/workflows` projection, read the template on a best-effort basis and treat it as unreadable, so they show less about that session rather than failing. A template that compiles today loads unchanged, with the same hash.

```
E-DECIDER-CHECK-SPEC: state "review" check "comments": the compiled template has a decider check with no decider_check spec, so there is nothing to grade
  remedy: compile the template again from its source
```

Fix: compile the template again from its source with this koto. A session whose cached template has lost its spec can't be resumed; start a new one.

#### `directive_rules` codes

A state's `directive_rules` list (rules its directive carries, recorded as telemetry) has six compile-time errors. Each names the state and, past the shape check, the entry's index.

**E-DIRECTIVE-RULE-SHAPE (error)**: the value isn't a non-empty list, an entry isn't a map, an entry has a key other than `rule_id`, `check`, `extent` and `when_set`, or a value isn't a string.

**E-DIRECTIVE-RULE-MISSING (error)**: an entry lacks one of the four fields; the message names it.

```
validation error: E-DIRECTIVE-RULE-MISSING: state "pr_creation": directive_rules entry 0: missing when_set
  remedy: give each entry rule_id, check, extent and when_set
```

**E-DIRECTIVE-RULE-EXTENT (error)**: `extent` is something other than `summary` or `full`, including another case such as `Full`.

**E-DIRECTIVE-RULE-ID (error)**: `rule_id` is blank or longer than 128 bytes.

**E-DIRECTIVE-RULE-CHECK (error)**: `check` isn't a check name: 1 to 128 letters, digits and `. _ : / @ -`, not starting with `/` or `~`.

**E-DIRECTIVE-RULE-WHEN-SET (error)**: `when_set` names neither a declared variable nor a `capture_stdout_as` name.

---

### template validate

**Schema invalid** — the compiled JSON doesn't match the expected schema:

```json
{"error":"invalid JSON: missing field `format_version`","command":"template validate"}
```

---

## Batch errors

Batch-scoped ticks (parents with `materialize_children`, or `retry_failed` submissions) emit a dedicated envelope with `action: "error"` and a typed `error.batch` field carrying a `BatchError` variant. Each variant uses a snake_case `kind` discriminator so agents can dispatch without string-matching on `message`.

| `batch.kind` | Exit | Meaning |
|---|:---:|---|
| `concurrent_tick` | 1 | Another `koto next` invocation holds the advisory flock on this batch parent. Retryable after backoff. Carries `holder_pid` (may be `null`). |
| `invalid_batch_definition` | 2 | A pre-append structural rule rejected the submission. Carries a nested `InvalidBatchReason` (`empty_task_list`, `cycle`, `dangling_refs`, `duplicate_names`, `spawned_task_mutated`, `invalid_name`, `reserved_name_collision`). |
| `limit_exceeded` | 2 | A pre-append hard limit (R6) was violated. Carries `which` (`tasks`, `waits_on`, `depth`, `payload_bytes`), `limit`, `actual`, and optional `task`. |
| `template_not_found` | 2 | A task's child template path did not resolve against any configured search base, or is inside a session's folder. Carries `task`, `path`, `paths_tried`. |
| `template_compile_failed` | 2 | A task's child template was found but failed to compile. Carries `task`, `path`, typed `compile_error`. |
| `backend_error` | 1 or 3 | Backend list/read failed during classification. Exit code 1 when `retryable: true`, else 3. Tick-wide. |
| `spawn_failed` | 3 | Per-task spawn failure after validation passed (`init_state_file` I/O, collision, compile). Carries `task`, `spawn_kind`, `message`. |
| `invalid_retry_request` | 2 | A `retry_failed` submission failed validation. Carries a nested `InvalidRetryReason` with pinned precedence: `unknown_children` → `child_is_batch_parent` → `child_cancelled` → `child_not_eligible` → `mixed_with_other_evidence` → `retry_already_in_progress`. |

Example envelope:

```json
{
  "action": "error",
  "error": {
    "code": "invalid_submission",
    "batch": {
      "kind": "limit_exceeded",
      "which": "tasks",
      "limit": 1000,
      "actual": 1500
    }
  }
}
```

All batch validation runs pre-append — rejected submissions leave no events on the parent's state file.

---

## Request errors

Every subcommand under `koto request` — `create`, `bind`, `attach`, `get`, `wait`, `watch`, `list`, `progress`, `resolve`, `abandon`, `abandon-request`, and `close` — reports failure through one nested envelope, the same shape `koto next`'s domain errors use:

```json
{
  "error": {
    "code": "epoch_fence_violation",
    "message": "leg 'review' was bound at dispatch epoch 3; this writer presented 2",
    "details": [
      {"field": "--dispatch-epoch", "reason": "expected 3, got 2"}
    ]
  }
}
```

The code set is closed. A consumer that had to match on `message` to tell "this leg already has a result" from "this request is closed" would have no contract at all, so each condition gets its own code and each code binds to exactly one exit class. `details` is empty when the rejection isn't tied to a specific flag or bound.

| Code | Exit | Meaning |
|------|:----:|---------|
| `wait_timeout` | 1 | `wait` hit its `--timeout-secs` deadline with the predicate still unsatisfied. |
| `wait_interrupted` | 1 | A signal arrived while `wait` or `watch` was polling. |
| `lock_contention` | 1 | The per-request write lock wasn't acquired within its five-second deadline. Retryable after backoff. |
| `request_not_found` | 2 | No request record exists at that identifier. |
| `leg_not_found` | 2 | The request has no leg by that name. |
| `invalid_identifier` | 2 | A request id, leg name, session id, or coordinator id failed its grammar. Never worth retrying. |
| `invalid_submission` | 2 | A flag payload was malformed, or the flag combination was — `--with-data` together with the `--role`/`--template`/`--inputs` triple, a creation payload with no legs, a duplicate leg name, a leg `template` list that is empty, longer than eight, or carries an empty entry, a value that isn't a JSON object, or an unparseable `watch --since` cursor. |
| `contract_mismatch` | 2 | `--cli-contract` named a contract this build doesn't serve. Checked before any read or write, so a mismatch has no side effect. |
| `request_closed` | 2 | A leg mutation, or a second `close`, on a closed request. |
| `leg_already_resolved` | 2 | A second result, or any mutation, on a leg that already answered. |
| `leg_abandoned` | 2 | A mutation on a leg the requester stopped waiting on. |
| `leg_bound_to_different_child` | 2 | A rebind that would point an already-bound leg at a different child. Rebinding to the same child is an idempotent success, not this. |
| `explicit_resolve_on_bound_leg` | 2 | `resolve` on a bound leg. A bound leg's result is promoted from its child's terminal tick; accepting an explicit one here would block the real one. |
| `child_not_found` | 2 | `bind` named a child whose session could not be read. |
| `child_not_fenceable` | 2 | `bind` named a child whose header does not satisfy the dispatch-fence predicate, or `attach` named a session that is neither a dispatched child nor a root. Binding it would produce a leg that could never be fenced, so the bind is refused instead. A root session (no parent workflow) attaches through `attach`. |
| `child_bound_to_different_leg` | 2 | `bind` or `attach` named a session that already points at a different request-and-leg pair. A child fulfils at most one leg, and this is the only place that can be checked — the lock is per-request, so two binds in different requests never serialize against each other. `attach` re-points a root session only when its old leg was abandoned or its old request closed. |
| `template_mismatch` | 2 | `attach` named a root session built from a template the leg's `template` doesn't name, compared by the source template's file name. A session with no template file (`--from-stdin`) matches nothing. |
| `input_mismatch` | 2 | `attach` named a root session whose recorded value for one of the leg's `inputs` differs, or whose template doesn't declare that input. `rebind: true` variables aren't compared. `details` names the key and both values. |
| `session_terminal` | 2 | `attach` named a session at a terminal state, or a cancelled one. |
| `self_attached_leg` | 2 | `progress`, `resolve`, or leg-scoped `abandon` on a leg a root session attached itself to. Refused whatever `--dispatch-epoch` says: the leg's result arrives only by promotion from that session's terminal tick, or from `koto cancel`, which promotes a cancelled result. `abandon-request` and `close` still work. |
| `request_id_collision` | 2 | The generated identifier already had a record on disk. |
| `idempotency_conflict` | 2 | A retry presented a known idempotency hash with a different payload, so it isn't the same logical write. |
| `bound_exceeded` | 2 | One of the bounds below rejected the call. `details` names the dimension. |
| `epoch_fence_violation` | 2 | The presented `--dispatch-epoch` doesn't match the epoch recorded on the leg's bind event, or was omitted on a leg that is bound. Equality is strict, so a future epoch rejects alongside a stale one. |
| `predicate_impossible` | 2 | The `wait` predicate could never hold, caught before polling began — asking for five resolved legs on a three-leg request, for instance. |
| `predicate_became_impossible` | 2 | The predicate stopped being reachable while the wait was running, through abandonment or close. Distinct from a timeout so a caller can tell "not yet" from "never". |
| `persistence_error` | 3 | The filesystem refused, or the log disagrees with itself, or the wake file `watch` reads could not be read. |

`watch` never returns `wait_timeout`: reaching `--timeout-secs` is a success with `woke: false`, exit 0, because the caller ticks either way.

An unsatisfiable predicate is a caller error rather than a transient one on purpose: telling a shell loop to retry forever on a condition that can never become true is worse than failing it.

`progress` and `resolve` appends carry an idempotency hash derived from the payload, so retrying either after an ambiguous failure is safe — an identical retry short-circuits instead of double-appending, and a payload that differs under a hash already on the log surfaces as `idempotency_conflict` rather than as a phantom second result.

### Bounds behind `bound_exceeded`

Rejecting is chosen over truncating: truncation silently drops the newest information, which is the most valuable, and rolling over would break the log's ordering guarantee.

| Dimension | Limit | Reported in `details` as | Tunable |
|-----------|-------|--------------------------|---------|
| Progress appends per leg | 256 | `progress_appends_per_leg` | `request_store.request_leg_append_cap` |
| Bytes per progress append | 16 KiB | `append_bytes` | fixed |
| Legs per request, at `create` | 256 | `legs_per_request` | `request_store.request_leg_cap` |
| Bytes in any JSON flag value | 1 MiB | the flag name, e.g. `--with-data` | fixed |
| Nesting depth in any JSON flag value | 128 | the flag name, or `json_depth` | fixed |
| Bytes in a stored leg or request `inputs` | 1 MiB | `leg_inputs_bytes`, `request_inputs_bytes` | fixed |
| Bytes in `--rationale` | 4 KiB | `rationale_bytes` | fixed |

The rationale cap is much tighter than koto's 1 MiB rationale precedent elsewhere because this text is prepended to a delegate's directive on every tick until it terminates. A large one is a context-exhaustion problem, not merely a large string. Control characters in an accepted rationale are replaced with spaces and runs of whitespace collapse, so the notice stays one line.

Every bound is checked inside the per-request lock, so none can be raced past, and a rejected `create` leaves no directory behind.

---

## Exit classes

The four classes are the same everywhere koto reports an error, whatever the envelope shape:

| Exit code | Class | What the caller should do |
|:---------:|-------|---------------------------|
| 0 | Success | Nothing. A read that succeeded is a success even when it reports an unfinished request. |
| 1 | Transient | Retry without changing anything, after a backoff. |
| 2 | Caller error | Change something — fix the payload, pick a different target, stop asking for a condition that can't hold. |
| 3 | Infrastructure | Inspect the workspace. Retrying the same call won't help. |

`koto request` uses only these four. The sysexits values that appear elsewhere in the CLI (64, 65, 66, 75) never surface from that group, so a wrapper can treat any status above 3 as coming from somewhere else.
