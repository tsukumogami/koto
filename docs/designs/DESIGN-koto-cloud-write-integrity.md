---
schema: design/v1
status: Draft
problem: |
  koto's cloud backend writes to this host first and pushes to the bucket
  afterwards, and a push that fails is a stderr warning with exit 0. The
  backend is also chosen per process from configuration, never from the
  session, so a process without the cloud settings appends to a cloud
  session's local copy as if it were a local session. Scripts and agents that
  read only the exit status can't tell either case from success.
upstream: docs/prds/PRD-koto-cloud-write-integrity.md
---

# DESIGN: koto cloud write integrity

## Status

Draft

## Context and Problem Statement

The cloud backend (`src/session/cloud.rs`) is a local store with a mirror. A
writing command changes the session directory under koto's root, then pushes
the changed objects to an S3-compatible bucket. Three structural facts make a
failed or misdirected write invisible to a caller that reads stdout and the
exit status.

The first is where the push runs. A tick opens a write window, applies its
changes locally, prints its JSON answer, and flushes the window on the way
out. The flush result can't reach stdout or the exit status, so a push that
fails becomes a `warning: cloud sync` line on stderr. Commands that push per
write swallow the error in the same way: the function that pushes the state
log after an append prints the error and returns success. `koto context add`
is the one command that was changed to wait for confirmation and exit 3.

The second is where the backend is chosen. `build_backend()` in
`src/cli/mod.rs` resolves local or cloud once per process from configuration
and environment. The session's header records the store it was created in,
and only `koto init` reads that record when attaching. The local backend and
the cloud backend's local copy share one directory, so a process that
resolved the local backend finds a cloud session, appends to it, and at the
last state removes it. Nothing is pushed and nothing is warned about. Three
ordinary conditions produce such a process: a hook whose environment lacks
the `KOTO_SESSION_*` settings, a launch policy that strips them, and a
project configuration file whose `[session]` table has no `backend` key,
which resets a user-level `cloud` to local.

The third is how the code reads a request that didn't finish. Existence
probes collapse "couldn't ask" into "absent" and go on to create. The version
record, `version.json`, is read, incremented and saved without a lock and
marked synced before its upload is confirmed. Removal deletes the local copy
before the bucket's side is known.

The requirements this design answers come from the upstream document and are
restated where each decision meets them. In short: a writing command on a
cloud session exits 0 only when every object a second host needs is confirmed
in the session's bucket, or when the caller asked on that command to work
without the bucket; every other outcome is exit 3 with one JSON object on
stdout that carries a stable `code` and says whether the write was applied
here; a process that resolved a different store is refused before it changes
anything; a check that couldn't finish is never read as "no"; and a tick that
succeeds makes no more bucket requests than it does at v0.50.0.

## Decision Drivers

- **Callers read stdout and the exit status only.** Every outcome that
  matters must be distinguishable there; stderr carries nothing a script
  needs.
- **Nothing is lost.** A write the agent made is kept on this host and
  reported as owed; it is never rolled back.
- **No request added to a successful tick.** Confirmation comes from the
  responses to the writes koto already sends, and the store check reads only
  local data.
- **No retries added.** A failing command makes at most the requests the
  succeeding one makes, plus the one retry the client library already does.
- **One place, not thirty.** koto has many writing verbs. A check or a
  failure path that each verb must remember to call will be forgotten by the
  next verb added.
- **Local sessions don't change.** A session whose record names no bucket
  produces the same stdout and exit status as at v0.50.0.
- **Explicit choices can't be set once and forgotten.** Offline work and the
  wrong-store override are options on the command; no configuration file,
  environment variable or default turns them on.
- **Other hosts run older releases.** The bucket layout and `version.json`
  stay readable by koto versions already in the field.
- **Tests run on every pull request.** Each behaviour is testable against the
  in-process bucket in `tests/support/fake_s3.rs`, with no feature flag.
- **Callers in other repositories change first.** The workspace hooks and
  shirabe's launch policy must carry the backend settings before a koto
  release refuses wrong-store writes.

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
