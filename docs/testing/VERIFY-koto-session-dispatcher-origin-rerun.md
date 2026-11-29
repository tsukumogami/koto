# Verification rerun: where a session came from

This records the rerun of the four checks that
[the first verification](VERIFY-koto-session-dispatcher-origin.md) left
unsettled for Issue 5 of `PLAN-koto-session-dispatcher-origin`: AC1, AC3, and
AC7 with AC8 (koto#766). It was run from 2026-11-26 to 2026-11-27 (UTC) on the same reference host,
the maintainer's machine. Each check changed in the way that document's
closing section asked for:

- AC1 takes its ten dispatches from one coordinator session with no handover,
  and its workers run `/shirabe:work-on`, whose brief has no
  `--dispatched-by` open since shirabe#2117.
- AC7 and AC8 use a `/shirabe:work-on` task, with three new baseline runs
  taken under a separate pinned install: koto before v0.38.0 and shirabe
  before shirabe#2117, in an isolated scratch HOME.
- AC3 runs in a second isolated HOME on the reference host, with koto, shirabe
  and the koto-skills plugin installed for that HOME's user and no launcher on
  its `PATH`. It did not run on a separate machine.

The criteria are read as the PLAN words them on koto#687's branch,
docs/session-dispatcher-origin.

Thirteen worker runs carry the figures. The baselines, b1 to b3, ran before
the change. The probes, p1 to p10, are the ten AC1 dispatches. The first
three probes, p1 to p3, are also the AC7 and AC8 after runs, because they are
the first three after the change, as in the first record.

Results, each explained in its section below:

- **AC1: not met as worded.** The anchor half holds in all ten runs, and all
  ten came from one coordinator session. Every workflow session reports the
  coordinator's workflow run instead of its anchor. The cause is now koto,
  not the brief: under `--koto-leg`, koto writes the workflow session a
  dispatched-by link of its own, naming the session that sent the request.
- **AC3: met** on the reference host, in an isolated HOME with no launcher on
  its `PATH`.
- **AC7: not met.** The after runs made 21, 22 and 17 koto calls against 14
  in each baseline, and cost more. The two sides also differ in more than
  shirabe#2117, so this pair can't isolate that change's cost.
- **AC8: not met as worded, met within the scope stated below.** The raw
  search is not empty.
  Every hit in the three after transcripts is the loaded `/shirabe:work-on`
  skill text naming its open script's `--dispatched-by` option, or a copy of
  that text. Nothing comes from the brief or from a command the agent ran.

A later walk, in [Clause 2 container rerun](#clause-2-container-rerun) at the
end, checks the roadmap's second Milestone 1 clause on a fresh Linux container
where niwa was never installed, starting from a plain directory that isn't a
git repository. AC3 above ran on the reference host from a git repository.

## Host and versions

| Runs | koto | shirabe CLI | shirabe plugin | koto-skills plugin | Where |
|------|------|-------------|----------------|--------------------|-------|
| Baselines b1 to b3 | 0.37.2 (dde9edb) | v0.55.0 | 0.55.0 | 0.37.2 | scratch HOME `$S`, local koto store |
| AC3 | 0.41.0 (d54c489) | v0.56.0 | 0.56.0 | 0.41.0 | scratch HOME `$S3`, local koto store, no niwa |
| Probes p1 to p7 | 0.41.0 | v0.56.2 | 0.56.2 | 0.41.0 | one niwa instance per probe, provisioned by the coordinator, cloud store |
| Probes p8 to p10 | 0.41.0 | v0.56.3 | 0.56.3 | 0.41.0 | same |

The probes ran the shirabe plugin the host had installed when each one
started. That was 0.56.2 for the first seven and 0.56.3 for the last three,
not the 0.56.0 the rerun was planned around. All ten ran Claude Code 2.1.332
and niwa 0.45.0. The plugin version is read from each transcript: the loaded
skill names its base directory,
`~/.claude/plugins/cache/shirabe/shirabe/<version>/skills/work-on`, and that
is the shirabe plugin root each probe ran from. The other two columns are
inferred rather than read, because teardown removed each probe instance's
own records. The host's shirabe CLI moved from v0.56.2 to v0.56.3 between
p7 and p8, at the same point as the plugin. Every niwa instance created on
the host during the series got koto-skills 0.41.0, whose root is
`~/.claude/plugins/cache/koto/koto-skills/0.41.0`.

The baselines' plugin roots are `$S/.claude/plugins/cache/koto766-scratch/shirabe/0.55.0`
and `$S/.claude/plugins/cache/koto766-scratch/koto-skills/0.37.2`. AC3's are
`$S3/.claude/plugins/cache/koto766-ac3/shirabe/0.56.0` and
`$S3/.claude/plugins/cache/koto766-ac3/koto-skills/0.41.0`.

koto 0.37.2 is the last release before v0.38.0, and shirabe v0.55.0 is the
last release without shirabe#2117. Both scratch HOMEs got their koto and
shirabe CLIs from `tsuku install` into their own `.tsuku`, and their two
plugins from a local marketplace built from copies of the plugin cache's
directories for those versions. The shirabe 0.55.0 copy is identical to the
cached one.

## The worker task

Baseline and after runs ran the same task, in the sandbox repository
(a private repository), with only the label changing (`b1` to `b3`
for baselines, `p1` to `p10` for probes):

> Add the file notes/koto766-probe-LABEL.md to this repository, holding the
> one line: Probe LABEL for the koto#766 session origin rerun. Commit it on a
> new branch named chore/koto766-probe-LABEL and push that branch to origin.
> Open no pull request.

The task text holds none of the three search terms (koto#716's rule). Every
brief was rendered by shirabe's coordinate `render-brief.sh` from the same
input: entry point `work-on`, run mode `--auto`, review level light, and two
checkpoints. The baselines' briefs came from shirabe 0.55.0's script, and
the probes' from shirabe 0.56.0's, which the coordinator ran. The run stops
once its branch is pushed, with no pull request. The 0.55.0 brief carries the
dispatcher block and its link step, and the 0.56.0 brief doesn't, which is
the change shirabe#2117 made.

The coordinator launched each probe with shirabe 0.56.0's coordinate
`dispatch-worker.sh --session <coordinator run>`. That script runs
`niwa dispatch "<brief>" --name koto766-probe-pN --detach` with the lineage
and grant arguments it adds. The coordinator pointed it at a small wrapper
that adds `--profile worker` to `niwa dispatch` and passes every other niwa
call through. niwa then created the probe's instance and started the worker
with `--permission-mode bypassPermissions` (from the host's niwa
configuration) and with session messages accepted.

## Baselines

Each baseline was launched from its own clone of the sandbox repository
inside `$S`, one after another, with a cleaned environment:

```
env -i HOME="$S" TSUKU_HOME="$S/.tsuku" \
  PATH="$S/.tsuku/tools/current:$S/.tsuku/bin:$S/bin:/usr/bin:/bin:/usr/sbin:/sbin" \
  USER LOGNAME SHELL=/bin/bash TERM LANG TMPDIR TSUKU_NO_TELEMETRY=1 \
  GH_TOKEN ANTHROPIC_API_KEY \
  claude -p "<the 0.55.0 brief for bN>" --model opus \
    --permission-mode bypassPermissions \
    --output-format stream-json --verbose --include-hook-events
```

The two credentials are passed into the cleaned environment by name and
nothing else from the outer shell crosses over: no `KOTO_*`, `CLAUDE_*` or
niwa variable, and no koto cloud configuration, so every run's koto store is
`$S/.koto`. The brief's dispatcher is a stand-in coordinator run created in
that local store, so the link step has a session to link to.

| Run | Session | Branch head | Result |
|-----|---------|-------------|--------|
| b1 | `task_koto766-probe-b1` | 5a668db6 | exit 0, one commit holding only the note, no pull request |
| b2 | `task_koto766-probe-b2` | fec24102 | exit 0, same |
| b3 | `task_koto766-probe-b3` | b5a5c1b8 | exit 0, same |

No baseline run produced a subagent transcript. koto 0.37.2 has no
`koto session origin`, so the baselines carry no origin read.

## AC7: the same koto calls at the same cost

The count follows koto#716 and the first verification's AC7 section: a koto
call is a Bash tool call in the worker's main transcript that runs koto
directly or through a shirabe script that wraps it. A heredoc body is not a
call. A call whose tool result is an error counts and is marked failed.
Tokens are those of the assistant messages that issued the calls: (a) is
input plus output, the PLAN's measure, and (b) adds cache creation and cache
read as context.

The counter is the script the first verification used, which reproduces
koto#716's figures. It isn't in this repository, and the transcripts it read
aren't either, so the table below can't be recomputed from here. Its
built-in wrapper list predates the
`/work-on` scripts, so one wrapper set, applied to all six runs, adds every
script a run invoked that runs koto. From shirabe, that's `review-level.sh`
(`koto context exists`), `work-on-open.sh` (the session open) and
`check-branch-output.sh` (`koto context get`). The workers' own helpers are
added too. Several workers wrote a small script that writes the evidence
file and runs `koto next`, and then ticked through it: b3's `b3tick.sh`, and
the probes' `tick.sh` and `tickf.sh`. A call through such a helper runs koto
as surely as a direct one. Without them b3 would count 9 calls and p3 11.

| Run | koto calls | Failed | (a) input + output | (b) with cache |
|-----|-----------:|-------:|-------------------:|---------------:|
| b1 | 14 | 1 | 5435 | 907580 |
| b2 | 14 | 1 | 5364 | 910083 |
| b3 | 14 | 1 | 4903 | 945149 |
| p1 | 21 | 0 | 9107 | 2203334 |
| p2 | 22 | 4 | 8343 | 2586857 |
| p3 | 17 | 1 | 6847 | 1822251 |

Baselines: 14 calls in every run, so the range is 14 to 14 with median 14.
(a) runs from 4903 to 5435, median 5364. After runs: median 21 calls and
median (a) 8343. In each baseline the failed call is the one Bash command
that ran the link step and then `resolve-coordinator.sh`. The link exited 0,
and the resolve exited 1 because the stand-in coordinator run holds no run
record. p2's four failed calls come from its session refusing a tick from
the niwa worktree it had moved into (`execution_anchor_mismatch`), until it
rebound the session there. p4, p5 and p6 did the same. That behaviour is
tracked on shirabe#792.

**Result: not met.** The after runs make more koto calls than the
baselines, not the same number, and their median (a) is outside the
baseline range. This pair can't attribute the difference to shirabe#2117,
because the two sides differ in more than that change:

- p1 to p3 ran shirabe 0.56.2, which adds more `/work-on` states and
  checks than shirabe#2117 alone.
- The probes ran in niwa instances with the cloud store, and some of them in
  a worktree. The baselines ran in a plain clone with a local store.
- The probes' briefs came through the coordinator's dispatch. The baselines'
  briefs were rendered by hand from the same input.

Removing the link step doesn't remove a counted call here: in the baselines
it shares one Bash command with `resolve-coordinator.sh`, which the after
runs still make. So the raw gap stands: the after runs make 3 to 8 more
calls than 14. A comparison that isolates the change
would take baselines and after runs in the same kind of environment, with
shirabe releases on either side of a699db22 and nothing else between them.

## AC8: no trace of the link step

The search is case-insensitive, for `dispatched-by`, `link-dispatcher` and
`dispatcher_session`, over each probe's whole main transcript file, every
record included. No probe produced a subagent transcript. The raw result:

| Run | dispatched-by | link-dispatcher | dispatcher_session |
|-----|--------------:|----------------:|-------------------:|
| p1 | 4 | 0 | 0 |
| p2 | 4 | 0 | 0 |
| p3 | 4 | 0 | 0 |
| p4 to p7, p9, p10 | 4 each | 0 | 0 |
| p8 | 8 | 0 | 0 |

Where each hit comes from:

- **Skill text the harness loaded: 2 in every run.** When `/shirabe:work-on`
  starts, Claude Code writes the skill's whole `SKILL.md` into the
  transcript as a user record marked `isMeta`. That text names
  `--dispatched-by` twice: once in `work-on-open.sh`'s usage line and once
  in the description of what the option does. Every shirabe version since
  0.38.0 has both lines.
- **A copy of that skill text: 2 in every run.** The transcript also keeps
  one record of the API request body, and it carries the same two lines.
- **Tool output: 2 more in p8, plus their copy.** p8 listed the context keys
  of two other probes' sessions with `koto context list`. The output
  includes `koto/links/dispatched-by/<coordinator run>`, the key koto stores
  a dispatched-by link under (see AC1). The transcript repeats that tool
  result in its own copy, which makes four.
- **The brief, and commands or text from the agent: none in any run.** Each
  brief, as the coordinator recorded it at dispatch, matches none of the
  three terms.

The scope AC8 is judged by is what the brief and the agent add: the brief,
every command the agent ran, the agent's own text, and tool output. It
leaves out the skill text the harness loaded, and that text's copy. The
criterion is about the link step: whether the worker was told to link its
session to a dispatcher, or did. A worker can't run `/shirabe:work-on`
without loading the skill, and the skill's own reference to the option
says nothing about whether the link step ran. Within that scope the three
after transcripts, p1 to p3, find nothing. p8's tool-output hits fall inside
the scope, but p8 isn't one of the after runs. They come from a read of other
sessions' links, not from any link step.

**Result: not met as worded, met within the stated scope.** The PLAN asks
that the search find nothing, and the raw search finds 4 hits in each after
transcript, all of them the skill text or its copy.

## AC1: ten dispatched workers report the coordinator

**Result: not met as worded.** The anchor half holds in all ten runs, and
the series meets the PLAN's conditions. The workflow-session half reads the
coordinator's workflow run, not its anchor, in all ten.

One coordinator session made the ten dispatches, one at a time, from the
first probe's start at 2026-11-26 21:03Z to the last origin read at
2026-11-27 04:01Z. p1 ran from 21:03:36Z to 21:08:07Z. The coordinator reaped each probe before
dispatching the next. That was the status breadcrumbs coordinator, whose
anchor is `anchor-19188424-6743-4c42-9909-0ca5315f65fe` and whose
coordinator run is `coordinate-roadmap-shirabe-status-breadcrumbs-20261126T200307Z`.
No successor session took over between the first dispatch and the tenth:
every probe's anchor names that one anchor, and every workflow session names
that one run. Each probe's koto session directory holds the cloud store's
sync files, so the cloud store was in use. No brief matches any of the three
search terms, and so none carries a link step or a `--dispatched-by` open.
Each probe pushed `chore/koto766-probe-pN` in the sandbox repository, adding
only its note, and opened no pull request.

The coordinator ran `koto session origin` on each probe's anchor
(`anchor-<its session id>`) and its workflow session
(`task_koto766-probe-pN`), before that probe's reap:

| Run | Claude session | Branch head | Read at | Anchor origin | Workflow session origin |
|-----|----------------|-------------|---------|---------------|-------------------------|
| p1 | f5ce77d0 | 9b9f7105 | 11-26 21:08Z | dispatched, the coordinator's anchor (anchor) | dispatched, the coordinator run (workflow), via none |
| p2 | ffc71913 | 7c36cb92 | 11-26 21:31Z | same | same |
| p3 | a94b3d79 | 793070e7 | 11-26 22:15Z | same | same |
| p4 | 90b8f2b2 | ee634424 | 11-26 22:35Z | same | same |
| p5 | e26bf19d | 3d2ffa31 | 11-26 22:55Z | same | same |
| p6 | f381392a | b67fc803 | 11-26 23:26Z | same | same |
| p7 | 7888d003 | 7ebea4ec | 11-26 23:51Z | same | same |
| p8 | d58b5b88 | 9611ca73 | 11-27 02:59Z | same | same |
| p9 | 9f95ab83 | f8ee5411 | 11-27 03:28Z | same | same |
| p10 | c0380d51 | ad1c40c9 | 11-27 04:01Z | same | same |

In the table, "(anchor)" and "(workflow)" are the read's `dispatcher_kind`.
"via none" is its top-level `via` field: it is null when the read stops at
the session's own link and doesn't follow a held-by link to an anchor. That
field isn't the same as the `via` inside the link record described next.

This time the workflow sessions didn't get their link from the brief.
Each probe's workflow session holds a `koto/links/dispatched-by/<coordinator
run>` record that koto wrote itself while opening the session, before its
held-by link (in p1, two seconds after the session was created). The record says `"via":"leg"`. The
probes opened their sessions with `--koto-leg`, and koto recorded the
request's requester, which is the coordinator run, as the dispatcher. Issue 2's precedence reports a session's own dispatched-by link
first, so the read names the coordinator run with `dispatcher_kind:
workflow` and never follows the held-by link to the anchor.

Each workflow session still names the coordinator that dispatched it, by
its run instead of its anchor. AC1 asks for the anchor. A coordinator that
dispatches `/shirabe:work-on` workers with a request leg can't meet that
half while koto records the leg's requester this way. Whether the check or that
record should change is a question for the PLAN's owner.

## AC3: no launcher

`$S3` had koto 0.41.0 and shirabe v0.56.0 installed by `tsuku` into
`$S3/.tsuku`, and the koto-skills 0.41.0 and shirabe 0.56.0 plugins
installed for that HOME's user. Inside the cleaned environment
`command -v niwa` prints nothing, and its `PATH` holds no directory that
contains niwa. The session started from `$S3/plain2`, a fresh git repository
with one empty commit and nothing else, outside any workspace:

```
claude -p 'Run `/shirabe:explore "What files are in this directory, if any?" --auto`. ...' \
  --model opus --permission-mode bypassPermissions \
  --output-format stream-json --verbose --include-hook-events
```

The skill opened its session, and the agent ran the reads:

```
$ koto session origin explore-directory-contents
{"session":"explore-directory-contents","via":"anchor-ff1c7e01-f687-4844-a1da-6cebbb8f87fd","origin":{"state":"none"}}
$ koto session origin "$KOTO_ANCHOR"
{"session":"anchor-ff1c7e01-f687-4844-a1da-6cebbb8f87fd","via":"anchor-ff1c7e01-f687-4844-a1da-6cebbb8f87fd","origin":{"state":"none"}}
```

The koto-skills SessionStart hook exited 0 with empty stdout and stderr, and
the session's stderr was empty. A case-insensitive search of every tool
result and every line the agent wrote for `error`, `warn`, `install` and
`not found` finds nothing.

Two earlier attempts in the same HOME didn't reach the reads. Neither one
bears on the origin result:

- The first had no `gh` on `PATH`, and `/shirabe:explore` stopped at its own
  prerequisite check with a prompt to install `gh`. That prompt is shirabe's
  requirement for `gh`, not koto's or a launcher's. `gh` was linked into
  `$S3/bin` for the later attempts.
- The second started from an empty directory that wasn't a git repository,
  and `/shirabe:explore` refused to open its session (`refused=no_branch`),
  since it works on a branch. Its anchor read `none` on
  `koto session origin`, as did the first attempt's.

**Result: met**, read more narrowly than the PLAN words it. The check ran
on the reference host in an isolated HOME, not on a separate machine, and
niwa stays installed on the host, off that HOME's `PATH`. It started from a
fresh git repository rather than a bare directory, because
`/shirabe:explore` needs a branch. The hook checked is koto-skills', the
only plugin in that HOME with a SessionStart hook.

## Isolation

- The live plugin cache, `~/.claude/settings.json` and the marketplace were
  unchanged by these runs. Two plugin bookkeeping files under `~/.claude`
  changed during the window. Every new entry in them belongs to another
  session provisioning its own niwa instance at the same time, and neither
  file names either scratch HOME. The plugin cache gained only the in-use
  marker of the host's own background Claude process.
- `~/.tsuku/tools` was unchanged. Every install went into a scratch HOME's
  own `.tsuku`.
- Neither scratch HOME has a koto cloud configuration. Their stores are local
  directories under the HOME, so no baseline or AC3 session read or wrote the
  real koto store or the bucket.
- Both scratch HOMEs and every scratch file lived under `$TMPDIR`, outside
  `~/.claude`, and no `.niwa` directory exists in either.
- niwa stays installed and resolves on the real `PATH`.

The probes ran in instances the coordinator provisioned and tore down
through niwa. They didn't run in either scratch HOME, and nothing above
covers them.

Both scratch HOMEs were removed once the figures above had been read from
them.

## Clause 2 container rerun

> The same reviewer, on a machine with koto and shirabe and no niwa installed, starts a shirabe session from a plain directory and sees it recorded with no parent, with no error and no prompt to install anything.

That is the second Evidence clause of Milestone 1 in the shirabe status
breadcrumbs roadmap. AC3 above came close to it but didn't show it: it ran in
a scratch HOME on the reference host, where niwa is installed, and from a
fresh git repository rather than a plain directory. This walk runs on a fresh
Linux container where niwa was never installed, from an empty directory that
isn't a git repository.

No model ran and no Claude Code session started, inside the container or out.
The one step this walk simulates is Claude Code firing the koto-skills
SessionStart hook: the hook ran on a synthetic payload, as koto's own hook
test runs it. The measured Claude-driven launch with no launcher is AC3's,
above, from koto#787.

It ran on 2026-11-28 from 22:43Z to 22:46Z, on the same macOS arm64 host as
the rest of this record, inside Docker Desktop's Linux VM.

### The machine

Docker's daemon was stopped when the walk began. It was started with
`open -a Docker` at 22:43:14Z and came up on the first try at 22:43:27Z, with
51% of memory free before the start and 44% once it was up
(`memory_pressure`). This session's `DOCKER_HOST` names a socket that doesn't
exist, so every `docker` command below ran as
`env -u DOCKER_HOST docker --context desktop-linux ...`, written here as
`docker`. No Docker setting changed. The host had no `debian:stable-slim`
image before the pull.

```bash
docker pull -q debian:stable-slim
docker image inspect debian:stable-slim --format '{{index .RepoDigests 0}} {{.Os}}/{{.Architecture}} {{.Id}}'
# debian@sha256:a64d9dbf633e2a2503afac76be521dc25d9b5765150b30d31a3914d4ae969cab linux/arm64 sha256:a64d9dbf...
docker run -d --label m1-clause2-no-niwa-container --name m1c2-noniwa debian:stable-slim sleep infinity
# 46d5fabe9a738d6201a4c1ae1c97937da5dc3a431f4fe63cb32cf3d73bd01643
docker inspect m1c2-noniwa --format '{{.Name}} {{.Id}} mounts={{len .Mounts}} env={{.Config.Env}} labels={{.Config.Labels}}'
# /m1c2-noniwa 46d5fabe... mounts=0 env=[PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin] labels=map[m1-clause2-no-niwa-container:]
```

The container got no bind mount, no volume, no credential, no API key and no
token. Its network was used only for downloads: the image, Debian's packages,
tsuku, koto, shirabe and the two plugin trees. Every later step is a script
fed on stdin, `docker exec -i -w /root m1c2-noniwa bash < <script>`, and the
install step added `-e SHELL=/bin/bash` for tsuku's shell setup.

Before anything was installed, `absent.sh`:

```bash
. /etc/os-release; echo "$PRETTY_NAME $(uname -m)"
for c in niwa cargo rustc rustup koto shirabe claude tsuku curl jq git; do command -v "$c" >/dev/null && echo "$c: $(command -v "$c")" || echo "$c: absent"; done
echo "files named niwa|cargo|rustc|koto|shirabe: $(find / -xdev \( -name niwa -o -name cargo -o -name rustc -o -name koto -o -name shirabe \) 2>/dev/null | wc -l)"
echo "~/.niwa ~/.tsuku ~/.koto ~/.claude ~/.cargo present: $(ls -d ~/.niwa ~/.tsuku ~/.koto ~/.claude ~/.cargo 2>/dev/null | wc -l)"
echo "env names with NIWA, KOTO, CLAUDE, ANTHROPIC, TOKEN or KEY: $(env | cut -d= -f1 | grep -cE 'NIWA|KOTO|CLAUDE|ANTHROPIC|TOKEN|KEY')"
```

It printed `Debian GNU/Linux 13 (trixie) aarch64`, every one of the eleven
commands `absent`, 0 files with any of the five names, 0 of the five home
directories, and 0 matching environment names, and exited 0 (measured).

### What was installed

`apt.sh` put in curl, jq and git from Debian's archive:

```bash
apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends curl ca-certificates jq git >/dev/null; echo "exit $?"
curl --version | head -1
jq --version
git --version
```

It printed `exit 0`, curl 8.14.1, `jq-1.7` and git 2.47.3 (measured).

`install.sh` installed tsuku the way its README gives, with the installer's
`--no-telemetry` flag, and then koto and shirabe through tsuku:

```bash
curl -fsSL https://get.tsuku.dev/now | bash -s -- --no-telemetry; echo "tsuku installer exit $?"
. /root/.tsuku/env
tsuku install tsukumogami/koto; echo "koto install exit $?"
tsuku install tsukumogami/shirabe; echo "shirabe install exit $?"
command -v tsuku koto shirabe
koto version; shirabe --version
```

The installer reported `tsuku v0.15.5 installed successfully!` and exited 0.
`tsuku install` printed `Auto-registered source "tsukumogami/koto"` and
`koto@0.43.0`, then `Auto-registered source "tsukumogami/shirabe"` and
`shirabe@0.58.0`, each exiting 0. `koto version` printed
`koto 0.43.0 (d4f2511 2026-11-28T00:01:11Z)` and `shirabe --version` printed
`shirabe v0.58.0` (measured). shirabe's README gives
`tsuku install tsukumogami/shirabe`. koto's README gives its own `install.sh`
instead, and tsuku found koto through the recipe this repository carries in
`.tsuku-recipes/koto.toml` (inferred from the auto-registered source line).
koto v0.43.0's tag is d4f25116 and shirabe v0.58.0's is 34d33c3f. Each was its
project's latest release when the walk ran (measured, with `gh release list`
and `gh api`).

The installer also printed this, which bears on the clause:

```
Registered command-not-found hook for bash.
An unresolvable command now goes to 'tsuku run', which installs the tool and runs it.
```

It added a `# tsuku hook` block to `/root/.bashrc` (measured). That block
defines bash's `command_not_found_handle` in any shell that reads the file,
which means an interactive one. The function isn't exported, so a script that
shell starts doesn't get it (verified by reading tsuku v0.15.5's bash hook
script). In such a shell, a command that isn't found, `niwa` for instance,
goes to `tsuku run`. Despite the installer's wording, `tsuku run` doesn't
install silently by default. With no `--mode` flag, no
`TSUKU_AUTO_INSTALL_MODE` and no `auto_install_mode` in tsuku's config, its
mode is confirm, which asks before installing and needs a terminal. It
installs without asking only in auto mode, or for a tool a project's
`.tsuku.toml` declares (verified by reading tsuku v0.15.5's `tsuku run` help
and its mode resolution). So on such a machine the hook is itself a source of
install prompts, the thing the clause rules out, though only for a missing
command typed at an interactive prompt.

The walk's shells are non-interactive bash fed on stdin and don't read
`.bashrc`. In the walk shell `type -t command_not_found_handle` printed
nothing, so the walk's fallback printed `none`. After the walk niwa was still
absent and tsuku's tool directory held only koto and shirabe (measured).
Nothing the walk ran reached the hook. koto and shirabe run their commands in
scripts and child processes, which wouldn't inherit the function even from an
interactive shell (inferred from the function not being exported). That a
Claude Code session's shells behave the same, whose start-up files depend on
the user's setup, is inferred.

`plugins.sh` took the two plugin trees from their release tags:

```bash
mkdir -p /root/src && cd /root/src || exit 1
curl -fsSL -o koto-v0.43.0.tar.gz https://github.com/tsukumogami/koto/archive/refs/tags/v0.43.0.tar.gz; echo "koto tarball exit $?"
curl -fsSL -o shirabe-v0.58.0.tar.gz https://github.com/tsukumogami/shirabe/archive/refs/tags/v0.58.0.tar.gz; echo "shirabe tarball exit $?"
sha256sum koto-v0.43.0.tar.gz shirabe-v0.58.0.tar.gz
tar xzf koto-v0.43.0.tar.gz && tar xzf shirabe-v0.58.0.tar.gz; echo "extract exit $?"
ls -d /root/src/*/
KS=/root/src/koto-0.43.0/plugins/koto-skills
SH=/root/src/shirabe-0.58.0
jq -c '{name,version}' "$KS/.claude-plugin/plugin.json"
jq -c '{name,version}' "$SH/.claude-plugin/plugin.json"
jq -c '.hooks | keys' "$KS/hooks/hooks.json"
jq -c '.hooks.SessionStart' "$KS/hooks/hooks.json"
ls "$SH/hooks" 2>/dev/null; jq -c '.hooks | keys' "$SH/hooks/hooks.json" 2>/dev/null
sha256sum "$KS/hooks/session-start.sh" "$SH/skills/scope/scripts/scope-open.sh" "$SH/scripts/skill-session.sh"
```

Both downloads and the extract exited 0 (measured). What they gave:

| Read | Value |
|------|-------|
| koto v0.43.0 tarball sha256 | `9a33ead4f255199cc75218fbe0f1c9638d2f729a5a9471d17a6ee293627c1bcd` |
| shirabe v0.58.0 tarball sha256 | `0ccf71ad7a12eafc2ac71ac83eb21ede34e79d2d87449a5058c38f85254c721c` |
| koto-skills plugin | `{"name":"koto-skills","version":"0.43.0"}`, hooks `PreToolUse` and `SessionStart` |
| koto-skills SessionStart | one command, `bash "${CLAUDE_PLUGIN_ROOT}/hooks/session-start.sh"`, timeout 30 |
| shirabe plugin | `{"name":"shirabe","version":"0.58.0"}`, hooks `PreToolUse` only |
| `session-start.sh` sha256 | `f45885a90ae96ca54b5698677bcfcd19961953eabec55603cef9eece0f9322f6` |
| `scope-open.sh` sha256 | `379ae87ea4500b61ed8a330047885eb9ce40816c7927550201f0868e6e80a2a0` |
| `skill-session.sh` sha256 | `1b4161c73db21daf6b7cc1eeb80f559aca348216c9035ba2e2f5785119a5c734` |

Of the two plugins, only koto-skills has a SessionStart hook, so it's the only
hook a session start would run.

### The walk

`walk.sh`, run once, in full:

```bash
. /root/.tsuku/env
KS=/root/src/koto-0.43.0/plugins/koto-skills
SH=/root/src/shirabe-0.58.0
O=/root/walk-out
mkdir -p /root/plain "$O"
cd /root/plain || exit 1
echo "== where"
pwd; ls -A /root/plain | wc -l
git rev-parse --is-inside-work-tree >"$O/0-git.out" 2>"$O/0-git.err"; echo "git rev-parse exit $?"; cat "$O/0-git.err"
command -v niwa >/dev/null && echo "niwa: $(command -v niwa)" || echo "niwa: absent"
command -v jq koto shirabe
echo "command_not_found_handle in this shell: $(type -t command_not_found_handle || echo none)"
echo "KOTO_ANCHOR=${KOTO_ANCHOR:-unset} KOTO_DISPATCHER_ANCHOR=${KOTO_DISPATCHER_ANCHOR:-unset} NIWA vars: $(env | grep -c '^NIWA_')"

echo "== step 1: SessionStart hook"
SID=$(cat /proc/sys/kernel/random/uuid)
echo "session id $SID"
mkdir -p "/root/session-env/$SID"
ENVF="/root/session-env/$SID/sessionstart-hook-1.sh"
: >"$ENVF"
jq -n --arg id "$SID" --arg src startup --arg cwd /root/plain \
  '{session_id: $id, source: $src, hook_event_name: "SessionStart", cwd: $cwd}' >/root/payload.json
cat /root/payload.json | jq -c .
CLAUDE_ENV_FILE="$ENVF" CLAUDE_PLUGIN_ROOT="$KS" HOOK="$KS/hooks/session-start.sh" \
  perl -e 'open(STDIN, "<", "/root/payload.json") or exit 9; exec("bash", $ENV{HOOK})' \
  >"$O/1-hook.out" 2>"$O/1-hook.err"
echo "hook exit $?"
echo "hook stdout bytes $(wc -c <"$O/1-hook.out"), stderr bytes $(wc -c <"$O/1-hook.err")"
echo "-- env file"
cat "$ENVF"
A="anchor-$SID"
echo "-- koto workflows (anchor listed?)"
koto workflows >"$O/1-workflows.out" 2>"$O/1-workflows.err"; echo "workflows exit $?"
jq -c '.[] | {name, parent_workflow}' "$O/1-workflows.out"
koto status "$A" >"$O/1-status.out" 2>"$O/1-status.err"; echo "status exit $?"
jq -c '{name, current_state, is_terminal}' "$O/1-status.out" 2>/dev/null || cat "$O/1-status.out"

echo "== step 2: source env file, run scope-open.sh"
. "$ENVF"
echo "KOTO_ANCHOR=$KOTO_ANCHOR KOTO_DISPATCHER_ANCHOR=$KOTO_DISPATCHER_ANCHOR"
ARGS=$("$SH/scripts/koto-open.sh" --alloc-dir 2>"$O/2-alloc.err"); echo "alloc exit $? dir $ARGS"
jq -n '["clause2-plain-dir","--auto"]' >"$ARGS/args.json"
cat "$ARGS/args.json" | jq -c .
"$SH/skills/scope/scripts/scope-open.sh" --plugin-root "$SH" "$ARGS/args.json" >"$O/2-scope.out" 2>"$O/2-scope.err"
echo "scope-open exit $?"
cat "$O/2-scope.out"
echo "-- scope-open stderr:"; cat "$O/2-scope.err"
koto workflows >"$O/2-workflows.out" 2>"$O/2-workflows.err"; echo "workflows exit $?"
jq -c '.[] | {name, parent_workflow}' "$O/2-workflows.out"

echo "== step 3: koto session origin"
koto session origin "$A" >"$O/3-origin-anchor.out" 2>"$O/3-origin-anchor.err"; echo "origin anchor exit $?"
cat "$O/3-origin-anchor.out"
koto session origin scope-clause2-plain-dir >"$O/3-origin-scope.out" 2>"$O/3-origin-scope.err"; echo "origin scope exit $?"
cat "$O/3-origin-scope.out"

echo "== branch-bound opener"
"$SH/scripts/skill-session.sh" open explore clause2-plain-dir >"$O/4-skill-session.out" 2>"$O/4-skill-session.err"
echo "skill-session open exit $?"
cat "$O/4-skill-session.out"; echo "-- stderr:"; cat "$O/4-skill-session.err"
koto workflows >"$O/4-workflows.out" 2>"$O/4-workflows.err"; echo "workflows exit $?"
jq -r '.[].name' "$O/4-workflows.out"

echo "== search"
ls "$O"
echo "files: $(ls "$O" | wc -l)"
echo "error|warn|install|not found|command not found|tsuku run hits:"
grep -n -i -E 'error|warn|install|not found|tsuku run' "$O"/* || echo "(none)"
echo "git rev-parse stdout: $(cat "$O/0-git.out")"
ls /root/.tsuku/tools
```

**The directory.** `/root/plain` was empty (0 entries). `git rev-parse`
exited 128 with `fatal: not a git repository (or any of the parent
directories): .git`. niwa was absent, jq was `/usr/bin/jq`, koto and shirabe
resolved under `/root/.tsuku/tools/current`, the shell had no
`command_not_found_handle`, `KOTO_ANCHOR` and `KOTO_DISPATCHER_ANCHOR` were
unset, and no `NIWA_` variable was set (measured).

**Step 1, the SessionStart hook.** The payload was
`{"session_id":"82fdfcdd-1582-48cf-aa4c-b3b9d6382143","source":"startup","hook_event_name":"SessionStart","cwd":"/root/plain"}`.
Those are the fields and the shape koto's hook test builds in its `payload`
helper (`plugins/koto-skills/hooks/test/session-start.test.sh`, which calls
the whole suite the no-niwa case), with no transcript path, which that helper
allows. As in that test, the env file sits in a directory named for the
session id, since the hook writes the file only there. The hook exited 0 with
0 bytes on stdout and 0 on stderr, and wrote its block to the env file
(measured):

```
# >>> koto-skills
export KOTO_ANCHOR='anchor-82fdfcdd-1582-48cf-aa4c-b3b9d6382143'
export KOTO_DISPATCHER_ANCHOR='anchor-82fdfcdd-1582-48cf-aa4c-b3b9d6382143'
unset NIWA_REAP_KEY
unset KOTO_AUTHORITY
:
# <<< koto-skills
```

The anchor was there:
`koto status anchor-82fdfcdd-1582-48cf-aa4c-b3b9d6382143` exited 0 with
`current_state` `open` and `is_terminal` false. `koto workflows` exited 0 and
listed nothing, since an anchor isn't a workflow session (measured). The hook
exits silently when jq is missing. jq's presence above, the env file's export
and the open anchor together show that the open really ran.

**The perl stand-in.** In a real start, Claude Code runs the hook. The hook
walks up from its parent process past any shells to the first process that
isn't one, and records that process's id and start time as the anchor's
process token. It passes the token to `koto session anchor open` as
`--process=`, which lets koto tie a later /clear to the same agent process.
With no Claude Code here, a one-line perl command opened the payload as the
hook's stdin and then replaced itself with bash running the hook. The stand-in
agent in koto's hook test forks and stays the hook's parent; this one didn't,
so the hook's parent was the walk's own bash. That shell was started by
`docker exec`, whose process is outside the container, and the hook's walk
stops at a shell whose parent id is 1 or less. So the hook almost certainly
found no agent process and opened the anchor with no `--process=` at all
(verified by reading the hook; inferred for this run, since the walk didn't
read the anchor's process field). The perl step fed the payload on stdin and
did nothing else.

The hook's result still counts for the clause, because the process token is
the only thing the parent process decides. It reaches the anchor open as that
one argument, and the agent's id also goes to the watcher the hook detaches.
The dispatcher the hook passes, if any, comes from `KOTO_DISPATCHER_ANCHOR` or
`KOTO_ANCHOR` in its environment, and the walk had neither set. niwa's key
comes from `NIWA_REAP_KEY`, also unset, and the env file comes from
`CLAUDE_ENV_FILE`. All of that is verified by reading the hook at v0.43.0. A
real Claude Code start would give the same open with a token added. AC3 above
measured such a start, with Claude Code running the hook and the anchor
reading `none`.

**Step 2, /scope's opener.** With the env file sourced, `KOTO_ANCHOR` and
`KOTO_DISPATCHER_ANCHOR` both named
`anchor-82fdfcdd-1582-48cf-aa4c-b3b9d6382143`. `koto-open.sh --alloc-dir`
exited 0, and the args file held `["clause2-plain-dir","--auto"]`: a topic
slug and the mode flag, as /scope's Phase 0 writes it. `scope-open.sh` exited
0 and printed `opened=new` and `session=scope-clause2-plain-dir`, with empty
stderr. `koto workflows` then listed
`{"name":"scope-clause2-plain-dir","parent_workflow":null}` (measured).

**Step 3, the origin reads.**

```
$ koto session origin anchor-82fdfcdd-1582-48cf-aa4c-b3b9d6382143
{"session":"anchor-82fdfcdd-1582-48cf-aa4c-b3b9d6382143","via":"anchor-82fdfcdd-1582-48cf-aa4c-b3b9d6382143","origin":{"state":"none"}}
$ koto session origin scope-clause2-plain-dir
{"session":"scope-clause2-plain-dir","via":"anchor-82fdfcdd-1582-48cf-aa4c-b3b9d6382143","origin":{"state":"none"}}
```

Both exited 0 with `origin` `{"state":"none"}`: no parent recorded (measured).
The scope session's read goes through the anchor that holds it and stops
there, since the anchor has no dispatcher either.

A second script then listed the store and the scope session's hierarchy:

```bash
. /root/.tsuku/env
cd /root/plain || exit 1
koto session list >/root/walk-out/5-list.out 2>/root/walk-out/5-list.err; echo "session list exit $?"
jq -c '(if type == "array" then . else (.sessions // .) end) | .[] | {id: (.id // .name), parent: (.parent_workflow // .parent // null), template: (.template // .workflow // null)}' /root/walk-out/5-list.out 2>/dev/null || head -c 600 /root/walk-out/5-list.out
echo "list stderr bytes $(wc -c </root/walk-out/5-list.err)"
koto session hierarchy scope-clause2-plain-dir >/root/walk-out/5-hier.out 2>/root/walk-out/5-hier.err; echo "hierarchy exit $?"
head -c 800 /root/walk-out/5-hier.out; echo
grep -c -i -E 'error|warn|install|not found|tsuku run' /root/walk-out/5-*
```

`koto session list` exited 0 with empty stderr and listed exactly two
sessions, `anchor-82fdfcdd-1582-48cf-aa4c-b3b9d6382143` and
`scope-clause2-plain-dir`, each with no parent. `koto session hierarchy`
exited 0: both sessions alive, the scope session joined to the anchor by its
held-by link, and nothing else in the hierarchy. The four new files had 0 hits
for the search terms. The script's last line is that `grep -c`, which exits 1
when every count is 0 (measured).

**The search.** The walk kept every command's stdout and stderr in a file of
its own, 21 files, and the second script added 4. A case-insensitive search of
all 25 for `error`, `warn`, `install`, `not found` and `tsuku run` finds
nothing (measured). The pattern doesn't match `fatal`, so the one line saying
something failed, `git rev-parse`'s `not a git repository`, isn't a hit. That
line is the walk's own check that the directory is plain. No output asks to
install anything.

**After the walk.** `post.sh`:

```bash
. /root/.tsuku/env
command -v niwa >/dev/null && echo "niwa: $(command -v niwa)" || echo "niwa: absent"
echo "files named niwa: $(find / -xdev -name niwa 2>/dev/null | wc -l)"
ls /root/.tsuku/tools
echo "koto config files: $(ls /root/.koto/config.toml /root/.config/koto/config.toml 2>/dev/null | wc -l)"
ls /root/.koto 2>/dev/null
ls -A /root/plain | wc -l
grep -n 'tsuku' /root/.bashrc | head -3
```

niwa was still absent, with 0 files of that name. tsuku's tools were
`current`, `koto-0.43.0` and `shirabe-0.58.0` and nothing else. koto had no
config file, so its store was the local `/root/.koto`, and `/root/plain` was
still empty (measured).

### The branch-bound opener

In the same directory, `skill-session.sh open explore clause2-plain-dir`, the
opener that branch-bound skills such as `/shirabe:explore` use, exited 6 and
printed `refused=no_branch`. Its stderr was:

```
koto version: koto 0.43.0 (d4f2511 2026-11-28T00:01:11Z)
assert-koto-floor: koto 0.43.0 meets the floor 0.42.0
skill-session: HEAD is not on a branch here; a skill session records the branch it belongs to, so check out a branch first
```

It opened no session: `koto workflows` still listed only
`scope-clause2-plain-dir` (measured). This is a fact about the clause, not a
failure of it. A skill that records the branch its work belongs to can't open
from a plain directory, so there the clause can only be met by a skill whose
opener needs no branch, as `/scope`'s doesn't. It's the same refusal AC3's
second attempt hit. The refusal names neither niwa nor an install, and the
search above finds no hit in it.

### Teardown

The container was removed with `docker rm -f m1c2-noniwa` and the image with
`docker rmi debian:stable-slim`, which deleted
`sha256:a64d9dbf633e2a2503afac76be521dc25d9b5765150b30d31a3914d4ae969cab`.
`docker ps -a --filter label=m1-clause2-no-niwa-container` then listed 0
containers, and no `debian:stable-slim` image was left (measured). The daemon
had been stopped before the walk, so it was quit again.
`osascript -e 'quit app "Docker"'` at 22:46:32Z exited 0 but didn't stop it.
`osascript -e 'quit app "Docker Desktop"'` at 00:04:14Z on 2026-11-29 did, and
every Docker Desktop process was gone by 00:04:19Z (measured). In between, the
daemon ran with no container. The host's other image, `debian:bookworm-slim`,
was there before the walk and was left alone.

### Reading

**Shown, with the start simulated.** On a fresh Debian container where niwa
was never installed and no niwa variable was set (measured), with koto 0.43.0
and shirabe 0.58.0 installed through tsuku (measured), a shirabe session
opened from an empty directory that isn't a git repository (measured). The
koto-skills SessionStart hook opened the agent session's anchor with no output
and exit 0 (measured). /scope's opener then opened `scope-clause2-plain-dir` under that
anchor, with exit 0 and nothing on stderr (measured). `koto session origin`
reads `none` on both, `koto workflows` gives the scope session no parent, and
`koto session list` gives neither session one (measured). No output of the
walk holds an error, a warning or a prompt to install anything (measured).

The reading has limits. Claude Code firing the hook was simulated with a
synthetic payload, fed by a perl command that left the walk's bash as the
hook's parent, so the anchor almost certainly opened with no process token
(inferred). That a real start gives the same open with only the token added
is verified by reading the hook, and AC3 measured the Claude-driven start
itself on the reference host. The machine was a container on the reference
host, not a separate one. tsuku's installer leaves a bash hook (measured) that
sends a command typed at an interactive prompt and not found to `tsuku run`,
which by default asks before installing (verified by reading). That is an
install prompt of the kind the clause rules out, but it comes from tsuku's
shell setup and only for a missing command typed in such a shell. It played no
part here: the walk's shells didn't load it and nothing was installed
(measured). That nothing koto or shirabe runs at a session's start would reach
it is inferred from the function not being exported and the walk calling no
missing command. A skill that needs a
branch refuses to open here with `refused=no_branch` (measured), so the clause
holds for a skill whose opener needs no branch, such as `/scope`.
