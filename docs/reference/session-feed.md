---
schema_version: 1

header:
  fields:
    schema_version:
      type: integer
      required: true
    workflow:
      type: string
      required: true
    template_hash:
      type: string
      required: true
    created_at:
      type: string
      required: true
      format: rfc3339
    session_id:
      type: string
      required: false
    root_session_id:
      type: string
      required: false
    parent_session_id:
      type: string
      required: false
    parent_workflow:
      type: string
      required: false
      nullable: true
    template_source_dir:
      type: string
      required: false
      nullable: true
    template_source_file:
      type: string
      required: false
    origin:
      type: object
      required: false
    execution_dir:
      type: string
      required: false
      nullable: true
    command_environment:
      type: object
      required: false
    kind:
      type: string
      required: false

events:
  workflow_initialized:
    tier: 1
    fields:
      template_path:
        type: string
        required: true
      variables:
        type: object
        required: false
      spawn_entry:
        type: object
        required: false
        nullable: true
      machine:
        type: string
        required: false

  transitioned:
    tier: 1
    fields:
      from:
        type: string
        required: true
        nullable: true
      to:
        type: string
        required: true
      condition_type:
        type: string
        required: true
        enum: ["auto", "gate", "skip_if"]
      skip_if_matched:
        type: object
        required: false
        nullable: true
      context_assignments:
        type: object
        required: false
      vars_matched:
        type: object
        required: false

  directed_transition:
    tier: 1
    fields:
      from:
        type: string
        required: true
      to:
        type: string
        required: true
      rationale:
        type: string
        required: false
        nullable: true

  rewound:
    tier: 1
    fields:
      from:
        type: string
        required: true
      to:
        type: string
        required: true
      rationale:
        type: string
        required: false
        nullable: true

  evidence_submitted:
    tier: 1
    fields:
      state:
        type: string
        required: true
      fields:
        type: object
        required: true
      submitter_cwd:
        type: string
        required: false
        nullable: true
      source:
        type: string
        required: false
        nullable: true
      exported_fields:
        type: object
        required: false

  workflow_cancelled:
    tier: 1
    fields:
      state:
        type: string
        required: true
      reason:
        type: string
        required: true
      replaced_by:
        type: string
        required: false
      replaced_by_session_id:
        type: string
        required: false

  gate_override_recorded:
    tier: 1
    fields:
      state:
        type: string
        required: true
      gate:
        type: string
        required: true
      rationale:
        type: string
        required: true
      override_applied:
        type: object
        required: true
      actual_output:
        type: object
        required: true
      timestamp:
        type: string
        required: true
        format: rfc3339

  batch_finalized:
    tier: 1
    fields:
      state:
        type: string
        required: true
      view:
        type: object
        required: true
      timestamp:
        type: string
        required: true
        format: rfc3339

  integration_invoked:
    tier: 2
    fields:
      state:
        type: string
        required: true
      integration:
        type: string
        required: true
      output:
        type: any
        required: true

  context_added:
    tier: 2
    fields:
      key:
        type: string
        required: true
      hash:
        type: string
        required: true
      size:
        type: integer
        required: true
      writer:
        type: string
        required: false

  context_removed:
    tier: 2
    fields:
      key:
        type: string
        required: true
      writer:
        type: string
        required: false

  context_cleared:
    tier: 2
    fields:
      state:
        type: string
        required: true
      keys:
        type: array
        required: true
      entry_seq:
        type: integer
        required: true

  log_tail_cut:
    tier: 2
    fields:
      bytes:
        type: integer
        required: true
      after_seq:
        type: integer
        required: true

  log_tail_seen:
    tier: 2
    fields:
      cut_seq:
        type: integer
        required: true

  context_read:
    tier: 2
    fields:
      key:
        type: string
        required: true
      reader:
        type: string
        required: true
      state:
        type: string
        required: true
      present:
        type: boolean
        required: true
      hash:
        type: string
        required: false
      access:
        type: string
        required: false
      gate:
        type: string
        required: false
      session:
        type: string
        required: false

  instructions_delivered:
    tier: 2
    fields:
      state:
        type: string
        required: true
      details_included:
        type: boolean
        required: false

  default_action_executed:
    tier: 2
    fields:
      state:
        type: string
        required: true
      command:
        type: string
        required: true
      exit_code:
        type: integer
        required: true
      stdout:
        type: string
        required: true
      stderr:
        type: string
        required: true
      truncated:
        type: boolean
        required: false
      attempt:
        type: integer
        required: false
      visit_attempt:
        type: integer
        required: false
      findings:
        type: array
        required: false
      findings_truncated:
        type: boolean
        required: false
      rule_counts:
        type: object
        required: false
      rule_counts_truncated:
        type: boolean
        required: false
      duration_ms:
        type: integer
        required: false
      reason:
        type: string
        required: false
        enum: ["rule_failed", "undecided", "no_finding", "timed_out", "spawn_failed", "error"]
      not_ready:
        type: boolean
        required: false
      fallback_logged:
        type: boolean
        required: false

  decision_recorded:
    tier: 2
    fields:
      state:
        type: string
        required: true
      decision:
        type: any
        required: true

  gate_evaluated:
    tier: 2
    fields:
      state:
        type: string
        required: true
      gate:
        type: string
        required: true
      output:
        type: object
        required: true
      outcome:
        type: string
        required: true
        enum: ["passed", "failed", "timed_out", "error", "pending"]
      timestamp:
        type: string
        required: true
        format: rfc3339
      attempt:
        type: integer
        required: false
      visit_attempt:
        type: integer
        required: false
      findings:
        type: array
        required: false
      findings_truncated:
        type: boolean
        required: false
      rule_counts:
        type: object
        required: false
      rule_counts_truncated:
        type: boolean
        required: false
      duration_ms:
        type: integer
        required: false
      stdout:
        type: string
        required: false
      stderr:
        type: string
        required: false
      stdout_truncated:
        type: boolean
        required: false
      stderr_truncated:
        type: boolean
        required: false
      poll:
        type: object
        required: false
      reason:
        type: string
        required: false
        enum: ["rule_failed", "undecided", "no_finding", "timed_out", "spawn_failed", "error"]
      not_ready:
        type: boolean
        required: false
      fallback_logged:
        type: boolean
        required: false
      rules_delivered:
        type: array
        required: false

  child_completed:
    tier: 2
    fields:
      child_name:
        type: string
        required: true
      task_name:
        type: string
        required: true
      outcome:
        type: string
        required: true
        enum: ["success", "failure", "skipped"]
      final_state:
        type: string
        required: true
      result:
        type: object
        required: false
      failure_reason:
        type: string
        required: false

  variable_captured:
    tier: 2
    fields:
      key:
        type: string
        required: true
      value:
        type: string
        required: true

  variables_rebound:
    tier: 2
    fields:
      variables:
        type: object
        required: true
      previous:
        type: object
        required: false

  execution_anchor_adopted:
    tier: 2
    fields:
      anchor:
        type: string
        required: true

  execution_dir_changed:
    tier: 2
    fields:
      from:
        type: string
        required: false
        nullable: true
      to:
        type: string
        required: true

  execution_anchor_rebound:
    tier: 2
    fields:
      from:
        type: string
        required: false
        nullable: true
      to:
        type: string
        required: true
      whole:
        type: boolean
        required: false
      epoch:
        type: integer
        required: false

  held_by_rebound:
    tier: 2
    fields:
      epoch:
        type: integer
        required: true
      added:
        type: string
        required: false
      removed:
        type: array
        required: false

  publish_location_dropped:
    tier: 2
    fields:
      epoch:
        type: integer
        required: true
      was:
        type: string
        required: true
      explicit:
        type: boolean
        required: false

  environment_rerecorded:
    tier: 2
    fields:
      epoch:
        type: integer
        required: true
      environment:
        type: object
        required: true
      dropped:
        type: array
        required: false
      changed:
        type: array
        required: false

  command_env_override:
    tier: 2
    fields:
      state:
        type: string
        required: true
      path_prepend:
        type: string
        required: false
      vars:
        type: object
        required: false

  session_imported:
    tier: 2
    fields:
      from_workspace:
        type: string
        required: true
      from_session:
        type: string
        required: true
      from_session_id:
        type: string
        required: true
      machine_id:
        type: string
        required: true
      machine_name:
        type: string
        required: false

  session_superseded:
    tier: 2
    fields:
      by:
        type: string
        required: true
      by_session_id:
        type: string
        required: true
      actor:
        type: object
        required: true
      at:
        type: string
        required: true
        format: rfc3339
      replaced:
        type: boolean
        required: false

  environment_adopted:
    tier: 2
    fields:
      environment:
        type: object
        required: true
      dropped:
        type: array
        required: false

  environment_refreshed:
    tier: 2
    fields:
      changed:
        type: array
        required: false
      dropped:
        type: array
        required: false

  decider_consulted:
    tier: 2
    fields:
      state:
        type: string
        required: true
      visit_seq:
        type: integer
        required: true
      provider:
        type: string
        required: true
      model:
        type: string
        required: true
      input_sha256:
        type: string
        required: false
        nullable: true
      outcome:
        type: string
        required: true
        enum: ["applied", "not_applied", "input_unavailable", "error"]
      error_class:
        type: string
        required: false
        nullable: true
      latency_ms:
        type: integer
        required: true
      directive_bytes:
        type: integer
        required: true
      endpoint_origin:
        type: string
        required: false
      fields:
        type: object
        required: true
      input_tokens:
        type: integer
        required: false
      output_tokens:
        type: integer
        required: false
      unread_usage_attempts:
        type: integer
        required: false
      reason:
        type: string
        required: false
        enum: ["unset", "over_budget", "not_text"]
      input_label:
        type: string
        required: false
      input_bytes:
        type: integer
        required: false

  decider_checked:
    tier: 2
    fields:
      state:
        type: string
        required: true
      visit_seq:
        type: integer
        required: true
      gate:
        type: string
        required: true
      rule_id:
        type: string
        required: true
      rule_ref:
        type: string
        required: true
      declaration_hash:
        type: string
        required: true
      mode:
        type: string
        required: true
        enum: ["shadow", "veto"]
      threshold:
        type: any
        required: true
      outcome:
        type: string
        required: true
        enum: ["pass", "fail", "escape", "unanswered", "not_graded"]
      reason:
        type: string
        required: false
      blocked:
        type: boolean
        required: true
      provider:
        type: string
        required: true
      model:
        type: string
        required: true
      probabilities:
        type: object
        required: false
      input_sha256:
        type: string
        required: false
      input_bytes:
        type: integer
        required: false
      input_tokens:
        type: integer
        required: false
      output_tokens:
        type: integer
        required: false
      unread_usage_attempts:
        type: integer
        required: false
      attempts:
        type: integer
        required: true
      latency_ms:
        type: integer
        required: true
      error_class:
        type: string
        required: false
      endpoint_origin:
        type: string
        required: false
      unit:
        type: object
        required: false
      unit_labels:
        type: object
        required: false
      stability:
        type: string
        required: false
        enum: ["stable", "experimental"]

  decider_fallback:
    tier: 2
    fields:
      state:
        type: string
        required: true
      visit_seq:
        type: integer
        required: true
      gate:
        type: string
        required: true
      rule_id:
        type: string
        required: true
      declaration_hash:
        type: string
        required: true
      mode:
        type: string
        required: true
        enum: ["shadow", "veto"]
      reason:
        type: string
        required: true
      input_sha256:
        type: string
        required: false
      input_bytes:
        type: integer
        required: false
      unit:
        type: object
        required: false
      unit_labels:
        type: object
        required: false
      stability:
        type: string
        required: false
        enum: ["stable", "experimental"]

  decider_check_answered:
    tier: 2
    fields:
      state:
        type: string
        required: true
      visit_seq:
        type: integer
        required: true
      gate:
        type: string
        required: true
      rule_id:
        type: string
        required: true
      declaration_hash:
        type: string
        required: true
      input_sha256:
        type: string
        required: false
      answer:
        type: string
        required: true
        enum: ["pass", "fail", "unclear"]
      fallback_seq:
        type: integer
        required: true
      unit:
        type: object
        required: false
      unit_labels:
        type: object
        required: false

  store_exception_recorded:
    tier: 2
    fields:
      kind:
        type: string
        required: true
        enum: ["offline", "store_mismatch"]
      recorded:
        type: object
        required: true
      resolved:
        type: object
        required: true

  rule_delivered:
    tier: 2
    fields:
      state:
        type: string
        required: true
      gate:
        type: string
        required: true
      rule_id:
        type: string
        required: true
      level:
        type: string
        required: true
        enum: ["summary", "full"]
      unit_count:
        type: integer
        required: false
      via:
        type: string
        required: false
        enum: ["check_output", "directive"]
      delivery:
        type: string
        required: false
        enum: ["printed", "refused"]

  finding_disputed:
    tier: 2
    fields:
      state:
        type: string
        required: true
      gate:
        type: string
        required: true
      rule_id:
        type: string
        required: true
      reason:
        type: string
        required: true
      source:
        type: string
        required: true
      attempt:
        type: integer
        required: false
      visit_attempt:
        type: integer
        required: false

  review_round_started:
    tier: 2
    fields:
      doc_type:
        type: string
        required: false
        enum: ["brief", "prd", "design", "plan"]
      doc_format:
        type: string
        required: false
        enum: ["brief", "prd", "design", "plan", "vision", "strategy", "roadmap"]
      schema:
        type: string
        required: true
        enum: ["brief/v1", "prd/v1", "design/v1", "plan/v1", "plan/v2", "absent", "other"]
      round:
        type: integer
        required: true
      seat_count:
        type: integer
        required: true
      fallback:
        type: boolean
        required: true

  review_verdict_recorded:
    tier: 2
    fields:
      doc_type:
        type: string
        required: false
        enum: ["brief", "prd", "design", "plan"]
      doc_format:
        type: string
        required: false
        enum: ["brief", "prd", "design", "plan", "vision", "strategy", "roadmap"]
      schema:
        type: string
        required: true
        enum: ["brief/v1", "prd/v1", "design/v1", "plan/v1", "plan/v2", "absent", "other"]
      round:
        type: integer
        required: true
      seat:
        type: string
        required: true
      rule_id:
        type: string
        required: true
      section:
        type: string
        required: true
      verdict:
        type: string
        required: true
        enum: ["pass", "fail"]

  review_decision_recorded:
    tier: 2
    fields:
      doc_type:
        type: string
        required: false
        enum: ["brief", "prd", "design", "plan"]
      doc_format:
        type: string
        required: false
        enum: ["brief", "prd", "design", "plan", "vision", "strategy", "roadmap"]
      schema:
        type: string
        required: true
        enum: ["brief/v1", "prd/v1", "design/v1", "plan/v1", "plan/v2", "absent", "other"]
      round:
        type: integer
        required: true
      decision:
        type: string
        required: true
        enum: ["rerun", "fix_and_proceed", "loop_back", "proceed", "stop"]

  doc_check_recorded:
    tier: 2
    fields:
      doc_type:
        type: string
        required: true
        enum: ["brief", "prd", "design", "plan"]
      schema:
        type: string
        required: true
        enum: ["brief/v1", "prd/v1", "design/v1", "plan/v1", "plan/v2", "absent", "other"]
      rule_id:
        type: string
        required: true
      outcome:
        type: string
        required: true
        enum: ["passed", "failed", "error"]

  doc_rule_checks_recorded:
    tier: 2
    fields:
      state:
        type: string
        required: true
      doc_format:
        type: string
        required: true
        enum: ["brief", "prd", "design", "plan", "vision", "strategy", "roadmap"]
      moment:
        type: string
        required: true
        enum: ["pre_jury", "post_fix", "post_create"]
      entries:
        type: array
        required: true

  doc_section_recorded:
    tier: 2
    fields:
      state:
        type: string
        required: true
      doc_format:
        type: string
        required: true
        enum: ["brief", "prd", "design", "plan", "vision", "strategy", "roadmap"]
      section:
        type: string
        required: true
      write:
        type: string
        required: true
        enum: ["first", "rewrite"]

  doc_fix_recorded:
    tier: 2
    fields:
      state:
        type: string
        required: true
      doc_format:
        type: string
        required: true
        enum: ["brief", "prd", "design", "plan", "vision", "strategy", "roadmap"]
      answers:
        type: string
        required: true
        enum: ["jury_fail", "check_fail"]
      round:
        type: integer
        required: false
      entries:
        type: array
        required: true

  code_review_round_recorded:
    tier: 2
    fields:
      state:
        type: string
        required: true
      round:
        type: integer
        required: true
      head:
        type: string
        required: true
      entries:
        type: array
        required: true

  anchor_started:
    tier: 3
    fields:
      source:
        type: string
        required: true
      harness_session:
        type: string
        required: true
      opened:
        type: string
        required: true
        enum: ["new", "continued", "reopened", "successor"]
      process:
        type: string
        required: false
      workspace:
        type: string
        required: false
      transcript:
        type: string
        required: false
      predecessor:
        type: string
        required: false
      reason:
        type: string
        required: false
      dispatched_by:
        type: string
        required: false
      dispatcher_prefix:
        type: string
        required: false
      origin:
        type: object
        required: false

  origin_unrecorded:
    tier: 3
    fields:
      named:
        type: string
        required: true
      reason:
        type: string
        required: true

  anchor_activity:
    tier: 3
    fields:
      session:
        type: string
        required: true
      command:
        type: string
        required: true

  scheduler_ran:
    tier: 3
    fields:
      state:
        type: string
        required: true
      tick_summary:
        type: object
        required: true
      timestamp:
        type: string
        required: true
        format: rfc3339
---

# Session-Feed Data Contract

koto records workflow sessions as append-only JSONL files. Each file represents one
session from birth to termination. This document is the authoritative contract for
consumers building against the session feed.

## File Structure

A session log is a JSONL file with two record types:

- **Line 1**: The header record (`StateFileHeader`). No `seq` field.
- **Lines 2+**: Event records, one per line, in strict monotonic `seq` order starting at 1.

Files are written with append semantics and `sync_data()` after each write. Readers
may encounter an incomplete final line due to a crash mid-write; see Partial-Write
Recovery below.

## Header Record

The header is a flat JSON object on line 1. It carries workflow metadata and the schema
version signal.

```json
{
  "schema_version": 1,
  "workflow": "issue_42",
  "template_hash": "a3f5b2c1deadbeef",
  "created_at": "2026-05-07T10:00:00.000Z",
  "session_id": "550e8400-e29b-41d4-a716-446655440000",
  "parent_workflow": null,
  "template_source_dir": "/home/user/.claude/plugins/cache/shirabe/skills/work-on",
  "template_source_file": "work-on.md",
  "origin": {
    "anchor": "/home/user/src/koto",
    "store": {
      "kind": "local",
      "base": "/home/user/.koto/sessions"
    }
  },
  "execution_dir": "/home/user/src/koto",
  "command_environment": {
    "path": "/home/user/.cargo/bin:/usr/local/bin:/usr/bin:/bin",
    "home": "/home/user",
    "pass": ["USER", "LOGNAME", "LANG", "TMPDIR", "GH_TOKEN", "HTTPS_PROXY"]
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `schema_version` | integer | Yes | Format version. Currently `1`. Readers MUST reject files where this exceeds their supported maximum. |
| `workflow` | string | Yes | Workflow name. Matches the session filename prefix. |
| `template_hash` | string | Yes | SHA-256 hex digest of the compiled template JSON at init time. |
| `created_at` | string | Yes | RFC 3339 UTC timestamp of session creation. |
| `session_id` | string | No | UUID v4 generated at `koto init` time. Absent (empty string) in files written before this field existed. |
| `root_session_id` | string | No | `session_id` of the root of the session's parent chain, recorded when a child is created (by a batch spawn, `koto init --parent` or `koto session start --parent`), so the child's run stays identifiable after the root is removed. A root's run is its own `session_id`. Absent on root sessions, on files written before the field existed, and on a child whose root couldn't be resolved when it was created. Never rewritten. The [run journal](run-journal.md#run-ids) records it as a child's run id. |
| `parent_session_id` | string | No | `session_id` of the parent session, recorded when a child is created. Absent on root sessions and on files written before the field existed. Never rewritten. |
| `parent_workflow` | string | No | Name of the parent workflow for batch-spawned children. Absent for top-level sessions. |
| `template_source_dir` | string | No | Absolute path to the directory containing the source template at init time. Absent for stdin/inline templates and older files. |
| `template_source_file` | string | No | File name (no directory) of the source template `koto init` compiled the session from, such as `work-on.md`. Together with `template_hash` it is the session's template identity, which `koto request attach` compares against the template a request leg names. Absent for `--from-stdin` sessions and older files; a leg attach refuses such a session rather than guessing. |
| `origin` | object | No | Where the session was started: `anchor` (the canonical execution anchor at creation) and `store` (`kind`, `"local"` or `"cloud"`; `base`, the canonical sessions directory; `bucket`, the cloud store's bucket, absent for the local store and on cloud records written before koto named it; and `prefix`, the bucket prefix the cloud store keeps the session under, derived from the directory koto ran in at creation, absent for the local store and on cloud records written before koto named it). Under the cloud backend, `prefix` and `anchor` decide which directories a command naming the session may run from; see the cloud sync guide. Written by `koto init` and every child spawn. `koto init --attach-live` compares it against the caller's own record and refuses a same-named session from another worktree, store or bucket; a session the local store started, attached under the cloud backend from the same anchor and sessions directory, is uploaded and its record rewritten to the caller's. Absent on older files, and `--attach-live` refuses such a session. `koto session update --execution-dir` on a cloud session whose record lacks `prefix` records the prefix the session lives under before it changes the directory, creating the record (with `anchor` set to the session's directory at that point) when the header has none, so the change can't move the session. `anchor` is never changed after it is written: it names where the session was created, not where it runs. `pointers`, an array of bucket prefixes absent when empty, lists each prefix of a directory the update set the session to run in that isn't its home; the update writes a home pointer under each (`<prefix>/<name>/koto/home`, holding the home prefix and the `session_id`), and `koto session cleanup` removes them. Files written by an older koto can carry `anchor_epoch`, `retired_anchors`, `whole_epoch` and `whole_parts_owed`, which this koto ignores. |
| `command_environment` | object | No | The environment record the session's commands run with: the recorded `PATH`, `HOME` and `XDG_CONFIG_HOME`, the default list of names read live, and the legacy flag. Described below. |
| `kind` | string | No | What koto keeps the session for when it isn't a workflow: `anchor` for an agent session's anchor, `anchor-close` for the close session that records an anchor's agent session ended. Absent on ordinary sessions and older files. A reader that meets a value it doesn't know treats the session as ordinary. See [Anchors](#anchors). |
| `execution_dir` | string | No | The session's execution anchor: the canonical absolute directory its ticks run gates and actions in. Recorded at `koto init` time from the process working directory, or from `--execution-dir`. A child copies its parent's value. Absent on files written before the field existed and on sessions created through `koto session start`; the first tick of such a session adopts the directory it is ticked from, writes it here, and records an `execution_anchor_adopted` event. Once recorded, `koto session update --execution-dir` is the only thing that changes it, and it records an `execution_dir_changed` event when it does. The change is a setting: the session keeps its id, name and place in the store, and no later write is refused because of it. |

`execution_dir` is where a session's commands *start*, not a boundary on what
they reach. A command that runs is free to name absolute paths or change
directory, and nothing in this contract stops it.

`command_environment` is the environment record every command of the session
runs with:

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `path` | string | No | `PATH` at creation, with empty and relative entries dropped. Absent when it was unset, when no entry survived, or when it contained a credential's value. Commands then get `/usr/bin:/bin`. |
| `path_absent` | array of strings | No | Entries of `path` that weren't directories when the record was made. They stay in `path`; the stale check skips them. Absent when empty. |
| `home` | string | No | `HOME` at creation. Absent when unset, relative, or containing a credential's value. |
| `xdg_config_home` | string | No | `XDG_CONFIG_HOME` at creation, under the same rules as `home`. |
| `home_absent` | boolean | No | `true` when the recorded `home` didn't exist when the record was made; the stale check skips it. Absent when false. |
| `xdg_config_home_absent` | boolean | No | The same for `xdg_config_home`. Absent when false. |
| `pass` | array of strings | Yes | The default list of names whose live values reach commands, as it stood in the koto release that made the record. Names only. The example above shortens it. |
| `legacy` | boolean | No | `true` when the session was created with `koto init --legacy-environment`, so its commands run with the ticking process's whole environment. Absent when false. |

The field is written at `koto init`, copied from the parent into every child
(including one made by `koto session start`). After that only `koto session update
--refresh-environment` replaces it, recording the invoking shell's values and keeping
`pass`, and it logs an `environment_refreshed` event first. An older koto
could replace it once, for an agent session taking the session over, and logged the new record
in an `environment_rerecorded` event first. It holds no value of any
variable except the three above. Names a template declares in `pass_env:` aren't
stored here; they come from the compiled template on each tick. The field is
absent on sessions created by a koto that didn't record one; the first tick of
such a session writes it and records an `environment_adopted` event. See
[What a command's environment is](../guides/default-action-authoring.md#what-a-commands-environment-is).

## Event Envelope

Every event record shares a common outer envelope. The payload fields vary by type.

```json
{
  "seq": 1,
  "timestamp": "2026-05-07T10:00:01.234Z",
  "type": "workflow_initialized",
  "payload": { ... }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `seq` | integer | Yes | Monotonic sequence number starting at 1. Each event increments by exactly 1. |
| `timestamp` | string | Yes | RFC 3339 UTC timestamp with millisecond precision. |
| `type` | string | Yes | Event type string (see event catalogue below). |
| `payload` | object | Yes | Type-specific payload fields (see event catalogue). |
| `home_id` | string | No | The [id of the koto home](../guides/cli-usage.md#the-koto-homes-id) that wrote the step. Only on a step, and absent when an older koto wrote it or the home's id couldn't be used. |
| `home_machine` | string | No | That machine's name, for a person to read. Only beside `home_id`, and it decides nothing. |

A step is a line that starts, imports, replaces or carries on the session, or opens its anchor:
`workflow_initialized`, `session_imported`, `session_absorbed`, `anchor_started`, `transitioned`,
`directed_transition`, `rewound`, `evidence_submitted`, `gate_evaluated`,
`default_action_executed` and `instructions_delivered`. An
`evidence_submitted` line whose `state` starts with `request_store.` isn't one. No other line
carries the two fields. The session runs in the koto home that wrote its last step: go by that
step alone, since an id on an earlier one is out of date when the last has none. koto goes by it
before it records a person's answer: `koto decisions answer` is refused with `session_elsewhere`
when the session runs in another koto home, and with `session_place_unread` when koto can't tell
(see [where a person's answer is recorded](../guides/cli-usage.md#where-a-persons-answer-is-recorded)).
An answer to a session of a shared store needs that store's settings; with others it's refused
with `store_mismatch`.
An older koto ignores both fields.

## Reader Guarantees

**Ordering**: Events are strictly monotonic on `seq`. A gap in `seq` indicates file
corruption. Readers MUST treat a non-final seq gap as a `StateFileCorrupted` error.

**Durability**: Each event is flushed with `sync_data()` before the next event is
written. A crash between writes leaves at most one incomplete final line.

**Atomicity**: Each event write is atomic at the line level. A line is either complete
and valid JSON, or truncated (partial write). There are no partial-JSON events in
mid-file positions.

**Partial-write recovery**: A truncated final line (incomplete JSON) is recoverable.
Readers SHOULD discard the truncated line and treat all preceding complete events as
valid. koto's own `read_events` does this with a stderr warning. The next koto command
that writes to the session cuts the line off and appends a `log_tail_cut` event in its
place, so a log that has gone on holds no trace of the line but that event.

**Single-writer**: Only the koto process that owns a session writes to its log. No
external process should append to a session log while koto holds it.

**Old format compatibility**: Files with `schema_version: 1` produced by older koto
binaries remain valid. Additive optional fields added to the header or event payloads
in minor koto releases use `serde(default)` semantics — readers MUST tolerate absent
optional fields without error.

**Unknown-version handling**: Readers MUST reject files where `header.schema_version`
exceeds their known maximum with a clear error. The error format is:
`"incompatible schema version: found {N}, max supported {M}"`.

**Unknown event types**: Readers MUST NOT hard-fail on unrecognized `type` strings.
The correct behavior is to skip the event and continue. koto's own `read_events`
implements this via `EventPayload::Unknown`.

**Terminal state detection**: There is no `workflow_completed` event. Consumers
determine whether a session has reached a terminal state by inspecting the most recent
`transitioned` event and checking whether its `to` field matches the template's defined
terminal states. This is a known gap in the current contract.

## Forward-Compatibility Rules

| Change type | Schema version bump? | Consumer impact |
|-------------|---------------------|-----------------|
| New optional field on existing event | No | Readers tolerant of unknown fields see no impact. |
| New required field on existing event | No (new type name instead) | New event type name used (e.g., `transitioned_v2`). Old type unchanged. |
| Field removed from existing event | No (new type name instead) | New type name guarantees old parsers are not silently broken. |
| New event type added | No | Readers MUST skip unknown type strings; no version bump needed. |
| Unknown type string encountered | — | Skip the event. Do not error. |
| Unknown field within known payload | — | Ignore the field. Do not error. |
| `schema_version` > reader's maximum | Yes | Reject the file with `IncompatibleSchemaVersion`. |

## Event Catalogue

### Tier 1: Required Display

Consumers MUST surface Tier 1 events in any user-visible session view. Omitting a
Tier 1 event produces an incomplete or misleading representation of session progress.

---

#### `workflow_initialized`

Marks the birth of a session. Written once at `koto init` time.

```json
{
  "type": "workflow_initialized",
  "payload": {
    "template_path": "/home/user/.koto/cache/compiled/abc123.json",
    "variables": {"ISSUE_NUMBER": "42"},
    "spawn_entry": null,
    "machine": "laptop"
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `template_path` | string | Yes | Path to the compiled template JSON in koto's cache directory. |
| `variables` | object | No | Variable bindings active at init time. String-to-string map holding every declared variable, with the value passed, its default, or the empty string. Absent when the template declares no variables. A declared variable without `rebind: true` keeps this value for the whole session. |
| `spawn_entry` | object | No | Present only for batch-spawned child sessions. Carries `template` (source path), `vars` (bindings), and `waits_on` (sorted dependency list). Absent for top-level sessions. |
| `machine` | string | No | The name of the machine that created the session: `KOTO_MACHINE_NAME` when it's set, non-empty and valid, else `machine.name` from the user-level config file, else the short hostname, coerced (see `machine.name` in `docs/guides/cli-usage.md`). Kept on this append-only event rather than the header, so a header rewrite can't drop it. Absent on sessions created before the field existed, which read as an unknown machine. A copy made by `koto session import` keeps the source's value here; its producing machine is the latest `session_imported` event's `machine_name`. |

---

#### `transitioned`

Records every automatic or evidence-driven state change. The primary workflow progress event.

```json
{
  "type": "transitioned",
  "payload": {
    "from": "review",
    "to": "complete",
    "condition_type": "gate",
    "skip_if_matched": null
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `from` | string or null | Yes | Source state name. `null` for the initial transition from no prior state. |
| `to` | string | Yes | Destination state name. |
| `condition_type` | string | Yes | Transition trigger: `"auto"`, `"gate"`, or `"skip_if"`. |
| `skip_if_matched` | object | No | Present when `condition_type` is `"skip_if"`. Carries the key-value pairs from the `skip_if` map that triggered the transition. |
| `context_assignments` | object | No | The taken edge's `context_assignments`, resolved when the transition fired: each context key mapped to the string value written. Absent when the edge declares none. |
| `vars_matched` | object | No | The value conditions that selected this transition: each variable name mapped to the value it matched, from the taken edge's `when` clause and, when `condition_type` is `"skip_if"`, from the `skip_if` map too. `{is_set: ...}` conditions aren't recorded. Absent on a transition that didn't route on a variable's value. |

A value route (`vars.MODE: auto` in a `when` clause) is how a template sends a
run down the path its variable chose, so `vars_matched` is the record a reader
groups runs by:

```json
{
  "type": "transitioned",
  "payload": {
    "from": "route",
    "to": "fast",
    "condition_type": "auto",
    "vars_matched": {"MODE": "auto"}
  }
}
```

The field is additive and optional; an older koto build ignores it and keeps
reading the log.

The event is the durable record of an assignment: the values ride the same
append as the transition, and the context store is written from them right
after. If that write doesn't land, a read answers the value from the log
without storing it, and the session's next tick repairs the store from the
log. A later `context_added` or `context_removed` for the same key supersedes
an assignment, so a consumer reconstructing context folds all three in `seq`
order, last write wins.

---

#### `directed_transition`

Records an explicit state override issued via `koto next --to <state>`.

```json
{
  "type": "directed_transition",
  "payload": {
    "from": "implement",
    "to": "review",
    "rationale": "skipping gate: CI is known-broken"
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `from` | string | Yes | Source state name. Always non-null (unlike `transitioned.from`). |
| `to` | string | Yes | Destination state name. |
| `rationale` | string | No | Human-readable reason. Absent when `--rationale` was not provided. |

---

#### `rewound`

Records a rollback to a prior state via `koto rewind`.

```json
{
  "type": "rewound",
  "payload": {
    "from": "review",
    "to": "implement",
    "rationale": "reviewer found a bug"
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `from` | string | Yes | State being rewound from. |
| `to` | string | Yes | State being rewound to. |
| `rationale` | string | No | Human-readable reason. Absent when not provided. |

---

#### `evidence_submitted`

Records what an agent submitted for a state.

```json
{
  "type": "evidence_submitted",
  "payload": {
    "state": "implement",
    "fields": {"pr_url": "https://github.com/..."},
    "submitter_cwd": "/home/user/project"
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `state` | string | Yes | State the evidence was submitted for. |
| `fields` | object | Yes | Agent-provided key-value evidence. Values are arbitrary JSON. |
| `submitter_cwd` | string | No | Working directory of the submitting process. Used internally by the batch scheduler. Consumers MAY ignore this field. |
| `source` | string | No | Who produced the evidence when it wasn't the agent. `"decider"` marks an answer koto applied from an opted-in decider; absent means the agent submitted it. Only koto sets it: a `source` key in `--with-data` lands in `fields`. Consumers MUST tolerate values they don't recognize. |
| `exported_fields` | object | No | The submission's enum and boolean fields as telemetry may carry them, keyed by field name: an enum value the state's `accepts` declares (its digest when it isn't name-shaped), `other` for one it doesn't, and `true` or `false` for a boolean. String, number and task-list fields have no entry. Written by `koto next --with-data` when there is at least one entry; the run journal relays each entry as an `evidence_field` record. |

---

#### `workflow_cancelled`

Records explicit workflow cancellation.

```json
{
  "type": "workflow_cancelled",
  "payload": {
    "state": "implement",
    "reason": "agent interrupted by user"
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `state` | string | Yes | State the workflow was in when cancelled. |
| `reason` | string | Yes | Human-readable cancellation reason. |
| `replaced_by` | string | No | The run that replaced this one, on the cancel an older koto wrote when it closed a run in favour of a fresh one. Absent on every other cancel. |
| `replaced_by_session_id` | string | No | The replacing run's `session_id`, as its header records it. Present only beside `replaced_by`. |

That close wrote this cancel in the same append as a `session_superseded` fence
marked `replaced` (see [`session_superseded`](#session_superseded)), and its
`reason` reads `replaced by <new>`. A run already standing cancelled, or one that
finished in a terminal state, gets the fence without a second cancel.

---

#### `gate_override_recorded`

Records when an agent bypassed a failing gate via `koto overrides record`.

```json
{
  "type": "gate_override_recorded",
  "payload": {
    "state": "implement",
    "gate": "ci-passes",
    "rationale": "CI infrastructure failure, not code failure",
    "override_applied": {"exit_code": 0, "error": null},
    "actual_output": {"exit_code": 1, "error": "timeout"},
    "timestamp": "2026-05-07T10:01:00.000Z"
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `state` | string | Yes | State containing the overridden gate. |
| `gate` | string | Yes | Gate identifier string. |
| `rationale` | string | Yes | Human-readable reason for the override. |
| `override_applied` | object | Yes | The value substituted as if the gate had produced it. Schema is gate-type-specific. |
| `actual_output` | object | Yes | The gate's actual output at override time. Schema is gate-type-specific. For a `decider-check` gate it lists the criteria that failed under `failed`, those that got no verdict under `unanswered`, and those waiting on the agent's answer under `awaiting`. |
| `timestamp` | string | Yes | RFC 3339 UTC timestamp. Matches the outer envelope `timestamp`. |

---

#### `batch_finalized`

Emitted once per completed batch: the first time a batching state's
`children-complete` gate reports `all_complete: true` for the batch it holds,
on the tick that completes it, whether that tick stays in the state, advances
out of it, or leaves it with `koto next --to`. `state` names the batching state,
not the state the tick stopped in. A log can hold several: one per batching
state that ran a batch, and another whenever a batch completes again after a
retry of one of its children or a rewind, or with different per-child outcomes
(or failed children's `reason_source`) than its last record.
The most recent `batch_finalized` event drives `koto status` batch display after
children are auto-cleaned, and its `view` is what the `batch_final_view`
context key holds.

**Note**: The `superseded_by` field is always absent in raw JSONL. It is populated
only by rendering code that annotates the event log after the fact. Consumers MUST NOT
expect this field in raw log files.

```json
{
  "type": "batch_finalized",
  "payload": {
    "state": "materialize_children",
    "view": {"all_complete": true, "total": 5, "success": 4, "failed": 1, "skipped": 0, "children": [...]},
    "timestamp": "2026-05-07T10:05:00.000Z"
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `state` | string | Yes | The `materialize_children` state the batch finalized from. |
| `view` | object | Yes | Frozen snapshot of the `children-complete` gate output at finalization time. |
| `timestamp` | string | Yes | RFC 3339 UTC timestamp. Matches the outer envelope `timestamp`. |

`view` holds the gate's aggregate counts and booleans (`total`, `completed`,
`pending`, `success`, `failed`, `skipped`, `blocked`, `spawn_failed`,
`all_complete`, `all_success`, `any_failed`, `any_skipped`,
`any_spawn_failed`, `needs_attention`) and a `children` array with one entry
per task. Each entry has `name`, `state`, `complete` and `outcome`, plus the
fields its outcome adds:

| Field | Present when | Description |
|-------|--------------|-------------|
| `reason` | `outcome: "failure"` | Why the child failed: the `failure_reason` context key the child wrote during its current run, or its failure state's name when it wrote none; `cancelled` for a child ended with `koto cancel`. Folded onto one line and cut to at most 500 characters. The same field `koto status` shows for a failed task. |
| `failure_mode` | `outcome: "failure"`, unless the child was cancelled | The name of the failure state the child ended in. |
| `reason_source` | failed, skipped or spawn-failed | Where the reason came from: `failure_reason`, `state_name`, `cancelled`, `skipped` or `not_spawned`. |
| `skipped_because` | `outcome: "skipped"` | The closest failed or skipped upstream task. |
| `skipped_because_chain` | `outcome: "skipped"` | Every failed ancestor, closest first. |
| `blocked_by` | `outcome: "blocked"` | The `waits_on` entries not yet terminal. |
| `result` | the child's result is in | The child's `status`, `summary` and optional `payload`. |

A view written by a koto older than `reason` has `failure_mode` and no
`reason`. The raw log keeps it that way, but the terminal response's
`batch_final_view` and `koto status` add `reason` from `failure_mode`, the
state name, when they read it. The `batch_final_view` context key is the view as it was
written, so a key written by an older koto still lacks `reason`.

A child's `reason` is fixed when the child reaches its failure state: koto
resolves the `failure_reason` then, records it with the child's result (see
`child_completed`), and every surface reads that record. A `failure_reason`
the child writes afterwards changes none of them.

---

### Tier 2: Optional Display

Consumers MAY surface Tier 2 events for enriched audit trails, detailed execution
history, and debugging views. A minimal viable consumer may omit them without
producing a misleading session view.

---

#### `integration_invoked`

Records when a named integration (external system call) ran during a state.

```json
{
  "type": "integration_invoked",
  "payload": {
    "state": "implement",
    "integration": "github",
    "output": {"pr_number": 42}
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `state` | string | Yes | State during which the integration ran. |
| `integration` | string | Yes | Integration name identifier. |
| `output` | any | Yes | Integration-specific output. Schema varies by integration. |

---

#### `context_added`

Emitted after a context artifact is stored: by `koto context add`, and by
koto itself when it writes a key of its own (the batch final view, the
published `/workflows` location) or pulls a newer copy of a key from cloud
storage. All `context_added` events with `seq < transition.seq` were available
before that transition.

```json
{
  "type": "context_added",
  "payload": {
    "key": "research/r1/lead-foo.md",
    "hash": "a3f5b2c1...",
    "size": 4096,
    "writer": "agent"
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `key` | string | Yes | Context key (e.g., `scope.md`, `research/r1/lead-foo.md`). |
| `hash` | string | Yes | SHA-256 hex digest of the artifact content. 64 hex characters. |
| `size` | integer | Yes | Byte length of the artifact content. |
| `writer` | string | No | Who wrote the key. An open vocabulary: consumers MUST tolerate values they don't recognize. Absent on events written before writers were recorded; treat absence as an unknown writer. |

The `writer` values koto writes on `context_added`:

| Value | Written by |
|-------|------------|
| `agent` | `koto context add`. |
| `koto` | koto's own keys: the batch final view (`batch_final_view`) and the published `/workflows` location. |
| `sync` | A cloud pull that brought down a newer copy of the key. |

A transition's `context_assignments` don't produce a `context_added`: the
`transitioned` event records them, and a reader treats that event's writer as
`transition` (see [Joining a read to its write](#joining-a-read-to-its-write)).
The key's stored metadata records `transition` for those writes, so the
vocabulary a consumer can meet across koto's surfaces is `agent`,
`transition`, `koto` and `sync`.

---

#### `context_removed`

Emitted by `koto context remove` after a context key is removed. A key with a
`context_added` event and no later `context_removed` is still present; the pair
is what lets a reader of the feed alone tell the two apart.

Emitted on the idempotent no-op too — removing a key that was never written
still appends one. The event records that the removal was requested and
completed, which is what a reader is reconstructing; suppressing it would make
the feed's silence ambiguous between "not asked for" and "asked for, nothing to
do".

```json
{
  "type": "context_removed",
  "payload": {
    "key": "research/r1/lead-foo.md",
    "writer": "agent"
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `key` | string | Yes | Context key that was removed. |
| `writer` | string | No | Who removed the key: `agent` for `koto context remove`, the only command that emits this event today. The same open vocabulary as `context_added.writer`. Absent on events written before writers were recorded. |

No `hash` or `size`: there is no content left to describe, and carrying the
departed artifact's digest would invite a reader to treat the feed as a way to
recover it.

---

#### `context_cleared`

Records one clearing of a state's `clear_on_entry` keys: koto removed them
from the context store because the workflow entered the state again. One event
per entry, however many keys it names and however many ticks follow; never one
per key. koto decides what to clear from the log alone and reads no key to
decide, so a clearing brings no `context_read` with it.

```json
{
  "type": "context_cleared",
  "payload": {
    "state": "implementation",
    "keys": ["review_results.json", "summary.md"],
    "entry_seq": 41
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `state` | string | Yes | The state whose entry was cleared. |
| `keys` | array of strings | Yes | The keys removed, in the order the template declares them. Names only, never values, hashes or sizes. A declared key written after the entry (by a `context_added` whose writer isn't `sync`) is kept and isn't listed. |
| `entry_seq` | integer | Yes | The `seq` of the entry event this clearing belongs to: the `transitioned`, `directed_transition` or `rewound` event into `state`. |

Which entries clear: every entry into a declaring state except the session's
first (`koto init`'s `transitioned` with no `from`), self-transitions included.
A gate override is not an entry and clears nothing. `entry_seq` therefore marks
an epoch, not a visit: a visit (the `visit_attempt` window) opens only on an
arrival from a different state or a rewind, so one visit can hold several
clearings. The visit a clearing belongs to is the one opened by the latest
arrival-from-elsewhere or `rewound` event at or before `entry_seq`; when the
event at `entry_seq` is itself such an arrival, the clearing opens that visit,
and when it's a self-transition, `visit_attempt` keeps counting across it.

A store removal that fails records no event; the next tick clears again. A
key's removal is also a supersession for any reader that rebuilds the store
from the log: a `context_cleared` naming a key supersedes an earlier write of
it exactly as a `context_removed` does. koto never clears a key a transition
assigns, so an older koto, which skips this event, has nothing to restore.

---

#### `log_tail_cut`

Records that a piece of the log is missing here. A writer that is stopped in
the middle of an event, or runs out of room, can leave part of a line at the
log's end. The next command that writes the log cuts that part off and puts
this event in its place, in the same step: the log never looks whole without
saying so.

```json
{
  "type": "log_tail_cut",
  "payload": {
    "bytes": 60,
    "after_seq": 41
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `bytes` | integer | Yes | How many bytes were cut off. |
| `after_seq` | integer | Yes | The `seq` of the last whole event before them, `0` when there is none. This event has the next one. |

What the piece held isn't recorded, and koto keeps no copy of it. Only an
unfinished last line is cut. A line that ends in a newline stays, readable or
not, and so does a whole event that lacks only its newline. A command that
takes back its own failed write leaves no event: its error says that nothing
was added. The event is about this copy of the log, not about a step of the
session, so it doesn't change where the session runs. A reader that doesn't
know the type skips it, like any Tier 2 event.

---

#### `log_tail_seen`

Records that a `koto next` on this session showed the missing piece a
`log_tail_cut` event stands for: its answer carried `tail_cut`, or what it
printed in the answer's place when its push failed did. Until this
event names it, the mark keeps the session's path needed.

```json
{
  "type": "log_tail_seen",
  "payload": {
    "cut_seq": 42
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `cut_seq` | integer | Yes | The `seq` of the `log_tail_cut` event that was shown. |

No other command writes it: not one that adds to the log, and not a parent's
`koto next`. A `koto next` that cuts a line in its own middle leaves the mark
for the next one. Like the mark, the event is no step of the session.

---

#### `context_read`

Records one read of a context key. It never carries the key's content or
size; a present key's `hash` is what joins the read to the write that
produced it.

The log holds the reads koto makes itself: a gate's, a result map's and a
decider's. A `koto context get` or `exists` made by another agent session is in
that session's anchor. Every other one, a gate script's included, is in the
host-local read spool beside the session (see the table below). When a visit
ends, the run journal's `context_reads` records fold them in and koto takes
them out of the spool, and it sums them there when the file passes 8 MB.
`koto::session::read_spool::read` returns only the single reads the file still
holds, so it isn't a count of a visit's reads. The exception is a read the
session's own tick makes when the log's last entry is more than two minutes
old, or when the session is kept in a bucket and the script's settings name no
bucket or another one: it is logged in the session, as a `reader: "cli"` event,
and not spooled.
So these events say that a script was still reading, not how often. koto 0.61
and earlier logged every read a gate script made of its session; the event
means what it always did. No field or event type changed, so `schema_version` stays 1 under
the [rules below](#forward-compatibility-rules).

This is the highest-volume event this feature adds, one per logged read. A consumer
that doesn't need context lineage can skip it like any Tier 2 event, and
nothing else in the feed depends on it.

```json
{
  "type": "context_read",
  "payload": {
    "key": "note",
    "reader": "gate",
    "state": "check",
    "present": true,
    "hash": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
    "access": "presence",
    "gate": "has_note"
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `key` | string | Yes | The key read. |
| `reader` | string | Yes | Who read it. An open vocabulary; koto writes the values below. Consumers MUST tolerate values they don't recognize. |
| `state` | string | Yes | The workflow's current state at the time of the read. |
| `present` | boolean | Yes | Whether the key existed. |
| `hash` | string | No | Lowercase hex SHA-256 of the key's content, 64 characters. Present exactly when `present` is `true`. |
| `access` | string | No | `content` for a read that fetched the content, `presence` for one that only asked whether the key exists. An open vocabulary. koto writes it on every read it logs; absence (possible only on events koto didn't write) means `content`. |
| `gate` | string | No | The gate's name, when `reader` is `gate`. Absent otherwise. |
| `session` | string | No | The session read, on a read recorded in the reader's anchor rather than in the session it read (see [Reads from another agent session](#reads-from-another-agent-session)). Absent on a read logged in the session it read; `state` then names that session's state at the read. |

| `reader` | Reads it covers |
|----------|-----------------|
| `gate` | A context-exists gate (`access: "presence"`) or a context-matches gate (`access: "content"`), on an evaluation that `gate_evaluated` records. |
| `cli` | `koto context get` (`content`) and `koto context exists` (`presence`). A gate script that calls `koto context get` itself is a `cli` read, not a `gate` one. koto writes these to the read spool or to the reader's anchor, and to the log of the session read only as the table below says. |
| `result` | A terminal state's result map reading `${context.<key>}`, including the `failure_reason` read. |
| `decider` | A decider's context input. |

A gate's reads are appended immediately before that evaluation's
`gate_evaluated`. A polling re-evaluation that koto doesn't record logs no
read, and neither do koto's internal bookkeeping reads. A key that fails the
key grammar logs nothing, since it isn't a key. A presence read of a key that
exists but has neither stored metadata nor readable content has no hash to
record, so it logs nothing rather than a `present: true` event without `hash`.

A read that can't be appended (a full disk, an unwritable log) produces a
warning on stderr and never fails the command that performed it, so the feed
can hold fewer reads than koto performed.

##### Reads from another agent session

`koto context get` and `koto context exists` decide where their read goes
by the reader's anchor, the session `KOTO_ANCHOR` names in the command's
environment:

| Reader's anchor | Where the `context_read` goes |
|---|---|
| Any, when the command runs inside the read session's own tick (a gate script or default action reading its own session) | No log: the reading host's read spool, as the last row. A script may read every key many times over, and the session's log doesn't grow with it. When the log's last entry is more than two minutes old (or lies in the future), the read goes into the log instead, so a script that only reads keeps its session active. So does every read of a script whose settings name no bucket, or another one, while its session is kept in a bucket; the spool doesn't take those. |
| Names an existing anchor that is the session read, or that holds the session read (the session read carries `koto/links/held-by/<anchor>`) | No log: the reading host's read spool, as the last row. The read is the session's own agent session's, but it runs outside the session's tick, so the session read stays byte-identical. |
| Names an existing anchor otherwise | The reader's anchor, with `session` naming the session read. The session read stays byte-identical. |
| Unset, or names no anchor in the local store | No log: the reading host's read spool, `context-reads.jsonl` beside the read session's local copy. The session read stays byte-identical. |

The table holds under both backends, and only the session's own tick writes
into the session read. The last row closes the cross-session writer koto#412 tracked, where a
read from a shell with no anchor appended to the session it read. A spooled
read is the same `context_read` payload, with no `session` field and no
`seq`, on a line of its own with its `timestamp`; the spool isn't part of the
feed, and koto reads it back only for the run journal, taking the lines out
when a visit ends and summing them in place past 8 MB. The spool holds only the reads made on its own host. Under the cloud backend, a `context_read` some other
caller appends outside the session's own tick is spooled the same way;
`koto context get` and `exists` route their reads as the table says on
both backends. A gate, result-map or decider read always logs in the session it
belongs to, since it runs inside that session's own tick.

A read recorded in the reader's anchor counts as that anchor's activity
when koto judges whether the anchor is idle, and never as activity of the
session read or of any anchor holding it. A spooled read counts as no
session's activity. An append to the reader's anchor or to the spool that
fails warns on stderr and never fails the read.

The consumers handle these reads this way:

- The session read's own run-journal fold reads that session's log and its
  spool, merged by timestamp, so a spooled read shows up in the visit it
  fell in. A read in another agent session's anchor isn't in either: when
  the anchor commits it, the run journal writes one `context_reads` record
  attributed to the session `session` names, with `koto.context.read_by`
  naming the anchor (see `docs/reference/run-journal.md`).
- Read records carry context key names and value hashes, so they stay on
  the host, with one exception: the user's own koto cloud backend, which
  they enabled, syncs the anchor's log to their own bucket like any other
  session. Every other shipper keeps `context_read` events local. Spooled
  reads never leave the host under either backend: no backend uploads the
  spool.

---

#### `instructions_delivered`

Records that a `koto next` response printed a phase's directive, and whether
it also carried the phase's instructions (`details`). A phase's delivery window runs from the state-entry event by which the
workflow *arrived* at it — an entry recording a different source phase, an entry
recording no source at all, as `koto init`'s does, or any rewind — to the end of
the log. With no such entry anywhere in the log, every event is in scope. A delivery recorded inside that window is what
lets a later response for the same phase leave the instructions out.

The window is deliberately not the epoch that the gate-blocked classification
reads. An entry event recording the same phase as both source and target — a
self-transition, or a directed transition into the phase the workflow already
occupies — closes the epoch but does not open a delivery window, so an agent
going around a loop it is already in is not re-sent instructions it holds.

Both `koto next` response-construction paths append this event for every
response that prints a non-terminal directive, after the response has been
printed. The ordering is deliberate: a crash between printing and appending
re-delivers on the next tick, which is the benign direction. Only an event whose
`details_included` is `true`, or absent (as on every event written before the
field existed, when koto appended one only for a response that carried the
details), counts as a delivery of the instructions; one whose value is `false`
records a directive printed with its details left out. The run journal reads
any of them as "the directive was shown in this visit" (its
`koto.check.pre_directive`).

Nothing else in the feed can stand in for it. A non-advancing tick on a phase
that is only waiting for evidence appends nothing else, so two sessions
differing only in whether the instructions went out differ only here.

```json
{
  "type": "instructions_delivered",
  "payload": {
    "state": "implement",
    "details_included": true
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `state` | string | Yes | The phase whose directive the response printed. |
| `details_included` | boolean | No | Whether the response also carried the phase's `details`. Absent on events written before the field existed, which a reader treats as `true`. |

The phase is named rather than left implicit because a tick can advance through
several phases at once, and a reader has to be able to tell a record left by a
phase the workflow passed through from one belonging to the phase it now
occupies.

---

#### `default_action_executed`

Records when a state's automatic shell command ran.

```json
{
  "type": "default_action_executed",
  "payload": {
    "state": "lint",
    "command": "cargo clippy -- -D warnings",
    "exit_code": 0,
    "stdout": "    Finished dev profile",
    "stderr": "",
    "truncated": false,
    "attempt": 1,
    "visit_attempt": 1,
    "duration_ms": 8412
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `state` | string | Yes | State where the command ran. |
| `command` | string | Yes | Shell command string as configured in the template. |
| `exit_code` | integer | Yes | Process exit code. `-1` when no exit status was ever obtained — the child could not be spawned, the command timed out and its process group was killed, or waiting on it failed. |
| `stdout` | string | Yes | Standard output, up to the retention bound, with every credential koto knows replaced by `[REDACTED:<source>]`. May be large. |
| `stderr` | string | Yes | Standard error, up to the retention bound, with every credential koto knows replaced by `[REDACTED:<source>]`. May be large. |
| `truncated` | boolean | No | True when either stream emitted more than the runner retains (64KB per stream) and `stdout`/`stderr` hold only the leading bytes, or when a background run stopped waiting for a stream that a leftover process kept open, so the text holds what was read by then. One flag covers both streams. Absent on events written before the field existed; readers MUST treat absence as `false`. |
| `attempt` | integer | No | The state's session attempt number, at least 1. See [Check Findings and Attempts](#check-findings-and-attempts). |
| `visit_attempt` | integer | No | The state's attempt number in the current visit, at least 1. Present whenever `attempt` is. |
| `findings` | array of finding objects | No | The action's findings, whether it passed or failed, at most 50. Absent when there are none. |
| `findings_truncated` | boolean | No | `true` when the action produced more findings than `findings` holds. Absent means `false`. |
| `rule_counts` | object | No | On a failed action: per-rule attempt counts for the rules it reported at `error`, under the check name `__action__`. At most 50 keys. |
| `rule_counts_truncated` | boolean | No | `true` when the action reported more distinct rule ids at `error` than `rule_counts` holds. Absent means `false`. |
| `duration_ms` | integer | No | The command's wall-clock run time in milliseconds. For an action with `polling:`, it covers the whole polling loop. |
| `reason` | string | No | Why a judged check didn't pass: `rule_failed` (it printed an `error` finding of its own), `undecided` (exit 2 with none), `no_finding` (any other failure with none), `timed_out`, `spawn_failed` or `error`. Absent when it passed or is pending. Telemetry only; nothing routes on it. |
| `not_ready` | boolean | No | `true` when the check said its input wasn't ready to judge: it printed a line starting with `::koto-not-ready::`, or exited with a code its gate lists in `not_ready_exit_codes`. Telemetry only: the outcome, routing and fallback finding are unchanged. Absent means `false`. |
| `fallback_logged` | boolean | No | `true` when `findings` holds koto's fallback finding, which is then the one `error` finding whose `rule_id` is the check's name. Absent means `false`. |

The fields from `attempt` down are described in
[Check Findings and Attempts](#check-findings-and-attempts). They're absent on
events written before koto recorded them.

**When an action failed.** The event has no `outcome` field, and it doesn't
record the `failure_kind` the `koto next` response reports. An action failed
when either of these holds:

- `exit_code` isn't `0`: the command exited non-zero, or `exit_code` is `-1`
  because it timed out, couldn't be spawned, or couldn't be waited on.
- `exit_code` is `0` but the state declares `capture_stdout_as` and the output
  couldn't be delivered under that name (the response's `failure_kind` is
  `capture_failed`). No `variable_captured` follows such an event.

On an event carrying `attempt`, `rule_counts` is present exactly when the
action failed: a failed action always reports at least one finding at
`error`, its own or the one koto writes with `rule_id` `__action__`, and a
passing action never carries `rule_counts`. That makes `rule_counts` the one
field that tells a capture failure after exit 0 apart from a success. On an
older event without `attempt`, only `exit_code` is available, and a capture
failure can't be told apart from a success except by the missing
`variable_captured`.

The event is written whenever koto tried to run the command, including a
spawn that failed. An action refused before that — an absolute `working_dir`,
or one that resolves outside the execution anchor — leaves no
`default_action_executed` behind and isn't an attempt.
That refusal reaches the caller as an `__action__` blocking condition on the
`koto next` response, not as a feed event; see the failure-kind vocabulary in
`error-codes.md`.

`truncated` marks the loss in the log rather than only in the response, so a
consumer reading the feed after the fact can tell a command that printed exactly
this much from one whose output was cut.

A state whose action requires confirmation writes this event on the tick that
stops for confirmation, not on the tick that confirms: the confirming tick
arrives with evidence, which skips the action rather than re-running it. One
command, one event.

A failed append of this event doesn't fail the command: koto prints a warning
on stderr and the tick's outcome is unchanged. See
[An attempt the log can't show](#an-attempt-the-log-cant-show) for what that means
for attempt counts.

---

#### `decision_recorded`

Records a structured agent decision captured via `koto decisions record`.

```json
{
  "type": "decision_recorded",
  "payload": {
    "state": "design",
    "decision": {"choice": "option-a", "rationale": "..."}
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `state` | string | Yes | State in which the decision was recorded. |
| `decision` | any | Yes | Free-form JSON value. No schema enforced by koto. |

---

#### `gate_evaluated`

Records each gate check result. Multiple `gate_evaluated` events may appear for the
same gate in the same state (e.g., during a polling sequence).

```json
{
  "type": "gate_evaluated",
  "payload": {
    "state": "lint",
    "gate": "ruff",
    "output": {"exit_code": 1, "error": ""},
    "outcome": "failed",
    "timestamp": "2026-05-07T10:01:00.000Z",
    "attempt": 5,
    "visit_attempt": 3,
    "findings": [
      {"rule_id": "E501", "level": "error", "message": "line too long (104 > 88)",
       "path": "app/main.py", "line": 12, "column": 89,
       "rule_ref": "https://docs.example.org/rules/E501", "effect_landed": true,
       "message_source": "check"}
    ],
    "rule_counts": {"E501": {"visit": 2, "session": 4}},
    "duration_ms": 1830,
    "stdout": "::koto-finding::{\"rule_id\":\"E501\",...}\nFound 1 error.\n",
    "stderr": ""
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `state` | string | Yes | State containing the gate. |
| `gate` | string | Yes | Gate identifier. |
| `output` | object | Yes | Gate evaluator output. Schema is gate-type-specific. Unchanged by the fields below. |
| `outcome` | string | Yes | `"passed"`, `"failed"`, `"timed_out"`, `"error"` or `"pending"`. `timed_out` is a command gate that ran past its timeout, or a polling gate still pending when its window ran out; `error` is a gate that couldn't be evaluated, such as a command that couldn't be spawned or waited on, or a context gate whose key or pattern is unusable. `pending` is a polling gate whose command said the check hasn't settled: nothing was judged. Only a template that declares a polling gate writes it. |
| `timestamp` | string | Yes | RFC 3339 UTC timestamp. Matches the outer envelope `timestamp`. |
| `attempt` | integer | No | The state's session attempt number, at least 1. The same on every check event of one attempt; never resets. |
| `visit_attempt` | integer | No | The state's attempt number in the current visit, at least 1. Present whenever `attempt` is. |
| `findings` | array of finding objects | No | The gate's findings, whether it passed or failed, at most 50. Absent when there are none. |
| `findings_truncated` | boolean | No | `true` when the gate produced more findings than `findings` holds. Absent means `false`. |
| `rule_counts` | object | No | On a failed gate that reported at least one finding at `error`: per-rule attempt counts for this gate. At most 50 keys. |
| `rule_counts_truncated` | boolean | No | `true` when the gate reported more distinct rule ids at `error` than `rule_counts` holds. Absent means `false`. |
| `duration_ms` | integer | No | For a command gate: the command's wall-clock run time in milliseconds, over the same span the timeout covers. Absent for gates that run no command. |
| `stdout` | string | No | On a command gate whose `outcome` isn't `passed`: the leading 4,096 bytes of its redacted standard output. |
| `stderr` | string | No | The same for standard error. Present whenever `stdout` is. |
| `stdout_truncated` | boolean | No | `true` when `stdout` holds less than the command printed, whether koto's 64 KiB capture bound or the 4,096-byte log cut removed it. Absent means `false`. |
| `stderr_truncated` | boolean | No | The same for `stderr`. |
| `poll` | object | No | On a polling gate's evaluation: where the poll stood. See [Polling gates](#polling-gates). |
| `reason` | string | No | Why a judged check didn't pass: `rule_failed` (it printed an `error` finding of its own), `undecided` (exit 2 with none), `no_finding` (any other failure with none), `timed_out`, `spawn_failed` or `error`. Absent when it passed or is pending. Telemetry only; nothing routes on it. |
| `not_ready` | boolean | No | `true` when the check said its input wasn't ready to judge: it printed a line starting with `::koto-not-ready::`, or exited with a code its gate lists in `not_ready_exit_codes`. Telemetry only: the outcome, routing and fallback finding are unchanged. Absent means `false`. |
| `fallback_logged` | boolean | No | `true` when `findings` holds koto's fallback finding, which is then the one `error` finding whose `rule_id` is the check's name. Absent means `false`. |
| `rules_delivered` | array | No | On a command gate: one `{rule_id, extent, delivery}` object per line the check printed starting with `::koto-rule-delivered::` and holding exactly those keys, `extent` `summary` or `full` and `delivery` `printed` or `refused`, at most 50. `koto next` appends a `rule_delivered` event per entry once its response prints. Telemetry only. Absent when the check printed none. |

The fields from `attempt` down are described in
[Check Findings and Attempts](#check-findings-and-attempts). They're absent on
events written before koto recorded them. The gate's `context_read` events,
if it read a context key, come immediately before this event.

Command, context-exists and context-matches gates produce findings. Other
gate types, including `children-complete` and `request-leg`, log none, so a
failure of one of them carries no `findings` and no `rule_counts`.

**A `decider-check` gate** (docs/designs/current/DESIGN-koto-decider-checks.md,
docs/designs/current/DESIGN-decider-fallback.md) logs `output` as
`{"failed": [...], "unanswered": [...], "awaiting": [...], "agent_answered": [...], "error": ""}`,
each list holding criterion `rule_id`s in declaration order:

- `failed`: the veto criteria that block on a fail, the decider's verdict or
  the agent's answer.
- `unanswered`: the veto criteria that got no verdict, neither from the
  decider nor from an answer the agent recorded. An agent-answered criterion
  is never listed here.
- `awaiting`: the criteria, veto or shadow, handed to the agent this
  evaluation and still waiting on its answer.
- `agent_answered`: the criteria whose outcome this evaluation took from an
  answer the agent recorded (`decider_check_answered`).

`awaiting` and `agent_answered` are absent from logs written before the
fallback, and from an override value that leaves them out; a reader treats
an absent list as empty. The event never logs `stdout` or `stderr`, since
its output is the agent's own text. Its `outcome` is:

- `failed` when `failed` is non-empty. `findings` holds one `error` finding
  per failing criterion, with its `rule_id` and `rule_ref`: `message_source`
  `decider` for a decider verdict, `koto` for an agent's `fail` answer.
- `pending` otherwise, when `awaiting` is non-empty. The check judged
  nothing yet: like a polling gate's pending evaluation, it carries no
  attempt stamp and no `rule_counts`. `findings` holds one `warning` finding
  per waiting criterion, `message_source` `koto`, naming the reason and the
  command that records the agent's answer. The state doesn't advance.
- `passed` otherwise. A shadow check is never `failed`: a shadow fail, from
  the decider or the agent, is recorded and not acted on.

A criterion that got no verdict is never read as a pass: it waits on the
agent, its `decider_checked` keeps outcome `unanswered` with the reason and
`blocked: false`, and a `decider_fallback` event names it.

`output.error` is `""` unless the check couldn't grade anything.
`log_unreadable`: the session log couldn't be read, so nothing is asked or
recorded; the event is `pending`, every criterion is listed under
`awaiting` (and every veto criterion under `unanswered`), and one `warning`
finding named for the gate says so. The evaluator keeps a `missing_spec`
value (the event `passed`, the lists empty) for a gate with no
decider-check spec as a defence in depth, but loading a compiled template
refuses such a gate (`E-DECIDER-CHECK-SPEC`), so a session never reaches
it. Consumers MUST tolerate other values.

Logs from koto between the decider-check release and the fallback hold
decider checks that passed with a veto criterion under `output.unanswered`;
they keep that meaning. Logs from before that may hold an event with outcome
`error` (no criterion failed, a veto criterion got no verdict) and koto's
own finding, `rule_id` the gate's name, `message_source` `koto`, message
beginning `no verdict was read`. koto no longer writes either. No reader
handles them specially: such logs still parse, and still validate against
this contract, because they hold ordinary values of fields it already
declares.

Each consultation's `decider_checked` event, then each `decider_fallback`
event, comes immediately before this event.

A failed append of this event fails the command, as it always has.

---

#### `child_completed`

Written to the **parent** session's log when a child workflow reaches a terminal state,
whether or not the child is then cleaned up (a child in a failure state is always kept).
Consumers replaying historical logs (without live child state access) should use this
event to reconstruct batch outcomes.

```json
{
  "type": "child_completed",
  "payload": {
    "child_name": "parent-wf.task-1",
    "task_name": "task-1",
    "outcome": "success",
    "final_state": "done"
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `child_name` | string | Yes | Full composed session name (`{parent}.{task_name}`). |
| `task_name` | string | Yes | Short task name — the segment after the parent prefix dot. |
| `outcome` | string | Yes | Terminal outcome: `"success"`, `"failure"`, or `"skipped"`. |
| `final_state` | string | Yes | The child's terminal state name. |
| `result` | object | No | Copy of the child's result (`status`, `summary`, optional `payload`), so the parent's `children-complete` gate can read it after the child session is gone. |
| `failure_reason` | string | No | For a child that ended in a failure state, the `failure_reason` context key it wrote during its current run, folded onto one line and cut to at most 500 characters. The same value is recorded on the child's own log with its result. Absent when the child wrote none. The batch view reports it as the child's `reason`. |

---

#### `variable_captured`

Records that a state's `default_action` delivered its stdout under the name the
state declared in `capture_stdout_as`. This event is the durable record of a
captured value — the per-tick overlay the engine threads through an advance is
only the in-memory view of the same write.

```json
{
  "type": "variable_captured",
  "payload": {
    "key": "BRANCH",
    "value": "feature/anchoring"
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `key` | string | Yes | The name the state declared in `capture_stdout_as`. Later states reference it as `{{BRANCH}}` for a key of `BRANCH`. |
| `value` | string | Yes | The command's stdout, already trimmed and checked against the variable allowlist. A value that reached the log is one substitution can use. Empty only when the action sets `capture_allow_empty: true` and printed nothing but whitespace. |

Consumers fold these in event order: re-entering the producing state means the
later value wins. A rewind past that state leaves the value in place — the log is
never truncated — so a captured name outlives the state that produced it.

The event appears only on a successful delivery. A command that ran but whose
output could not be delivered (empty, over 4096 bytes, or holding a character
the allowlist forbids) appends no `variable_captured`; the tick stops instead,
and the reason reaches the caller on the response. With
`capture_allow_empty: true` an empty output is delivered: the event carries
the empty string and a directive that interpolates the name renders nothing
in its place.

A capture is delivered on a tick that stops for confirmation as well as on one
that advances, so this event does not imply the workflow moved. It has to work
that way: confirming re-enters the state with evidence, which skips the action,
so capturing only on the unconfirmed path would mean a confirmed action never
delivered its value at all. The consequence for a reader is that a confirmed
action leaves exactly one `variable_captured` and one `default_action_executed`
in the log — both on the tick that stopped for confirmation, neither on the tick
that confirmed.

---

#### `variables_rebound`

Records that an accepted attach to a live session re-applied the template's
`rebind: true` variables from the attaching invocation. Variables are otherwise
fixed by `workflow_initialized`; this event is the only way a declared variable
changes afterwards, and nothing but an accepted attach writes it.

```json
{
  "type": "variables_rebound",
  "payload": {
    "variables": {
      "MERGE": "true"
    },
    "previous": {
      "MERGE": "false"
    }
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `variables` | object | Yes | The variables this attach changed, each mapped to its new value. A `rebind: true` variable whose value didn't change is left out, and an attach that changes nothing appends no event. |
| `previous` | object | No | The value each changed variable held before this attach, keyed like `variables`. Together with `workflow_initialized.variables` it gives a variable's whole history: its value at init, then each change with its old and new value. Absent on logs written before the field existed. |

Consumers fold these in event order together with `workflow_initialized` and
`variable_captured`: the later of two rebinds wins, and the new value is what
the next tick substitutes and what `vars.*` conditions see. Every value has
already passed the variable's declared constraint and the allowlist.

The event is additive and doesn't change the state file's schema version. An
older koto build reads it as an unknown event and keeps reading the log, though
it won't apply the new values.

---

#### `execution_anchor_adopted`

Written once, on the first tick of a session whose header carries no
`execution_dir`, recording the directory that tick bound the session to. A
session normally records its anchor at `koto init` time and never produces this
event. It is written for the cases that leave the header field absent: a log
written before the field existed, a session created through `koto session start`,
and the corner where `koto init` could not read a working directory to record.

```json
{
  "type": "execution_anchor_adopted",
  "payload": {
    "anchor": "/home/user/src/koto"
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `anchor` | string | Yes | The canonical absolute directory the session is now bound to. Matches the `execution_dir` the same tick writes to the header. |

The event is appended before the header field is written, so a crash between the
two repeats a visible adoption on the next tick rather than leaving a silent one.
A consumer that sees two adoptions for one session is looking at that crash, not
at a directory change — a change has its own event.

---

#### `execution_dir_changed`

Written by `koto session update --execution-dir`, the command that changes a
session's execution directory after it is recorded. (Its deprecated alias,
`koto session rebind`, writes
[`execution_anchor_rebound`](#execution_anchor_rebound) instead.) A checkout that moved, or a
session whose directory was deleted, is pointed at the new directory by one
deliberate command, and this event is what keeps the change from being silent.
The session keeps its id, its name and its place in the store.

```json
{
  "type": "execution_dir_changed",
  "payload": {
    "from": "/home/user/src/koto",
    "to": "/home/user/work/koto"
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `from` | string | No | The directory the session ran in before the change. Absent when it recorded none. |
| `to` | string | Yes | The canonical absolute directory the session runs in now. Matches the `execution_dir` the same command writes to the header. |

Several of these can appear in one log. Setting the directory the session
already has writes nothing, so consecutive events always differ. The event is
appended before the header field is written, the same ordering
`execution_anchor_adopted` uses and for the same reason.

---

#### `execution_anchor_rebound`

Written by the deprecated `koto session rebind`, in this koto and in older ones,
for the same change `execution_dir_changed` records. Each change is logged as
one of the two, never both, so a reader that wants the session's current
directory takes the latest event of either type.

```json
{
  "type": "execution_anchor_rebound",
  "payload": {
    "from": "/home/user/src/koto",
    "to": "/home/user/work/koto"
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `from` | string | No | The directory the session was bound to before the rebind. Absent when it recorded none — a log written before anchoring existed, rebound before a tick had the chance to adopt one. |
| `to` | string | Yes | The canonical absolute directory the session is now bound to. Matches the `execution_dir` the same command writes to the header. |

Several of these can appear in one log: a checkout can move more than once, and
each move is its own event. A rebind to the directory the session is already
bound to writes nothing, so consecutive events always differ.

The event is appended before the header field is written, the same ordering
`execution_anchor_adopted` uses and for the same reason.

A log can also hold this event type with two more fields, `whole` and `epoch`,
written by an older koto that could move a session's whole binding to the agent
session taking it over. That move filled `from` from the session's anchor when it
recorded no directory, so a reader that knows only `from` and `to` still reads the
move as the anchor change it is:

```json
{
  "type": "execution_anchor_rebound",
  "payload": {
    "from": "/home/user/src/koto",
    "to": "/home/user/work/koto",
    "whole": true,
    "epoch": 2
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `from` | string | No | The directory the session was bound to before the rebind: its execution directory, or its anchor when it recorded none; absent only when it recorded neither. |
| `whole` | boolean | No | `true` on a whole-binding move. Absent on a plain rebind. |
| `epoch` | integer | No | The `origin.anchor_epoch` the move commits, which the header also records as `origin.whole_epoch`. Absent on a plain rebind, and on a whole-binding move of a session with no origin record, which has no epoch to raise. |

A whole-binding move's later parts followed in a fixed order, each logged before
it's made and each carrying the same `epoch`: `held_by_rebound`,
`publish_location_dropped` and `environment_rerecorded`. A part with nothing to
change logs nothing, and on a session with no origin record they carry `epoch: 0`.
Other events, such as the `context_added` and `context_removed` of the links
the move writes, can fall between them. A move stopped part way and run again
logs only the parts it hadn't logged, so each appears once per move. A crash
between this event and the header rewrite leaves the event alone in the log; the
re-run finishes the header from it without appending a second one.

---

#### `held_by_rebound`

Written by an older koto's whole-binding move, before it made the caller's anchor
(the one `KOTO_ANCHOR` named) the session's only held-by link. Current koto
writes none, but older logs can carry it.

```json
{
  "type": "held_by_rebound",
  "payload": {
    "epoch": 2,
    "added": "anchor-9a07",
    "removed": ["anchor-1f3c", "anchor-55e0"]
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `epoch` | integer | Yes | The epoch of the move this part belongs to, as on its `execution_anchor_rebound`. |
| `added` | string | No | The caller's anchor, when the session had no held-by link to it. Absent otherwise. |
| `removed` | array of strings | No | Every other anchor the session held a link to, sorted. The link keys are `koto/links/held-by/<anchor>`. |

---

#### `publish_location_dropped`

Written by an older koto's whole-binding move, before it dropped the session's
stored `/workflows` publish location, so the next commit published where the new
holder reads: `KOTO_WORKFLOWS_DIR` when set, otherwise the folder of the Claude Code
session driving the tick. Only written when a location was stored.

```json
{
  "type": "publish_location_dropped",
  "payload": {
    "epoch": 2,
    "was": "/home/user/.claude/projects/p/s/workflows",
    "explicit": true
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `epoch` | integer | Yes | The epoch of the move this part belongs to. |
| `was` | string | Yes | The location that was stored. |
| `explicit` | boolean | No | `true` when `koto workflows publish` set it, so the move removed its explicit mark too. |

---

#### `environment_rerecorded`

Written by an older koto's whole-binding move, before it replaced the session's
`command_environment` with the caller's, so the change to what every later
command runs with is in the log. Current koto writes none, but older logs can
carry it.

```json
{
  "type": "environment_rerecorded",
  "payload": {
    "epoch": 2,
    "environment": {
      "path": "/usr/bin:/bin",
      "home": "/home/user",
      "xdg_config_home": "/home/user/.config-two",
      "pass": ["TERM"]
    },
    "dropped": ["node_modules/.bin"],
    "changed": ["XDG_CONFIG_HOME"]
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `epoch` | integer | Yes | The epoch of the move this part belongs to. |
| `environment` | object | Yes | The new record, in the shape of the header's `command_environment`, and exactly what the header holds from this event on. The legacy flag is carried over from the old record. |
| `dropped` | array of strings | No | The `PATH` entries recording dropped (empty and relative ones). |
| `changed` | array of strings | No | The variables whose recorded value changed: `PATH`, `HOME`, `XDG_CONFIG_HOME`. Names only, never values. |

The payload holds no value of any variable except the three recorded ones, under
the same rules as `environment_adopted`. A log can hold more than one at the
same `epoch`, when the move was run again from a shell with different values.

---

#### `session_imported`

Written by `koto session import`, as the last event of the log it creates.
Every event before it is the source session's, copied verbatim from the
source's remote object; this one records where they came from.

```json
{
  "type": "session_imported",
  "payload": {
    "from_workspace": "/srv/ws-a",
    "from_session": "coord",
    "from_session_id": "source-session-id",
    "machine_id": "a1b2c3d4e5f6",
    "machine_name": "machine-b"
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `from_workspace` | string | Yes | The source workspace's path as the import resolved it: the canonical form of `--from` when that path exists on the importing host, the literal absolute path otherwise. Its hash is the remote prefix the session was read from. |
| `from_session` | string | Yes | The source session's name. |
| `from_session_id` | string | Yes | The source header's `session_id`. The imported header carries a new one. |
| `machine_id` | string | Yes | The importing machine's id, from koto's user config. |
| `machine_name` | string | No | The importing machine's name, chosen the way `workflow_initialized.machine` is. From this event on, the copy's producing machine (the `machine` the dashboard shows) is this name, not the source's. Absent on an import made by a release before the field existed; such a copy reads as having no recorded machine, even though its copied `workflow_initialized` names the source's. |

A log imported more than once carries one of these per import, oldest first.

The import also settles the copy's reserved `koto/` context keys, which the
log doesn't record: it leaves behind the source's observed marker
(`koto/anchor/observed`), close record (`koto/anchor-close`),
`koto/links/closes/*` links and `koto/imported-from`; drops any link whose
key or body is malformed, with a warning on stderr; keeps each
`koto/links/held-by/<anchor>` whose anchor resolves on the importing host to
an open, unmigrated anchor, rewrites the others to the importing command's
`KOTO_ANCHOR` with `"was"` naming the old anchor, or drops them when the
import runs with no anchor; and writes `koto/imported-from`
(`{"from_session", "from_session_id"}`, the same values this event carries).
It refuses an anchor's close session as a source. For an imported anchor,
this event is its last activity until its own agent session writes again,
and with its observed marker gone, the anchor closes once the idle period
has passed since it.

---

#### `session_superseded`

The fence another session puts in this session's log. It's written by
`koto init <succ> --continues <pred> --supersede`, which takes `<pred>`'s work
over and continues it. A log can also hold a fence marked `replaced`, written
when an older koto closed a run in favour of a fresh one that restarted its work.

```json
{
  "type": "session_superseded",
  "payload": {
    "by": "deploy-r2",
    "by_session_id": "9f2e5c1a",
    "actor": {"claude_session": "c-1", "host": "build-1", "user": "dev"},
    "at": "2026-11-27T10:00:04.512Z",
    "replaced": true
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `by` | string | Yes | The session that superseded or replaced this one. |
| `by_session_id` | string | Yes | That session's `session_id`, as its header records it. |
| `actor` | object | Yes | Who ran the command: `claude_session` (`CLAUDE_CODE_SESSION_ID`), `host` and `user` (`USER`, else `LOGNAME`), each absent when the environment didn't say. May be `{}`. |
| `at` | string | Yes | When the fence was written, RFC 3339 UTC. |
| `replaced` | boolean | No | `true` when `by` replaced this run rather than continuing it. Absent on a plain supersede fence, so such a fence reads as it always has. |

From this event on, koto refuses every write to the session except a
`context_read` record, with `session_superseded`, and its reads keep working.
State derivation ignores the event. A log holding more than one fence is read by
its first.

A fence marked `replaced` comes right after the close's `workflow_cancelled`
(carrying `replaced_by` and `replaced_by_session_id`), in the same append, unless
the run already stood cancelled or had finished. Events recording a second stop
of the run's background runner can follow it, when the close was made while a
tick was in flight; nothing else is appended after it. `koto status` on such a
run reports `replaced_by`, and reads a run that stands cancelled as terminal with
`status: "cancelled"`. A koto release older than the field reads the fence as a
plain supersede and still refuses writes past it.

---

#### `environment_adopted`

Written once, on the first tick of a session whose header carries no
`command_environment`: a session created by a koto that didn't record one. The
tick records the ticking process's `PATH` (normalized), `HOME` and
`XDG_CONFIG_HOME` and the default list of live names, writes them to the header,
and appends this event. A session created by a koto that records at creation
never produces it.

```json
{
  "type": "environment_adopted",
  "payload": {
    "environment": {
      "path": "/home/user/.cargo/bin:/home/user/.local/share/fnm/bin:/usr/bin:/bin",
      "path_absent": ["/home/user/.local/share/fnm/bin"],
      "home": "/home/user",
      "pass": ["USER", "LOGNAME", "LANG", "TMPDIR", "GH_TOKEN", "HTTPS_PROXY"]
    },
    "dropped": ["", "node_modules/.bin"]
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `environment` | object | Yes | The record adopted, in the same shape as the header's `command_environment`: `path`, `path_absent`, `home` and `xdg_config_home` (each absent when not recorded), `pass`, and `legacy` (never set by adoption, so always absent). Matches what the same tick writes to the header. |
| `dropped` | array of strings | No | The `PATH` entries normalization removed, in order. An empty entry appears as `""`. Absent when nothing was dropped. |

The payload holds no value of any variable except the three recorded ones, and a
value containing a credential's value was recorded unset before it got here. The
first response after adoption carries a one-time notice on `directive` naming the
recorded values and the dropped entries.

The event is appended before the header field is written, so a crash between the
two repeats the adoption on the next tick. Two of these in one log mean that
crash, not a second record; the last one is what the header holds.

---

#### `environment_refreshed`

Written by `koto session update NAME --refresh-environment`, run from the shell
whose values the session should record. The update records that shell's `PATH`
(normalized), `HOME` and `XDG_CONFIG_HOME` under the same rules as `koto init`,
keeps the record's `pass` list, appends this event and then writes the new
record to the header's `command_environment`. A refresh that would record what
the header already holds appends nothing. A session created with
`--legacy-environment` is refused, so it never has one.

```json
{
  "type": "environment_refreshed",
  "payload": {
    "changed": ["PATH"],
    "dropped": ["node_modules/.bin"]
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `changed` | array of strings | No | The recorded variables whose value changed, from `PATH`, `HOME` and `XDG_CONFIG_HOME`. Absent when none did (only which recorded directories exist changed). |
| `dropped` | array of strings | No | The entries of the shell's `PATH` that normalization removed, in order. An empty entry appears as `""`. Absent when nothing was dropped. |

The payload carries no value of any variable except the dropped `PATH` entries;
the new values are in the header. A log can hold several.

---

#### `decider_consulted`

Records one consultation of an opted-in decider: koto asked a typed decision
model to answer a state's declared fields instead of stopping for the agent's
evidence. It appears only for users with an API key whose settings let koto ask, only on
states whose template declares a `decider` block, and at most once per visit to
a state. A question whose `stability` the user's setting leaves to the agent
isn't in it, and a state with no other question gets no event. With
`classifier.stability` at `experimental`, `koto next` also asks the questions
that aren't `stable`, on trial, but no session store keeps what the classifier
said to them yet, so this koto writes an event only for `stable` questions.

```json
{
  "type": "decider_consulted",
  "payload": {
    "state": "review",
    "visit_seq": 4,
    "provider": "jev",
    "model": "jev-1.2.3",
    "input_sha256": "3b1f...e09a",
    "outcome": "applied",
    "latency_ms": 212,
    "directive_bytes": 318,
    "endpoint_origin": "default",
    "input_tokens": 240,
    "output_tokens": 4,
    "unread_usage_attempts": 0,
    "fields": {
      "verdict": {
        "declaration_hash": "9c2d...71f0",
        "modes": {"proceed": "auto", "exit": "never"},
        "probabilities": {"proceed": 0.95, "exit": 0.03, "unclear": 0.02},
        "winning": "proceed",
        "confidence": 0.95,
        "threshold": 0.9,
        "at_threshold": true,
        "outcome": "qualified",
        "stability": "stable"
      }
    }
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `state` | string | Yes | The state consulted. |
| `visit_seq` | integer | Yes | The `seq` of the event that began this visit to the state. A visit is consulted at most once. |
| `provider` | string | Yes | The provider name, such as `"jev"`. |
| `model` | string | Yes | The model build the provider reported, or `"unknown"`. A 2xx answer koto couldn't use still names its model when it named one, so an event that carries tokens says which model they were billed on. |
| `input_sha256` | string | No | SHA-256 of the assembled inputs. Absent when they couldn't be assembled. |
| `outcome` | string | Yes | `"applied"`, `"not_applied"`, `"input_unavailable"`, or `"error"`. |
| `error_class` | string | No | How the provider call failed, present only with `"error"`. Consumers MUST tolerate values they don't recognize. |
| `latency_ms` | integer | Yes | Wall time of the provider call. |
| `directive_bytes` | integer | Yes | Byte length of the directive and details the agent would have received for this state. |
| `endpoint_origin` | string | No | Where the endpoint came from: `"default"`, `"user"`, or `"env"`. |
| `fields` | object | Yes | Keyed by declared field. Each holds its `declaration_hash`, the effective `modes` (for a question that names a `stability`, they come from the level: `never` for an answer the template marks so, `auto` for a `stable` question's others), `probabilities` rounded to four places (absent when there was no usable answer), `winning`, `confidence`, `threshold`, `at_threshold`, a per-field `outcome`, and `stability` (`"stable"` or `"experimental"`) when the template names a level for the question. |
| `input_tokens` | integer | No | Input tokens the provider reported for a billed answer: any 2xx answer, including one koto couldn't use (`outcome` `"error"`). Only the answer's usage counts are read. Absent when no usage could be read, including for a non-2xx status or a transport failure, which aren't billed. Counted as `decider_checked` counts them. |
| `output_tokens` | integer | No | Output tokens, likewise. |
| `unread_usage_attempts` | integer | No | Billed answers whose usage couldn't be read (0 or 1, since the routing decider makes one attempt), the size of any remaining undercount. Written on every event; absent only on events from before it existed, which read as 0. |
| `reason` | string | No | With `"input_unavailable"`: why a declared input stopped the consultation, `"unset"` (its context key or variable isn't set), `"over_budget"` (it's longer than its `max_bytes`) or `"not_text"` (the context key holds bytes that aren't UTF-8 text). Absent on every other outcome, on events from before it existed, and when the request couldn't be built from the declaration, which a compiled template rules out. |
| `input_label` | string | No | With `reason`: the declared `label` of the input that stopped it, the first in declaration order. |
| `input_bytes` | integer | No | With `reason` `"over_budget"` or `"not_text"`: that input's size in bytes. |

The event carries no input content and no credentials: inputs appear only as
`input_sha256`, and the API key, the response body, and error text are never
recorded.

An `applied` outcome is always followed by an `evidence_submitted` with
`source: "decider"` carrying the answer, then a `transitioned` out of the
state. Any other outcome leaves the state waiting for the agent, exactly as it
would for a user who hadn't opted in.

koto also appends each consultation to `~/.koto/_decider_ledger.jsonl`, which
outlives the session log; see `docs/workspace-layout.md`.

---

#### `decider_checked`

Records one consultation of one criterion of a `decider-check` gate: koto
asked the decider whether an extracted slice of the agent's work
meets a closed criterion (docs/designs/current/DESIGN-koto-decider-checks.md). It
appears only for users with an API key whose settings let koto ask, only on
states whose template declares a decider check with a `stable` criterion, and
immediately before that gate's `gate_evaluated`. A
verdict reused from earlier in the same visit, for an unchanged slice,
appends none.

```json
{
  "type": "decider_checked",
  "payload": {
    "state": "review",
    "visit_seq": 2,
    "gate": "comments",
    "rule_id": "comment_reason",
    "rule_ref": "https://example.org/rules/comment_reason",
    "declaration_hash": "e0f8...0c2b",
    "mode": "veto",
    "threshold": 0.9,
    "outcome": "fail",
    "blocked": true,
    "provider": "jev",
    "model": "jev-1.13.0",
    "probabilities": {"pass": 0.02, "fail": 0.95, "unclear": 0.03},
    "input_sha256": "202c...db4d",
    "input_bytes": 34,
    "input_tokens": 100,
    "output_tokens": 3,
    "unread_usage_attempts": 0,
    "attempts": 1,
    "latency_ms": 250,
    "endpoint_origin": "default",
    "stability": "stable"
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `state` | string | Yes | The state evaluated. |
| `visit_seq` | integer | Yes | The persisted `seq` of the event that opened the visit: the latest arrival from a different state, or rewind, into `state`. A self-transition doesn't open a visit, so it keeps the value. |
| `gate` | string | Yes | The decider check's name. |
| `rule_id` | string | Yes | The criterion's id, as the template declares it. Opaque to koto; once a rule registry exists it must be that registry's id, so adjudications naming the rule can join. |
| `rule_ref` | string | Yes | The criterion's reference to its rule text. Opaque. |
| `declaration_hash` | string | Yes | SHA-256 over the criterion's `rule_id`, question, pass, fail and escape descriptions, and its check's command (before substitution), byte budget and label. Mode, threshold and `rule_ref` are left out. |
| `mode` | string | Yes | The effective mode, which the criterion's level decides: `veto` for a `stable` one and `shadow` for every other. A criterion that names no `stability` is `shadow`, whatever mode the template declares and whatever the user's old decider setting says, so a `veto` on one comes from an older koto. With `classifier.stability` at `experimental`, `koto next` asks the others too, but no session store keeps what the classifier said to them yet, so this koto writes an event only for `stable` criteria. |
| `threshold` | number | Yes | The criterion's threshold, from 0.5 to 1.0. The frontmatter types it `any`, since the vocabulary has no number type. |
| `outcome` | string | Yes | `pass`, `fail`, `escape`, `unanswered` or `not_graded`. Consumers MUST tolerate other values. |
| `reason` | string | No | With `unanswered` only: `provider_error`, `unreadable_response`, `over_budget`, `extraction_failed`, `cap_spent` or `busy`. |
| `blocked` | boolean | Yes | Whether this criterion blocked the state. Only a veto `fail` does; an `unanswered` outcome is always `false`. Logs from older koto may hold `true` on a veto `unanswered`. |
| `provider` | string | Yes | The provider name, such as `"jev"`. |
| `model` | string | Yes | The model build the provider reported, or `"unknown"` when no answer named one. A 2xx answer koto couldn't use counts as naming its model. |
| `probabilities` | object | No | `pass`, `fail` and `unclear`, each rounded to four places. Present when an answer was read. |
| `input_sha256` | string | No | SHA-256 of the labelled slice, hashed as the routing decider hashes its inputs. Present whenever the extraction produced output. |
| `input_bytes` | integer | No | Byte length of the redacted slice. Present with `input_sha256`. |
| `input_tokens` | integer | No | Input tokens the provider reported, summed over every attempt that got a 2xx answer, including one koto couldn't use, since it was billed. Only the answer's usage counts are read. A non-2xx status or a transport failure adds nothing. |
| `output_tokens` | integer | No | Output tokens, likewise. |
| `unread_usage_attempts` | integer | No | Attempts that got a 2xx answer whose usage couldn't be read, the size of any remaining undercount. Written on every event; absent only on events from before it existed, which read as 0. |
| `attempts` | integer | Yes | Provider attempts made: 0 when nothing was sent, 1, or 2 after one retry. |
| `latency_ms` | integer | Yes | Wall time of the attempts, summed. |
| `error_class` | string | No | How the last attempt failed, when it did: the routing decider's closed vocabulary (`timeout`, `connect`, `http_status`, `malformed`, `mismatched`). Consumers MUST tolerate values they don't recognize. |
| `endpoint_origin` | string | No | Which configuration layer supplied the endpoint: `"default"`, `"user"` or `"env"`. A label, never a URL, host, query string or credential. |
| `unit` | object | No | For a check in unit mode (`units: jsonl`), the unit graded, as its extraction printed it: `key`, and `document` and `section` when printed, each a name-shaped string. Absent for a check that grades one slice, and for a unit-mode check whose extraction failed or printed no unit. |
| `unit_labels` | object | No | Beside `unit`, the names the check declares for its units: `document` (its `unit_document`) and `section` (its `unit_section`), each present only when declared. Absent when the check declares neither. They are what the run journal exports in place of the printed values. |
| `stability` | string | No | The level the template names for the criterion, `"stable"` or `"experimental"`. Absent for a criterion that names none, which counts as experimental, and on events an older koto wrote. |

**Not graded and escape** are both "not checkable" and stay distinct: `not_graded` means
the slice was empty or only whitespace, so nothing was asked and nothing sent; `escape` means the
decider read the slice and answered that it can't be judged, or no value won
at its threshold. **`unanswered`** is a checker fault, never a judgment about
the agent's work: it never blocks as a fail, and it is never read as a pass; the criterion falls back to the agent (see `decider_fallback`).

The event carries no slice content and no credentials: the slice appears only
as `input_sha256` and `input_bytes`, and the API key, the response body and
error text are never recorded. koto also appends each consultation to
`~/.koto/_decider_ledger.jsonl` as a `checked` line with the same fields, and
an override of a blocking decider check as one `check_overridden` line per
failed criterion; see `docs/workspace-layout.md`.

#### `decider_fallback`

Records one criterion of a `decider-check` gate handed to the agent: it got
no verdict this evaluation, for any `reason` an `unanswered`
`decider_checked` can carry, and no answer the agent recorded applies to
it (docs/designs/current/DESIGN-decider-fallback.md). It appears after the
evaluation's `decider_checked` events and before the gate's
`gate_evaluated`, in criterion declaration order. Only a `stable` criterion is
handed over, so `mode` is `veto`; an event with `shadow` comes from an older
koto. An evaluation whose criterion takes a recorded agent answer appends
none for that criterion. A criterion still waiting is evaluated again on
every `koto next`, so each evaluation that hands it over again appends
another.

```json
{
  "type": "decider_fallback",
  "payload": {
    "state": "review",
    "visit_seq": 2,
    "gate": "comments",
    "rule_id": "comment_reason",
    "declaration_hash": "e0f8...0c2b",
    "mode": "veto",
    "reason": "over_budget",
    "input_sha256": "202c...db4d",
    "input_bytes": 4096,
    "stability": "stable"
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `state` | string | Yes | The state evaluated. |
| `visit_seq` | integer | Yes | As for `decider_checked`. |
| `gate` | string | Yes | The decider check's name. |
| `rule_id` | string | Yes | The criterion's id, as the template declares it. |
| `declaration_hash` | string | Yes | As for `decider_checked`. An answer binds to it. |
| `mode` | string | Yes | The criterion's effective mode, `veto` or `shadow`. |
| `reason` | string | Yes | Why no verdict: `provider_error`, `unreadable_response`, `over_budget`, `extraction_failed`, `cap_spent` or `busy`. Consumers MUST tolerate other values; every value is a fixed identifier, never a message, path or instruction text. |
| `input_sha256` | string | No | The slice's hash, as for `decider_checked`. Absent with `extraction_failed`, which has no slice. An answer binds to it. |
| `input_bytes` | integer | No | Byte length of the redacted slice as captured. Present with `input_sha256`. Capture stops at 64 KiB, so 65,536 means at least that many. |
| `unit` | object | No | For a check in unit mode, the unit handed back, as for `decider_checked`. An answer binds to it. |
| `unit_labels` | object | No | The check's declared unit labels, as for `decider_checked`. |
| `stability` | string | No | The level the template names for the criterion, as for `decider_checked`. |

#### `decider_check_answered`

Records the agent's answer to a criterion that fell back to it, appended by
`koto decider answer`. The answer binds to the slice and declaration of the
latest `decider_fallback` for that check and criterion in the visit, and
decides the criterion on a later evaluation of the same slice in the same
visit; the latest answer for a slice wins.

```json
{
  "type": "decider_check_answered",
  "payload": {
    "state": "review",
    "visit_seq": 2,
    "gate": "comments",
    "rule_id": "comment_reason",
    "declaration_hash": "e0f8...0c2b",
    "input_sha256": "202c...db4d",
    "answer": "fail",
    "fallback_seq": 7
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `state` | string | Yes | The state the answer was recorded in. |
| `visit_seq` | integer | Yes | The visit, as for `decider_checked`. |
| `gate` | string | Yes | The decider check's name. |
| `rule_id` | string | Yes | The criterion's id. |
| `declaration_hash` | string | Yes | Copied from the fallback answered. |
| `input_sha256` | string | No | Copied from the fallback answered; absent when it had none. |
| `answer` | string | Yes | `pass`, `fail` or `unclear` (the criterion's escape). |
| `fallback_seq` | integer | Yes | The `seq` of the `decider_fallback` event answered. |
| `unit` | object | No | Copied from the fallback answered, for a check in unit mode: the answer applies to that unit only. |
| `unit_labels` | object | No | Copied from the fallback answered. |

Neither event carries the slice, a question, a description, or anything the
agent wrote beyond its one-word answer. An agent answer is never a decider
verdict: it appends no `decider_checked` and no ledger line.

#### `rule_delivered`

Records that a `koto next` response handed back a failed criterion's rule:
one event per entry in a blocking condition's `rules` list, appended after the
response has printed. A crash between the two loses the record, never the
delivery. A criterion that declares neither a `summary` nor a `rule_text`, and
a shadow criterion, deliver nothing.

```json
{
  "type": "rule_delivered",
  "payload": {
    "state": "review",
    "gate": "ac_binary",
    "rule_id": "ac_binary",
    "level": "summary",
    "unit_count": 2
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `state` | string | Yes | The state whose check failed, or whose directive carried the rule. |
| `gate` | string | Yes | The decider check's name, the command gate's name, or a directive rule's declared `check`. |
| `rule_id` | string | Yes | The failed criterion's id, the id the check printed, or a directive rule's declared `rule_id`. |
| `level` | string | Yes | `summary` on the first failing evaluation of this check and rule in the visit, `full` on every later one; a criterion declaring only one text always gets that text's level. For a command check or a directive rule, the declared or printed extent. |
| `unit_count` | integer | No | How many units the rule was handed back for. Present only for a check in unit mode. |
| `via` | string | No | `check_output` when a command gate's check reported the delivery by printing a `::koto-rule-delivered::` line (see `gate_evaluated`'s `rules_delivered`); `directive` when the state's `directive_rules` declared it and its directive was printed. Absent on a decider check's delivery. |
| `delivery` | string | No | Beside `via`: `printed` when the check printed the rule's text, `refused` when it declined to release it. Always `printed` for `directive`. |

A command gate's reported delivery is appended the same way, one event per
entry of its `gate_evaluated`'s `rules_delivered`, after the response prints
and after any decider check's deliveries. Its `level` is the `extent` the
check printed, and it never carries `unit_count`.

A state that declares `directive_rules` records its rules the same way, as
telemetry: each time `koto next` prints that state's directive (on an advance
or a `--to` move), one event per entry whose `when_set` variable or capture
holds a non-empty value, with `via: directive`, `delivery: printed` and the entry's
`rule_id`, `check` (as `gate`) and `extent` (as `level`). They are appended
after the response prints and after any check's deliveries. An entry whose
value is empty records nothing, every print records again (a second tick that
re-prints the directive, a rewind back into the state), `koto status` records
nothing, and `unit_count` is never present.

The event never carries the rule's text: that lives in the compiled template
and the printed response only.

#### `store_exception_recorded`

Records that a write was applied to this host's copy without the bucket
confirming it, because the command ran with `--offline` or with
`--allow-store-mismatch`. It is appended in the same command as the write it
covers, and the write is owed to the bucket until a later command on the
session's own store pushes it. A reader can tell from it which transitions
the bucket never saw at the time they were made.

```json
{
  "type": "store_exception_recorded",
  "payload": {
    "kind": "store_mismatch",
    "recorded": {"kind": "cloud", "bucket": "team-sessions"},
    "resolved": {"kind": "local"}
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `kind` | string | Yes | `offline` when the command ran with `--offline`, `store_mismatch` when it ran with `--allow-store-mismatch` on a session whose header records another store. |
| `recorded` | object | Yes | The store the session's header records: `kind` (`local` or `cloud`) and, for a cloud store that names one, `bucket`. |
| `resolved` | object | Yes | The store the writing process resolved, in the same shape. Under `offline` it is the same as `recorded`. |

Neither store object carries an endpoint, a credential or a key prefix. A
reader that doesn't know the type skips it, like any Tier 2 event.

#### `finding_disputed`

Records that an agent or a person says a rule's finding at a gate is wrong,
appended by `koto disputes record`. A dispute is recorded, not obeyed:
nothing that decides a gate outcome, a route or the current state reads it,
and the next `koto next` responds as it would have without it. To move past
a gate, record an override instead.

```json
{
  "type": "finding_disputed",
  "payload": {
    "state": "implement",
    "gate": "lint",
    "rule_id": "W291",
    "reason": "the file is generated; trailing whitespace is upstream's",
    "source": "agent",
    "attempt": 2,
    "visit_attempt": 2
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `state` | string | Yes | The state whose evaluation of the gate is disputed: the current state, or an earlier one the command named. |
| `gate` | string | Yes | The gate's name, or `__action__` for a state's default action. The log holds at least one settled evaluation of it in that state (an outcome other than `pending`); the dispute is about the most recent. |
| `rule_id` | string | Yes | The disputed rule's id, 1 to 128 bytes. The evaluation needn't have logged a finding for it, since a logged finding list may have been cut. |
| `reason` | string | Yes | Why the finding is wrong, 1 to 1,000 bytes, after koto's known-credential redaction (the same pass captured output and findings get), so a credential value koto knows appears as a `[REDACTED:<source>]` marker. |
| `source` | string | Yes | Who disputed it: `agent` or `person`. Open on read. |
| `attempt` | integer | No | The disputed evaluation's `attempt`, copied from the most recent settled evaluation of the gate in `state`, so a reader can join the dispute to exactly that evaluation. Absent when that evaluation predates attempt numbers. |
| `visit_attempt` | integer | No | The disputed evaluation's `visit_attempt`, under the same rule. |

The [run journal](run-journal.md#check_disputed) relays each one as a
`check_disputed` record, with the gate as `koto.check.name` and the two
attempt numbers, without the reason. Additive: an older koto lands
the event in its unknown-event bucket and reads the rest of the log.

#### Review events

`koto review record` appends four events that record a document review as
telemetry: `review_round_started`, `review_verdict_recorded` (one per entry
of a `verdicts` batch), `review_decision_recorded` and `doc_check_recorded`
(one per entry of a `doc-checks` batch). Like a dispute, each is recorded,
not obeyed: nothing that decides a gate outcome, a route or the current state
reads them, and the next `koto next` responds as it would have without
them. The verb refuses a session at a terminal state or cancelled.

Every value is koto's own word for it by the time it is stored, so nothing
the caller wrote reaches the log unchecked:

| Field | Type | Events | Description |
|-------|------|--------|-------------|
| `doc_type` | string | all four | `brief`, `prd`, `design` or `plan`. Left out of the first three when `doc_format` is `vision`, `strategy` or `roadmap`. |
| `doc_format` | string | all but `doc_check_recorded`, when the call gave `--doc-format` | `brief`, `prd`, `design`, `plan`, `vision`, `strategy` or `roadmap`. Given with `--doc-type`, both must name the same document; `round-started` and `decision` need one of the two, and a `verdicts` entry may leave out `doc_type` under `--doc-format`. |
| `schema` | string | all four | The document's schema value, bucketed: `brief/v1`, `prd/v1`, `design/v1`, `plan/v1` or `plan/v2` as given (surrounding whitespace ignored), `absent` for no value or an empty one, `other` for anything else. |
| `round` | integer | all but `doc_check_recorded` | The round's number, at least 1. |
| `seat_count` | integer | `review_round_started` | How many seats the round spawned, at least 1. |
| `fallback` | boolean | `review_round_started` | Whether the round is a fallback round. |
| `seat` | string | `review_verdict_recorded` | The seat as given when the session's template declares it in `review_vocabulary.seats`, `other` otherwise, and always `other` when the template declares no vocabulary. |
| `section` | string | `review_verdict_recorded` | The section, under the same rule with `review_vocabulary.sections`. |
| `rule_id` | string | `review_verdict_recorded`, `doc_check_recorded` | The rule's id: 1 to 128 characters from `A-Z a-z 0-9 . _ : / @ -`, not starting with `/` or `~`. |
| `verdict` | string | `review_verdict_recorded` | `pass` or `fail`. |
| `decision` | string | `review_decision_recorded` | `rerun`, `fix_and_proceed`, `loop_back`, `proceed` or `stop`. |
| `outcome` | string | `doc_check_recorded` | `passed`, `failed` or `error`. |

```json
{
  "type": "review_verdict_recorded",
  "payload": {
    "doc_type": "prd",
    "schema": "prd/v1",
    "round": 1,
    "seat": "clarity",
    "rule_id": "rs-012",
    "section": "goals",
    "verdict": "fail"
  }
}
```

The [run journal](run-journal.md#review-records) relays each as one record:
`review_round`, `review_verdict`, `review_decision` and `doc_checked`.
Additive: an older koto lands the events in its unknown-event bucket and
reads the rest of the log.

Three more record a document while it is drafted, recorded the same way and
under the same checks: `doc_rule_checks_recorded` (a `rule-checks` call),
`doc_section_recorded` (a `section-written` call) and `doc_fix_recorded` (a
`fix` call). A `rule-checks` or `fix` call appends one event holding every
entry of its batch, so the journal's records of one call share its `seq`.
Each entry counts against the session's cap of 2,000 review entries, as
each event of the four above does.

| Field | Type | Events | Description |
|-------|------|--------|-------------|
| `state` | string | all three | The state the session was in when the call was made. |
| `doc_format` | string | all three | `brief`, `prd`, `design`, `plan`, `vision`, `strategy` or `roadmap`. |
| `moment` | string | `doc_rule_checks_recorded` | When the checks ran: `pre_jury`, `post_fix` or `post_create`. |
| `entries` | array | `doc_rule_checks_recorded`, `doc_fix_recorded` | One object per entry of the batch, at most 200. A rule check's is `{"rule_id", "outcome"}`, `outcome` one of `pass`, `fail`, `not_ready` or `error`; a fix's is `{"rule_id", "section", "check_rule"}`, `check_rule` a rule id or `none`. Rule ids are bound as `rule_id` above, and `section` as on `doc_section_recorded`. |
| `section` | string | `doc_section_recorded` | The section as given when the session's template declares it in `review_vocabulary.sections`, `other` otherwise, and always `other` when the template declares no vocabulary. |
| `write` | string | `doc_section_recorded` | `first` or `rewrite`. |
| `answers` | string | `doc_fix_recorded` | What the fix answers: `jury_fail` or `check_fail`. |
| `round` | integer | `doc_fix_recorded` | The jury round a `jury_fail` fix answers, 1 to 50, when the call gave `--round`. A `check_fail` fix takes no round. |

```json
{
  "type": "doc_fix_recorded",
  "payload": {
    "state": "draft",
    "doc_format": "design",
    "answers": "jury_fail",
    "round": 2,
    "entries": [
      {"rule_id": "rs-004", "section": "decisions", "check_rule": "doc-required-sections"},
      {"rule_id": "rs-009", "section": "other", "check_rule": "none"}
    ]
  }
}
```

The run journal relays `doc_rule_checked` and `doc_fix_applied` records,
one per entry, and one `doc_section_written` record per section event.

One more records a code review round (a pull request review panel) as an
event of its own, kept apart from the document review events so a reader of
those never counts a code review panel as a document jury:
`code_review_round_recorded`, appended by a `code-round` call with the round
and every seat in one event. It is recorded, not obeyed, refused on a
finished session and checked like the events above; an invalid seat refuses
the whole call. It counts one entry for the round and one per seat against
the session's cap of 2,000 review entries.

| Field | Type | Description |
|-------|------|-------------|
| `state` | string | The state the session was in when the call was made. |
| `round` | integer | The round's number, at least 1. |
| `head` | string | The reviewed head as koto's digest of the `--head` value: `sha256:` and 32 lowercase hex characters. The value given (a commit id, say) is never stored; the same value gives the same digest in every session. |
| `entries` | array | One object per seat, at least 1 and at most 200: `{"seat", "model", "verdict"}`. `seat` is kept as given when the session's template declares it in `review_vocabulary.seats` and is `other` otherwise; `model` is the model the seat ran on, kept as given when it has the name shape of `rule_id` above and `other` otherwise (a missing or empty model refuses the call); `verdict` is `pass` or `fail`. |

```json
{
  "type": "code_review_round_recorded",
  "payload": {
    "state": "review",
    "round": 1,
    "head": "sha256:9c1185a5c5e9fc54612808977ee8f548",
    "entries": [
      {"seat": "correctness", "model": "claude-opus-4-5", "verdict": "pass"},
      {"seat": "security", "model": "claude-opus-4-5", "verdict": "fail"},
      {"seat": "other", "model": "gpt-5.1", "verdict": "pass"}
    ]
  }
}
```

The [run journal](run-journal.md#code-review-records) relays one
`code_review_round` record and one `code_review_verdict` record per seat,
all under the event's `seq`. Additive: an older koto lands the event in its
unknown-event bucket and reads the rest of the log.

---

### Tier 3: Internal

Tier 3 events are intended for developer tooling and audit purposes. End-user
dashboards SHOULD NOT surface them in user-visible session views.

---

#### `scheduler_ran`

Per-tick audit record from the batch scheduler. Emitted only on non-trivial ticks
(at least one child spawned, reclassified, errored, or skipped). Pure no-op ticks
are suppressed to prevent log bloat.

```json
{
  "type": "scheduler_ran",
  "payload": {
    "state": "materialize_children",
    "tick_summary": {
      "spawned_count": 3,
      "errored_count": 0,
      "skipped_count": 0,
      "reclassified": false
    },
    "timestamp": "2026-05-07T10:01:00.000Z"
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `state` | string | Yes | State the scheduler ran against. |
| `tick_summary` | object | Yes | Per-tick outcome counts: `spawned_count` (integer), `errored_count` (integer), `skipped_count` (integer), `reclassified` (boolean). |
| `timestamp` | string | Yes | RFC 3339 UTC timestamp. Matches the outer envelope `timestamp`. |

---

#### `anchor_started`

Appended to an anchor (a session whose header has `kind: "anchor"`) by every
`koto session anchor open`, whether the call created the anchor or continued
it. A created anchor carries it among its initial events. It's a step, so its
line has `home_id` and `home_machine` when the koto home has an id; the open
makes none.

```json
{
  "type": "anchor_started",
  "payload": {
    "source": "clear",
    "harness_session": "5f0c2a9e-0d7b-4c1e-9a52-3b8d1e7f6a40",
    "opened": "successor",
    "process": "9c1f0e4b7a2d3c5e8f6a1b2c3d4e5f60",
    "workspace": "/home/user/src/koto",
    "predecessor": "anchor-1b7e4f3a-2c9d-4e8a-b6f1-0d3c5a7e9b21",
    "reason": "clear"
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `source` | string | Yes | What started the agent session: `startup`, `resume`, `compact`, `clear` or `other`. |
| `harness_session` | string | Yes | The harness session id the anchor was opened for. |
| `opened` | string | Yes | What the open did: `new`, `continued`, `reopened` (a removed anchor created again under its name) or `successor`. |
| `process` | string | No | A SHA-256 prefix (32 hex characters) of the agent process's token, `<host>:<pid>:<epoch-start>`. The token itself, with its host name and pid, is never stored. |
| `workspace` | string | No | The agent session's workspace directory. |
| `transcript` | string | No | A SHA-256 prefix of the harness's transcript path, never the path. |
| `predecessor` | string | No | For a successor, the anchor it succeeds. |
| `reason` | string | No | Why a successor was opened: `closed` (its predecessor read closed), `migrated`, `resume` (a resume under a new id, matched through a hint) or `clear`. |
| `dispatched_by` | string | No | The dispatcher the caller inherited, when it named a valid anchor name other than this anchor's own. Recorded on every call; the dispatched-by link itself is written only when the anchor is created. A malformed or self-naming value is never put here. |
| `dispatcher_prefix` | string | No | The bucket workspace prefix the dispatcher lives under (16 lowercase hex digits), recorded with `dispatched_by` when the open created the anchor: `--dispatcher-prefix`, else `KOTO_DISPATCHER_PREFIX`, else the anchor's own prefix under the cloud backend. A value of another shape is never put here. With `dispatched_by` it is the record a children pointer under the dispatcher is checked against. |
| `origin` | object | No | Where the anchor came from, on the event that created it (`opened` of `new`, `reopened` or `successor`); absent on a continue and on events written before koto recorded it. `state` is `dispatched` (with `dispatcher`, the name the starting environment gave), `none` (it gave none, or an empty value), or `unrecorded` (with `named` and `reason`). `named` is the value's first 64 characters when it holds only letters, digits, `.`, `_` and `-`, and otherwise `sha256:<prefix> (<n> bytes)`. `reason` is `malformed: not an anchor name` (over 256 bytes, or not a valid session name) or `self: names this anchor` (it names this anchor or its family's first anchor). `dispatched` is what the starting environment claimed, not an authenticated fact. `koto session origin` reports it, read together with the dispatched-by link and any `origin_unrecorded` event. |

```json
{"source": "startup", "harness_session": "h2", "opened": "new",
 "dispatched_by": "anchor-h1",
 "origin": {"state": "dispatched", "dispatcher": "anchor-h1"}}
```

---

#### `origin_unrecorded`

Appended to an anchor by the `koto session anchor open` that created it,
when the dispatched-by link its creating `anchor_started` called for couldn't
be written. At most one per anchor. The open still succeeds and prints
`origin=unrecorded`. The store's error is never recorded.
The event only explains a missing link: while the link is missing,
`koto session origin` reads the anchor as `unrecorded` with this event's
`named` and `reason`, and as `unrecorded` with `link not found` when this
event is missing too. The next open that continues the anchor, or
`koto session link`, writes the link without a further event, and from then
on the anchor reads `dispatched`.

```json
{
  "type": "origin_unrecorded",
  "payload": {
    "named": "anchor-h1",
    "reason": "link write failed: store error"
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `named` | string | Yes | The dispatcher the creating event named, as a preview. |
| `reason` | string | Yes | `link write failed: store error`. |

---

#### `anchor_activity`

Appended to the running agent session's anchor by a `koto init` or `koto
next` run with `KOTO_ANCHOR` naming it, at most once per tenth of the idle
period: the throttle reads the anchor's last event and keeps no other state.

```json
{
  "type": "anchor_activity",
  "payload": {
    "session": "issue_42",
    "command": "next"
  }
}
```

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `session` | string | Yes | The session the command opened or ticked. |
| `command` | string | Yes | `init` or `next`. |

### Anchors

An anchor is the session koto keeps for one agent session, named
`anchor-<harness session id>`, with successors `anchor-<id>-s2`, `-s3` and
so on. Its embedded one-state template never finishes. Its context holds
`koto/anchor/observed`, the observed marker
(`{"v":1,"key":"<reap key>","at":"<rfc3339>"}`), and dispatched-by links.
When the agent session is observed to end, `koto session anchor close`
writes a separate close session, `<anchor>-closed`, with `kind:
"anchor-close"` and a terminal initial state; its context holds
`koto/links/closes/<anchor>` and `koto/anchor-close`
(`{"v":1,"anchor","anchor_session_id","kind":"observed","key","at"}`). The
anchor itself is never written by a close. Anchors and close sessions are
left out of `koto workflows`, the dashboard and the native `/workflows`
file.

---

## Check Findings and Attempts

`gate_evaluated` and `default_action_executed` are the feed's check events.
Each one can carry the check's findings, the attempt it belongs to, per-rule
attempt counts and the check's run time, and a failed command gate's event
also carries the leading bytes of its output. `context_read` and the `writer`
fields on `context_added` and `context_removed` let a reader name the write a
read saw. This section defines what those fields mean and how to read them
together. The frontmatter declares each top-level field and its type; the
nested shapes are defined here.

All of these fields are optional and absent on events written before koto
recorded them. None of them identifies the host, the agent, or the agent's
session.

### Conventions

- **A failed check** is a `gate_evaluated` whose `outcome` is anything other
  than `passed`, or a `default_action_executed` that meets the test under
  "When an action failed" in [`default_action_executed`](#default_action_executed).
- **Present "on" a condition.** A field described as present on some
  condition is absent otherwise. An absent boolean means `false`. koto never
  writes `null` for these fields; a reader treats `null` as absent.
- **Byte bounds** are measured on the redacted UTF-8 text, before JSON
  escaping. 4 KiB is 4,096 bytes. A cut never splits a UTF-8 character or a
  redaction marker, so a cut string can be a few bytes shorter than its bound.
  JSON escaping (a control character becomes `\u0000`, for instance) can make
  the encoded field longer than the bound.
- **Redaction markers.** Every string in a finding, and every captured stream,
  has had each credential koto knows replaced by a marker of the form
  `[REDACTED:<source>]`. `<source>` names where the value came from: an
  environment variable name, or, when it contains a dot, a koto configuration
  setting. It is never the value.
- **Open vocabularies.** `reader`, `writer`, `access`, a finding's `level` and
  a finding's `message_source` are open: consumers MUST tolerate values they
  don't recognize. The frontmatter declares them as strings with no `enum`, so
  `koto template validate-feed` doesn't reject a later value.
- **Untrusted text.** Finding strings and captured streams come from the
  check's own output and can hold control characters or terminal escapes.
  Consumers render them as data.

### The finding object

Each entry of `findings` is an object:

| Field | Type | Required | Meaning | Bound |
|-------|------|----------|---------|-------|
| `rule_id` | string | Yes | What the finding violated. Opaque to koto. On a koto-written finding, the check's name (see below). | 128 bytes |
| `level` | string | Yes | Severity: `error`, `warning` or `info`. Open vocabulary. It never changes the check's outcome. | |
| `message` | string | Yes | The rule's own message, or the koto-written message. Can contain newlines when the check printed them. | 1,000 bytes |
| `effect_landed` | boolean | Yes | Whether the change attempted on this invocation was recorded. The check's own claim when it made one; otherwise `true` when this invocation recorded evidence for the state, or the state's `default_action` exited 0 and delivered its capture if it declares one, and `false` otherwise. | |
| `message_source` | string | Yes | Where `message` came from. Open vocabulary; values below. | |
| `path` | string | No | Where the problem is. | 512 bytes |
| `line` | integer | No | Line number, at least 1. Only with `path`. | |
| `column` | integer | No | Column number, at least 1. Only with `line`. | |
| `rule_ref` | string | No | Opaque pointer to the rule's full text, such as a URL. | 512 bytes |

| `message_source` | Meaning |
|------------------|---------|
| `check` | The check printed this finding. |
| `output` | koto wrote the finding, and its message is a line taken from the check's output. |
| `koto` | koto wrote the finding and its message, a sentence describing the outcome (such as `command exited with status 1`). |
| `decider` | A decider's `fail` verdict on a decider-check criterion produced the finding. Its `rule_id` and `rule_ref` are the criterion's. |

A check reports a finding by printing a line to standard output that starts
with `::koto-finding::` followed by one JSON object; see
[Reporting findings](../guides/default-action-authoring.md#reporting-findings).
Findings are recorded whether the check passed or failed, so a passing check's
warnings reach the log too.

**The koto-written finding.** A failed command gate, context-exists gate,
context-matches gate or `default_action` whose findings include no `error`
gets one more finding, written by koto: level `error`, no location, no
`rule_ref`, and `message_source` `output` or `koto`, never `check`. Its
`rule_id` is the gate's name, or `__action__` for a `default_action`. That
`rule_id` is a koto default, not an id from any rule registry: it names the
check, not a rule. A consumer telling it apart from a check that happened to
print its own gate name as a rule id reads `message_source`. Its message is
folded onto one line and cut to 500 characters, then held to the 1,000-byte
bound like any message.

**Order and the cap.** An event holds at most 50 findings. When a check's
findings fit, they're in the order the check printed them, with the
koto-written finding last. When they don't, koto keeps them by level: every
`error` first, then `warning`, then `info`, then any other level, each level
in the order printed, until 50 are kept, and sets `findings_truncated`. An
error is never dropped in favour of a warning. The koto-written finding is
only added when no printed finding is an error, so on an overflowing list it
comes first.

### `rule_counts`

`rule_counts` is an object keyed by rule id. Each value has this shape:

| Field | Type | Meaning |
|-------|------|---------|
| `visit` | integer | Attempts on this state in the current visit on which this same check failed and reported this rule at `error`, including this one. At least 1. |
| `session` | integer | The same, over the whole session. At least `visit`. |

```json
"rule_counts": {"E501": {"visit": 2, "session": 4}, "F401": {"visit": 1, "session": 1}}
```

It appears only on a failed check that reported at least one finding at
`error`. Its keys are the distinct rule ids the check reported at `error`,
taken from every finding the check produced rather than only the ones the
event lists, plus the koto-written finding's `rule_id` when there is one. So a
key can name a rule that isn't in `findings` when `findings_truncated` is
`true`; that's expected, not corruption. At most 50 keys, with
`rule_counts_truncated` set when there were more. koto writes the keys in the
order the check first reported them, but JSON object order carries no meaning
and readers MUST NOT depend on it.

A rule a check reports several times in one attempt counts once. Warnings and
info findings never raise a count, and neither do findings from a check that
passed. Counts are kept per state and per check: the same rule id reported by
two gates keeps two counts, and the same rule in two states counts separately.

### Reading attempts from the log

An attempt is one entry into a state that evaluates at least one check. Every
check event of that entry, the `default_action_executed` and each
`gate_evaluated`, carries the same `attempt` and `visit_attempt`. To read
attempts:

1. Skip check events without `attempt`. They predate the fields.
2. Group the rest by `(state, attempt)`. Each group is one attempt.
3. Read per-rule counts keyed by `(state, check, rule_id)`, where the check is
   the event's `gate`, or `__action__` for `default_action_executed`. An
   attempt's counts are its events' `rule_counts`, each under its own check.

`attempt` is one more than the highest `attempt` on any earlier check event
for the state, and never resets. `visit_attempt` goes back to 1 on the first
attempt after the workflow arrives from a different state or is rewound; a
self-transition, an evidence submission and an override keep it running.

Some cases that follow from the definition:

- A state left and re-entered in one `koto next` makes two attempts.
- A polling loop that re-evaluates its gates several times before they pass
  is one attempt.
- A state with no checks, a state whose gates are all overridden, and
  `koto next --to` record no attempt. An overridden gate appends no
  `gate_evaluated`.
- An action refused before koto tries to run it isn't an attempt.

### An attempt the log can't show

A `default_action_executed` append that fails doesn't fail the command; koto
warns on stderr and carries on. A failed action stops the state before its
gates run, so its event is the only check event of its attempt, and losing
that event loses the attempt. The next attempt then reuses its number and the
log shows no gap. A reader can't detect this, so attempt numbers and counts
read from the log can undercount a state's real attempts. A `gate_evaluated`
append that fails fails the command, so a lost gate event can't cause this.

### Joining a read to its write

A `context_read` with `present: true` names a key K and a hash H. The write
that produced what it read is the write of K with the highest `seq` below the
read's `seq` whose hash equals H. Writes of K are:

- a `context_added` with `key` K, whose hash is its `hash` field;
- a `transitioned` whose `context_assignments` holds K, whose hash is the
  lowercase hex SHA-256 of the assigned string's UTF-8 bytes.

The matched write's writer is its `writer` field for a `context_added`, or
`transition` for a `transitioned` assignment. A `context_added` without
`writer` was written before writers were recorded, and its writer is unknown.
When no write matches, the writer is unknown: the value came from a write the
log doesn't hold, such as one whose event failed to append.

A read with `present: false` has no write to join to.

This joins the reads the log holds. Most reads a session's own script makes with
`koto context get` or `exists` aren't among them: they are in the reading host's
[read spool](#reads-from-another-agent-session), with a `timestamp` and no
`seq`, so whoever joins reads to writes by their place in the log doesn't find
them. Join a spooled read by time and hash instead: the latest write of
K at or before the read's `timestamp` whose hash equals H. That is weaker
than an order by `seq`: when a write and a read carry the same millisecond,
or the host's clock was set back between them, the order isn't certain and
the join can name the wrong write or none. It also works only while the spool
holds the single read, until its visit ends or the file is summed. After that
the run journal has the counts and the first and last hash, not each read.

### Worst-case sizes

With the bounds above, the fields in this section add at most about 120 KiB to
one check event: 50 findings of about 2.2 KiB each, 8 KiB of gate output, and
50 `rule_counts` keys. A `default_action_executed` can already hold 128 KiB of
`stdout` and `stderr` on top of that. In a `koto next` response, one blocked
condition's `failure` adds at most about 350 KiB: 100 findings and 128 KiB of
captured output. Both figures are before JSON escaping, which can enlarge
strings holding control characters.

### Polling gates

A `command` gate that declares `poll:` can answer "not yet": its command exits
with the gate's pending code (75 unless the template sets another) while the
check it watches hasn't settled. Each tick runs the command at least once, may
re-run it within the template's `hold_secs`, and records one `gate_evaluated`
for the gate: the tick's last run. Its `poll` object:

| Field | Type | Meaning |
|-------|------|---------|
| `status` | string | `done`, `pending`, `failed` or `timed_out`. Open vocabulary. |
| `evaluations` | integer >= 1 | Command runs since the polling window opened, summed across ticks. On the evaluation that resolves the poll, the total cost of the wait. |
| `since` | string (RFC 3339) | The window start: the first run of this gate since the latest entry into the state. The same on every evaluation in one window; a new entry, self-transitions included, opens a new window. |
| `elapsed_secs` | integer >= 0 | Seconds from `since` to the end of the recorded run. |

- **Pending.** `outcome` is `pending` and `poll.status` is `pending`. The
  check judged nothing, so the event carries no `attempt`, no
  `visit_attempt`, no `rule_counts` (now or in any later version) and no
  koto-written fallback finding. Findings the command printed are logged, for
  the log only.
- **Resolved.** The evaluation where the poll settles takes the attempt: exit
  0 is `outcome: passed` with `poll.status: done`; the pending code at or past
  the window's end is `outcome: timed_out` with `poll.status: timed_out` and
  koto's finding `command still pending after N seconds`; anything else is a
  failed command gate as always, with `poll.status: failed`. A run killed by
  the gate's own per-run `timeout` keeps `outcome: timed_out` but has
  `poll.status: failed`: the command never answered.
- **Attempts across a wait.** A pending evaluation doesn't advance `attempt`
  or `visit_attempt`, so retries and fix loops see one attempt per CI result,
  not one per tick. Another gate of the same state that resolves on a pending
  tick keeps its stamp: a failed gate on that tick takes attempt N and the
  polling gate, when it resolves later, takes N+1.

The attributes a consumer can export from this section and
[`context_cleared`](#context_cleared): `gate_evaluated.outcome` value
`pending`; `gate_evaluated.poll.status`, `.evaluations`, `.since` and
`.elapsed_secs`; `context_cleared.state`, `.keys` and `.entry_seq`.

### Reserved and aligned names

- `escalation` is reserved on `gate_evaluated` and `default_action_executed`
  for a later feature that acts on attempt counts, such as a retry cap or an
  escalation step. It isn't defined and koto doesn't write it. Readers ignore
  it until this contract defines it.
- If a check is ever answered by a model rather than a command, its event
  will name the model with the `provider` and `model` fields
  `decider_consulted` already uses. koto writes neither field on a check event
  today.

## Dashboard `--once` Feed

`koto dashboard --once` prints one tab-separated line per session and exits (no TUI).
It is the scripting surface over the session feed. The dashboard derives the columns
of this machine's sessions at read time from the data already in this contract (the
event log, header, and computed current state); running the dashboard writes nothing.
On the cloud backend it also lists other machines' sessions from the bucket, reading
each one's `summary.json`, the small object every push publishes beside the session's
state file, and never its state file or context.

Each `--once` run reads the bucket's current state and keeps nothing between runs: one
top-level listing, one listing per workspace prefix, and one `summary.json` read per
session. The interactive dashboard keeps what it read in memory and reads a summary
again only when its listed ETag changed, rescans 55 seconds after each scan ends, and
lists at most 200 workspace prefixes per refresh; `docs/guides/cloud-sync-setup.md`
states the full cost.

### Columns

Lines are tab-separated. The first six columns are stable and positionally compatible
with earlier koto releases; columns 7 and 8, then 9 and 10, were appended additively.

| # | Column | Description |
|---|--------|-------------|
| 1 | `id` | Session name (the tree key). |
| 2 | `current_state` | Current state derived from the event log; empty when the run never advanced. |
| 3 | `elapsed` | Time since session creation (`created_at`), compact form (e.g. `2m5s`, `1h1m`). |
| 4 | `status` | Coarse bucket: `done`, `failed`, `blocked`, `running`, or `unknown`. |
| 5 | `intent` | Derived intent (last `IntentUpdated`, including the init default). |
| 6 | `template` | Template name from the header. |
| 7 | `idle` | **(appended)** Time since the last event (last activity), compact form. |
| 8 | `liveness` | **(appended)** Read-time liveness token (see vocabulary below). |
| 9 | `machine` | **(appended)** The machine that produced the session: the `machine_name` of its latest `session_imported` event when it was imported, else the `machine` on its `workflow_initialized` event (`KOTO_MACHINE_NAME`, else the user-level `machine.name`, else the short hostname). Empty when no machine is recorded, as for a session from before the machine stamp, or when the recorded name breaks the machine name rule. |
| 10 | `workspace` | **(appended)** The 16-hex workspace prefix the session's copy lives under in the bucket. Empty on the local backend. |

Every string a remote row takes from the bucket passes one sanitizer, in `--once` and
in the TUI. It replaces each C0 and C1 control character, DEL, U+2028, U+2029, the
bidirectional override and isolate characters (U+202A to U+202E, U+2066 to U+2069,
U+061C), the zero-width and directional marks (U+200B to U+200F, U+FEFF) and the tag
characters (U+E0000 to U+E007F) with a single space. That removes tab and newline, so
the tab-separated contract holds, and ESC, so no terminal escape reaches the screen;
other text, such as `café`, is unchanged. The `machine` value isn't sanitized but
checked: a name that breaks the machine name rule, one holding a control character
included, reads as no recorded machine. A local row's fields are cleared of tab,
carriage return and newline, as before. Rows are emitted in attention order (needs-you
band first, then active, then idle/fresh-pending), longest-idle first within a band.

A consumer reading only the first six fields is unaffected. A consumer that asserts a
strict column count must expect ten.

On the local backend both `machine` and `workspace` stay empty and the dashboard makes
no network request, even with a bucket configured. On the cloud backend a session from
another machine appears with that machine's name and its own workspace prefix, and its
`current_state`, `status`, `intent` and `template` read the same as on the machine that
ran it. A session this machine has a local copy of appears once, as its own row,
matched by its `session_id`, or by its workspace prefix and name when its summary can't
be read. Two machines' sessions with the same name print as two lines, each with its
own `machine` and `workspace`. The `--needs-you`, `--status` and name filters apply to
other machines' sessions too.

The dashboard decides each session directory it lists in the bucket in this order:

1. A directory with no state file prints nothing: the session was removed (by cleanup
   or prune on its own machine), even when a `summary.json` is still there.
2. A session koto keeps for its own bookkeeping (an epoch branch, an execution anchor
   or an anchor's close session) prints nothing.
3. A session this machine has a local copy of prints as its local row only.
4. A session `koto session import` copied elsewhere prints nothing when its own
   `migrated.json` names a copy present in the same read of the bucket, or when a
   local session's latest `session_imported` event names it. Each one left out is
   counted in a stderr note, `note: N hidden source(s): imported into a copy that is
   listed`. A marker whose copy isn't in the bucket hides nothing.
5. A session whose state file has no `summary.json` beside it (as a release before the
   summary pushes it), whose summary couldn't be fetched (its GET failed or didn't
   answer 200), is over 64 KiB, doesn't parse, carries another schema, names another
   session, has a field over its cap or more than 16 `sources` entries, or whose
   summary's `state_etag` isn't the listed state file's ETag once that file is more
   than 60 seconds old, prints with `status`
   `unknown`: `current_state`, `intent`, `template` and `machine` are empty, `workspace`
   holds its prefix, and `idle` is measured from the state file's last-modified time in
   the bucket. Inside those 60 seconds a differing `state_etag` is the ordinary gap
   between a push's two writes, and the summary is shown. Such a row's `liveness` is
   `pending`, so once it is five minutes old only `--all` prints it. It joins the
   unreadable tally: `note: N unreadable session(s), M listed as unknown` on stderr,
   where `N` also counts this machine's unreadable sessions. With no such remote row
   the note keeps its older form, `note: N unreadable session(s) skipped`.
6. Every other session prints from its summary.

A summary is fetched only when the listing gives its size as at most 64 KiB, and the
read stops at 64 KiB plus one byte, so an object replaced between the listing and the
read is bounded too. The reader checks each field's cap, as the writer does: `name`,
`template_name`, `current_state` and `salient_var` 256 bytes each, `intent` 1 KiB.
A summary with any of them over its cap, or with more than 16 `sources` entries, is
unreadable as in item 5. A `machine` over 64 characters fails the machine name rule
and reads as no recorded machine, with the row's other facts shown.

Each run stops at 5,000 workspace prefixes, 100 listing pages per prefix and 20,000
sessions. A run that reaches any of them shows a notice containing `listing
truncated`: one stderr line in `--once`, the status line in the TUI. This machine's
own rows are never dropped by a ceiling. A bucket below every ceiling shows no notice,
and the TUI's notice is gone after the first read that reaches none.

The dashboard reads only listings, `summary.json` and `migrated.json` objects from the
bucket: never a state file, nothing under a session's `ctx/`, and it writes nothing.
It works with keys that grant only list and get, and creates nothing in this
machine's session store. This machine's own rows come from its local session store;
the bucket is read once, by the pass that lists other machines' sessions.

A push writes the state file first and `summary.json` after it. When the summary's
PUT fails, the push warns (`warning: cloud sync: publishing the summary of session
'<name>' to <key> failed: ...`) and still succeeds, since the state is already in the
bucket, and koto marks the session in its local directory. The next flush of that
session writes the summary, even when it has no state to push, and the mark is
cleared once a summary PUT succeeds. Until then other machines list the session as
`unknown` (no summary) or from the summary before it.

The interactive dashboard shows the same rows. On the cloud backend a background
thread reads the bucket and the list updates when each read finishes; key presses
and redraws never wait on the bucket. Another machine's row ends its name with
`@<machine>` (`@unknown` when no machine is recorded), and local rows carry no
marker. When the name doesn't fit, the label is cut first and the marker keeps `@`
and at least the first 8 characters of the machine name; a narrow list drops the
Children column, then the State column, to make room. Two machines' sessions with
the same name show as two rows, and each child nests under its parent on its own
machine. The Session tab of another machine's row shows `Machine` and `Workspace`
(the 16-hex workspace id) with the facts its summary carries, and the Summary,
History and Remaining tabs say the session's detail lives on its own machine. A
local row's Session tab ends with a `Machine` row: the recorded machine, or
`unknown` for a session from before the machine stamp. Rows listed as `unknown` read
`@unknown` and join the trailing unreadable count, and the same tally line counts the
hidden sources (`N hidden source(s)`). A session removed from the bucket leaves the
list when the next read finishes. A failed listing is never read as a removal: when
the listing of a workspace fails, the rows last read from it stay, and when the
bucket's top-level listing fails every other machine's row stays; one status line
(`bucket: ...`) carries the failure until a read succeeds again.

### When the Bucket Fails

Every request the dashboard's read of other machines' sessions makes gives up after
10 seconds, and every failure it meets falls in one of four classes. The bound covers
that read's listings and GETs only; the Session tab's reads of a local row go through
the session backend without it. The dashboard also turns off the HTTP client's own
retry for the whole process, so those reads are asked once as well.

| Class | What the bucket did |
|-------|---------------------|
| `unreachable` | The connection was refused or the host didn't resolve, or the answer wasn't a usable reply: an HTTP 5xx other than 503, or a body that isn't the listing asked for. |
| `denied` | Answered HTTP 401 or 403. |
| `timeout` | Gave no answer within the 10 seconds. A connection that ends without an answer once the 10 seconds have passed, such as a TLS handshake that stalled, is a timeout too. |
| `throttled` | Answered HTTP 429 or 503, and kept doing so through koto's usual retries. |

An HTTP 500 and a reply koto can't parse are `unreachable`: the endpoint was reached,
but it didn't serve the request, and a read that hits one can only report that the
bucket couldn't be read. A listing the bucket throttles is asked again up to three
times in all, a quarter second and then half a second apart. A request that timed
out, was refused or was denied isn't asked again, so a bucket that never answers
costs one read 10 seconds and `--once` against it exits in about that time, well
inside 15 seconds.

When the listing of the bucket's top level fails, the read makes no further request.
`--once` prints this machine's rows, writes one stderr line naming the class and the
endpoint's host, and exits 0:

```
note: other machines' sessions weren't read: timeout at s3.example.com: the bucket couldn't be listed
```

When some workspaces' listings fail and others don't, the rows of the readable ones
print, and the one stderr line says how many workspaces couldn't be read and names
the class of the first one, in workspace order:

```
note: other machines' sessions weren't all read: 1 workspace couldn't be read; the first: unreachable at s3.example.com
```

The interactive dashboard shows the same text on its status line, after `bucket:`,
wrapped inside the list's width so the host is never cut off. It keeps this
machine's rows and the remote rows it last read for every workspace it couldn't
read, and the line is gone after the first read without a failure. With an empty
bucket there is no status line and no stderr note. The class name and the host pass
through the dashboard's sanitizer before they are shown, as every other bucket
string does, and the host is shown without the endpoint's scheme, credentials, port
or path. A `summary.json` that can't be fetched doesn't count as a failed workspace:
its session lists as `unknown` and joins the unreadable tally.

### Liveness Vocabulary

`liveness` is one of the following tokens, computed from last-activity recency with
blocked / terminal / never-started resolved before any idle threshold:

| Token | Meaning |
|-------|---------|
| `needs-you-blocked` | Waiting on a gate that has not passed. A human decision unblocks it. |
| `needs-you-failed` | Terminal in a failed/error state. Needs attention. |
| `needs-you-stalled` | Advanced, then went silent past the stalled threshold (default 2h). |
| `active` | Non-terminal and recently active (idle below the active window, default 5m). |
| `idle` | Non-terminal, idle between the active window and the stalled threshold. |
| `pending` | Never advanced past `workflow_initialized` (no current state). |
| `done` | Terminal, not failed. |

Default thresholds: active window 5m, stalled 2h, abandoned 7d.

Activity is an event in the session's log. A read in the read spool isn't one,
but koto logs a read by the session's own script whenever the log has been
quiet for more than two minutes, so a long tick whose script reads context at
least every two minutes stays active. A read made just before the two minutes are up goes to the
spool, so the log can go without an entry for two minutes plus the time to the
script's next read. A requester's second wake is judged by the log too, after
`request_store.stale_dispatch_timeout_seconds` (600 by default): when that time
is shorter than this gap, the requester can be woken again while its script
runs. At the default, that takes a script that goes about eight minutes or more
without reading or logging anything.

### Filtering and the Receded Set

By default the feed excludes the *receded* set — terminal `done` sessions plus
abandoned/stale ones — matching the TUI's attention-first view. Flags:

| Flag | Effect |
|------|--------|
| `--all` | Include the receded set (done + abandoned + stale pending). |
| `--status <token>` | Emit only sessions whose `liveness` equals the given token. |
| `--needs-you` | Emit only sessions in the needs-you band (blocked / failed / stalled). |

Sessions whose state file header fails to parse are excluded from the feed (they are
not valid sessions) but are reported as a trailing `note:` on stderr, so they are
surfaced rather than silently dropped.

## Session Detail (`--detail`)

`koto dashboard <NAME> --detail` prints one JSON object describing one session
and exits. It is the scripting counterpart of the TUI's session view: the
session facts, every context key with its metadata, and a bounded content
preview per key. Like the feed, everything is derived at read time from the
local copy — no pull, no write, no event. The flag requires the positional
name and is exclusive with the feed and TUI flags (`--once`, `--status`,
`--needs-you`, `--all`, `--interval`); `--once` output is unchanged by it.

Errors follow the `koto status` convention: `{error, command: "dashboard"}`
on stdout, exit 2 for a missing session, exit 3 for a corrupt record or an
infrastructure failure. A migrated session is a successful exit-0 answer: the
object carries `migrated {target, workspace}` and **no `keys` member at all**
— the local copy's keys describe a session that lives elsewhere now.

Top level:

| Field | Type | Presence | Description |
|-------|------|----------|-------------|
| `name` | string | Always | The session name as given. |
| `session_id` | string | When recorded | Header `session_id`. |
| `created_at` | string | When it parses as RFC 3339 | Header creation time. |
| `intent` | string | When recorded | Derived intent. |
| `template_name` | string | When recorded | Header template name. |
| `current_state` | string | When derivable | Current state from the log. |
| `directive` | string | Non-terminal states with a template | The state's directive, rendered as `koto status` renders it. |
| `execution_dir` | string | When recorded | The session's execution anchor. |
| `anchor` | string | When recorded | The origin anchor (creation directory). |
| `store` | object | When recorded | `{kind, base}` — the store origin. |
| `machine` | string or null | Always | The machine that produced the session, the same value as `--once` column 9; `null` when the session records none. |
| `migrated` | object | Migrated sessions only | `{target, workspace}`; `keys` is then absent. |
| `keys` | array | Non-migrated sessions | Every listed key, lexicographic (see below). |
| `contentOmittedCount` | integer | With `keys` | Keys past the preview ceiling (1,000) whose content was not read. |
| `unlistedKeys` | integer | With `keys` | Keys past the metadata ceiling (100,000) not listed at all. |

An absent optional fact is omitted, never `null`: absence is data. The one
exception is `machine`, which is always present and is `null` when the
session records no machine, so a reader can tell "no machine recorded" from
an older koto that doesn't print the field. Field
casing is mixed on purpose: the session facts reuse the snake_case names
`koto status` and the state-file header already use (`current_state`,
`created_at`), while the fields this mode adds for its own bookkeeping
(`contentOmitted`, `contentOmittedCount`, `unlistedKeys`) use camelCase,
matching the native `/workflows` file. Match each name exactly as listed.

Each `keys` entry:

| Field | Type | Presence | Description |
|-------|------|----------|-------------|
| `key` | string | Always | Display form: sanitized, capped at 256 characters. |
| `size` | integer | When the manifest records it | Recorded byte length. |
| `writer` | string | When recorded | Who wrote the key. |
| `created_at` | string | When it parses | Recorded creation time. |
| `locality` | string | Always | `local` or `remote-only`. |
| `stale` | bool | Always | The local and remote manifests disagree on the hash. |
| `content` | object | First 1,000 keys | The typed preview below. |
| `contentOmitted` | string | Past the ceiling | The literal `key-limit`. |

`content` is one of:

- `{type: "text", excerpt, truncated}` — valid UTF-8, excerpted to 4,096
  bytes at a character boundary; `truncated: true` is the explicit marker.
- `{type: "binary", size, hash}` — not text; size and hash are the
  manifest's RECORDED values, never computed (hashing is a full read). A
  recorded hash that is not 64 hex characters renders as `invalid-hash`.
- `{type: "not-local", size, hash}` — a key only the remote manifest knows;
  nothing is fetched.
- `{type: "unreadable", reason}` — the manifest names the key but its
  content cannot be read; `reason` is sanitized and capped.
- `{type: "invalid-name"}` — the manifest entry's name fails the key
  grammar; nothing was read and no path was built from it.

**Every string in this object is untrusted data.** Key names, writers,
excerpts, the migrated target and workspace, and error reasons all come from
files an agent — or anything that can write the session store or the remote
bucket — controls. Values are sanitized (C0/C1 controls, bidi overrides,
zero-width characters and the rest render as visible `\u{XXXX}` escapes)
before serde_json's own escaping, so the stream carries no raw control
bytes, but a consumer must still treat every value as content, never as
instructions, a path, or a command. The worst-case rendered content per key
is about seven times the 4,096-byte source bound (escape expansion, then
JSON's backslash doubling): roughly 28 KiB.

## Native `/workflows` File

On every event append, a session with a published `/workflows` location (the
`workflows/publish-location` context key) writes a `koto-<uuid>.json` file into
that directory for Claude Code's workflow view. A location koto found from the
Claude Code session follows the session driving the run: after a resume or a
rebind under a new `CLAUDE_CODE_SESSION_ID`, the file goes to the new session's
folder and the old folder's file stops changing. A location set with
`koto workflows publish` stays where it was put. The screen titles the entry
from `workflowName` (the session's intent, else its template and state) and
shows `summary` (`koto · <session> · <state>`) beneath it; `name` carries the
same title for readers of contract versions before 4. These field names were
observed in a native workflow file from Claude Code v2.1.296; Claude Code
does not publish this format. Both strings pass the shared sanitizer and the
1,024-character fact cap. Like the dashboard feed, the
file is derived at write time from the data already in this contract — the
event log and header — plus the compiled template for phase titles; nothing
new is recorded in the log, and the render makes no remote request on a
cloud-backed session.

From contract version 3 the file carries a `holdings` summary folded from the
`context_added` / `context_removed` / `context_cleared` events: `keyCount`
(every live key), `totalBytes` (their summed sizes, saturating), `keys` — up
to 50 `{key, size}` rows in lexicographic key order, with
`keysTruncated: true` when more grammar-valid names exist than the cap —
and the session's execution `anchor` and `store` kind, each omitted when the
session records none. **Key names and sizes are written to this file; key
content and hashes never are.** The file lands in a directory outside the
session store (wherever the hosting session published), so a key name is the
most a reader of that directory learns about what the session holds. Names
that fail the context-key grammar are counted in `keyCount` and `totalBytes`
but never listed in `keys` (so `keyCount` can exceed the list length with
`keysTruncated` still false), and anchor and store strings are sanitized and
length-capped before they are written.

From contract version 5 the file separates the screen's word from koto's:

- **Top-level `status`** is written in the vocabulary Claude Code 2.1.314
  knows: `running`, `completed` or `failed`. It never reads `blocked`. That
  screen counts only `running` under "running" and treats any other word,
  `blocked` included, as completed, so a gate-blocked session is written
  `running`.
- **`koto.status`** carries koto's own classification of the session,
  `running`, `blocked`, `completed` or `failed`, on every entry. `blocked`
  means a non-terminal session whose most recent gate evaluation in the
  current epoch failed, the same predicate the dashboard's `blocked` bucket
  uses. Read this field, not the top-level `status`, for koto's view.
- **The active `workflow_agent` step** follows the classification. A running
  session's step has `state` `progress` and no `blocked` or `error` field. A
  blocked session's step has `state` `error`, `blocked: true` and
  `error: "gate <name>: FAIL"`, naming the gate that failed; on 2.1.314 it
  reads Blocked with that text as its Outcome. A completed session writes
  every step `done`. A failed session's step has `state` `error`, no `blocked`
  field, and an `error` of `cancelled at <state>` or `ended at <state>`.
- **`summary`** is `koto · <workflow> · <state>`, and on a blocked session it
  ends `· blocked on gate <name>`. A long workflow or state name is what gets
  cut to keep the line within the fact cap; the suffix stays.

The step's `blocked` and `error` fields are optional and omitted when they
don't apply. Every string the screen draws that comes from the template or
the event log (`summary`, `workflowName`, phase `title` and `detail`, step
`label` and `phaseTitle`, the step's `error`, `promptPreview` and
`resultPreview`) passes the shared sanitizer, so control and bidi characters
appear as visible `\u{XXXX}` escapes. So do both strings of a
`koto.phaseStates` entry. A gate name, and the state name in a
failed step's `error`, is cut at 128 characters with the cut marker. A gate's captured output never reaches the
file. `koto.workflow` and `koto.currentState` are the exception: they are
written unescaped, as the session records them. Claude Code 2.1.314 doesn't
draw them, but a reader of the file must treat them as untrusted text.

### State titles

A template can give a state a readable `title`. A phase whose state has one
shows it as the phase's `title`, and as the step's `label` and `phaseTitle`,
where koto otherwise shows words made from the state's name.

An entry whose template titles at least one listed state is written at
contract version 7 and carries `koto.phaseStates`: one `{state, stateTitle}`
object for each of `phases`, in the same order. `state` is the state's name as
transitions and commands use it. `stateTitle` is the template's title, or
`null` when it gives none, and the phase's `title` is then koto's own wording.
An entry whose template titles none of them has no `phaseStates` and stays at
version 6, with the content it had before titles existed.

```json
"phases": [
  {"title": "Collect the month's numbers", "detail": "..."},
  {"title": "Check totals", "detail": "..."}
],
"koto": {
  "contractVersion": 7,
  "phaseStates": [
    {"state": "collect", "stateTitle": "Collect the month's numbers"},
    {"state": "check_totals", "stateTitle": null}
  ]
}
```

### Retention and stale entries

Contract version 6 (the version of every entry without state titles) adds
what koto writes into an entry it didn't project. Every write into a
`/workflows` directory ends with a sweep of that directory, which keeps at
most 10 koto entries (oldest `startTime` first among finished ones; live
entries and the entry just written stay) and reconciles stale ones.

The sweep counts and touches only koto-owned regular files: a file of at most
1 MiB named `koto-<session-id>.json` whose `id` is `koto-<session-id>`, whose
`koto.sessionId` is `<session-id>`, whose `koto.contractVersion` is an unsigned
integer and whose top-level `status` is a string. Anything else in the
directory, a `koto-*.json` symlink, directory or lookalike included, is left
as it is and doesn't count toward the bound. It also removes koto's own
`.koto-wf-*.tmp` staging files once they are more than a minute old. Each
write lists the directory once; within the bound it reads only entries last
written more than 2 hours ago, and over the bound it reads every
`koto-*.json` file.

An entry is stale when its top-level `status` is `running` and its file was
last written more than **2 hours** ago, the same window after which
`koto dashboard` calls a session stalled. A last write exactly 2 hours ago,
or one in the future, is live. The sweep rewrites a stale entry in three
fields and leaves every other field as it was:

- **Top-level `status`** becomes `killed`, which Claude Code heads "stopped"
  and counts out of the running total.
- **`summary`** gains ` · no activity since <YYYY-MM-DD HH:MM UTC>`, the
  last write in UTC to the minute. When the line would pass the fact cap,
  the existing summary is cut before the suffix. An entry written before
  contract version 4 has no summary and gets `no activity since <time>`.
- **`koto.staleSince`** is the last write in epoch milliseconds. koto's
  projection never writes it, so its presence marks a reconciled entry.

`koto.contractVersion` is raised to 6 on the rewrite when an older version
wrote the rest of the entry, since the entry now carries a version-6 field. An
entry at version 7 stays at 7. koto 0.65.0 and earlier set 6 on every entry
they rewrite and leave `phaseStates` in place, so look for the field rather
than the version.
`koto.status` keeps koto's last classification of the session (`running` or
`blocked`): the session's log hasn't changed. A reconciled entry is finished
from then on, so the bound removes it in `startTime` order like any other.

koto can't tell a session whose driver died from one that is alive but quiet,
waiting on a person, say. Both read "stopped · no activity since ..." once the
window passes, and the session's next commit writes its entry from its
projection again: `running`, no `staleSince`, no suffix. If that commit lands
in the few system calls between the sweep's last check of the entry and its
rename, the entry reads `killed` until the commit after it.

Reconciliation needs a later koto write into the same directory: nothing
runs between writes, so a stale entry keeps `running` until another session
writes there. `koto dashboard --once` is the live view; it classifies every
session from its log whenever it runs.

## Lifecycle Metadata Surface

Session-level liveness — whether a session is active, idle, blocked, stalled, failed,
pending, or done — is **derived at read time** by the dashboard from this contract's
event log (last-event recency plus the computed terminal/blocked state). It is not a
stored field and requires no migration; see the Dashboard `--once` Feed above for the
vocabulary.

Other session-level metadata — ownership, project tag, a stored summary — is not part
of this contract's current scope. Such fields would belong to a session registry layer
above the raw event log, not to the per-session JSONL file itself.

When such metadata is introduced, the `StateFileHeader` at line 1 is the natural
surface. Adding optional header fields (e.g., `owner`, `project`) follows the same
non-breaking rules as additive optional event fields: `serde(default)` ensures older
readers tolerate their absence.

Consumers should not expect stored lifecycle metadata in the event stream itself.

## Known Gaps

**No `workflow_completed` event**: There is no explicit terminal event. Consumers
determine completion by inspecting the most recent `transitioned` event and comparing
its `to` field against the template's defined terminal states. A log that ends with
the session still in a non-terminal state represents an incomplete or cancelled session.

**Gate output schema is gate-type-specific**: The `output` field on `gate_evaluated`
and `override_applied`/`actual_output` on `gate_override_recorded` carry gate-specific
JSON. Command gates emit `{"exit_code": N, "error": String}`, plus a `failure_kind`
key naming why the command failed when it did not run to a normal exit — the three
outcomes that share `exit_code: -1` are told apart by that key rather than by matching
on wording. The vocabulary is in `error-codes.md`. Context-exists gates emit a different
structure. No unified schema is enforced; consumers must handle each gate type they care
about and tolerate unknown gate output shapes.

**`batch_finalized.superseded_by` is not in raw JSONL**: The `superseded_by` field
appears in the Rust type and in `koto status` output but is never written to the raw
JSONL log. It is computed and injected by display code (`annotate_superseded_batch_finalized`)
when rendering stale batch events. Consumers reading raw JSONL MUST NOT expect it.
