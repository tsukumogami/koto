---
schema: plan/v2
status: Active
execution_mode: multi-pr
split_mode_source: default
split_rationale: |
  Incremental Value. Each step lands one behaviour a reader can run alone: the
  directory change itself with the fence gone, the environment refresh, the
  by-name open from the new directory, and the children carried along. The
  design asks for one pull request per step, and keeping each small lets it
  rebase over the parent-child list work that touches the same session and
  advance code in parallel.
tracking_level: none
upstream: docs/designs/DESIGN-session-working-directory.md
milestone: "A session's working directory is a setting"
step_count: 4
---

# PLAN: A session's working directory is a setting

## Status

Active

## Scope Summary

`koto session rebind` goes, and `koto session update` takes its place with
`--execution-dir DIR` and `--refresh-environment`. Changing a session's
directory leaves its id, name and place in the bucket alone and refuses
nothing: the session's bucket prefix is recorded the first time it is updated
if it wasn't at creation, and the rebind fence (epoch, retired anchors,
`session_rebound`), the whole-move leftovers and the context carry are
deleted. A directory change on the cloud backend also writes a pointer under
the new directory's prefix so a second host running there finds the session by
name, and `--children` carries live children along.

The resolver that turns a name into its home is shaped so the replace-in-a-live-tree
design (`docs/designs/DESIGN-session-replace-live-tree.md`) can call it rather
than copy it. shirabe's callers of `koto session rebind` change to the new verb
in their own pull request in that repository.

## Decomposition Strategy

Walking skeleton. Step 1 crosses the whole path a directory change takes: the
command line, the prefix backfill, the event, the header rewrite pushed through
the cloud backend, and the next tick reading the new directory, on a parent and
batch child in the in-process S3 test endpoint. It also deletes the fence, since
the move back that the fence refuses is part of what step 1 shows. Later steps
each add one behaviour on top of it, in the order of the design's
Implementation Approach.

## Steps

### Step 1: a session's directory changes with `session update --execution-dir` and nothing is refused

**Goal**: `koto session update NAME --execution-dir DIR` moves a session's
working directory, on the local and cloud backends, without changing its id,
name or bucket prefix, and without any later write from any directory being
refused. `koto session rebind`, the rebind fence and the context carry are gone.

**Acceptance Criteria**:

- [ ] On the fake S3 endpoint, a parent and batch child are created in A;
  `koto session update CHILD --execution-dir B` and then `--execution-dir A`
  both exit 0, the child's header keeps the same `session_id`, and a
  `koto context add` on the child from A and from B each exits 0 with no
  `session_rebound` anywhere in their output.
- [ ] The set of bucket keys under every prefix is the same before and after
  the two updates, apart from the session's own log and context objects
  changing in place (the run appears under one prefix).
- [ ] With the creation directory deleted, `koto session update NAME
  --execution-dir NEW` run from NEW and again from a third directory exits 0,
  and `koto next` from NEW runs the state's action in NEW (its marker file
  appears there) from the state the session was in.
- [ ] A session whose header has its prefix stripped (the existing
  `drop_recorded_prefix` helper) gets `origin.store.prefix` recorded by the
  update, equal to its home before the update, and its bucket keys don't move.
- [ ] The log records an `execution_dir_changed` event with `from` and `to`;
  logs that hold `execution_anchor_rebound` still read.
- [ ] An update to a directory that doesn't exist or isn't a directory exits
  non-zero naming the path, and writes nothing; one during a `background: true`
  run refuses with `background_run_in_flight` as before; one while a tick holds
  the tick lock waits for it, bounded the way `koto next` waits for another.
- [ ] No error message or skill under `src/` or `plugins/` sends anyone to
  `koto session rebind`; `cargo test --test doc_names` passes. (The command was
  removed here and later brought back as a deprecated alias of the update; the
  design's Decision Outcome says why.)

**Check**: Run `cargo test --test cloud_working_dir_test`: the scenario tests
for the move away and back, the deleted creation directory and the stripped
prefix pass. Then `cargo test` and
`cargo clippy --all-targets -- -D warnings` exit 0.

**Dependencies**: None

**Files**: `src/cli/mod.rs`, `src/cli/session.rs`, `src/session/cloud.rs`,
`src/session/local.rs`, `src/session/rebind_fence.rs`,
`src/session/fence_state.rs`, `koto-session-reader/src/engine/types.rs`,
`tests/cloud_rebind_test.rs`, `tests/tick_lock_test.rs`

### Step 2: `session update --refresh-environment` re-records the command environment

**Goal**: A session whose recorded `PATH`, `HOME` or `XDG_CONFIG_HOME` has gone
stale (koto#971) can be repaired in place by `koto session update NAME
--refresh-environment`, run from the shell whose environment should be
recorded, instead of starting a new session.

**Acceptance Criteria**:

- [ ] After a `PATH` entry the session recorded is removed from the invoking
  shell's `PATH`, `koto session update NAME --refresh-environment` exits 0,
  the header's `command_environment` holds the new `PATH`, and the next
  `koto next` runs its command with it.
- [ ] The log gains an `environment_refreshed` event listing the names that
  changed and the dropped `PATH` entries, and no other value; a credential-like
  variable in the invoking shell never appears in the header or the event.
- [ ] The `pass` list is unchanged by a refresh.
- [ ] A session created with `--legacy-environment` refuses the refresh,
  saying it records no environment, and writes nothing.
- [ ] `--execution-dir DIR --refresh-environment` in one call applies both and
  appends both events; either alone leaves the other's field untouched.
- [ ] The remedy printed by `command_environment_note` for a missing recorded
  `PATH` entry names `koto session update NAME --refresh-environment`.

**Check**: Run `cargo test refresh_environment`: the tests that drop a `PATH`
entry, refresh, and run a tick with the new value pass, as do the legacy and
credential cases. `cargo test --test doc_names` passes.

**Dependencies**: Step 1

**Files**: `src/cli/session.rs`, `src/engine/command_env.rs`,
`src/cli/next_types.rs`, `koto-session-reader/src/engine/types.rs`

### Step 3: a second host opens a moved session by name from the new directory

**Goal**: After `koto session update NAME --execution-dir D` on the cloud
backend, a host with no copy of the session that runs from a directory with
D's prefix finds it by name and reads and writes its one copy, under the prefix
the session was created under.

**Acceptance Criteria**:

- [ ] A directory change whose new directory's prefix differs from the
  session's home PUTs `<prefix of D>/<name>/koto/home`, holding the home prefix
  and the session id, and appends D's prefix to the header's `origin.pointers`.
  A change back to a directory under the home's prefix writes no pointer.
- [ ] On a second host with no local copy, `koto status NAME` and
  `koto context get NAME KEY` from a directory with D's prefix exit 0 and
  answer from the copy under the home prefix, and a `koto context add` from
  there lands in that copy. Nothing new is written under D's prefix except the
  pointer.
- [ ] `koto --workspace D status NAME` answers from the home through the
  pointer.
- [ ] A pointer whose session id differs from the copy it names, or whose
  prefix isn't a workspace prefix, is refused with `session_unlocated`, and
  nothing is read from or written to the copy it names. A session created
  under D's prefix with the same name and another id is not mistaken for the
  moved one.
- [ ] A host running from a third directory, neither the home's prefix nor D's,
  still gets `session_unlocated` (`no_local_copy`).
- [ ] `koto session cleanup NAME` removes the pointer under every prefix the
  header's `origin.pointers` names.
- [ ] The lookup is one named function in the cloud backend, which takes a
  session name and answers its home, confirmed against the bucket without
  pulling, or the refusal. The recorded prefix wins, then a pointer under the
  caller's prefix, then the candidates an unrecorded session is located among.
  The replace-in-a-live-tree design's resolver calls it.

**Check**: Run `cargo test --test cloud_working_dir_test`: the two-host tests
on one in-process S3 endpoint (status, context get, context add and
`--workspace` from D's prefix on the second host, the same-named different
session, the forged pointer, the third directory, and cleanup) pass.
`cargo test --test doc_names` passes.

**Dependencies**: Step 2

**Files**: `src/session/cloud.rs`, `src/session/cloud_workspace_read.rs`,
`src/cli/session.rs`, `koto-session-reader/src/engine/types.rs`,
`tests/cloud_working_dir_test.rs`

### Step 4: `session update --children` carries live children, and without it the output names them

**Goal**: A parent whose directory changes no longer leaves its running
children behind without a word: the update names them, and `--children`
changes theirs too (koto#698).

**Acceptance Criteria**:

- [ ] A directory change of a parent with live (non-terminal) children whose
  `execution_dir` differs from the new directory, run without `--children`,
  changes only the parent and lists those children by name under
  `execution_dir.left`. A child already in the new directory, and a terminal
  child, isn't listed. With no such child, `left` is an empty array.
- [ ] With `--children`, each such child gets its own `execution_dir_changed`
  event and its header's `execution_dir` set to the new directory, on the
  cloud backend with its own home pointer, and the output lists them under
  `execution_dir.children`; `left` is empty. Terminal children are left as
  they were.
- [ ] Only direct children count: a live grandchild is neither changed nor
  listed.
- [ ] `--children` without `--execution-dir` is a usage error (exit 2) and
  writes nothing.
- [ ] A child with a `background: true` run in flight refuses the whole
  update with `background_run_in_flight` before anything is written.

**Check**: Run `cargo test --test session_update_children_test`: a parent with
three children (one live in the old directory, one live already in the new
directory, one terminal) and a live grandchild is updated with and without
`--children` on the local backend, and the output, events and headers match
each criterion. `cargo test --test cloud_working_dir_test` carries a child on
the in-process S3 endpoint and finds it by name from a second host through its
own pointer. `cargo test --test doc_names` passes.

**Dependencies**: Step 3

**Files**: `src/cli/mod.rs`, `src/cli/session.rs`,
`tests/session_update_children_test.rs`, `tests/cloud_working_dir_test.rs`

## Implementation Sequence

The steps run in order, each in its own pull request. Step 4 shares code with
the parent-child list (`docs/designs/current/DESIGN-parent-child-list.md`); step 4
finds a parent's children by listing the sessions whose header names it as
parent, and if that work lands first it reads the parent's list instead.
