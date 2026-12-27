# Cloud sync setup

koto can sync sessions to any S3-compatible bucket, so a session's state and context survive the machine it runs on, and a session can be moved to another host with `koto session import`. Sync rides on the commands you already run; there's no separate sync step.

## 1. Install koto

```bash
curl -fsSL https://raw.githubusercontent.com/tsukumogami/koto/main/install.sh | bash
```

Or build from source:

```bash
cargo install koto
```

Cloud sync is included in the default binary. No feature flags needed.

## 2. Configure the backend

`koto config set` writes to the project config, `.koto/config.toml` in the current directory, unless you pass `--user`. That's the right place for settings a team shares, since the file can be committed:

```bash
koto config set session.backend cloud
koto config set session.cloud.endpoint https://<account-id>.r2.cloudflarestorage.com
koto config set session.cloud.bucket my-koto-sessions
koto config set session.cloud.region auto
```

A project config applies only once it's trusted on each machine. The file `koto config set` creates is trusted as written. A teammate who clones the repository gets a note on stderr that the file is ignored until they check where it sends session state and run `koto config trust` in their checkout, and any later change to the file needs that again. See [config](cli-usage.md#config).

To keep the settings to your own machine instead, add `--user`, which writes `$HOME/.koto/config.toml`:

```bash
koto config set --user session.backend cloud
koto config set --user session.cloud.endpoint https://<account-id>.r2.cloudflarestorage.com
```

Project config wins over user config where both set a key.

### From the environment

Every session setting except `marker_retain_days` can also come from an environment variable, named `KOTO_` plus the setting's dotted name, upper-cased, with dots turned into underscores. A variable wins over both files, setting by setting, so you can put one workspace's sessions in the bucket by setting its processes' environment and leave every config file alone:

```bash
export KOTO_SESSION_BACKEND=cloud
export KOTO_SESSION_CLOUD_ENDPOINT=https://<account-id>.r2.cloudflarestorage.com
export KOTO_SESSION_CLOUD_BUCKET=my-koto-sessions
export KOTO_SESSION_CLOUD_REGION=auto
export KOTO_SESSION_CLOUD_PATH_STYLE=false   # optional
```

This is the safe way to switch one workspace on a host that runs other sessions: koto re-reads `$HOME/.koto/config.toml` on every command, so changing that file moves every running session on the host to the new backend at once.

A config file sets `session.backend` only when it names the key: a project file whose `[session]` table sets only `[session.cloud]` values leaves the backend the user file or the default chose.

Values are trimmed, and an empty or whitespace-only variable counts as unset, so the setting falls through to the files. `KOTO_SESSION_BACKEND` must be `local` or `cloud`, `KOTO_SESSION_CLOUD_PATH_STYLE` `true` or `false`, in lower case, and `KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS` a whole number of seconds. Any other value never falls back to a file or to the local backend: every command that opens a session refuses with an error naming the variable, while `koto config list` and `koto config get` still show it so you can see what's wrong.

The commands a session runs (gates, actions) get the `KOTO_SESSION_*` variables that set its configuration, so a `koto` command a gate runs reaches the same backend.

### Endpoints given as an IP address, and self-hosted stores

By default koto addresses the bucket as a virtual host, `<bucket>.<endpoint-host>`. That can't work when the endpoint's host is an IP address, and a self-hosted store behind a hostname often doesn't serve bucket subdomains either. Set `session.cloud.path_style` to `true` and koto puts the bucket in the path instead, `<endpoint>/<bucket>/<key>`:

```bash
koto config set session.cloud.endpoint http://10.0.0.5:9000
koto config set session.cloud.bucket koto-sessions
koto config set session.cloud.region us-east-1
koto config set session.cloud.path_style true
```

A plain `http://` endpoint needs nothing extra; koto uses the scheme you give it. Leaving `path_style` unset is the same as `false`.

## 3. Set credentials

Credentials go in environment variables (recommended for CI) or user config (for developer machines). They're never allowed in project config.

**koto's own variables:**

```bash
export KOTO_SESSION_CLOUD_ACCESS_KEY=<your-access-key>
export KOTO_SESSION_CLOUD_SECRET_KEY=<your-secret-key>
```

Under these names the bucket key isn't picked up by every AWS tool the session runs. They're a pair: when either is set, both credentials come from them and nothing else is consulted, not the `AWS_*` pair and not the user file. If only one is set, every command that uses the cloud backend refuses, naming the missing one, before it sends anything. And while they're in use, the endpoint and the bucket can't come from the project file: a committed `.koto/config.toml` doesn't get to choose where your key is sent. Set those in the environment (`KOTO_SESSION_CLOUD_ENDPOINT`, `KOTO_SESSION_CLOUD_BUCKET`) or the user file.

**AWS variables (CI/CD):**

```bash
export AWS_ACCESS_KEY_ID=<your-access-key>
export AWS_SECRET_ACCESS_KEY=<your-secret-key>
```

These work as they always have when the koto pair isn't set.

**User config (persistent on your machine):**

```bash
koto config set --user session.cloud.access_key <your-access-key>
koto config set --user session.cloud.secret_key <your-secret-key>
```

The `--user` flag is required for credentials. They're blocked from project config to prevent accidental commits to git. Env vars take precedence over user config. `koto config list` redacts credential values in output, and koto replaces any credential it knows of with `[REDACTED:<source>]` in the output of the commands a session runs.

### What the keys must be allowed to do

Each host needs to list, read, write and delete objects under the workspace prefixes it uses (see [Where a session lives in the bucket](#where-a-session-lives-in-the-bucket)). Beyond those, it needs:

- PUT and LIST under `koto-names/`
- GET of `koto-names/_complete`
- LIST of prefix `koto-floor.` and GET of the keys under it, the bucket's minimum koto version (see [Requiring a minimum koto version](#requiring-a-minimum-koto-version)). A host whose keys the bucket refuses that listing writes nothing to the bucket and says so with `version_floor_denied`.

`koto-names/` is the bucket's index of session names. Before a session copy's first state object goes up, koto writes an empty object `koto-names/<name>/<prefix>`. The object has no body: its key alone records the session's name and the prefix of the workspace that holds it. It's written once per copy and per host: after a create, an import, a rename, or the first push of a copy an older koto created. Deleting a session (`koto session cleanup`, `koto session prune`) leaves that object in the bucket, so nothing needs DELETE under `koto-names/`.

A host whose keys can't PUT the index object warns on stderr and pushes anyway, leaving the object for a later push to write. To tell whether it may skip the object, it checks for `koto-names/_complete` once: it lists that key, and reads the object only when the listing shows it. When the listing doesn't show it, the push warns and goes on. The push fails instead when the listing fails (keys without LIST under `koto-names/`, or a bucket that fails the request), when the object is listed but can't be read (keys without GET on it), or when it holds a valid declaration, the way a failed state upload does, with an error that names the index object and the missing PUT permission. So grant all three permissions together. Only the operator commands in [Indexing the bucket's older sessions](#indexing-the-buckets-older-sessions) write `koto-names/_complete` and `koto-names/_audit` or delete anything under `koto-names/`; the keys that run them also need DELETE under `koto-names/` and GET of `koto-names/_audit`.

## 4. Use koto normally

There are no sync commands. These commands read or write the session's copy in the bucket as part of their normal work:

- `koto init`, `koto next`, `koto status`
- `koto context add`, `koto context get`, `koto context list`, `koto context exists`, `koto context remove`
- `koto session list`, `koto session update`, `koto session cleanup`, `koto session resolve`, `koto session import`, `koto session flush`

That list isn't exhaustive: any command that reads a session's state through the cloud backend checks it against the bucket first. If the bucket is unreachable, a command that only reads keeps working on the local copy and prints a warning to stderr; a command that writes fails instead, as [When a push fails](#when-a-push-fails) describes. Once the bucket has answered that its copy of the state file, the context manifest or a key changed, though, a failure to fetch that copy fails the command instead: a 404 for a key the manifest names, say, or an answer that breaks off. The local copy may be behind the bucket's then, so a read never answers from it silently. Run the command again once the bucket serves the object.

koto compares what arrived with the `Content-Length` the bucket announced, and a shorter body is a failed read. When the bucket announces no length, as in an answer sent in chunks, koto takes the body only if it can show that it's whole: it fills the range named in `Content-Range`, or its MD5 is the object's `ETag`. Otherwise that is a failed read too.

A context key's object always goes up before any manifest names it. `koto context add` asks the bucket up to twice to store the object and, when the last failure could still have stored it, reads it back. If the bucket doesn't confirm it, the command exits 3 with `push_owed`, listing the key, the context manifest and the version record as owed. The content stays on this host, recorded in `cloud-ctx-owed.json` beside the session (never uploaded), and every manifest koto uploads leaves the key out until a later push of the session uploads the object. `koto session resolve --keep local` does the same for each key it can't upload, and exits non-zero naming them.

### When a push fails

A command that writes a session pushes what it wrote before it prints its answer. When the bucket doesn't confirm a required object (the state log, the template, a context key, the context manifest or the version record), the command keeps the write on this host, prints one `push_owed` object on stdout in place of its answer, and exits 3:

```json
{"error":"the write to session 'review' is kept on this host, but the bucket didn't confirm it; run push_command to push what is owed","code":"push_owed","reason":"unreachable","applied":true,"session":"review","state":"implement","owed":[{"object":"state_log"},{"object":"version_record"}],"push_command":"koto session flush review"}
```

`applied: true` means the write happened here: don't send the same evidence again, since koto doesn't deduplicate it and would evaluate it against the state the failed command reached. To recover, run `koto session flush <name>` once the bucket answers, then `koto next <name>` with no evidence, which returns the directive of the state in `state`. You can skip the flush: the next command that writes the session pushes what is owed before its own write, and if that push still fails it changes nothing and prints the same object with `applied: false`.

When another host wrote the bucket's copy since this host last read it, the object's code is `session_conflict` and it names `koto session resolve <name> --keep <local|remote>`; settle it as in [Handle conflicts](#6-handle-conflicts-rare). A bucket version ahead of the one this host last synced at is caught before the write lands, so that conflict comes with `applied: false`. A write whose check of the bucket's version record or migration marker couldn't be answered is kept on this host with nothing sent, and fails as `push_owed` with `applied: true`. The summary, the name-index entry and pin records are optional: a failure to push one never fails a command, `koto status` lists it under `owed`, and `koto session flush` pushes it. `koto status` reads only and sends no write while anything is owed. The [error code reference](../reference/error-codes.md#push_owed-and-session_conflict) has the fields.

This host keeps its own record of what the bucket still owes, `cloud-owed.json` beside the session (never uploaded). An object is marked owed before its local write and cleared only when the bucket confirms it, so a process killed between the two leaves the object listed rather than lost. `koto status <name>` reads that record and lists it under `owed`; `koto session flush <name>` pushes everything in it and exits 3 with `push_owed` while anything, optional or required, is still listed, and exits 0 once nothing is. Every writing command pushes what the record lists before it applies its own write. A record that can't be parsed is read as owing every required object, so the next push sends the whole session.

### When the process's store isn't the session's

A session records in its header the store it was created on: the cloud backend and its bucket, or the local backend. A command that would change an existing session compares that with the store this process resolved, and when they differ it refuses before it writes a byte or sends a request, printing one object on stdout and exiting 3:

```json
{"error":"store_mismatch: session 'review' belongs to the cloud store on bucket team-sessions, but this process resolved the local store; nothing was written. ...","code":"store_mismatch","applied":false,"session":"review","recorded":{"kind":"cloud","bucket":"team-sessions"},"resolved":{"kind":"local"}}
```

The usual causes are a shell or a launched process that lost the `KOTO_SESSION_*` variables, a project `.koto/config.toml` that selects `local`, `KOTO_HOME` forcing the local root, or settings that point at another bucket. Without the check, such a process would advance this host's copy only, and the bucket's copy, the one every other host reads, would never see it. Run the command again with the settings the session was created with. Reads still work from such a process: `koto status` adds `"store": {"local_only": true, ...}` to say the copy it shows may be behind. A session whose header records the local store, or no store, is never refused. The [error code reference](../reference/error-codes.md#store_mismatch) has the fields.

### Writing without the bucket

`koto --offline <verb> ...` writes this host's copy only and sends no request, for when you know the bucket is out of reach; `koto --allow-store-mismatch <verb> ...` does the same for a session whose header records another store. Both are given on the command line only, never in a configuration file or the environment, and each records a `store_exception_recorded` event in the session's log. The next command without the flag pushes what was left owed. Neither is a step to take on a `push_owed` or `session_conflict`; they exist for a person who decided to work without the bucket.

### What a read costs

A read checks a session with one listing of its objects in the bucket, which says whether it was imported elsewhere and whether its state file and its context manifest changed since this host last pulled or pushed them. Only what changed is downloaded, so a read whose local copy is current costs that one request. Inside a tick, a session the tick's commands already checked isn't checked again: the tick is the window a command relies on, so its later reads of that session make no request. That includes the tick's own session after its commands wrote to it, since those writes wait in the tick's batch and the tick checks the bucket again before it pushes them. A change another host makes during the tick is read by the next tick.

koto waits at most about 10 seconds for that listing, connecting and resolving the endpoint's name included, and the same goes for the listings that locate a session recording no prefix and for the check of whether the bucket holds a session at all. A bucket that accepts the request but gives no answer by then counts as one that can't be reached: from the session's own workspace the command warns and uses the local copy, and from another directory it fails, as described below. A failed listing isn't asked again in the same command.

Outside a tick, every koto command is its own process, so a script that calls `koto` many times would check the same session once per call. Instead, a check one koto process on this host made stands in for the next ones for `session.cloud.check_window_secs` seconds (default 5; `KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS` sets it from the environment). A write from this host ends the window at once, so this host always reads its own writes. The cost is the window itself: a write another host makes to a session can go unseen by this host's reads for up to that many seconds, and so can another host's import of the session. Writes don't share checks: each `koto context add` or `remove`, and each push of a session's state on its own, checks the bucket itself, so nothing this host writes reaches a session imported elsewhere. Set it to `0` to check in every process, as before, when sessions are written from more than one host at once and a read must see the other host's write immediately.

koto keeps what it last knew of the bucket's copy in host-local files beside the session in the local store (`cloud-sync.json`, `cloud-manifest.json`, `cloud-tick.id`, and `cloud-check.json` for the shared check). Nothing uploads them.

A `koto context get` or `koto context exists` records the read for the run journal. The read goes into `context-reads.jsonl` beside the session on this host, whether a script in the session's own tick made it or your shell did, and is never pushed. There are two exceptions. A script's read made when the session's log has had no entry for two minutes is logged in the session, so the session still counts as active. So is every read of a script whose own settings name no bucket, or another one, for instance because it changed to a directory without the project's config. Both are pushed with the tick. (A read from another agent session goes into that session's anchor.) When a visit's ticks run on two hosts, the run journal of the host that closes the visit counts only the spooled reads made there. The other host writes its own to its run journal as late reads, when it next ends a visit of that session.

A read of a key another host changed downloads the key into this host's copy of the session first, and records that pull as a `context_added` whose writer is `sync`. The pull follows the read: from the session's own tick it goes into the log and up with the tick's push; from anywhere else it goes into `context-reads.jsonl` beside the read, and the session's log and its copy in the bucket are left as they were. The next read finds this host's copy current and costs one listing.

### Commands a `koto next` runs

A `koto context` call made from a template's command (a default action or a gate) works on the session that `koto next` is advancing, and it doesn't push to the bucket itself. It writes the local copy and leaves the push to the tick, which pushes everything its commands wrote once, before it returns. A call costs a request or two instead of a full round of pulls and pushes, so an action can make many of them inside its time limit.

The tick's own writes to the session wait the same way: the events it appends as it moves through states, the header changes it makes, and the evidence fields a template copies into context. So a tick that passes through several states uploads the state file once, however many events it appends, rather than once per event. The batch-open marker described below goes up with the tick's first write.

Two checks still run: whether the session was imported elsewhere, which refuses, once per tick, and on the first write of the tick, whether another host's writes conflict with this one's, which also refuses. The tick checks both again before it pushes. The tick's own session is pulled from the bucket once, when the tick starts, not again by each command.

While the tick or its commands have writes it hasn't pushed, the bucket holds a `batch-open.json` object beside the session's state file, and `koto session import` refuses the session (`import_source_unpushed`). A koto command on the session that runs outside the tick on the same host, a read included, pushes the writes before it reads. A tick that was killed before it pushed leaves the writes on its host. The next koto command on the session there, `koto status <name>` for instance, pushes them and removes the object. The same command removes an object left by a `koto context` call killed while it was putting the object in the bucket, before it had written anything.

A `koto context add` or `koto context remove` for any other session, or made outside a tick, pushes at once, as before, unless it runs in a write window.

### Writing many keys outside a tick

Outside a tick, each `koto context add` or `remove` pushes the key, the context manifest and the session's whole state file, so a script that writes many keys in a row pays for a full push each time. A write window gives such a script the tick's batch. Set `KOTO_WRITE_WINDOW` to the session's name in the environment of the koto commands that write it, and close the window with `koto session flush <name>`:

```bash
export KOTO_WRITE_WINDOW=review
printf '%s' "$summary" | koto context add review summary.md
koto context add review findings.json --from-file findings.json
koto context remove review draft.md
koto session flush review
unset KOTO_WRITE_WINDOW
```

Every koto process carrying the variable writes that session's local copy and records the write in the session's batch, the same one a tick's commands use, without pushing it. A command that needs the bucket to hold the session whole before it goes on pushes the whole batch then, as it would a tick's. That covers every write koto makes to the session from such a process, not only context adds and removes: the log events they append, and those of any other command run with the variable, such as `koto decisions record`. The first write of the window pulls the session as any write does, checks whether another host's writes conflict, and puts `batch-open.json` in the bucket. After that the window's processes don't pull the state file again, and a read inside the window answers a key the window wrote from this host's copy. `koto session flush` then pushes the written keys, the manifest, the state file and `version.json` once, deletes the keys the window removed, and removes `batch-open.json`. It prints `{"name": "review", "flushed": true}`. Exit 0 means the bucket holds every write the window made; `"flushed": false` only says this command found nothing left to push, because nothing was written or something else on this host pushed it first. A flush that fails leaves the writes waiting and says why. One the bucket couldn't take, unreachable for instance, goes through when run again. A `session conflict`, another host having written the session since the window's first write, doesn't clear on a retry: settle it with `koto session resolve <name> --keep local` or `--keep remote`, as for any conflict.

While the window holds writes, `koto session import` refuses the session (`import_source_unpushed`), as it does during a tick's batch. A koto command on the session run without the variable pushes the window's writes before it does anything else, so a script killed before it closed its window leaves nothing stuck: the variable goes with the script, and the next koto command on the session on this host, `koto status <name>` for instance, pushes the writes and removes the object. The same holds for any other process on this host that writes or reads the session while the window is open, which ends the batch early but never loses a write. A `koto next` on the session pushes what the window held along with its own writes before it returns, whether or not it carries the variable. The variable only affects the cloud backend; under the local backend there is nothing to push and `koto session flush` changes nothing.

### Where a session lives in the bucket

A session's remote objects sit under a prefix derived from the workspace that created it: the first 16 hex digits of the SHA-256 of the canonical path of the directory koto ran in. A session named `review` created in `/srv/ws-a` lives under `<hash-of-/srv/ws-a>/review/`, and the commands above find it there from any directory on that host.

So the prefix is part of the session's identity. Running `koto next review` on another machine doesn't continue it, and on its own host `koto next` runs only from inside its execution anchor.

A session set to run in another directory (`koto session update review --execution-dir /srv/ws-c`) stays under its creation prefix, and koto writes a home pointer under the new directory's prefix, `<hash-of-/srv/ws-c>/review/koto/home`, naming that prefix and the session's `session_id`. The header lists the pointer's prefix in `origin.pointers`. A host with no copy of the session that runs a command naming it from a directory with the new directory's prefix finds it through the pointer: the command reads and writes the copy under the creation prefix, once that copy proves to carry the pointer's `session_id`, and `--workspace /srv/ws-c` reads it the same way. A pointer whose named copy is missing or carries another `session_id` is refused with `session_unlocated` (reason `pointer_mismatch`), with nothing read. A session created under the new directory's prefix with the same name is that directory's own, and the pointer doesn't stand in for it. Removing the session (`koto session cleanup`) deletes each pointer its header lists that still names it. A directory with neither prefix still gets `no_local_copy`. To continue a session in another workspace or on another host, import it (next section). To only read it, name its workspace with `--workspace` (below).

Every workspace on a host shares one local session store, and a session records the prefix it was created under with its origin (`origin.store.prefix`). koto reads and writes a named session at that prefix whatever directory a command runs in: `koto context get review notes.md` from `/srv/ws-b`, a subdirectory or anywhere else on the host reads the copy under `<hash-of-/srv/ws-a>/review/`, a write from there goes to that copy, and an older session called `review` under the current directory's prefix is never read or written. The same holds for `koto next` from a subdirectory of the session's execution anchor, for the header `koto session update --execution-dir` rewrites, and for the copy `koto session prune` deletes. Read from anywhere but its own workspace, the copy is read strictly: when the bucket can't answer (a failed listing, a GET failing after a good listing, a timeout) the command fails instead of answering from this host's copy. From the session's own workspace a bucket that can't be listed still gives a warning and the local copy, as before.

A session created by an older koto records no prefix (and one whose recorded value isn't the 16 lowercase hex digits koto derives counts as recording none). From the directory it is bound to, its execution anchor, it reads and writes exactly as before, with no extra request. From any other directory koto locates its copy among two candidates: the prefix of its execution anchor (`execution_dir`, else `origin.anchor`) and the prefix this host's last sync of it ran under. Each distinct candidate is listed once, so the command makes one or two listings more than the same command run from the anchor. When exactly one candidate holds the session's state, koto reads and writes that copy, strictly, as for a recorded prefix, once the copy proves to carry the local header's `session_id`; the pull the command makes anyway checks that, so it costs no extra fetch. Otherwise the command refuses with `session_unlocated` and changes nothing on this host.

When koto can't tell which copy is the session's own, the commands that name it refuse before they read or write anything: every `koto context` subcommand, `koto status`, `koto decisions record` and `list`, `koto overrides record` and `list`, `koto rewind`, `koto cancel` and `koto session resolve`. They exit 2 with a flat error whose `code` is `session_unlocated`, naming the session, a `reason` and the bucket prefixes it concerns in `locations`:

```
{"error":"session_unlocated: session 'review' records its copy under prefix 3f2a9c0d4b1e7a65, but the copy there is another session's (session_id 0b6f...), so nothing was read or written","code":"session_unlocated","command":"context get","session":"review","reason":"recorded_copy_mismatch","locations":["3f2a9c0d4b1e7a65"]}
```

The reasons are:

- `no_local_copy`: this host holds no copy of the session and the bucket holds none under the current directory's prefix, but another directory's prefix holds one. A session the bucket holds under no prefix was never used, and reads as absent. Run the command from the directory the session was started in, or read it with `--workspace` (below). The one exception is a declared bucket, one carrying a valid `koto-names/_complete`: there a session that only older koto releases have touched has no entry in the name index, so from other directories it reads as absent instead of refusing with `no_local_copy`, until the next `koto session index audit` revokes the declaration (see [Indexing the bucket's older sessions](#indexing-the-buckets-older-sessions)).
- `recorded_copy_mismatch`: the bucket holds no copy at the recorded prefix, or the copy there carries another `session_id`, so it is another session of the same name.
- `pointer_mismatch`: this host holds no copy of the session, and the home pointer under the current directory's prefix names a copy that is missing or carries another `session_id` than the pointer's; `locations` names the prefix the pointer names. Nothing was read or written. Run the command from the directory the session was started in.
The other four concern a session that records no prefix, named from outside its execution anchor. Each message names the anchor, where the session still reads and writes as before:

- `no_candidate_copy`: neither candidate prefix holds a copy of the session; `locations` lists the prefixes koto asked.
- `ambiguous_copies`: both candidates hold a copy, so koto can't tell which is the session's own; `locations` names both.
- `candidate_copy_mismatch`: the one candidate's copy carries another `session_id`, so it is another session of the same name, or one side carries no `session_id` to confirm it by.
- `candidate_unreadable`: listing a candidate failed, so koto can't tell what it holds. Run the command again once the bucket answers.

Telling a never-used name from one held under another directory's prefix costs listings. A command that names a session with no copy on this host, and finds no state for it under the current directory's prefix, lists the bucket's top level to learn the workspace prefixes, then lists `<prefix>/<session>/` under each of the others, 64 at a time, until one holds the session. A name used nowhere pays for all of them: with N workspace prefixes in the bucket, N listings after the top-level one, in about N/64 rounds of round trips, and on every such command, since nothing is kept between commands. A few hundred prefixes cost a few seconds, and the cost grows with the number of directories that have ever used the bucket, since a name lookup keeps no record of where names live. The whole lookup has a 6-second deadline (below), so on a bucket of a few thousand prefixes the scan may not finish, and a name used nowhere then gets `session_lookup_failed` instead of not-found until the bucket is declared (see [Indexing the bucket's older sessions](#indexing-the-buckets-older-sessions)). `koto dashboard` reads the bucket differently, at a cost that doesn't grow with history; see [What the dashboard reads](#what-the-dashboard-reads). A session with a copy on this host, or with state under the current directory's prefix, makes none of these listings.

The whole lookup, from the first listing of `<session>/` under the current directory's prefix to the last listing of the scan, has a deadline of 6 seconds. A listing the bucket throttles or fails to answer (429, 500, 502, 503 or 504), or that gets no answer, is asked up to three times, and koto waits at most 10 seconds for each ask, connecting and resolving the endpoint's name included, but never past the deadline: each ask is cut to the time left, and no ask starts once it is spent. A failed listing doesn't stop the scan: the other prefixes are still asked, and one that holds the session within the deadline still wins, so the command refuses with `no_local_copy` as above. When the lookup can't finish, because a listing still fails after its asks, the deadline passes with prefixes left unasked, or the bucket can't be reached at all, koto can't tell whether another prefix holds the session. The command then exits 3 with `code` `session_lookup_failed`, rather than reading the session as absent, within about 6 seconds of the lookup's start. The error names the listings that failed and what the bucket answered, and the prefixes it didn't get to ask, up to 10 in all with a count for the rest; when the bucket couldn't be reached, or gave no answer within the deadline, it says which. A session koto removed itself on this host is the one exception: with the bucket out of reach, `koto status` still answers from the finished record it left. Run the command again once the bucket answers. `koto init` doesn't make this lookup, so a new session can still be created offline.

A missing name the bucket did answer for still gets the not-found reply, exit 2 with no `code` (`koto context exists` exits 1), so a caller tells "no session has this name" from "koto couldn't find out" by the `code` and the exit status, without reading the message:

```
{"error":"session 'review' has no copy on this host and the bucket holds none under this directory's prefix 3f2a9c0d4b1e7a65, and koto can't tell whether another directory's prefix holds it: ...; nothing was read, so run the command again once the bucket answers","command":"status","code":"session_lookup_failed","session":"review","reason":"listing_failed","index":"declared"}
```

The refusal's `reason` is `timed_out` when a read got no answer before the deadline or the deadline passed with prefixes unasked (the bucket may only be slow, and asking again can succeed), `unreachable` when the bucket couldn't be reached, and `listing_failed` when the bucket answered a listing with a failure that persisted after koto asked again. Its `index` is `declared`, `undeclared` or `unknown`, as the lookup read the bucket's name index. On an undeclared bucket of many prefixes the top-level listing and the sweep can't fit inside the deadline however often the command runs, so there the message names `koto session index audit` and `koto session index declare`; see [Indexing the bucket's older sessions](#indexing-the-buckets-older-sessions).

The local backend answers a name the same from every directory and never refuses.

### The deadline of a decisions read

The deadlines above bound one lookup. A read-only decisions command (`koto decisions list`, `show`, `open` and `content read`) makes many bucket requests: the sync pull, the locate lookup, and one listing for each session area it reads. Each of them has its own timeout, so without an overall bound a bucket that answers slowly, or stops answering, could hold the command for as long as every request's timeout and retry took together.

Each of these commands has an overall deadline of 120 seconds, from the moment it starts, covering everything it does: connecting and resolving the endpoint's name, the pull, the lookup and every listing. `--deadline-secs <n>` sets it for one call, at least 1. The default is twice the longest timeout koto gives a single request (60 seconds), so one slow request that still answers doesn't fail the read. `koto decisions open --person --at` also has shorter limits of its own, which name what they cut in `unread`; a `--deadline-secs` of 27 or more lengthens them (see the fleet read in [cli-usage](cli-usage.md#decisions-open)).

A read that hasn't finished when its deadline passes exits 4, and its stdout holds only one JSON error, where koto's other refusals go:

```
{"error":"koto decisions show didn't finish within its 120 s deadline: the bucket didn't answer for 2 of the 9 sessions it was asked about; pass a larger --deadline-secs to wait longer","code":"read_deadline","command":"decisions show","deadline_secs":120,"sessions_asked":9,"sessions_unanswered":2}
```

`sessions_asked` counts the session reads the command set out to make and `sessions_unanswered` the ones not answered when the deadline passed, including any still queued behind a slow one. A read that finished before its deadline prints exactly what it would without one. Exit 4 is used for this alone; 0 to 3 keep their meanings (see [the decisions read deadline](cli-usage.md#the-decisions-read-deadline)). `koto decisions chain`, `history`, `precedent` and `attempts` read only this host's copies and take no deadline.

### Indexing the bucket's older sessions

The sweep above is what a lookup falls back on because the name index can't be trusted to be complete: sessions an older koto created have no entry under `koto-names/`. Three operator commands change that. Each works only under the cloud backend (under the local backend it refuses with exit 2 and makes no request), prints every key it will write or delete before it writes, and asks `[y/N]`; anything but `y` or `yes`, end of input included, exits 2 with nothing written. `--yes` skips the question, for a scheduled run.

```bash
koto session index audit [--prune [--revoke]] [--yes]
koto session index declare [--no-probation] [--yes]
koto session index revoke [--yes]
```

`koto session index audit` lists the bucket's top level, each workspace prefix, each session under it and every entry under `koto-names/`, then PUTs the empty entry `koto-names/<name>/<prefix>` for each state object that has none. It ends by writing the audit record `koto-names/_audit`, a small JSON object with the audit's start and finish times and its counts, and prints the counts: prefixes, sessions, entries written, entries pruned, stale entries and keys skipped. A listing that still fails after its retries doesn't stop the walk, but the run then writes no audit record and exits 3. A name or prefix that isn't one koto would write (a key under a workspace prefix whose session part fails the session-name rule, an entry whose prefix isn't 16 lowercase hex digits) is skipped, counted and printed escaped, and never written or deleted.

An entry whose prefix holds no state for its name is stale: the session was deleted or moved. The audit counts stale entries and keeps them. `--prune` deletes them. On a declared bucket, pruning would remove entries lookups trust, so `--prune` alone refuses there with exit 2, and `--prune --revoke` deletes `koto-names/_complete` first, before any entry, giving up the declaration until someone declares again.

`koto session index declare` walks the bucket again and PUTs the declaration, `koto-names/_complete`, only when every listing answered, a valid audit record exists, no state object lacks its entry (it names any that does), and the probation has passed: the newest state object in the bucket must be at least 7 days younger than the audit record. Both times are the `LastModified` the bucket gave the objects, never the host's clock, so a host whose clock is wrong can't shorten the wait. The 7 days are there to catch an older koto still writing to the bucket: its new sessions arrive with no entry, and both the next audit and `declare` see them. On a quiet bucket, where no state object is written in the 7 days after the audit, the probation can't pass on its own; `declare --no-probation` declares without it, and every other check still holds. Running the audit again restarts the probation.

`koto session index revoke` deletes `koto-names/_complete` and nothing else.

A declared bucket trades one case for speed. A lookup of a name the bucket doesn't hold costs 3 requests whatever the number of prefixes, instead of one listing per prefix. But a session that only older releases have touched has no entry, so from other directories it reads as not found rather than refusing with `no_local_copy`, until the next audit finds it. When an audit on a declared bucket finds a state object with no entry that is newer than the declaration's audit, it deletes `koto-names/_complete` before anything else, prints that object's key, and backfills its entry. So for any declared bucket that older releases might still reach, run `koto session index audit --yes` on a schedule.

Securing the index:

- Restrict writes of `koto-names/_complete` to the operator's credentials with a bucket policy. A host that can write it can make lookups trust an incomplete index.
- Turn on object versioning, so an overwritten declaration or audit record can be inspected and reverted.
- Keep `koto-names/` out of lifecycle rules that expire objects. An expired entry makes its session read as absent on a declared bucket.
- Session names, and the prefix that holds each, are readable by anyone who can list `koto-names/`. Deleting a session leaves its name there until an audit with `--prune`.

koto's own reads of other sessions, such as an agent session's anchor or another member of a hierarchy, use the same copy, and a session koto can't locate is read as this host holds it. `koto next` keeps its own check: it refuses a directory outside the session's execution anchor with `execution_anchor_mismatch`.

### Requiring a minimum koto version

A bucket can refuse writes from koto builds older than a version, its floor. Raise it when a release changes something older builds would get wrong, once every host has upgraded:

```bash
koto session floor show [--json]
koto session floor raise <X.Y.Z> [--yes]
koto session floor lower <X.Y.Z> [--yes]
```

The floor is a set of empty keys `koto-floor.v1.<X.Y.Z>` at the bucket's root, and the highest one wins. Every command that can write the bucket checks it first; a build below it is refused with `version_floor_unmet`, exit 3, before it writes anything here or in the bucket, and its reads keep working (see [the error codes](../reference/error-codes.md#version_floor_unmet-version_floor_unreadable-and-version_floor_denied)). A key under `koto-floor.` that a build can't read refuses that build's writes too.

Each host lists the floor at most once per process and remembers the answer for 5 minutes in `cloud-floor.json` in the koto home, so a warm host's commands send no request for it. A raise therefore reaches every host within 5 minutes; `show` counts it as in effect 8 minutes after the bucket wrote the key, which covers that window and a write already in flight.

- `show` lists the floor, reads the key that sets it for the bucket's own clock, and prints the floor, when it was raised, when it takes effect and whether this build meets it. It only reads, so a build below the floor can run it. With `--json` it prints `bucket`, `floor`, `key`, `raised_at`, `effective_at`, `bucket_now`, `in_effect`, `window_secs`, `margin_secs`, `keys`, `unreadable`, `running` and `meets`.
- `raise` makes the floor at least the version. It refuses a version this build doesn't meet with `floor_above_build`, exit 2, since that would refuse this host's own writes. When the floor is already at least the version it writes nothing and exits 0, so a rollout script can run it twice. Otherwise it PUTs the key once, create-only.
- `lower` works from any host, even one the floor locks out. It PUTs the lower key if it's absent, then deletes every floor key above it and every `koto-floor.v1.` key this build can't read, in that order, so the floor never drops below the version partway. Builds between the two versions may write again, and other hosts may go on refusing for up to 5 minutes.

`raise` and `lower` print what they will write and ask `[y/N]` unless given `--yes`. All three refuse the local backend and `--offline` with exit 2 before any request, and exit 3 when the bucket doesn't answer. Restrict writes under `koto-floor.` to the operator's credentials where the store allows it: a host that can write there can lock every other host out until someone lowers the floor.

### Changing a session's directory

`koto session update <name> --execution-dir <dir>` is a different thing. It's for a checkout that moved on the same host, or one that was deleted: it points the session at the directory its ticks should run in from now on. Don't use it to carry a session to another machine.

The change is a setting, not a move. The session keeps its id, its name and its prefix in the bucket, so the rewritten header and its `execution_dir_changed` event go up to the session's own copy and nothing moves in the bucket. You can run it from any directory, the new one, the old one or neither, and it works even when the old directory is gone. No later write from any directory is refused because the directory changed.

A session created by an older koto records no prefix. Before its directory changes, the update records the prefix the session lives under now in `origin.store.prefix`, so the change can't move it; when the header has no origin at all, the update writes one, anchored at the session's directory at that point. Finding that prefix follows the rules in [Where a session lives in the bucket](#where-a-session-lives-in-the-bucket): when koto can't tell which copy is the session's own, the update refuses with `session_unlocated` and changes nothing.

When the new directory's prefix isn't the session's own, the update also writes the home pointer described in [Where a session lives in the bucket](#where-a-session-lives-in-the-bucket), after listing its prefix in the header's `origin.pointers`, so a second host running from the new directory finds the session by name. It's written again on every `--execution-dir` to that directory, so an update whose pointer write failed is finished by running it again. A session whose header records no `session_id` gets no pointer.

If the bucket doesn't confirm the push, the update still finishes on this host and exits 3 with `push_owed` listing what is owed; run `koto session flush <name>` once the bucket answers.

### Reading a session's template on another machine

A session's log records its compiled template at a path in the koto home of the machine that created it, so on another machine that file is usually missing, or in a home you can't enter. `koto status`, `koto cancel` and `koto decisions record` then read the copy koto pushed to the bucket at `koto init`, and so do `koto status <parent>` and `koto workflows --children <parent>` for each child. The copy must match the hash the session records. When it doesn't, or the bucket has none, `status`, `cancel` and `decisions record` exit 3 with `failed to read template` and the reason. A child whose copy can't be used reads `pending`, with a warning on stderr (none under `--offline`, which never asks the bucket), and `koto workflows --children` leaves out the batch details when the parent's can't.

koto keeps no file from such a read. The template holds the commands a session runs, and `koto next` doesn't take it from the bucket: on another machine it still exits 3 with `template_error`. To continue the session there, import it (next section), which has its own `--trust-template`. Other commands that take something from the template also still need the recorded file, among them `koto overrides record`, `koto review record`, `koto decider answer` and `koto init --attach-live`. `koto rewind` works without it, but warns and leaves the keys the state clears on entry for the next tick.

### Reading a session in another workspace

A finished session is often the record of what a run did, and a later reader, say on a fresh checkout on another machine that shares the bucket, wants to read it without importing it. Name the workspace before the verb:

```bash
koto --workspace /srv/ws-a status review
koto --workspace /srv/ws-a context get review summary.md
koto --workspace 3f9a1c0d2b4e6f81 context list review
```

`--workspace` takes the workspace's absolute path as it was on the host that created the session, the same path `koto session import --from` takes, or its id: the 16 lowercase hex digits of its prefix in the bucket. Four verbs accept it: `koto status`, `koto context get`, `koto context exists` and `koto context list`. They read the session where it is and write nothing: no object in the bucket, no `context_read` record, and no copy in this host's session store. Because they never touch this host's shared copy, they don't refuse with `session_unlocated`. What a read downloads is kept in a temporary directory that koto removes before it exits. This host doesn't become the session's host, and the source isn't marked migrated.

Every other verb refuses the option with `workspace_read_only` (exit 2) before it reads or writes anything, so a reader can't advance, change or remove another workspace's session by mistake. The option goes before the verb; after it, the verb's own arguments are parsed and `--workspace` is an unexpected argument (`koto session anchor open` has an unrelated `--workspace` of its own).

The errors a read through `--workspace` can print, each as JSON with a `code`:

| `code` | Exit | Meaning |
|--------|------|---------|
| `session_not_found` | 2 | The workspace has sessions in the bucket, but not this one |
| `workspace_not_found` | 2 | The bucket holds no session under the workspace's prefix |
| `workspace_unreadable` | 3 | Listing or reading the bucket failed; nothing is reported as empty |
| `invalid_workspace` | 2 | The value is neither a 16-digit lowercase hex id nor an absolute path |
| `invalid_session` | 2 | The session name isn't one koto could have created |
| `workspace_needs_cloud` | 2 | The session backend here is local, so there's no bucket to read |
| `workspace_read_only` | 2 | The verb writes or removes |

A session that was imported elsewhere is still read: the four verbs answer from the source's last pushed copy in the bucket, as they do in its own workspace (see "What happens to the old copy" below).

## 5. Moving a session to another host

`koto session import` reads a session from another workspace's prefix in the bucket and creates it as a new local session in the directory you run it from. Both hosts need the cloud backend pointed at the same bucket.

### Stop the source first

Import a stopped session only: if the source keeps advancing after the import, the session forks into two copies that nothing reconciles. Before you import:

1. Stop every process that advances the session on the source host: the agent, any loop ticking `koto next`, anything writing context.
2. Make sure its last write reached the bucket. If any command on the source host exited 3 with `push_owed`, `koto status <name>` there lists anything under `owed`, or you aren't sure, run this on the source host, from the source workspace:

   ```bash
   koto session resolve review --keep local
   ```

   `--keep local` uploads the whole local session, state file and context, to the bucket.

koto can't tell whether a source is still moving. Anything the old host writes after the import has read the source never reaches the new copy.

### Have the template on the new host

The imported session needs the compiled template it recorded, matched by hash. By default koto takes it from the new host's own template cache, so compile the session's template there first, from a checkout that matches the one the session started with:

```bash
koto template compile path/to/review.md
```

Or pass `--trust-template` to the import, which takes the compiled template the source pushed to the bucket at `koto init`, after checking that its hash matches the session's. That template holds every command the session runs, so pass it only when you trust everyone who can write to the bucket. A session created by a koto that didn't push its template has no copy in the bucket; compile locally for those.

### Run the import

On the new host, `cd` to the directory the session should run in and run:

```bash
koto session import review --from /srv/ws-a
```

`--from` is the absolute path of the source workspace as it was on the host that created the session, symlinks resolved. A relative path is refused. To find it, run `pwd -P` in the source workspace; `koto session list` there shows the session's name. The current directory becomes the new session's execution anchor and its workspace, so run the session's later commands from there.

If a different session called `review` already exists on this host or under this workspace's prefix, give the import a new name. The source's own local copy doesn't count: on the host that created the session, the import takes the name over (see "Importing on the same host" below).

```bash
koto session import review --from /srv/ws-a --as review-b
```

On success it prints one JSON object:

```json
{"name":"review","imported":true,"from":{"workspace":"/srv/ws-a","session":"review"},"keys":4,"template":"local-cache","marked":true}
```

| Field | Meaning |
|-------|---------|
| `name` | The session's name here (the `--as` name when given) |
| `from.workspace`, `from.session` | Where it came from |
| `keys` | How many context keys came across, after the keys the import leaves behind (see "What the import settles in koto's own keys" below); the `koto/imported-from` record the import writes isn't counted |
| `template` | Where the compiled template came from: `local-cache`, `bucket` (under `--trust-template`), or `unchanged` when a re-run found the session already built |
| `marked` | The source now carries its migration marker |

The new session holds the source's events plus a `session_imported` event, every context key, and the compiled template, and a continues relation to the source (see "What the import settles in koto's own keys" below). Before the copy is pushed under this workspace's prefix, the import writes a back-reference beside the source; only after the push does it leave a `migrated.json` marker there, so a push that fails leaves no marker.

Running the same import again on a copy an earlier release built, which has no relation, adds the relation and exits 0. If the copy's relation names a different session, the import exits 2 with `relation_conflict` and changes nothing.

Two keys are the exception. `workflows/publish-location`, the Claude Code `/workflows` folder koto renders the session into, names a folder on the host that wrote it, so it never goes to the bucket and the import doesn't carry it. `workflows/publish-explicit`, which `koto workflows publish` writes to mark that same folder as set by hand, stays on the host with it. A manifest pushed by koto 0.19.0 or earlier can list the location without its object; the import skips that entry too. On its first commit on the new host, the session publishes its own location from `KOTO_WORKFLOWS_DIR` or the Claude Code session there.

A child session isn't imported on its own, and importing a parent doesn't bring its children: the import copies only the named session's own objects. Neither is an anchor's close session (a session whose header has `kind: "anchor-close"`): the import refuses one with `import_source_is_anchor_close`.

### What the import settles in koto's own keys

The keys under `koto/` are koto's records about the session (see "The reserved `koto/` area" in the [CLI usage guide](cli-usage.md#the-reserved-koto-area)). The import treats the bucket as untrusted for them:

- It leaves behind the observed marker (`koto/anchor/observed`), any close record (`koto/anchor-close`), every `koto/links/closes/*` link and any `koto/imported-from` the source carried. An imported anchor therefore has no observed marker: it closes once `retention.idle_period` has passed since its last activity, which is the `session_imported` event the import appends.
- It checks every link it keeps (`koto/links/<kind>/<peer>`): a known kind, a session name as the peer, and a body of at most 4 KiB naming that same peer. A link that fails is dropped, with a warning on stderr naming the key and why.
- It settles each `koto/links/held-by/<anchor>` link by the anchor it names, using the `KOTO_ANCHOR` the import runs with as the importing agent session's anchor. The link is kept when that name resolves in this host's store to an anchor that is open and not migrated; the anchor's recorded workspace is a hint only and never decides it. Otherwise it is rewritten to `koto/links/held-by/<your anchor>`, its body carrying `"was"` with the old name, or, when the import runs with no anchor (or `KOTO_ANCHOR` names no anchor here), dropped. Dispatched-by links are carried unchanged.
- It writes `koto/imported-from`, `{"from_session": "<source name>", "from_session_id": "<source id>"}`, into every copy, replacing anything the source held there. That record is what lets the retention rule treat the source as migrated and resolve links naming it to the copy.
- It drops every `koto/links/continues/*` relation the source held, since the copy continues the source, not the source's own predecessor, and writes the copy's one relation, `koto/links/continues/<source name>`. Its body records the source's name, session id, workspace path and bucket prefix, plus the copy's own session id. That relation is what keeps the source while the copy stands (see "Removing the old copy and its marker").

The copy's manifest is written from what it then holds, so later verification sees the changed keys. The source gets a back-reference to the copy and the migration marker, and nothing else.

An anchor's template is embedded in koto and never reaches the template cache, so an anchor imports with this build's embedded template when its hash matches, with no `koto template compile` first.

So import an anchor before the sessions it holds when you move them together: a session imported after its anchor, while that anchor is still open, keeps its held-by link naming it. Import from your own agent session's shell (with `KOTO_ANCHOR` set) to have that session hold what you import, or from a bare shell to let the retention rule release a finished session once `retention.keep` has passed since it finished.

### What happens to the old copy

From then on the source is a read-only predecessor of the copy. Every command that would change it, in its own workspace, exits 2 with `session_migrated` and a message naming where the session went: `koto next`, `koto context add` and `remove`, `koto rewind`, `koto cancel`, `koto decisions record`, `koto overrides record`, `koto session link`, `resolve`, `update`, `pin` and `unpin`.

```
session_migrated: session 'review' was migrated to 'review' in /srv/ws-b; continue it there
```

The reads still work. `koto status`, `koto context get`, `exists` and `list`, and `koto decisions list` and `koto overrides list`, exit 0 on the source, and so do their `--workspace` forms. They answer from the source's last pushed copy in the bucket, and a read changes nothing: the source's objects, the marker and the copy stay byte-identical, and no read record is written.

Apart from the back-reference and the marker, nothing under the source's prefix is written, and nothing is deleted. The source's state file and context keys stay in the bucket while the copy stands (see below), or until someone runs `koto session cleanup review` in the source workspace, which removes them and the local copy but keeps `migrated.json`. Cleanup, a terminal tick and `koto session prune` without `--migrated-from` never delete a `migrated.json`, so any copy of the session still left in that workspace keeps refusing.

An imported session is an ordinary session in its new workspace, so it can be imported again from there to a third one.

### Importing on the same host

Workspaces on one host share one local session store, so on the host that created the session its old copy already holds the name. Run the import without `--as` and it takes the name over, so every caller that looks the session up by name finds the new copy:

```bash
cd /srv/ws-b
koto session import review --from /srv/ws-a
```

It prints the same JSON as an import from another host, with `name` set to `review`. Afterwards `koto status review` run from the source workspace answers with the source's state, and from this workspace with the copy's. Before it writes anything, it checks the old copy and refuses, leaving it untouched, when:

- another process holds the session's lock, or a `koto next` on it is still running (`import_source_running`): stop it first;
- the local copy holds events or context the bucket lacks (`import_source_unpushed`): run `koto session resolve review --keep local` in the source workspace, then import again;
- a local session names it as its parent (`import_source_has_children`).

A local copy behind the bucket is fine: the import takes the bucket's events, as it does from another host.

The import builds the new session in `~/.koto/sessions/.takeover-review/`, pushes it under this workspace's prefix, writes the marker on the source, and only then swaps the two directories in one atomic call. After the swap `.takeover-review/` holds the old copy, which is deleted once the import has checked it's still the copy it read. A copy that changed in between is moved aside to `~/.koto/sessions/.kept-takeover-review-<time>/`, with a warning naming it, so nothing it holds is lost and the name stays usable. While `.takeover-review/` exists, commands on `review` refuse and name the import to run.

If the import stops at any step, run the same command again: a stop before the marker starts over, and a stop after it finishes the swap with the session id the marker recorded. A re-run never overwrites a copy under this workspace's prefix that has moved past its `session_imported` event; it refuses with `import_source_migrated` instead.

The swap needs a filesystem that can exchange two directories atomically (`renameat2` on Linux, `renamex_np` on macOS) with the store on one device. Where that isn't available, the import refuses before writing anything and names `--as`; an import under a new name works everywhere. Running the import from the source workspace itself, or with `--as`, behaves as it always has.

### Removing the old copy and its marker

Markers pile up under the old workspace's prefix, each beside whatever of the old copy is still there. The old copy stays while the session that continues it stands. Once it doesn't, and the old host can't come back and advance its copy, remove the markers with `koto session prune --migrated-from`, run from any workspace on the same bucket:

```bash
koto session prune --migrated-from /srv/ws-a                  # preview
koto session prune --migrated-from /srv/ws-a --apply --plan <token>
```

Pass the old workspace's absolute path as it was on its own host, the same path `koto session import --from` took. The preview lists every marker under that workspace's prefix with the session it names, where the session went, the marker's age (from its `migrated_at`), what the target holds now, and whether it would be removed and why. The target status comes from a listing of the target's prefix and a read of its state file, checked against the old copy's own state file:

| `target_status` | What the bucket holds for the target |
|-----------------|--------------------------------------|
| `present` | A state file whose header carries the session id the marker names, and whose whole log reads with no error and begins with every event of the old copy's log, unchanged |
| `replaced` | A state file for another session under the same name |
| `migrated` | A marker of its own: the session moved on again |
| `absent` | No state file |
| `unverified` | The right session's state file, but its log doesn't read to the end (a line that doesn't parse, the last one included, or a gap in its sequence), it ends before the old copy's does, it holds a different event at some point the old copy's log reaches, or the old copy can't be listed or its log can't be read |
| `unknown` | The listing or the read failed |

A marker is removable only when its target is `present` and the continues relation no longer keeps the old copy. For a `present` target the prune walks the relation with the copy as a later member. While the copy, or any session that continues it, has standing (it is running, pinned, or within its retention period), the marker and the old copy are kept with the reason `relation`, and the entry carries `relation_keepers`: each keeper with its `standing` (`alive` for a running copy), `retention_passes_at`, `pin` and the `path` of sessions between the old copy and it. When the copy has finished, its retention has passed and it is unpinned, the entry is removable with the reason `released`. Any other target status keeps the marker, with the status as the reason (`absent` for an absent target), because the old copy beside it may be the only one left. A marker whose body doesn't parse, has no `migrated_at`, or whose target doesn't name a session and a workspace prefix is kept as `unreadable`. Every entry carries `removable`, a `reason` and a `detail` sentence. An entry whose old copy could be listed and its log read also carries `objects`, the number of objects its removal deletes, the marker included.

A source imported by an earlier release, whose copy has no relation but whose marker names the copy, is still kept while the copy runs, with the copy named as the keeper. So is a prune run on a second host that never pulled the copy. In a chain, if v1 was imported into v2 in one workspace and v2 into a third with the copy running, a prune of the first workspace keeps v1, naming the copy as keeper with v2 in its `path`.

`session.cloud.marker_retain_days` is still accepted but no longer decides removal. A run where a config file sets it adds `ignored` (`["marker_retain_days"]`) to its JSON, prints `ignored: marker_retain_days no longer decides removal` on stderr, and otherwise behaves as it would without it.

Removing a marker deletes everything under `<prefix>/<name>/` in the old workspace's prefix, the marker last. The marker isn't removed on its own: without it, the old copy would read as a live session again. An old copy whose state file is already gone, as a removal that stopped part way leaves it, has no events left to compare, so a retry only needs a target whose log reads cleanly. Apply reads each marker again and judges it again, so a marker rewritten since the preview, or whose target changed, is skipped with the reason. Nothing locks the bucket between that last judgement and the deletes, so a target that changes in that short window isn't seen. If a delete fails, that entry stops before its marker goes, so the old copy still refuses; it is listed under `failed`, the run exits 3, and running it again finishes the job.

The plan token and stored plan work as they do for finished sessions (see the [CLI usage guide](cli-usage.md#session-prune)): an unchanged token applies, one whose set changed exits 4 with `prune_plan_stale`, and the stored plan records the workspace. `--apply` without `--plan` removes what is removable now. Marker removal never touches the local session store: a local copy of the old session on the host you run it from stays, and the only local write is the stored plan.

Remove the old host's local copy first. Once the marker and the old copy in the bucket are gone, nothing is left to refuse for it: a local copy still on the old host reads as an ordinary session there, and the next command that syncs it pushes it back under the old workspace's prefix. Run `koto session cleanup <name>` in the old workspace on that host before you prune (cleanup leaves the marker in place), or retire the host. A pin on the old copy doesn't stop this: the import carried the pin to the moved copy, so the old copy's pin keeps nothing, cleanup removes it, and `koto session unpin` refuses it as a migrated source. An import an older release ran may not have carried the pin, so check that the moved copy is pinned (`koto session list --pinned` in the new workspace) before removing the old one. Any other pinned session refuses cleanup until `koto session unpin <name>` releases it.

### Older releases

The relation only protects the old copy from a release that knows it. An older release's local prunes over-keep a chain. Under the cloud backend, an older release can delete a predecessor whose successor it never pulled. And an older release's `koto session import` still retires its source: it leaves the marker and no relation on the copy.

### Import errors

A refusal or failure prints `{"error": {"code": "...", "message": "..."}}`. Exit 2 means you need to change something before running it again; exit 1 is a failure where running it again can help.

| Code | Exit | What it means | What to do |
|------|------|---------------|------------|
| `import_requires_cloud` | 2 | The backend here is local, so there's no bucket to read | Set `session.backend` to `cloud`, pointing at the source's bucket |
| `import_source_not_found` | 2 | The source workspace's prefix holds no state file for that name, or `--from` isn't absolute | Check the session name and pass the source workspace's canonical absolute path as it is on its own host; check both hosts use the same bucket |
| `import_source_migrated` | 2 | The source already carries a migration marker | Continue the session where the message says it went, or import from that workspace instead |
| `import_source_is_child` | 2 | The named session is a child of another session | Import the session at the top of its tree |
| `import_source_is_anchor_close` | 2 | The named session is an anchor's close session (`kind: "anchor-close"`), which records a close on its own host | Import the anchor or the sessions it holds instead; a close session is never imported |
| `import_name_taken` | 2 | A different session already has the name here or under this workspace's prefix | Pass `--as <new-name>`, or remove the session holding the name if it isn't wanted |
| `import_template_unavailable` | 2 | No usable compiled template with the session's hash: none in this host's cache, or under `--trust-template` none in the bucket or one that doesn't match | Run `koto template compile` here on the session's template from a matching checkout, then import again without `--trust-template` |
| `import_source_unreadable` | 1 | A source object is missing, failed validation (for example, a state log this koto can't carry intact), or was refused for a reason other than the bucket being unreachable | If the message names a validation failure, the source needs repair on its host |
| `import_source_unreachable` | 1 | A source context key couldn't be fetched because the bucket didn't answer (a dropped connection, a timeout, a throttle or a 5xx), still failing after retries. The keys fetched before it are kept | Run it again after a backoff; the re-run fetches only the keys still missing |
| `import_push_failed` | 1 | Building the session here, pushing it, or moving it into place failed. Before the source is marked, what the run pushed was taken back; once it's marked (a same-host import whose swap failed), everything is kept and the message says so | Fix what the message names (usually connectivity or local disk) and run the same import again; after the marker, that finishes it. When the message names `--as` (a same-host import this host's store can't swap), import under another name instead |
| `import_source_running` | 2 | Same host only: another process holds the source session's lock, or a `koto next` on it is in flight and holds its `tick.lock` | Stop whatever is advancing the session, then import again |
| `import_source_unpushed` | 2 | The source's host holds writes the bucket lacks. On the same host: the source's local copy holds events or context keys the bucket lacks. From any host: the bucket holds the source's `batch-open.json`, left by a `koto next` that stopped before it pushed its commands' writes, or by a write window not yet closed | Same host: run `koto session resolve <name> --keep local` in the source workspace. For `batch-open.json`: run any koto command on the session in the source workspace on its host, such as `koto status <name>`. Then import again |
| `import_source_has_children` | 2 | Same host only: a local session names the source as its parent | Finish or clean up the child it names, or import under `--as` |
| `import_unmarked` | 1 | The session was imported and pushed, but the marker on the source couldn't be written, so the old copy won't refuse yet | Run the same import again; it writes only the marker. Keep the source stopped until it succeeds |

## 6. Handle conflicts (rare)

If the local copy and the bucket's copy of the same session both advanced since they last agreed, koto detects the conflict:

```
session conflict: local version 7 (machine a1b2c3), remote version 6 (machine d4e5f6)
```

Resolve by picking a side:

```bash
koto session resolve <name> --keep local   # force-upload your version
koto session resolve <name> --keep remote  # download the bucket's version
```

`--keep local` uploads in one pass: it reads the bucket's manifest once and uploads only the context keys whose content the bucket doesn't already hold, several at a time, then the manifest, the state file and the version. The response's `elapsed_ms` says how long the session took.

The resolve works from any directory on the host that holds the session's copy. It doesn't first push a batch that a failed push left open: `--keep local` uploads that batch's writes with the rest of the session, and `--keep remote` drops them.

A host learns from the bucket's version number that another host wrote. A write that reaches the bucket late, because it was made with `--offline` or while the bucket couldn't be reached, raises that number past the bucket's when it goes up. So a host that hasn't read it gets the conflict at its next write instead of writing over it. What this host meets when another one wrote first is [below](#when-a-late-write-went-up-after-another-machines). If other hosts write the version record at the same moment, koto counts again, up to four times. After that the record stays owed and the command exits 3 with `push_owed`: what it wrote is in the bucket, but the number doesn't show it yet, and the next command that pushes sends it. A `koto session resolve` that ends this way while a failed push's batch is open has to be run again.

A version record in the bucket that doesn't parse says nothing about who wrote last, so no push writes over it. Commands exit 3 with `push_owed` and `koto session flush` as the `push_command`, but a flush can't clear this; the message on stderr names `koto session resolve <name>`, which replaces the record with either side. The number it sets can be lower than one another host has already seen, and that host's next write would then go over this one's without a conflict. So before the other hosts write again, copy what only they have and run `koto session resolve <name> --keep remote` there. Copy the folder `ctx` in the directory that `koto session dir <name>` prints, without a `koto context get` first: a read can bring the bucket's value over that host's, or send that host's over the bucket's.

An older koto sends a late write with its own number, so every host that shares a session needs a release with this check.

The state log is checked the same way on every sync. A pull replaces this host's log with the bucket's copy only when the copy holds every local event (or is another session's under the same name, which it replaces as before); a copy that lacks some, such as another directory's older copy, leaves the local log as it is. A push goes up only over the copy this host last synced (an `If-Match` on its ETag, or `If-None-Match: *` for a first push), and when that copy moved, only if the push holds every event the copy has. A copy that moves again before the push lands is read and compared again, up to four tries in all. A copy that already holds everything in the push needs nothing more, and the push is done. If the copy kept changing under all four tries and never diverged, that isn't a conflict: the state log stays owed, the command exits 3 with `push_owed`, and the next push of the session carries it. When the two sides each hold an event the other lacks, the command refuses and overwrites nothing:

```
session conflict: session 'review' has diverged between this host's log (14 events, 5210 bytes, last seq 14) and the bucket's copy at 3f9a1c0d2b4e6f81/review/koto-review.state.jsonl (14 events, 5198 bytes, last seq 14); the pull was refused. Nothing was overwritten. ...
```

Resolve it with `koto session resolve` as above. A push that refuses this way after an append leaves the event in this host's log, and the command exits non-zero.

Context keys are compared one at a time when they're read. When this host's copy of a key differs from the home's, the read keeps whichever is newer. Which one that is comes from the hash this host last synced for the key, kept beside the session in `cloud-ctx-synced.json` and never uploaded: a local copy still at that hash means the home moved on, and the home's copy is pulled; a home still at it means this host's copy moved on. Only a key that changed on both sides since, or that this host never synced with this home, falls back to the manifests' write times, which come from each host's clock. A read that keeps this host's copy, or finds a key the home's manifest doesn't list, pushes the copy and then says on stderr whether the push went up or failed, and why. A key the home lacks because another host removed it after this host synced it isn't pushed back.

### When a late write went up after another machine's

Say another machine wrote last, and this one then writes with `--offline` or during an outage. What happens when the late write goes up depends on what this machine had read before it wrote. The message on stderr tells three cases apart, and they need different things from you:

- "The version numbers don't say which side is newer": this machine's log had everything the other's has. See [the first case](#the-logs-agree).
- "has diverged between this host's log (... events ...) and the bucket's copy": each log has something the other lacks. This is what you get when this machine hadn't read the other's writes. See [the second case](#each-log-has-something-the-other-lacks).
- Only "session conflict: local version ... (machine ...), remote version ... (machine ...)", without either of those: koto saw the other machine's number before it sent anything. You get this from an online write, and from a flush of a write window that was still open. See [the third case](#nothing-went-up).

A tick that says `"applied": true` in its JSON and prints none of these on stderr belongs to the third case too, with one exception: if the other machine was writing at that very moment, the tick's own keys may already have replaced the other machine's in the bucket. Step 2 there saves the other values either way.

A machine that works on a session alone never gets the first two. It can get the third, with its own id on both sides, when the bucket stored one of its uploads and the answer got lost.

#### The logs agree

This machine had read something from the session after the other one's last write. One read is enough to bring the other's log here. The late write goes up with the next command or with `koto session flush`, and the flush exits 0, which only means that this machine owes the bucket nothing. This machine's next online write or tick exits 3 with `session_conflict`, and so does every one after it until `koto session resolve`. The same happens when another machine writes while a write or a resolve of this one is on its way.

```
session conflict: another machine wrote to this session before a write of this machine had fully reached the bucket. koto stopped here so that nothing more is overwritten unnoticed. Of a context key that both wrote, the bucket has only the value that arrived last. The version numbers don't say which side is newer: local version 6 (machine a1b2c3), remote version 6 (machine a1b2c3)
```

The two numbers, and the two machines, can be the same here: the record in the bucket is then this machine's own, sent over the other's. Reading the other machine's values, before or after, doesn't prevent the conflict or clear it, since koto can't tell from the version record what was read. What to do:

1. Leave the session alone on the other machines until you're done.
2. Run `koto session flush <name>`. If it exits 3 with the other message, about the diverged log, stop here: the second case applies. If it exits 3 with this same message, a write window is still open here and this flush sent nothing: go on with [the third case](#nothing-went-up). When it exits 0, the bucket has all of this machine's log. Don't read before this flush: a read of a key that hasn't gone up yet tries to send it, and exits 3 with the same conflict.
3. Run `koto context list <name>`, then `koto context get <name> <key>` for every key it lists. Leave none out: `--keep local` in step 5 makes this machine's copy the bucket's, so a key you haven't read here can go up with an older value, or drop off the list. If the other machine is at hand, compare with `koto context list <name>` there. The reads bring the other machine's log and values here. For a key both machines wrote, you get the value the bucket has now; the other one is gone from the bucket.
4. If a key has the wrong one of two values, find the right one, for example in the file it was added from.
5. Run `koto session resolve <name> --keep local`. This machine's copy, with what you just read, becomes the bucket's.
6. If you had to correct a value, add that key again. Then run the refused write or tick again, if its JSON on stdout said `"applied": false`: it's stored nowhere, so keep its source until then. For a tick, look at `koto status <name>` first, as in [the third case](#nothing-went-up).

`--keep remote` takes the bucket's copy instead and drops what only this machine has.

Until the resolve, `koto session prune` keeps such a session, because koto can't tell whether the bucket has something this machine never read. `koto session resolve` is the way out there too.

#### Each log has something the other lacks

Here the flush itself exits 3 with `session_conflict`, and so does any other command that sends the late write. The message says that nothing was overwritten, but that holds for the log only. The late write's context keys, and this machine's list of keys, went up before the logs were compared. So in the bucket:

- a key both machines wrote has this machine's value, and the other one is gone;
- a key only the other machine wrote can be missing from the list, so other machines don't find it, although its content is still there.

Neither side of the resolve undoes that. What each one drops for good is the rest of the other log:

- `--keep local` drops every event only the bucket's log has: the other machine's ticks and evidence, so the run goes back to where this machine last saw it.
- `--keep remote` drops every event only this machine's log has, its own ticks and evidence included, and the late write's `context_added` event.

There is no side that's right in general. Leave the session alone on both machines apart from these steps:

1. Run `koto status <name>` on both machines and compare how far each got.
2. On the other machine, before any `koto context get` there, copy the folder `ctx` in the directory that `koto session dir <name>` prints to a place outside `~/.koto`. It holds that machine's value of each key, one file per key. For a key both machines wrote, this can be the last copy of the other value: a `koto context get` would bring the bucket's value and write it over that file. Then run `koto context list <name>` there and keep the list.
3. Resolve on this machine, with the side whose ticks have to stay.
4. Run `koto context list <name>` here and compare it with the list from step 2. Add every missing key again, and every key that has the wrong one of two values. If the command that got the conflict said `"applied": false` in its JSON, its own write is stored nowhere: run it again as well, a tick only as in [the third case](#nothing-went-up).

#### Nothing went up

The command exits 3 with `session_conflict`, and it left the other machine's values in the bucket alone. What this machine still has depends on the command:

- An online write or tick whose JSON on stdout says `"applied": false` changed nothing here either, and no action ran. The value is stored nowhere, so keep its source, and run the command again after the resolve, as step 5 says.
- A tick whose JSON says `"applied": true` met the other machine's write only at its end. Its events are here, and the action of the state it entered may have run. Don't repeat it before the resolve. `--keep local` keeps the tick. `--keep remote` drops it, and when you then repeat it, the action runs a second time. After either, a plain `koto next` in a state with an action runs that action again, as it does without a conflict.
- The writes of a write window are here and still owed. `koto context get` on this machine shows its own value of a key both machines wrote, not the other one.

When the message names this machine on both sides, the record in the bucket is its own, from an upload whose answer got lost. Its keys and its log can be there already. koto can't tell whether another machine has written since, so the steps are the same. If you know that no other machine has written to the session, skip steps 1 to 3 and take `--keep local`, which keeps everything this machine has.

1. Leave the session alone on the other machines until you're done.
2. On the other machine, first copy the folder `ctx` as in step 2 of [the second case](#each-log-has-something-the-other-lacks). Then run `koto context list <name>` there and save every key with `koto context get <name> <key> --to-file <path>`. Where the two differ, the copied file is that machine's own value. Do the same here for the keys this machine wrote. `--keep local` in step 4 makes this machine's list and values the bucket's, so a key it hasn't read drops off the list, and one it read long ago goes up with its old value.
3. Compare `koto status <name>` on both machines, as in the second case: `--keep local` drops the events only the bucket's log has, `--keep remote` those only this machine's log has.
4. Resolve on this machine. `--keep local` puts this machine's value of a key both machines wrote over the other one, `--keep remote` takes the other one here. `--keep remote` also drops the keys only this machine has.
5. Run `koto context list <name>` here and compare it with what you saved from both machines in step 2. Add every missing key again, and every key that has the wrong value. Then run the refused command again, if its JSON said `"applied": false`. If it's a tick with evidence, run `koto status <name>` first: if the other machine has moved the session to another state, the evidence was meant for the old one, so run `koto next <name>` without it and answer what that asks for.

## Config reference

| Key | Variable | Description | Default | Project config |
|-----|----------|-------------|---------|---------------|
| `session.backend` | `KOTO_SESSION_BACKEND` | Storage backend | `local` | Yes |
| `session.cloud.endpoint` | `KOTO_SESSION_CLOUD_ENDPOINT` | S3-compatible endpoint URL | (none) | Yes |
| `session.cloud.bucket` | `KOTO_SESSION_CLOUD_BUCKET` | Bucket name | (none: required with the cloud backend; commands that act on a session refuse with `cloud_bucket_unset`, exit 3, before any request when it's unset) | Yes |
| `session.cloud.region` | `KOTO_SESSION_CLOUD_REGION` | Region | (none) | Yes |
| `session.cloud.path_style` | `KOTO_SESSION_CLOUD_PATH_STYLE` | Address the bucket in the path (`true`) rather than as a subdomain; needed for an IP-address endpoint | `false` | Yes |
| `session.cloud.marker_retain_days` | (none) | No longer decides anything: `koto session prune --migrated-from` accepts it but ignores it, and reports it as `ignored` | `30` | No (user only, as before; it decides nothing now) |
| `session.cloud.check_window_secs` | `KOTO_SESSION_CLOUD_CHECK_WINDOW_SECS` | Seconds this host's koto processes share one check of a session outside a tick; `0` turns the sharing off. Another host's write can go unseen for up to this long (see [What a read costs](#what-a-read-costs)) | `5` | No (user/env only: a cloned repository's config can't widen it) |
| `session.cloud.access_key` | `KOTO_SESSION_CLOUD_ACCESS_KEY`, else `AWS_ACCESS_KEY_ID` | Access key ID | (none) | No (user/env only) |
| `session.cloud.secret_key` | `KOTO_SESSION_CLOUD_SECRET_KEY`, else `AWS_SECRET_ACCESS_KEY` | Secret access key | (none) | No (user/env only) |
| `machine.name` | `KOTO_MACHINE_NAME` | The name this machine records on the sessions it creates and publishes to the bucket (see [The machine name](#the-machine-name)) | short hostname | No (user/env only) |

Precedence for each setting: its variable, then project config (once trusted), then user config, then the default. For the credentials: the koto pair as a whole, else the `AWS_*` pair, else user config. `machine.name` has no project level: its variable, then user config, then the hostname.

### The machine name

Every session records the name of the machine that created it, and under the cloud backend that name is published to the bucket with the session's summary, so `koto dashboard` on every machine sharing the bucket shows where each session came from. By default the name is the short hostname: the part before the first `.`, with every character outside `[A-Za-z0-9._-]` replaced by `-` and cut to 64 characters, so a host called `my host_01.example.com` publishes `my-host_01`. If you'd rather not publish the hostname, or several machines share one, set another name:

```bash
koto config set --user machine.name laptop-01
```

or set `KOTO_MACHINE_NAME` for one command or shell, which wins over the config key. A name is 1 to 64 characters of `[A-Za-z0-9._-]` and is never `unknown`. `koto config set` refuses anything else; an invalid `KOTO_MACHINE_NAME`, or an invalid `machine.name` edited into the file by hand, is skipped with one warning on stderr and the next source is used. A project's `.koto/config.toml` can't set it. The name is recorded when a session is created, so changing it doesn't rename sessions that already exist; a session brought over with `koto session import` takes the importing machine's name.

### What the dashboard reads

`koto dashboard` and `koto dashboard --once` show the sessions other machines pushed to the bucket by listing it, never by downloading a session's history. A pass makes one top-level listing to learn the workspace prefixes, then one listing per prefix, which returns each session's top-level objects with their ETags and folds its whole `ctx/` tree into one entry, so a listing's size follows the number of sessions, not the size of their context. For each session it then reads one small `summary.json`, at most 64 KiB.

`--once` keeps nothing between runs: every run lists every prefix and reads every summary, 201 listings and 2,000 summary reads with 200 prefixes and 2,000 sessions. The interactive dashboard rescans 55 seconds after each scan ends and remembers what it read, in memory only: it reads a session's summary again only when the listing shows the summary's ETag changed, so a refresh in which no remote session changed makes listing requests only. A change shows within 60 seconds of its object's last-modified time. Each refresh lists at most 200 workspace prefixes. At 200 or fewer, that is every prefix on every refresh. Above 200, a prefix the dashboard hasn't seen yet and every prefix with an object changed in the last 30 minutes are listed every refresh, and the rest of the budget goes to idle prefixes in rotation, longest since listed first, which keep the rows they last showed meanwhile. A change in a long-idle workspace can then take one rotation to show: about five minutes with 1,000 prefixes.

Each run stops at 5,000 workspace prefixes, 100 listing pages per prefix and 20,000 sessions, and shows a `listing truncated` notice when it reaches one: a stderr line from `--once`, the status line in the TUI. This machine's own rows are never dropped. `--once` still exits 0 when a ceiling truncates the listing, so a script that reads its output learns of the truncation only from that stderr notice.

The dashboard treats everything it reads from the bucket as untrusted. It replaces control and invisible formatting characters with spaces, reads a summary that's too large, malformed or over a field's cap as `unknown`, and treats a machine name that breaks the name rules as not recorded: the interactive dashboard shows `unknown` in its place (`@unknown` in the list), and `--once` leaves the `machine` field empty. What it can't do is tell a forged summary from a real one. Any machine with write credentials for the bucket can make a row show the wrong state or the wrong machine. It can hide a row by planting a `migrated.json` beside it and a copy for it to name, though every row hidden that way is counted in the `hidden source(s)` note. And it can pad the bucket past a ceiling so real sessions drop out of the listing, which the `listing truncated` notice shows. Give write credentials only to machines you'd trust with what every other machine's dashboard shows.

## Supported providers

Any S3-compatible storage works:

| Provider | Endpoint format | Notes |
|----------|----------------|-------|
| AWS S3 | `https://s3.<region>.amazonaws.com` | |
| Cloudflare R2 | `https://<account-id>.r2.cloudflarestorage.com` | |
| MinIO | `http://10.0.0.5:9000` | Set `session.cloud.path_style` to `true` |
| DigitalOcean Spaces | `https://<region>.digitaloceanspaces.com` | |
| Backblaze B2 | `https://s3.<region>.backblazeb2.com` | |

Set `session.cloud.endpoint` to your provider's S3-compatible URL.

State pushes are conditional writes (`If-Match`, `If-None-Match`), which AWS S3, Cloudflare R2 and MinIO support. A provider that answers them with `501 Not Implemented` gets the push without the check and a warning on stderr, as before conditional pushes.

## Verifying sync

Check your resolved config:

```bash
koto config list
```

After the tables it lists where each session setting came from, as comment lines, so the output is still valid TOML:

```toml
# origin: session.backend = env KOTO_SESSION_BACKEND
# origin: session.cloud.endpoint = user
# origin: session.cloud.bucket = project
# origin: session.cloud.region = unset
# origin: session.cloud.path_style = default
# origin: session.cloud.access_key = env KOTO_SESSION_CLOUD_ACCESS_KEY
# origin: session.cloud.secret_key = env KOTO_SESSION_CLOUD_SECRET_KEY
# origin: session.cloud.marker_retain_days = default
```

`env` names the variable, `project` and `user` the config file, `default` means koto's built-in value applies, and `unset` means nothing set it and there's no default. `koto config list --json` has the same under a top-level `origins` object: `{"session.backend": {"source": "env", "variable": "KOTO_SESSION_BACKEND"}, ...}`. A file counts as an origin only when it names the key.

This shows all settings with credential values redacted. If `session.backend` shows `cloud` and the endpoint and bucket are set, sync is active.

To verify a round-trip, init a workflow and check your bucket for uploaded files:

```bash
koto init sync-test --template <template>
echo "test" | koto context add sync-test hello.txt
# Check your bucket: you should see files under <prefix>/sync-test/
koto session cleanup sync-test
```
