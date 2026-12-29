# Koto template format

This guide covers the koto template format in three layers: structure, evidence routing, and advanced features. Each layer builds on the previous one. Snippets are minimal -- see the linked examples for complete, compilable templates.

## Layer 1: Structure

A koto template is a markdown file with YAML frontmatter defining the state machine and body sections containing directive text for each state.

### Frontmatter schema

The frontmatter declares the machine's shape:

```yaml
---
name: my-workflow
version: "1.0"
description: What this workflow does
initial_state: first_state

variables:
  MY_VAR:
    description: Explain what this variable is for
    required: true

states:
  first_state:
    transitions:
      - target: second_state
  second_state:
    transitions:
      - target: done
  done:
    terminal: true
---
```

Required fields: `name`, `version`, `initial_state`, `states`.

Optional fields: `description`, `variables`, `pass_env` (environment variable names a gate or action command reads; see [`pass_env:`](#pass_env--variables-a-command-reads)), `review_vocabulary` (seat names and section slugs `koto review record` may record; see [`review_vocabulary:`](#review_vocabulary--seats-and-sections-a-review-may-record)).

### Variables

Variables are declared at the root level and interpolated into directive text using `{{VARIABLE_NAME}}` syntax. The agent supplies values at init time via `--var KEY=VALUE`. Each variable has a `description`, a `required` flag, and an optional `default`.

An optional variable (`required: false`) that the caller omits resolves to its `default`, or to an empty string when no default is declared. Every declared variable is always materialized, so a `{{VARIABLE_NAME}}` reference never fails to resolve. When such a reference lands unquoted in a gate or action command (`--flag {{VAR}}`) and the value is empty, koto renders it as an explicit empty argument (`--flag ''`) so the command stays well-formed instead of dropping the token.

#### Constraining a variable: `values:`, `pattern:`, `rebind:`

A declaration can narrow what `koto init` accepts, so argument checking is a koto refusal rather than directive prose:

```yaml
variables:
  INTENT_FLAG:
    pattern: ^(continue|stop)?$      # whole-value match, regex crate syntax
  MERGE:
    values: ["true", "false"]        # closed set, exact match
    default: "false"
    rebind: true
```

- `values:` is a non-empty list; each entry must pass the value allowlist. `pattern:` is applied as `^(?:<pattern>)$`, so it always matches the whole value; the `regex` crate has no lookaround. Declare at most one of the two.
- A non-empty `default` must satisfy the constraint. An optional variable with no default resolves to `""`, so its constraint must accept the empty string, or the template doesn't compile.
- Unknown keys in a variable declaration are compile errors (`valuez:` is caught, not dropped), and `rebind` must be a YAML boolean.
- A refused value makes `koto init` exit 2 with no session and `"code": "invalid_var"` plus `var`, `value`, and `constraint`. A repeated key is `duplicate_var` and an undeclared one `unknown_var`.
- `rebind: true` marks a per-invocation setting (merge on/off, a round limit) rather than an identity variable. When a later invocation attaches to the live session through `koto init --attach-live`, koto re-applies every `rebind: true` variable from that invocation, falling back to the default, and records a `variables_rebound` event. Nothing else changes a declared variable after init, and a capture (`capture_stdout_as`) can't take a declared variable's name.

Koto also provides two built-in variables that don't need to be declared. Both resolve everywhere a declared variable does: directives, details, a gate's `command`, `key` and `pattern`, and a `default_action` command and its `working_dir`.

- `{{SESSION_NAME}}` -- the active session name
- `{{SESSION_DIR}}` -- the session directory path

Write a path into the session directory as `{{SESSION_DIR}}/name` in the command itself. Don't put one in a variable or a capture, and don't join a variable to it (`{{SESSION_DIR}}/{{NAME}}`): when a variable's value leads a gate's or action's command, or its `working_dir`, into a folder koto keeps session data or compiled templates in, or through a process path such as `/proc/self/cwd`, the tick stops with `precondition_failed` and nothing runs. No `when` clause sees it. Any other path is fine.

A reference in a context gate's `key` is how you scope a context key to the session that owns it, so an action storing `{{SESSION_NAME}}-note` and a gate reading `key: "{{SESSION_NAME}}-note"` agree. In a `context-matches` `pattern`, the substituted value is escaped and matches itself -- the regex you wrote around it still works, but the value cannot contribute regex syntax of its own. A `children-complete` gate's `name_filter` resolves a reference too, which is how you scope a gate to your own fan-out: children spawned as `{{SESSION_NAME}}.research.1` are matched by `name_filter: "{{SESSION_NAME}}.research."`. It takes the plain form, since it is a name prefix rather than a shell word or a regex. If it resolves to an empty string the gate refuses with a reason instead of running -- an empty prefix would not narrow the gate, it would remove the filter and match every child of the parent.

**A value may hold characters a context key may not, so choose key names that survive substitution.** The two grammars are different and are staying that way:

| | Allowed |
|---|---|
| A variable value | letters, digits, `.`, `_`, `/`, `-`, and also a space, a `:`, an `@` and a `+` |
| A context key | `/`-separated components, each starting with a letter or digit and continuing in letters, digits, `.`, `_` and `-` |

A value is content: it lands in a directive an agent reads, in a command argument, in a pattern, so it admits a space, a `:`, an `@` and a `+` on purpose -- a calendar title, a filter like `from:user@example.com`, or a path through a directory named like `workspace+instance` is a legal value. A key is an address: it becomes a directory name under the session, a key in the store's manifest, and an argument in the `koto context add` and `koto context get` commands your own template runs, where a space would split it into two words.

So `key: "{{TITLE}}-note"` with a `TITLE` of `Weekly Planning` is a gate that cannot pass. koto tells you which character it refused and in which component rather than reporting the key absent, but the fix is yours: scope the key on a slug-shaped variable and keep the prose value for the directive.

### States

Each state is a key under `states:`. A state can have:

| Field | Type | Purpose |
|-------|------|---------|
| `title` | string | A readable name for the state, shown beside its own name (see "State titles" below) |
| `transitions` | list | Where the machine can go next |
| `gates` | map | Conditions checked before transitioning |
| `accepts` | map | Evidence schema for agent-submitted data |
| `terminal` | bool | Marks this as an end state |
| `result` | map | Terminal only: the structured result the workflow reports (see "Terminal `result:` maps" below) |

Every non-terminal state needs at least one transition. Terminal states need `terminal: true` and no transitions.

#### State titles

A state's `title` is what a person reads where a program lists the workflow's steps. It's optional, and one template can title some states and not others:

```yaml
states:
  run_tests:
    title: Run the tests
    transitions:
      - target: open_pull_request
  open_pull_request:
    title: Open the pull request
    transitions:
      - target: done
  done:
    terminal: true
```

- Write it the way a step list does: "Run the tests", not "Running the tests". The same words stand in a header while the state is current and in a list once it's over, and there is no second wording for a finished state.
- It's for display only. Transitions, gates, evidence and every `koto` command use the state's name, and a title there is not recognized.
- koto gives it out as `state_title`, always beside the state's name: in `koto status`, `koto session list --state` and `--steps`, and `koto session workflows --json`. The value is `null` for a state without a title. In Claude Code's `/workflows` screen the title replaces the words koto makes from the state's name.
- The compiler refuses a title that is empty, longer than 60 characters, or holds a line break, a tab or a control, bidirectional or zero-width character, and names the state. That covers U+200D and U+200C, so a joined emoji and a Persian word with a non-joiner are refused. A title of only whitespace and characters with Unicode's property Default_Ignorable_Code_Point counts as empty. Quote a title that holds a colon followed by a space, as YAML requires, or a space followed by `#`: without quotes YAML reads the rest as a comment, so `title: Fix it #12` compiles as "Fix it" and nothing warns you.
- `{{VAR}}` in a title is not substituted; it shows as written.
- A running session keeps the template it was opened with, so titles added to a template show only in sessions opened afterwards.
- koto 0.65.0 and earlier refuse a template with `title`. Add titles once every machine that compiles the template has a later koto.

### Transitions

Transitions are a list of objects with a `target` field and an optional `when` condition:

```yaml
transitions:
  - target: next_state
```

When there's only one transition and no conditions, the machine advances unconditionally (after gates pass). We'll cover conditional transitions in Layer 2.

### Directive body sections

Below the frontmatter, each state gets a markdown section headed by `## state_name`. This is the directive text the agent receives when it calls `koto next` in that state.

```markdown
## first_state

Clone {{REPO_URL}} and check out the {{BRANCH}} branch.

## done

Repository is ready.
```

Every state declared in the frontmatter must have a corresponding body section. The compiler will reject templates with missing sections.

### The `<!-- details -->` marker

A directive section can be split into two parts using the `<!-- details -->` HTML comment:

```markdown
## state_design

Define the full state machine: states, transitions, evidence routing, gates, and variables.

<!-- details -->

Read the template format guide at `${CLAUDE_SKILL_DIR}/references/template-format.md`. Read only the layers you need:

- **Layer 1 (Structure)** -- always read this.
- **Layer 2 (Evidence routing)** -- read if your workflow has decision points.
- **Layer 3 (Advanced)** -- read if you need gates, self-loops, or split topology.

Work through the design in this order:

1. List every distinct phase in your workflow.
2. Draw the transitions between them.
3. Identify decision points -- these need evidence routing.
4. Identify retry loops -- these need self-loops.
5. Identify preconditions -- these need gates.
```

Content before the marker is the **directive** -- always returned by `koto next`. Content after is the **details** -- delivered when the agent **arrives** at the state, or whenever the caller passes `--full`.

An arrival is the workflow entering the state from a different one, however it got there: a conditional or unconditional transition, a directed (`--to`) transition, a loop-back from later in the workflow, or a multi-hop tick that passes through another state and comes back. A `koto rewind` into the state is also an arrival, whichever state it came from, because a rewind means redo this rather than continue -- useful when a phase is meant to be redone with its full instructions in view again.

This is what an author can rely on, and the part worth reading twice: **a self-loop is not an arrival.** A state that transitions to itself, and a `koto next --to <this state>` issued while the workflow is already there, are laps around a loop the agent is already inside -- the agent still holds the procedure, so `details` is not repeated. Neither is a tick that does not move at all: a gate-blocked state re-evaluating the same failing gate shows `details` once and not again on every retry. Don't write directive text that assumes any of these repeat.

Use details for multi-paragraph instructions, step-by-step procedures, or reference material that clutters the directive on repeat ticks. Keep the directive itself short: a one- or two-line summary of what the state expects, since it's what the agent sees on every tick regardless of delivery state.

States without the marker behave exactly as before -- everything is the directive, and `details` is empty.

An agent that has lost track of a state's `details` can retrieve them unconditionally with `koto status <session-name>` -- it returns the current state's `directive`, `details`, and `expects` regardless of what's already been delivered, and records no delivery itself. `koto next` responses also carry a short pointer to this command in `directive` whenever the current state declares instructions, whether or not this particular response included them.

If a section contains multiple `<!-- details -->` markers, only the first one counts. Everything after the first marker is details.

### Feature-to-action mapping

Different template features produce different `action` values in the `koto next` response. This table shows what the caller sees for each feature:

| Template feature | Caller sees `action` |
|-----------------|---------------------|
| State with `accepts` block | `evidence_required` |
| State with failing `gates` (no accepts) | `gate_blocked` (with `category: "temporal"` for `children-complete`, `"corrective"` for others) |
| State with `integration` | `integration` or `integration_unavailable` |
| Terminal state (`terminal: true`) | `done` |
| State with `default_action` + `requires_confirmation` | `confirm` (only after a successful run) |
| State whose `default_action` failed | `gate_blocked`, with a condition named `__action__` |

Knowing these values helps you predict how callers will interact with each state. A state with an `accepts` block always surfaces as `evidence_required` -- the caller's automation can key on that string to know it needs to submit data.

## Layer 2: Evidence routing

Evidence routing lets the agent submit structured data that determines which transition fires. This is how you build branching workflows.

### The accepts block

Define an `accepts` block on a state to declare what fields the agent can submit:

```yaml
states:
  triage:
    accepts:
      severity:
        type: enum
        values: [critical, normal, low]
        required: true
      notes:
        type: string
        required: false
    transitions:
      - target: escalate
        when:
          severity: critical
      - target: process
        when:
          severity: normal
      - target: backlog
        when:
          severity: low
```

### Reserved evidence field values

A few `--with-data` field values are reserved by koto and rejected at parse time:

- The top-level `"gates"` key is reserved — agents can't submit it; koto fills it in from gate evaluation.
- The `fields.kind` discriminator collides with the request-store audit-event family if its value is one of `ChildDispatched`, `ChildRedelegated`, `RequesterWoken`, `RequesterRespawn`, or anything starting with `request_store.`. Template authors authoring `accepts` blocks must pick a different value for any `kind`-shaped enum (`"verdict"`, `"scrutineer"`, `"decision"`, etc.).

Both rejections surface as `invalid_submission` with a `reserved`-flavored message before any disk write.

### Reserved event-type namespaces

Two prefixes in koto's wire namespace are koto-owned. They're separate namespaces, and confusing them is easy:

- **`request_store.`** — the evidence-`kind` family described just above, plus the `request_store.result` event. This one the CLI actively rejects on submission.
- **`request.`** — the event types the request store writes on a request's own log: `request.created`, `request.leg_bound`, `request.leg_progress`, `request.leg_result`, `request.leg_abandoned`, `request.closed`. koto owns the whole prefix, not just those six.

Templates don't write event types, so there's nothing to reject at compile time — which is exactly why it's worth saying. Don't author a template, a tool, or a downstream consumer that emits or expects a `request.*` event of its own invention: the six variants are a closed enumeration, koto adds to it as the request lifecycle grows, and a name you pick today can collide with one koto ships tomorrow. A reader on an older koto build deserializes an unrecognized `request.*` type to `Unknown` and keeps going rather than erroring, so a collision degrades silently instead of failing loudly.

If your workflow needs to record something about a request, record it through `koto request progress` (an ordered append that belongs to the leg) or as ordinary evidence on your own session — not as a new event type.

### Field types

| Type | Requires | Notes |
|------|----------|-------|
| `enum` | `values` list | Agent must submit one of the listed values |
| `string` | -- | Free-form text |
| `number` | -- | Numeric value |
| `boolean` | -- | True or false |

All fields support `required: true/false`.

### The when condition

A `when` block on a transition matches against submitted evidence. The transition fires only if all fields in the `when` block match the submitted values (AND semantics).

```yaml
transitions:
  - target: deploy
    when:
      result: pass
      environment: production
```

This transition fires only when `result` is `pass` AND `environment` is `production`.

A transition without a `when` block is unconditional -- it fires if no conditional transition matches first. Use this as a fallback:

```yaml
states:
  process:
    accepts:
      outcome:
        type: enum
        values: [success, error, unknown]
        required: true
    transitions:
      - target: complete
        when:
          outcome: success
      - target: failed
        when:
          outcome: error
      - target: review
```

Here, `outcome: success` goes to `complete`, `outcome: error` goes to `failed`, and anything else (including `unknown`) falls through to `review`.

### Mutual exclusivity

The compiler enforces that conditional transitions don't overlap. For any pair of conditional transitions from the same state, at least one shared field must have different values. If two transitions could both match the same evidence, compilation fails.

This is valid (the `verdict` field differentiates):

```yaml
transitions:
  - target: approved
    when:
      verdict: approve
  - target: rejected
    when:
      verdict: reject
```

This would fail (both transitions match when `status` is `ready`):

```yaml
# WON'T COMPILE
transitions:
  - target: fast_track
    when:
      status: ready
  - target: normal_track
    when:
      status: ready
```

See [evidence-routing-workflow.md](examples/evidence-routing-workflow.md) for a full compilable template using this pattern.

### Routing on a variable's value

A `vars.NAME` key in a `when` clause can name a value. The transition fires when the variable holds exactly that value, so koto takes the branch instead of directive prose asking the agent to read the variable and choose:

```yaml
variables:
  MODE:
    values: [auto, interactive]
    default: interactive

states:
  confirm:
    transitions:
      - target: proceed
        when:
          vars.MODE: auto
      - target: ask_author
        when:
          vars.MODE: interactive
```

When one of a state's value routes matches, the state advances as soon as it's entered, without asking for evidence, and the agent never sees its directive. A value condition combines with the clause's other keys by AND, like any other key, so `{vars.MODE: auto, verdict: approve}` fires only when both hold.

Matching rules:

- The comparison is exact: case-sensitive, no trimming. `Auto` doesn't match `auto`.
- The value must be a string. Quote one YAML would read as a boolean or a number: `vars.MERGE: "true"`, not `vars.MERGE: true`.
- An empty or unset variable matches no value. Test emptiness with `vars.NAME: {is_set: false}`, which keeps working as before.
- When the variable matches none of a state's value routes, the state behaves as it does when no conditional transition matches: the unconditional fallback fires if evidence was just submitted, and otherwise koto asks for evidence and returns the directive.
- The same condition in a `skip_if` map means the same thing.

The compiler checks every value route against the variable's declaration, so a typo fails at compile time rather than leaving a route that never fires:

| Code | Refuses |
|------|---------|
| `E-VAR-ROUTE-UNDECLARED` | a route on a name the `variables:` block doesn't declare |
| `E-VAR-ROUTE-VALUE` | a value the variable can't hold: empty, not a string, outside the value allowlist, or refused by its `values:` or `pattern:` |
| `E-VAR-ROUTE-CAPTURE` | a route on a capture's value; a later state can overwrite a capture (`{is_set: true}` on one is fine) |
| `E-VAR-ROUTE-OVERLAP` | two routes out of one state that one value could satisfy, including a value route beside an `{is_set: true}` route on the same variable |

Declare `values:` (or `pattern:`) on a variable you route on: without one the compiler can check the variable's name but not the value, and `koto init` refuses a value outside it before any session exists.

Which variables a route may read. A declared variable without `rebind: true` is fixed at `koto init`, so a route on it is decided by the value the run started with. A `rebind: true` variable can change when a later invocation attaches to the session; the attach logs a `variables_rebound` event with the new and old values, and routes resolved after it see the new value. A transition taken on a value route records the variable and value in its event's `vars_matched` field.

To vary only the text a run reads, you don't need a route: a directive can name a file through a variable (`read references/{{ARM}}.md`), since `{{VAR}}` is substituted into directives.

### Decider declarations on accepts fields

An `enum` or `boolean` field can carry a `decider` block that declares the field as a decision a typed decider could answer from the inputs you name. This section covers the block's syntax, its defaults, and the compile rules. Everything lives inside the field, so an older koto that doesn't know the block drops it and treats the field as an ordinary one.

```yaml
accepts:
  verdict:
    type: enum
    values: [proceed, exit]
    required: true
    description: Is the plan outline item clear and scoped enough to implement?
    decider:
      answers:
        proceed: {description: "Names a concrete change with checkable criteria.", threshold: 0.92}
        exit:    {description: "Vague, contradictory, or needs design first.", mode: never}
      escape:  {value: unclear, description: "Missing, truncated, or unjudgeable."}
      inputs:
        - {context: outline.md, label: outline_item, max_bytes: 12000}
        - {var: PLAN_DOC, label: plan_path}
  rationale:
    type: string
    required: false
```

The field's `description` is the question. The block has three keys:

| Key | Meaning |
|-----|---------|
| `answers` | One entry per value, keyed by value. On a boolean field the keys are `true` and `false` (bare YAML `true:`/`false:` work). Each entry has a `description` (required), a `mode`, and a `threshold`. |
| `escape` | Enum fields only, and required there: `{value, description}`. The value the decider gives when the question can't be judged. It must not be in `values`, and no `when` clause may route on it. A boolean field takes no escape. |
| `inputs` | At least one entry. Each names exactly one of `context: <key>` (a context-store key) or `var: <NAME>` (a declared variable or a `capture_stdout_as` name), plus a `label` that's unique within the field and an optional `max_bytes`. |

A boolean field declares `true` and `false` answers and no escape:

```yaml
accepts:
  needs_design:
    type: boolean
    required: true
    description: Does this change need a design document before anyone implements it?
    decider:
      answers:
        true:  {description: "Touches several components, changes a public interface, or leaves open questions."}
        false: {description: "A contained change whose implementation is obvious from the issue.", threshold: 0.95}
      inputs:
        - {context: issue.md, label: issue, max_bytes: 6000}
```

Defaults are resolved at compile time. An answer with no `mode` is `shadow`, one with no `threshold` is `0.9`, and an input with no `max_bytes` gets `8192`. Writing a default explicitly compiles to the same thing as leaving it out.

`threshold` must be a number from 0.5 to 1.0 inclusive. On an enum the decider's winning value is the one with the highest probability (a tie counts as the escape), and its confidence is that probability. On a boolean, `true` wins when P(true) meets the `true` threshold and `false` wins when P(false) meets the `false` threshold; neither or both counts as the escape.

`mode` is one of four values, set per answer:

| Mode | What koto does with that answer |
|------|---------------------------------|
| `off` | Never consults for it. A state whose answers are all `off` is never consulted. |
| `shadow` (default) | Consults and records the answer, never applies it. The agent answers as usual. |
| `auto` | Applies the answer and advances past the state when it wins at or above its threshold and every other condition holds. Floor-checked. |
| `never` | Like `shadow`, and marks the answer as one you don't intend to promote. Config can't make it act. |

The template's mode is only a ceiling. For each answer koto uses the lowest of the user's global mode (`KOTO_DECIDER` or `decider.mode` in user config, default `off`), the project's `decider.mode` when set, and the template's mode, in the order `off` < `shadow` < `auto`. So a template never switches a decider on for anyone; users opt in themselves (see `docs/guides/decider-authoring.md`).

**One question per state.** koto sends every declared field on a state in a single consultation, and applies an answer only when every declared field wins in `auto` at or above its threshold, none is the escape, and the combined answer matches exactly one conditional transition. A state with two questions gets help on neither unless both qualify, and the report needs `--field` to tell them apart. Put each question in its own state, with one declared field and any other field optional.

For users who opt in, every consultation and every agent answer to a consultation koto didn't apply is appended to `~/.koto/_decider_ledger.jsonl`, keyed by the field's declaration hash. That ledger survives session cleanup and is the evidence for moving a value from `shadow` to `auto`.

**The declaration hash.** The hash is computed per field from the question (the field's `description`), the values, every answer's `description`, the escape's value and description, and the inputs (each one's source, label, and `max_bytes`, in order). It leaves out every `mode` and `threshold`. That split is what makes promotion work: editing a value from `shadow` to `auto`, or tightening a threshold, keeps the evidence that justified the edit. Rewording a description, adding a value, or changing an input starts the evidence over, because the report treats the result as a new question with no history. Reordering `values` doesn't change the hash. Settle the wording before a template ships in `shadow`.

A `context` input may use `{{VAR}}` references to declared variables or captures, and it has to be a key that some `context-exists` or `context-matches` gate in the template checks. The compiler can't see what a `default_action` writes, so the usual pattern is for the state that produces the key to gate on it:

```yaml
gather:
  default_action:
    command: "koto context add {{SESSION_NAME}} outline.md --from-file outline.md"
  gates:
    outline:
      type: context-exists
      key: outline.md
  transitions:
    - target: review
      when:
        gates.outline.exists: true
```

Neither kind of input can use a runtime name like `SESSION_NAME` or `SESSION_DIR`, and no input can read an environment variable or a file.

`max_bytes` is a budget, not a truncation point. If an unset context key or an input over its budget means the inputs can't be assembled, koto doesn't call the provider: it records the consultation as `input_unavailable` and the state stops for the agent as usual. Size each budget to the real content.

The compiler refuses a declaration that breaks any of these rules, with an `E-DECIDER-*` code naming the state, the field, and the value where there is one:

- the block sits on a `string`, `number`, or `tasks` field (`E-DECIDER-FIELD-TYPE`);
- the field has no `description` (`E-DECIDER-QUESTION`);
- the `answers` keys differ from `values`, or from `true`/`false` (`E-DECIDER-ANSWERS`);
- an answer has no `description` (`E-DECIDER-VALUE-DESCRIPTION`);
- the escape is missing, empty, undescribed, or in `values` on an enum, or present on a boolean (`E-DECIDER-ESCAPE`), or a transition routes on it (`E-DECIDER-ESCAPE-ROUTED`);
- a `mode` isn't one of the four (`E-DECIDER-MODE`), or a `threshold` is outside 0.5 to 1.0 (`E-DECIDER-THRESHOLD`);
- an input is missing, unlabelled, duplicated, zero-budget, names both or neither source, or names an undeclared variable, an unusable or ungated context key, or reuses another declared field's label with a different source or budget on the same state (`E-DECIDER-INPUT`);
- the state has another `required: true` field without a `decider` block (`E-DECIDER-SIBLING-REQUIRED`). Optional siblings, like `rationale` above, are fine.

**The floor.** An answer in `auto` can't take a transition that targets a terminal state, targets a state whose `default_action` has `requires_confirmation: true`, or has a `when` clause that also tests a `gates.*` key. The compiler checks every transition whose `when` tests the field at that value, and it counts `"true"` and `true` alike on a boolean. A violation fails with `E-DECIDER-FLOOR` naming the target state and the rule. Nothing in the template relaxes it, and `--allow-legacy-gates` doesn't either. The only way past it is to take the answer out of `auto`. `shadow`, `never`, and `off` answers aren't floor-checked.

A rejected `auto`, worked through. This state routes `duplicate` straight to a terminal state:

```yaml
dedupe:
  accepts:
    verdict:
      type: enum
      values: [duplicate, new]
      required: true
      description: Does this issue repeat one that's already open?
      decider:
        answers:
          duplicate: {description: "Asks for the same change as an open issue.", mode: auto}
          new:       {description: "Asks for something no open issue covers.", mode: auto}
        escape: {value: unclear, description: "Can't tell from the text."}
        inputs:
          - {context: issue.md, label: issue}
  transitions:
    - target: closed      # closed is terminal: true
      when:
        verdict: duplicate
    - target: work
      when:
        verdict: new
```

```
E-DECIDER-FLOOR: state "dedupe" field "verdict" value "duplicate": mode auto is not allowed on the transition to "closed": the target is a terminal state
  remedy: set this value's mode to shadow or never; an auto answer can't route to a terminal state, to a state whose default_action requires confirmation, or along a when clause that tests a gate
```

Setting `duplicate` to `never` (or `shadow`) makes it compile; `new` can stay `auto` because `work` isn't terminal. If you want `duplicate` promotable later, route it through a non-terminal state that does the closing instead of straight to `closed`.

At run time koto checks the floor again on the one transition an answer actually matched, so a route the compiler couldn't tie to the field (one that reaches it only through an `evidence.<field>: present` or `vars.*` key) still can't carry an `auto` answer to a terminal state, a confirmation-guarded state, or along a `gates.*` test. Such an answer is recorded and not applied. An `auto` answer also applies only when every declared field on the state qualifies, none is the escape, and exactly one conditional transition matches.

Keys inside the block are strict, so a typo like `thresold:` fails compilation and names the key. The field's own keys stay lenient.

A declared field adds `description` and `value_descriptions` to its `expects` entry in `koto next` and `koto status`. The escape never appears there, and submitting it as evidence is rejected like any other value outside `values`. A template with no `decider` block compiles exactly as before and keeps its `template_hash`.

See `docs/reference/error-codes.md` for each `E-DECIDER-*` message.

#### Promoting an answer to `auto`

Every answer ships in `shadow` or `never`. Don't write `auto` into a new declaration: there's no evidence yet that the decider gets it right. Promotion is a human edit, made after the evidence is in:

1. Ship the template with every answer in `shadow` (or `never` for answers you won't promote). Opted-in users' ledgers collect paired observations: what the decider said, and what the agent then chose.
2. Write a golden fixture file, one JSON object per line: `{"id": "k1", "inputs": {"issue": "..."}, "expected": "duplicate"}`. `inputs` maps each declared input label to its text; `expected` is a value, the escape, or JSON `true`/`false` on a boolean.
3. Run `koto decider report --fixtures <file> --template <template> --state <state>` (add `--field <field>` when the state declares more than one) as an opted-in user. It runs every case through the same request and evaluation code the runtime uses, reads the ledger, and marks each value promotion-eligible or not, naming each condition that failed.
4. Only for a value the report marks eligible, change that answer's `mode` to `auto`, recompile (the floor still applies), and send the edit for review.

A value is eligible when all of these hold:

- at least 10 fixture cases are labelled with it and at least 40 in total (the escape needs none; a boolean needs 10 each for `true` and `false`), and every case got an answer;
- no false positives: no case labelled with another value was answered with this value at or above its threshold;
- macro recall across the values beats always guessing the most frequent label (the majority baseline);
- the ledger holds at least 30 paired observations under the current declaration hash, with at most one disagreement where the decider chose this value;
- no ledger visit where the decider chose this value at or above its threshold was left with `koto next --to` instead of answered;
- the run and the counted consultations used the default endpoint, unless `--include-custom-endpoints` is passed.

The report never changes a mode. It reads the ledger and prints; the edit to `mode` is always yours. `docs/guides/decider-authoring.md` walks the same workflow for a human reader, and `docs/guides/cli-usage.md` has the report's full output and exit codes.

#### Choosing what to declare and promote

The decider sends declared inputs to a third party and, in `auto`, lets its answer route the workflow. Three rules follow:

- **`auto` only on answers whose wrong outcome costs a reversible step.** A misroute someone can walk back (a rewind, a later review state) is acceptable. An answer that leads toward anything a user can't undo isn't, even where the floor doesn't catch it structurally.
- **Inputs carrying externally authored text are weaker promotion candidates.** An issue body, a PR description, or a comment can hold text written to steer the provider. In `shadow` and `never` the worst case is misleading evaluation data; in `auto` a steered answer picks a route. Agreement with agents isn't evidence against this, because both read the same text. Prefer inputs your own tooling computed, like a list of changed paths or a derived fact.
- **Declare the narrowest context key that answers the question.** Opted-in users send each declared input, up to its budget, to a third-party provider, and opting in covers every template they run. If the question needs an issue's title and summary, have an earlier state store just those under their own key rather than pointing at the whole thread.

## Layer 3: Advanced features

### Gates

Gates are preconditions evaluated before any transition fires. A state can have multiple gates -- all must pass before the engine attempts transition resolution.

| Type | Passes when | Required fields |
|------|-------------|-----------------|
| `context-exists` | A key exists in the context store | `key` |
| `context-matches` | Content for a key matches a regex | `key`, `pattern` |
| `command` | A shell command exits 0 | `command` |
| `children-complete` | All child workflows have reached their completion condition | (none required) |
| `request-leg` | A request leg is resolved or abandoned (an open leg blocks; a missing one fails) | `request`, `leg` |

```yaml
gates:
  plan_ready:
    type: context-exists
    key: plan.md
  plan_has_steps:
    type: context-matches
    key: plan.md
    pattern: "^## Step \\d+"
```

`key` and `pattern` both resolve `{{KEY}}` references, so a gate can be scoped to whatever the action beside it wrote:

```yaml
default_action:
  command: 'koto context add {{SESSION_NAME}} {{SESSION_NAME}}-note --from-file note.txt'
gates:
  has_note:
    type: context-exists
    key: "{{SESSION_NAME}}-note"
```

A value substituted into `pattern` is escaped, so it matches itself rather than acting as a regex fragment -- write the regex structure in the pattern and let the variable carry the value. That holds in a character class you opened and under `(?x)` too. An undeclared reference in either field is a compile error, the same as in a gate command.

What the compiler cannot check is the value, since it does not exist yet. Two cases are caught at run time and reported as a gate `error` with the reason attached: a `key` that resolves to something the context store will not accept (empty, or breaking the key rules -- note a value may hold a space, `:`, `@` or `+`, and a key may not), and a `pattern` that resolves to empty, which would otherwise match every input and pass the gate on anything.

#### `children-complete` gate type

The `children-complete` gate waits for child workflows to finish. It discovers children by scanning session headers for workflows whose `parent_workflow` matches the current workflow.

```yaml
gates:
  children-done:
    type: children-complete
    completion: "terminal"        # optional, default "terminal"
    name_filter: "research."      # optional, prefix filter
```

| Field | Required | Description |
|-------|----------|-------------|
| `completion` | No | When a child counts as complete. Default: `"terminal"` (child reached a terminal state). `"state:<name>"` and `"context:<key>"` are reserved for future releases. |
| `name_filter` | No | Prefix filter for child names. Only children whose names start with this prefix are checked. Useful when a parent has multiple fan-out phases with different child name prefixes. |

The compiler rejects unknown completion prefixes. If zero children match the filter, the gate fails (prevents vacuous pass).

When the gate blocks, the blocking condition's `category` is `"temporal"` — the agent should retry later rather than take corrective action.

**Single-state fan-out pattern.** The most common hierarchy pattern puts the directive (telling the agent what to spawn) and the children-complete gate on the same state. The agent reads the directive, spawns children, then polls `koto next` until children finish:

```yaml
states:
  fan_out:
    gates:
      children-done:
        type: children-complete
    transitions:
      - target: converge
        when:
          gates.children-done.all_complete: true
          gates.children-done.needs_attention: false
      - target: triage_failures
        when:
          gates.children-done.all_complete: true
          gates.children-done.needs_attention: true
  converge:
    # ... process child results
  triage_failures:
    # ... retry, skip, or give up
```

This is the one shape to memorize, and every part of it is load-bearing.

**Two conjuncts per branch, not one.** `all_complete: true` is the "the batch has
stopped moving" half; `needs_attention` is the "and here's how it went" half.
Splitting them across branches -- `all_success: true` on one, `needs_attention:
true` on the other -- is rejected at compile time, because the mutual-exclusivity
rule needs the two branches to share a field with differing values, and those two
share none. Repeating `all_complete: true` in both branches gives them the shared
field; `needs_attention` differing across them makes the pair exclusive.

**Two branches, and deliberately no third one for the waiting case.** While
children are still running, `all_complete` is `false`, so the first conjunct
fails on *both* branches and neither matches. The tick doesn't advance: a state
with no `accepts` block stops with `gate_blocked` and `category: "temporal"`, and
a coordinator that also accepts a task list stops with `evidence_required`
carrying the same gate output. Either way the workflow sits still and the agent
ticks again. That stop **is** the wait -- you don't write a transition for it.

**Never guard a branch on a `false` aggregate on its own.** While children are
pending, `all_complete`, `all_success`, and `needs_attention` are *all* `false`.
So a lone `needs_attention: false` branch fires while the batch is still running
and converges on results that don't exist yet. Pairing it with
`all_complete: true`, as above, is what holds it back.

**Don't add a self-loop to "keep polling."** A `gates.children-done.all_complete: false`
transition pointing back at `fan_out` looks like it keeps the agent cycling, but
the engine takes it: it records a `fan_out -> fan_out` transition that moved
nothing, re-evaluates the same gate on the next lap of the advance loop, resolves
to `fan_out` a second time, and now sees a state it has already visited this
tick. `koto next` then fails with `template_error` (exit 3), "cycle detected:
advancement loop would revisit state 'fan_out'" -- every poll, for as long as the
children run. Leaving the transition out gets the wait described above instead.

**Never route the clean branch on `all_complete` alone.** `all_complete` only
says every child stopped. A child that stopped *in failure* satisfies it too, so
a success branch guarded by `all_complete` by itself walks a failed batch
straight into `converge`. That's the second conjunct's whole job. On a state that
also declares `materialize_children`, the compiler catches the omission as
warning W4 -- see [batch-authoring.md](batch-authoring.md) for the full rule.

**The state you route into can read the finished batch.** On a state that
declares `materialize_children`, the tick on which the batch completes
records it: a `BatchFinalized` event and the context key
`batch_final_view`. That happens whichever state the tick ends in, so a
`converge` or summary state reached by one of the branches above can run
`koto context get {{SESSION_NAME}} batch_final_view` for the per-child outcomes.

#### `request-leg` gate type

The `request-leg` gate reads one leg of a koto request and reports what the
session answering it recorded, so a coordinator can wait for another workflow's
result and route on it without the agent relaying anything.

```yaml
gates:
  scope_leg:
    type: request-leg
    request: "{{REQ}}"          # request id; {{VAR}} allowed
    leg: scope                  # leg name; {{VAR}} allowed
    expect:                     # optional: payload key -> allowed values
      outcome: [scoped, declined]
    overridable: false          # recommended
transitions:
  - target: scoped
    when:
      gates.scope_leg.disposition: resolved
      gates.scope_leg.payload.outcome: scoped
    context_assignments:
      pr: "${gates.scope_leg.payload.pr}"
  - target: request_abandoned
    when:
      gates.scope_leg.disposition: abandoned
```

- A literal `request` or `leg` is checked at compile time against `koto request`'s
  id and leg-name rules; a substituted one is checked at evaluation, and a bad
  value makes the gate report outcome `error`. `expect` must be a non-empty map of
  non-empty scalar lists.
- `resolved` and `abandoned` legs pass (so does an unresolved leg on an abandoned
  or closed request, reported as `abandoned`). A `missing` request or leg fails,
  and an arm on `disposition: missing` can still fire. An `open` leg fails with
  `category: "temporal"`: that stop is the wait, so write no arm for it.
- Route on keys inside the payload with `gates.<gate>.payload.<key>` (deeper keys
  work too). A `when` clause on the whole `payload` object is a compile error.
- The gate only reads: it never writes to the request log.
- Declare it `overridable: false`. Its built-in default names no outcome, and an
  override would let an agent claim the child finished. Non-overridable also
  exempts the state from the strict reachability check (see
  [Reachability check](#reachability-check-and-non-overridable-gates)).

### Gate output fields

Each gate type produces structured output that the engine injects into the evidence map under the `gates.<gate_name>` namespace. Use these fields in `when` conditions to route on gate results.

| Gate type | Field | Type | Meaning |
|-----------|-------|------|---------|
| `command` | `exit_code` | number | Process exit code. `0` = passed; positive = failed; `-1` = timed out or spawn error. |
| `command` | `error` | string | Empty on normal pass or fail. `"timed_out"` on timeout. OS error message on spawn failure. |
| `context-exists` | `exists` | boolean | `true` if the key was found in the context store. |
| `context-exists` | `error` | string | Empty on normal pass or fail. Carries the reason when the store is unavailable, or when `key` is not a usable context key -- the same wording `koto context exists` prints for that key. |
| `context-matches` | `matches` | boolean | `true` if the content at `key` matches `pattern`. |
| `context-matches` | `error` | string | Empty on normal pass or fail. Carries the reason when the store is unavailable, when the pattern is invalid, or when `key` is not a usable context key. |
| `children-complete` | `total` | number | Total number of matching children. |
| `children-complete` | `completed` | number | Children in a terminal state (success + failure + skipped). |
| `children-complete` | `pending` | number | Children not yet terminal (covers both "not yet spawned" and "spawned and running"). |
| `children-complete` | `success` | number | Terminal children whose final state is not flagged `failure: true` or `skipped_marker: true`. |
| `children-complete` | `failed` | number | Terminal children whose final state carries `failure: true`. |
| `children-complete` | `skipped` | number | Terminal children whose final state carries `skipped_marker: true` (synthesized when a dependency failed). |
| `children-complete` | `blocked` | number | Tasks that declare `waits_on` dependencies whose upstream children are non-terminal. |
| `children-complete` | `spawn_failed` | number | Tasks the scheduler could not spawn (template resolve errors, collisions, I/O). |
| `children-complete` | `all_complete` | boolean | `pending == 0 AND blocked == 0 AND spawn_failed == 0`. Gate passes when true. |
| `children-complete` | `all_success` | boolean | `all_complete AND failed == 0 AND skipped == 0 AND spawn_failed == 0`. The clean-completion route guard. |
| `children-complete` | `any_failed` | boolean | `failed > 0`. |
| `children-complete` | `any_skipped` | boolean | `skipped > 0`. |
| `children-complete` | `any_spawn_failed` | boolean | `spawn_failed > 0`. |
| `children-complete` | `needs_attention` | boolean | `any_failed OR any_skipped OR any_spawn_failed`. Route to retry / analysis states on this boolean. |
| `children-complete` | `children` | array | Per-child detail: `[{"name", "state", "complete", "outcome", ...}]`. Each entry carries `outcome` (`success \| failure \| skipped \| pending \| blocked \| spawn_failed`); failed entries add `reason` (the child's `failure_reason` context key, else its state name), `failure_mode` (the state name) and `reason_source` (`"failure_reason"` or `"state_name"`, naming which), or, for a child ended with `koto cancel`, `reason` and `reason_source` `"cancelled"` and no `failure_mode`; skipped entries add `skipped_because` (direct blocker), `skipped_because_chain` (all unique failed ancestors, closest-first), and `reason_source: "skipped"`; blocked entries add `blocked_by` (non-terminal `waits_on` entries). |
| `children-complete` | `error` | string | Empty on normal evaluation. Error message on backend failures. |
| `request-leg` | `found` | boolean | `true` when the request and leg exist and were read. |
| `request-leg` | `disposition` | string | `open`, `resolved`, `abandoned`, or `missing`; empty when the gate errored. |
| `request-leg` | `bound` | boolean | Whether a session is bound to the leg. |
| `request-leg` | `source` | string | For a resolved leg: `promoted`, `explicit`, or `refused`. Empty otherwise. |
| `request-leg` | `status` | string | The result's `status` (`success`, `failure`, `skipped`); empty until resolved. |
| `request-leg` | `final_state` | string | Terminal state a promoted result came from; empty for explicit and refused results. |
| `request-leg` | `template` | string | The bound session's template source file name; empty for explicit and refused results. |
| `request-leg` | `outcome` / `step` / `reason` | string | The payload's string keys of the same names; empty when absent or not a string. |
| `request-leg` | `valid` | boolean | Resolved, payload is an object, and every `expect` key carries a listed value (extra keys are fine). |
| `request-leg` | `payload` | object | The result's payload, or `{}`. Route on keys inside it: `gates.<gate>.payload.<key>`. |
| `request-leg` | `error` | string | Why the leg couldn't be read; empty on a normal read. |
| `request-leg` | `promoted_by` | object | Who wrote the result, as koto saw it: `{"harness_id", "anchor", "label": "observed"}`, with `"unknown"` for a value it couldn't read. Present only once the leg has a stamped result. Outside the gate's schema: a `when` clause can't read it and an `override_default` doesn't list it. |

`passed` is not a field name in any gate type. Don't use it in `when` conditions.

### `poll:` — a command gate koto waits on

A check that settles later than the tick that asks about it (CI on a pull
request is the common case) can be a polling gate. Its command exits 0 when
the check is done, a pending code (75, `EX_TEMPFAIL`, unless you set
`pending_exit_code`) while it's still running, and anything else when it
failed:

```yaml
gates:
  ci:
    type: command
    command: "{{PLUGIN_ROOT}}/scripts/ci-status.sh"
    timeout: 60            # one run; unchanged
    poll:
      interval_secs: 30    # wait between runs, at least 1
      timeout_secs: 3600   # the whole wait, at least 1
      hold_secs: 240       # optional, default 0: how long one koto next keeps re-running
      pending_exit_code: 75  # optional, 1-255
```

Every tick runs the command once; while it says pending, koto re-runs it every
`interval_secs` for at most `hold_secs` of that tick, and never starts a run
past the deadline. The deadline is `timeout_secs` after the gate's first run
since the latest entry into the state, so each entry (a self-transition
included) starts a new wait. Set `hold_secs` to what the agent's harness lets
one command run for; with 0 the tick returns after one run.

What the agent sees: pending is a `temporal`, non-actionable blocking
condition with `status: "pending"`, no `failure`, and a `poll` object whose
`retry_after_secs` says when to tick again. Failed is the usual corrective
command-gate failure. Still pending when the deadline passes is `timed_out`,
with a finding saying so. The gate's routable output is unchanged
(`gates.ci.exit_code` is 75 while pending), so route the done case on
`exit_code: 0` and leave pending to block.

Compile-time rules: `poll:` only on `command` gates; `interval_secs` and
`timeout_secs` at least 1; `hold_secs` no more than `timeout_secs`; not in a
state whose `default_action` declares `polling:`. The command is yours: koto
knows no forge and holds no credential, so a script over your forge's CLI
(mapping "pending" to the pending code) is what makes this a CI wait.

### `decider-check` — grading the agent's work against closed criteria

A `decider-check` gate asks an opted-in user's decider whether a slice of what
the agent produced meets a few closed criteria. Its command prints the slice;
each criterion is one question with a pass, a fail and an escape:

```yaml
gates:
  comment_reasons:
    type: decider-check
    command: "git diff --unified=2 --no-color {{BASE}} -- ':(exclude)*.md'"
    timeout: 20           # optional, seconds, as for command gates
    max_bytes: 2560       # optional, 1-8192, default 2560
    label: change         # optional, default artifact
    criteria:
      comment_reason:     # the rule_id: opaque, unique on the state
        rule_ref: "https://example.org/rules/comment-reason"
        question: "Does every comment this change adds record why the code is shaped this way?"
        pass: "Each added comment gives a reason the code can't show."
        fail: "At least one added comment restates what the code does."
        escape: "The change adds no comment, or it can't be judged."
        threshold: 0.9    # optional, 0.5-1.0
        mode: shadow      # optional: shadow (default) or veto
```

A check only ever vetoes. A criterion in `veto`, for a user whose effective
decider mode is `auto`, blocks the state on a `fail` verdict only. A
missing or malformed verdict is never read as a pass: the criterion falls
back to the agent, in veto and in shadow. The check is `pending` and the
agent is shown the criterion's `question` and its `pass`, `fail` and
`escape` descriptions, so write them for the agent as well as the decider;
the agent answers with `koto decider answer`, and its `fail` blocks in veto
(see `docs/guides/decider-authoring.md`). A pass, an escape and an empty or whitespace-only slice (not
graded, nothing asked) never block, and a pass
never advances anything. In `shadow` nothing blocks and every verdict
is recorded. For users who aren't opted in, the state behaves as if the check
weren't declared. A blocking check stops the state even when it accepts
evidence; the agent's way past a wrong verdict is `koto overrides record`.

Compile-time rules (`E-DECIDER-CHECK-*`): a non-empty command; each criterion
needs `rule_ref`, `question`, `pass`, `fail` and `escape`; at most four
criteria across a state's decider checks, each `rule_id` once; a decider check
can't be `overridable: false`, can't `poll:`, and no `when`, `skip_if` or
context assignment may read its output. `max_bytes`, `label` and `criteria`
belong to decider checks only. koto also refuses to load a compiled template
whose decider check has lost its criteria (`E-DECIDER-CHECK-SPEC`), so a
session never starts or resumes on it; compile the template again from its
source. The full reference is `docs/guides/decider-authoring.md` ("Checking
the agent's work").

#### Unit mode: grading each item on its own

A check whose output is a list of items (acceptance criteria, sections,
findings) can grade each one apart with `units: jsonl`. The command then prints
one JSON object per line, `{"key": "ac-1", "text": "...", "document": "prd",
"section": "acceptance-criteria"}`, where `key` and `text` are required and
`document` and `section` are optional. Each unit is graded against each
criterion on its own, and only that unit's text is sent:

```yaml
gates:
  acceptance:
    type: decider-check
    command: "cat units.jsonl"
    max_bytes: 512             # now the budget for one unit's text
    units: jsonl
    max_units: 8               # optional: grade at most this many units
    unit_document: prd         # optional: the label the run journal exports
    unit_section: acceptance-criteria
    criteria:
      ac_binary:
        rule_ref: "https://example.org/rules/ac-binary"
        question: "Can this acceptance criterion be checked pass or fail with no judgment?"
        pass: "It names one observable outcome a tester can check."
        fail: "It needs judgment, or names no observable outcome."
        escape: "It isn't an acceptance criterion."
        mode: veto
        summary: "State one observable outcome per criterion."     # optional, 1-300 bytes
        rule_text: "Each acceptance criterion names one observable outcome a tester can check without judgment."  # optional, 1-4096 bytes
```

- **The unit bound.** One `koto next` sends at most 32 unit consultations, a
  budget apart from the four-consultation cap routing and single-slice checks
  share. The compiler sums `max_units` times criteria over a state's unit-mode
  checks and refuses more than 32. A check without `max_units` gets the
  default share: 32 divided by the criteria across the state's unit-mode
  checks, rounded down (16 for a two-criterion check alone), or of what the
  checks declaring `max_units` leave. Units past the cap fall back with
  `unit_limit`.
- **Per-unit outcomes.** A failing unit gives an error finding whose `unit`
  names it, and `output.units` lists every printed unit in order with the
  criteria it `failed`, is `awaiting` on, or the agent answered. A unit over
  `max_bytes`, or one the decider gives no verdict for, falls back to the agent
  alone; its waiting finding's command carries `--unit <key>`. An empty unit
  isn't graded. A line that isn't such an object, a key outside the name shape
  below (one starting with `-`, say), or a key printed twice fails the
  extraction (`extraction_failed`) and names no unit.
- **The labels.** `unit_document` and `unit_section` are names (letters,
  digits and `._:/@-`, 1 to 128 bytes, not starting with `/`, `~` or `-`). The
  run journal exports them in place of what the extraction printed, which it
  only ever exports as a digest. They don't move the declaration hash.
- **The rule coming back.** A veto criterion that fails hands its rule back in
  the blocking condition's `rules`: `summary` on the first failing evaluation
  of that check and rule in the visit, `rule_text` on every one after it. A
  criterion declaring only one gets that one; declaring neither adds nothing.
  Shadow criteria deliver nothing. Both texts work on single-slice checks too.

`max_units`, `unit_document` and `unit_section` belong to unit-mode checks
only (`E-DECIDER-CHECK-UNITS`); an empty or over-long `summary` or `rule_text`
is `E-DECIDER-CHECK-RULE`.

### Findings: telling the agent why a check failed

A failed `command`, `context-exists` or `context-matches` gate, and a failed `default_action`, carry a `failure` object on their blocking condition beside `output`. It holds `findings`, `findings_truncated`, and for command gates and actions the `captured` streams. None of it is routable: `when` clauses, `override_default` and recorded overrides see only the fields in the table above.

A check gets one finding for free. When it fails without reporting an `error` finding, koto writes one: `rule_id` is the gate's name (or `__action__`), `level` is `error`, and the message is the last non-blank stderr line, else the last non-blank stdout line that isn't a finding line, else a sentence koto writes (`command exited with status 1`, `context key 'plan.md' is not set`).

A command that knows more prints one finding per line to **stdout**, prefixed with `::koto-finding::` and followed by exactly one JSON object:

```text
::koto-finding::{"rule_id":"E501","level":"error","message":"line too long (104 > 88)","path":"src/app.py","line":12,"column":89,"rule_ref":"https://docs.example.org/rules/E501"}
::koto-finding::{"rule_id":"W291","level":"warning","message":"trailing whitespace","path":"src/app.py","line":40}
```

| Key | Required | Type | Meaning |
|---|---|---|---|
| `rule_id` | Yes | non-empty string | What the finding violated. Opaque to koto |
| `level` | Yes | `"error"`, `"warning"` or `"info"` | Severity. Doesn't change whether the check passes |
| `message` | Yes | string | The rule's message |
| `path` | No | string | Where the problem is |
| `line` | No | integer, 1 or more | Only with `path` |
| `column` | No | integer, 1 or more | Only with `line` |
| `rule_ref` | No | string | Pointer to the rule's full text. Agents aren't told to fetch it |
| `effect_landed` | No | boolean | The check's own claim that the change it judged was recorded; koto fills it in otherwise |

The prefix must start the line and the object must be the only thing after it. A missing required key, a wrong type, an empty `rule_id`, an unknown `level`, or a `line` without `path` (or `column` without `line`) makes the whole line ordinary output. `null` counts as absent and unknown keys are ignored. Standard error is never read for findings, finding lines stay in the captured text, and a check that exits 0 returns no `failure` whatever it printed. The exit status decides pass or fail, not the levels. A passing check's `warning` findings still reach the agent, under the response's top-level `advisories`, without blocking, so `warning` is the level for something the agent should see but needn't fix to move on; `info` stays out of the response.

Emit these lines from a wrapper -- `jq` over a linter's JSON output, a few lines of Python -- rather than hand-built `echo`, so the JSON is always valid. Caps, ordering past 100 findings, `message_source` and `effect_landed` are in the [`default_action` authoring guide's Reporting findings section](../../../../../docs/guides/default-action-authoring.md#reporting-findings), which applies to gates as well as actions. You own what your checks print: koto redacts only the credentials it knows about, and the agent reads findings as data, not instructions.

#### Saying "not ready" (telemetry only)

A check whose input wasn't there to judge yet (no pull request open, no body written) can say so, for telemetry, in either of two ways:

- print a line that starts with `::koto-not-ready::` on **stdout**; anywhere else in a line, or indented, it's ordinary output;
- on a `command` gate, list the exit codes that mean it in `not_ready_exit_codes` (1 to 255; refused on other gate types):

```yaml
gates:
  pr_body:
    type: command
    command: ./check-pr-body.sh
    not_ready_exit_codes: [2]
```

Either one marks the evaluation `not_ready` in its run-journal record and nothing more: the outcome, routing, overrides and the fallback finding are exactly what they'd be without it. A check that echoes text it didn't write (a PR body, a commit message) should prefix those lines so none starts with `::`.

#### Reporting rule deliveries (telemetry only)

A `command` gate's check that hands the agent a rule's text, or declines to, can say so with one stdout line per rule:

```
::koto-rule-delivered::{"rule_id":"pr-body/one-separator","extent":"full","delivery":"refused"}
```

The object takes exactly three keys: `rule_id` (non-empty), `extent` (`summary` or `full`) and `delivery` (`printed` or `refused`). Any other shape, or the prefix anywhere but at the start of the line, is ordinary output. koto keeps each valid line on the gate's evaluation and, once the `koto next` response has printed, records a `rule_delivered` event for it. Nothing else changes: the outcome, routing and findings are the same with or without the line.

### Routing on gate output (`gates.*` paths)

Reference gate output in `when` conditions using `gates.<gate_name>.<field>`. When at least one `when` clause on a state references a `gates.*` key, the engine injects gate outputs and resolves transitions automatically -- no agent action is needed.

**`command` gate routing on exit code:**

```yaml
states:
  check:
    gates:
      ci_check:
        type: command
        command: "cargo test"
    transitions:
      - target: passed
        when:
          gates.ci_check.exit_code: 0   # gate passed
      - target: failed
        when:
          gates.ci_check.exit_code: 1   # gate failed with exit code 1
```

The engine evaluates `ci_check`, injects `gates.ci_check.exit_code` and `gates.ci_check.error` into the evidence map, and resolves the matching transition. No agent submission required.

**`context-exists` gate routing on existence:**

```yaml
states:
  await_doc:
    gates:
      doc_check:
        type: context-exists
        key: research/lead.md
    transitions:
      - target: proceed
        when:
          gates.doc_check.exists: true    # key present, advance
      - target: await_doc                 # self-loop: wait for the key
        when:
          gates.doc_check.exists: false
```

**When presence gating is the wrong gate.** A `context-exists` gate answers "is
this key here", never "is what is here current". That is sound only when the key
cannot survive from one evaluation of the gate into another, by any path.

The example above is sound: the key does not exist yet, and the state waits for
it to appear. It stops being sound as soon as the state can be re-entered after
the key was written — a review phase that loops back to `implementation` on a
failure and then walks forward into itself again, say. On re-entry the gate finds
the *previous* round's artifact, reports `exists: true`, and the state advances on
work that predates the fix.

Note "by any path" is doing real work in that sentence. It is a property of the
key, not the state: a state entered exactly once can still read a stale key, if
an upstream state that wrote it sits on a cycle.

Two ways out, and the choice matters:

- **`koto context remove <session> <key>` on the loop-back edge.** The key goes
  away, so the gate reports absent and the state cannot advance until something
  writes a fresh one. This is the direct answer, and it is content-agnostic —
  it works whatever the artifact looks like, including markdown.
- **Gate on content with `context-matches` instead**, and overwrite the key with
  a value the pattern rejects. Works when the artifact has a shape you can write
  a pattern against, and couples the gate to that shape.

What does **not** work is overwriting the key while keeping `context-exists`.
`context add` replaces content but leaves the key present, so the gate is
satisfied by the replacement and the state advances against whatever you wrote.

**Path format rules:**

- Exactly three dot-separated segments: `gates.<gate_name>.<field>`. The one
  exception is a `request-leg` gate's `payload`, routed by key:
  `gates.<gate_name>.payload.<key>[.<key>...]`.
- `<gate_name>` must be declared in the same state's `gates` block.
- `<field>` must be a valid output field for that gate type.
- The compiler enforces all three rules (D3 check) and rejects malformed paths.
- Agents can't submit evidence with a `gates.*` key -- the engine rejects it.

### `override_default` on gate declarations

Add `override_default` to a gate to control what value the engine uses when an operator records an override with `koto overrides record`. It must be a JSON object matching the gate type's output schema exactly.

```yaml
gates:
  ci_check:
    type: command
    command: "cargo test"
    override_default:
      exit_code: 0
      error: ""
```

When `koto overrides record` runs, the value to inject is resolved in this order:

1. `--with-data @<file>` (or the JSON inline) supplied on the command line (highest priority)
2. `override_default` declared on the gate
3. Built-in default for the gate type (lowest priority)

Built-in defaults by gate type:

| Gate type | Built-in default |
|-----------|-----------------|
| `command` | `{"exit_code": 0, "error": ""}` |
| `context-exists` | `{"exists": true, "error": ""}` |
| `context-matches` | `{"matches": true, "error": ""}` |
| `children-complete` | `{"total": 0, "completed": 0, "pending": 0, "success": 0, "failed": 0, "skipped": 0, "blocked": 0, "spawn_failed": 0, "all_complete": true, "all_success": true, "any_failed": false, "any_skipped": false, "any_spawn_failed": false, "needs_attention": false, "children": [], "error": ""}` |
| `request-leg` | `{"found": true, "disposition": "resolved", "bound": true, "source": "promoted", "status": "", "final_state": "", "template": "", "outcome": "", "step": "", "reason": "", "valid": true, "payload": {}, "error": ""}` |

Every built-in type has a built-in default, so `koto overrides record` always succeeds for them without `--with-data` or `override_default`. Setting `override_default` is useful when you want a specific non-passing value injected (for example, a known exit code that triggers a particular routing branch).

The compiler validates `override_default` at compile time (D2 check): all required fields must be present, no extra fields, and each value must match the expected type.

### Override commands

When a gate is blocking and can't be resolved normally, an operator can record an override to unblock it:

```bash
# Override a gate using the built-in or declared default
koto overrides record <session-name> --gate <gate-name> --rationale "<reason why>"

# Override with an explicit value (takes priority over override_default and built-in),
# written to a file rather than passed inline
OV=$(mktemp -d)
printf '%s\n' '{"exit_code": 0, "error": ""}' > "$OV/override.json"
koto overrides record <session-name> --gate <gate-name> --rationale "<reason why>" \
  --with-data @"$OV/override.json"
rm -rf "$OV"

# List all overrides recorded in the session
koto overrides list <session-name>
```

`--rationale` is required. `--with-data` is optional. The override is epoch-scoped -- it applies until the next state transition and is then superseded. The override is recorded in the session event log and appears in `koto overrides list` output even after a rewind.

In `koto next` responses, `blocking_conditions[].agent_actionable` is `true` for all four built-in gate types, signaling that `koto overrides record` is available -- unless the gate is declared `overridable: false`.

### `overridable: false` on gate declarations

Declare `overridable: false` on a gate that must never be forced: one whose output decides progress, a merge, or a report that nothing downstream re-checks. The rule of thumb: a gate that routes on a context key your own `default_action` script wrote should be non-overridable, or an override lets the agent supply the value the script exists to produce. It works on every gate type.

```yaml
gates:
  verdict:
    type: context-matches
    key: merge.verdict
    pattern: "^ready$"
    overridable: false
```

For such a gate, `koto overrides record` exits 2 with the typed code `gate_not_overridable` whatever `--with-data` holds, and appends nothing; `blocking_conditions[].agent_actionable` is `false`; `koto next` ignores any override already in the log for it and evaluates the gate for real; and `koto next --to <target>` evaluates it when the edge to the target depends on it, refusing with `gate_blocked` when its result doesn't satisfy that edge (the full rule is under "Directed transitions and non-overridable gates" in koto's CLI usage guide).

The field defaults to `true` and is omitted from the compiled JSON when `true`. Compile errors:

- `overridable` that isn't a YAML boolean (`overridable: "no"`, `overridable: no`).
- `override_default` on a gate with `overridable: false` -- no override could ever apply it.
- Any unknown key on a gate (for example the misspelling `overrideable`), named with its state and gate.

### Reachability check and non-overridable gates

Strict compilation checks every state whose transitions route only on `gates.*`
keys: with each gate set to its override value (`override_default`, else the
built-in default), at least one of those pure-gate transitions must fire, or the
compile fails with `no transition fires when all gates use override defaults`.
The point is that an override must be able to move a stuck state; the usual fix
is an `override_default` that selects an arm.

Transitions whose `when` clause references an `overridable: false` gate are left
out of the check, and a state whose pure-gate transitions all reference one is
exempt, because no override can ever apply to such a gate. Transitions on
overridable gates are still checked, even on a state that also has a
non-overridable gate. This is what lets a non-overridable `request-leg` gate
routed on `payload.outcome` values, or a non-overridable `context-matches` gate
routed only on `matches: false`, compile strictly.

### Combining gates and evidence routing

Gates and `accepts` blocks work together on the same state. Use mixed `when` conditions -- combining `gates.*` fields and agent evidence fields -- when you want the engine to verify both a gate result and an explicit agent decision before advancing.

```yaml
states:
  review:
    gates:
      lint:
        type: command
        command: "cargo clippy --quiet"
    accepts:
      decision:
        type: enum
        values: [approve, reject]
        required: true
    transitions:
      - target: merge
        when:
          gates.lint.exit_code: 0   # lint must have passed
          decision: approve          # agent must approve
      - target: revise
        when:
          decision: reject           # agent rejects regardless of lint
```

The `merge` transition fires only when lint exited 0 AND the agent submitted `{"decision": "approve"}`. The `revise` transition fires on rejection regardless of the lint result. States using mixed routing must declare an `accepts` block for the agent evidence fields.

### D5 diagnostic and `--allow-legacy-gates`

If a state has gates but none of its `when` clauses reference a `gates.*` key, the compiler rejects it in strict mode with a D5 error:

```
state "preflight": gate "config_exists" has no gates.* routing
  add a when clause referencing gates.config_exists.exit_code, gates.config_exists.error, ...
  or use --allow-legacy-gates to permit boolean pass/block behavior
```

**Fix:** add transitions with `gates.<name>.<field>` conditions as shown in the examples above.

**Escape hatch during migration:** if you're working with a template that predates `gates.*` routing, compile it with `--allow-legacy-gates` to suppress D5 temporarily:

```bash
koto template compile --allow-legacy-gates <template-path>
```

This flag is transitional. New templates should always use `gates.*` routing and won't need it.

`koto init` always runs in permissive mode and never requires the flag -- it emits a warning for legacy-gate states and initializes anyway.

### Compiler validation for `children-complete`

The compiler validates `children-complete` gate fields at compile time:

- `completion` must use a recognized prefix: `"terminal"` (the only one shipped so far), `"state:<name>"`, or `"context:<key>"`. Unknown prefixes are rejected.
- `name_filter` is optional. `{{KEY}}` references in it are validated like any other, so one naming a variable you never declared is refused at compile time; the prefix match itself happens at runtime, and a filter that resolves to an empty string is refused there.
- Like all gate types, `children-complete` gates must have corresponding `gates.*` when-clause routing or the D5 check will fail.

### `default_action` — a command the engine runs

A state can declare a command koto runs itself, on entering the state, before that state's gates are evaluated. It's how a workflow does the mechanical step instead of writing prose asking the agent to do it and then gating on whether it did.

**Action, gate, or prose.** All three run commands, and they answer different questions. A **gate** is for a command whose *result* is the question -- the workflow must not proceed until something is objectively true; a gate routes on its output and carries nothing forward. A **`default_action`** is for a command whose *effect or output* is the point, and `capture_stdout_as` is what carries the output into later states. **Prose in the directive** hands the command to the agent, which is the right answer whenever the rule below puts it there, and a reasonable answer any time the step needs judgment the engine can't apply.

**Read the rule before writing one.** The [default_action authoring guide](../../../../../docs/guides/default-action-authoring.md) states which commands the engine may run, with worked examples on both sides. In one line: *does the command's risk live in a bad success, or only in a bad failure?* A command whose successful exit is itself the irreversible, externally visible event -- `gh pr create`, `gh pr comment`, `gh pr ready` -- stays with the agent permanently, because no signal arriving afterward can un-fire it. A command whose only irreversibility is local and repairable is engine-runnable; its bad-failure risk is what the failure path below exists to answer.

```yaml
states:
  detect:
    default_action:
      command: git rev-parse --abbrev-ref HEAD
      capture_stdout_as: BRANCH
      fallback: "Read the branch name yourself and carry on with it."
    transitions:
      - target: write_up
```

| Field | Required | Type | Meaning |
|---|---|---|---|
| `command` | Yes | string | The command line, passed to `/bin/sh -c` as a single string |
| `capture_stdout_as` | No | string | A name the command's trimmed stdout is delivered under, readable by later states |
| `capture_allow_empty` | No | bool | With `capture_stdout_as`: deliver an empty output as the empty string instead of failing the tick |
| `fallback` | No | string | Prose the agent reads when the action fails. Spliced onto `directive` after substitution, so write it as literal text |
| `working_dir` | No | string | A **relative** path under the session's execution anchor. An absolute literal is a compile error |
| `requires_confirmation` | No | bool | After a *successful* run, stop for confirmation before transitioning |
| `polling` | No | map | `interval_secs` + `timeout_secs`. Re-runs the command on an interval, re-evaluating the state's gates between runs, until they pass or `timeout_secs` expires |
| `pool` | No | string | A host pool the action runs under, written literally (`test-suite`). Only the machine's operator sizes it; a pool their config doesn't define is no limit. See [Host pools and background actions](#pool-and-background--host-pools-and-long-commands) |
| `background` | No | bool | Run the command through a detached runner that outlives the tick. Needs `timeout_secs` |
| `timeout_secs` | With `background` | integer | A background run's time limit, 1 to 86400 seconds. Refused without `background: true` |

**Invocation.** One `/bin/sh -c` argument, in its own process group, with standard input at end of file. It does not inherit the environment of the `koto next` process: it runs in a cleared environment holding the live values of koto's default list and the template's `pass_env:` names, the `PATH`, `HOME` and `XDG_CONFIG_HOME` recorded when the session was created, and `KOTO_TICK_SESSION` and `KOTO_SESSIONS_BASE`. See [`pass_env:`](#pass_env--variables-a-command-reads). Every single run gets 30 seconds and that isn't configurable -- `polling`'s `timeout_secs` bounds how long koto keeps retrying, not how long one attempt may take. A command that can't finish in 30 seconds isn't one the engine can run. `{{VARIABLE}}` references are substituted in the shell-safe form before the shell sees the string; quote the reference when a value must stay one argument.

**When it runs.** Whenever the advance loop enters the state on a tick carrying no evidence for it. A tick that submits evidence skips the action -- which is how confirming doesn't re-run the command. Every other tick that reaches the state runs it again, gate-blocked retries and self-loops included, so the command must be safe to re-run (`mkdir -p`, not `mkdir`).

**Where it runs.** At the session's execution anchor, not the directory `koto next` was typed in. `working_dir` moves one action to a subdirectory: an absolute value is refused before any join, then the value is joined to the anchor, then canonicalized and refused if it escaped via `..`. The anchor guarantees the directory a workflow's commands *start* in, checked on every tick. It does not bound what an authorized command can reach once running -- a command is still free to name absolute paths or change directory -- so don't author as if it did, and don't describe it to anyone else as if it did.

**What it must not do.** Call `koto next`. A command runs inside a tick, and a tick started from inside one advances the session while the outer tick goes on reporting the state it started with -- the caller gets a wrong answer, not a missing one. koto refuses the nested call with the `nested_invocation` error code, so an author who reaches for it finds out immediately rather than shipping a workflow that lies. The refusal is scoped to the process tree, so it covers a tick on any session, not just this one. Every other `koto` subcommand is fine from a command; `koto context` reads and writes in particular are a supported pattern. This applies to command gates too. One caveat if you write a command that detaches: koto sets the marker in every command's environment, whatever the command starts gets it too, and nothing checks that the tick is still running, so a process that escapes the process-group kill at timeout keeps it and gets refused by a tick that already exited. The message names the way out; not leaving processes behind a command is the better answer.

**Its output.** Every run appends a `default_action_executed` event with the command, exit code, both streams (known credentials already replaced by `[REDACTED:<source>]` markers), and a `truncated` flag; each stream is bounded at 64KB. On a successful run with no `capture_stdout_as`, that log entry is where the output ends -- the agent never sees it.

**When it fails.** The tick stops at the state that ran the command, in an ordinary blocked response (not an error envelope) carrying a condition named `__action__` whose `output` holds the command, `failure_kind`, both streams, and `state`, and whose `failure` object holds the action's findings (see [Findings](#findings-telling-the-agent-why-a-check-failed)). `exit_code` is present only for `nonzero_exit`. Route on `failure_kind`: `nonzero_exit`, `spawn_failed`, `timed_out`, `wait_failed`, `capture_failed`. The state's `fallback` prose rides the `directive`. It all arrives in the tick that ran the command.

`__action__` is a reserved condition name, so `agent_actionable` is always `false` on it and the compiler rejects any state that declares a gate called `__action__`. A caller can therefore tell an action failure from a gate failure by name alone, and never has to wonder which one it's looking at.

**Its gates do not evaluate after it fails.** A state's gates judge the work its action did, and the action didn't happen. Running them anyway would let a passing gate carry the workflow past a failed command. This holds for a state with no gates at all, which is the case that detected nothing before. Failure is classified ahead of `requires_confirmation`, so a failing action stops as a failure whether or not the flag is set.

#### `capture_stdout_as`

The declared name carries the command's trimmed stdout to states entered after it ran -- in a later tick, and in the same tick when the engine auto-advances through to the reading state.

The name is its own declaration and deliberately does **not** go in the `variables:` block: a declared variable is materialized by `koto init`, so a run that never entered the producing state would render the reference as an empty string. The compiler validates `{{KEY}}` references against the union of the variables block, every state's capture name, and the runtime names, and rejects a capture name colliding with a declared variable, a reserved runtime name, or another state's capture.

Read it anywhere a variable can be read: a later directive or details section, a `vars.NAME: {is_set: true}` when-clause (against a capture, `is_set` answers "has the producing command run yet"), a gate command, a later action command.

Two bounds apply and they do different jobs. **64KB per stream** bounds what the response and event log carry. **4096 bytes** bounds what a capture may deliver, measured after trimming -- far smaller because a captured value is a token landing in prose and possibly a shell word, not a transcript.

Delivery fails four ways (three under `capture_allow_empty: true`, below), all of them action failures with `failure_kind: "capture_failed"` and a `capture_error` object naming the case: the trimmed output is `empty`, it held a known credential that koto replaced with a `[REDACTED:<source>]` marker (`redacted`, with `source` naming where the credential came from), it is `too_large` (over 4096 bytes), or it holds a `disallowed_character` -- the same allowlist declared variables pass, `^[a-zA-Z0-9._/:@+ \-]*$`, which forbids newlines and so makes multi-line capture unrepresentable. A skip would be a silent drop, and it would move the error to the reading state where the message names a variable instead of the command that failed to produce it.

**`capture_allow_empty: true`** turns the `empty` case into a value: an output that is empty once trimmed is delivered as the empty string, so a directive that interpolates the name renders nothing in its place. Use it for a command whose silence is an answer, such as one that prints a rule only for some runs. A non-empty output still takes every other check, and without the flag an empty output fails exactly as described above. The compiler refuses the flag on an action with no `capture_stdout_as`.

```yaml
  changelog_rule:
    default_action:
      command: ./changelog-rule.sh
      capture_stdout_as: CHANGELOG_RULE
      capture_allow_empty: true
```

Reading a name the run never delivered stops the tick with the `capture_unset` error code rather than rendering an empty string or a raw `{{NAME}}` token. That covers a state's own action: a `{{NAME}}` in `command` or in `working_dir` is checked before either is substituted, so the token never reaches `sh -c` and nothing is spawned. It is a stop and not an action failure, so `fallback` prose is not delivered for it.

It covers a state's gates the same way, across every field a gate substitutes — `command`, `key`, `pattern` and `name_filter`. Every field of every gate is checked before any of them is substituted, so nothing is handed to `sh -c`, no context key is read and no regex is compiled. It is a stop rather than a gate error for the reason it is a stop rather than an action failure: gate output is injected into the evidence map whatever the outcome, so a `when` clause could route past a gate error with the value still unset.

One ordering follows from where the check sits, and it is worth knowing when you write a gate against a value the same state produces. A state's gates are resolved after its action has run, so a gate reading that action's own `capture_stdout_as` name resolves normally. Under a **polling** action it does not: the gates are resolved on the way in, before the command has finished, so the value cannot exist yet and the gate is refused. Write such a check into the state that consumes the value rather than the one that produces it.

Lifetime: re-entering the producing state runs the command again and the later value wins; two states declaring the same name is a compile error; a `koto rewind` past the producing state **leaves the value in place**, because a rewind appends an event and truncates nothing; a captured value holding a `{{...}}` token is never re-expanded; and a capture is delivered on a tick that stops for confirmation as well as one that advances.

#### `pool` and `background` — host pools and long commands

A command that loads the machine -- a test suite, a full build -- can name a host pool, so only as many sessions on one machine run it at once as the operator allows:

```yaml
  test:
    default_action:
      command: "cargo test --locked"
      pool: test-suite
      background: true
      timeout_secs: 3600
    transitions:
      - target: review
```

**`pool`.** 1 to 63 characters of lowercase letters, digits and hyphens, starting with a letter or digit, written literally: `{{POOL}}` is refused. The template never sizes the pool: `size`, `claim_secs`, `lapse_secs` and `wait_secs` under a state or its action are compile errors, because only the user config (`[pools.<name>]`) defines a pool. Where no such table exists the action runs as if `pool` weren't there, so naming a pool in a shared template is safe. Where it exists and is full, the tick stops with a temporal `__pool__` condition (`status: "queued"`) before the command and before the gates, and a later tick runs the action once the session's turn comes. Nothing fails.

**`background: true`.** For a command longer than the 30-second action limit. The first tick starts it through a detached runner and returns at once; later ticks report a temporal `__action__` condition with `status: "running"` (or `orphaned`, when the runner died but processes of the run live on) until it ends; the tick after that delivers `capture_stdout_as`, evaluates the gates and advances, or fails the action with `nonzero_exit`, `timed_out` or `lost`. A pooled background run keeps its slot until every process of the run has exited. It needs `timeout_secs` (1 to 86400; the operator's `[background] max_timeout_secs`, 7200 by default, may cut it, which the running report shows as `timeout_capped: true`), and can't be combined with `polling` or `requires_confirmation`. A background action without `pool` runs detached without a slot. Like any action, the command must be safe to re-run: a failed or lost run is started again on the next tick.

If the command leaves behind a process that koto can't stop and that still has stdout or stderr open (on macOS, one that called `setsid`), koto waits up to 5 seconds for both streams to end. It then delivers what it has read, and marks a stream that didn't end: `... [output truncated]` at its end, and `truncated: true`, even when the text is short. `capture_stdout_as` never delivers a stdout marked this way. It fails with `capture_failed`: as `redacted` when the text holds a redaction marker, else as `too_large` over 4096 bytes, else as `disallowed_character` because of the note. To avoid the wait and the mark, send the output of anything the command leaves running to a file or `/dev/null`.

**Compile errors.** Each names the state and the field: an invalid or templated `pool`, a pool setting under a state, `timeout_secs` without `background: true`, `background: true` without `timeout_secs`, a `timeout_secs` of 0, negative, fractional or over 86400, `background` with `polling` or `requires_confirmation`, and `background: true` on a platform other than Linux and macOS.

**Compatibility.** A template using none of the three fields keeps its compiled bytes and hash. A koto release from before pools (v0.38.0 and earlier) ignores them and runs the action unthrottled and in the tick, where a `background` command longer than 30 seconds times out. `docs/guides/host-pools.md` in the koto repository covers the operator's settings, the queue's order, the nesting marker and `koto pool status`.

### `pass_env:` — variables a command reads

Gate and action commands don't see the caller's environment. Each runs in a cleared environment holding exactly:

1. the live value, on each tick, of each name on koto's default list and each name the template declares in `pass_env:`, minus the refused names below;
2. `PATH`, `HOME` and `XDG_CONFIG_HOME` as recorded when the session was created (an unset recorded `PATH` becomes `/usr/bin:/bin`);
3. `KOTO_TICK_SESSION` and `KOTO_SESSIONS_BASE`, set by koto.

The default list is `USER`, `LOGNAME`, `LANG`, `LANGUAGE`, `LC_ALL`, `LC_CTYPE`, `LC_COLLATE`, `LC_MESSAGES`, `LC_NUMERIC`, `LC_TIME`, `LC_MONETARY`, `TZ`, `TMPDIR`, `TERM`, `NO_COLOR`, `CI`, `XDG_CACHE_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `XDG_RUNTIME_DIR`, `SSL_CERT_FILE`, `SSL_CERT_DIR`, `SSH_AUTH_SOCK`, `DBUS_SESSION_BUS_ADDRESS`, `GH_TOKEN`, `GITHUB_TOKEN`, `GH_ENTERPRISE_TOKEN`, `GITHUB_ENTERPRISE_TOKEN`, `GH_HOST`, `HTTP_PROXY`, `http_proxy`, `HTTPS_PROXY`, `https_proxy`, `NO_PROXY`, `no_proxy`, `ALL_PROXY`, `all_proxy`. Nothing else: not `GH_REPO`, no `GIT_*`, no `AWS_*`, no other `KOTO_*`.

**If a command reads any other variable, declare its name** in a top-level `pass_env:` list, or the command finds it unset:

```yaml
pass_env: [DEPLOY_TARGET, NPM_CONFIG_REGISTRY]
states:
  preflight:
    gates:
      target_set:
        type: command
        command: 'test -n "$DEPLOY_TARGET"'
    transitions:
      - target: done
        when:
          gates.target_set.exit_code: 0
```

Rules the compiler applies to each name:

- It must match `^[A-Za-z_][A-Za-z0-9_]*$`. List names, not patterns or values.
- A refused name is a compile error: `BASH_ENV`, `ENV`, `GIT_SSH_COMMAND`, `GIT_ASKPASS`, `GH_CONFIG_DIR`, and any name starting `BASH_FUNC_` or `GIT_CONFIG`. These make the shell, `git` or `gh` run code or load configuration chosen by whoever ticks the session. koto also filters them at run time.
- A name koto sets itself (`PATH`, `HOME`, `XDG_CONFIG_HOME`, `KOTO_TICK_SESSION`, `KOTO_SESSIONS_BASE`) compiles with warning **W7**, since koto's value wins and the declaration does nothing. Remove it.

Declared values are read live on each tick and never written to the session, so declaring a token's name is safe.

**Every declared value is treated as a credential.** koto can't tell a token from a hostname, so any `pass_env:` value 8 bytes or longer that reaches a command is replaced with `[REDACTED:<NAME>]` in that command's output before the response, the session log or a finding sees it. A `capture_stdout_as` whose output holds one is refused with `capture_error.case: "redacted"`, naming the variable and never the value. So don't declare a variable whose value you need a command to print back or capture; pass it through a template variable instead if it isn't secret. A value under 8 bytes is never matched. koto looks for a value without its closing white space (line breaks, spaces and tabs), if 8 or more bytes are left. A template that declares nothing compiles to the same hash as before the field existed. A command can still set variables for itself (`GIT_DIR=/srv/mirror.git git log -1`).

Author with two more facts in mind. `PATH` is recorded without its empty and relative entries (`.`, `node_modules/.bin`), so a command that relied on one must spell the path, such as `./node_modules/.bin/eslint`. And the record outlives the shell that made it: a tool that moves off the recorded `PATH` fails until the session is replaced, and koto's response says so when it happens. No command records new values on a running session. A caller's per-run toolchain, job cap or build directory doesn't belong in `pass_env:`: the caller passes it on the tick, with `koto next --tick-env` (only `CARGO_BUILD_JOBS`, `CARGO_INCREMENTAL`, `RUSTUP_TOOLCHAIN`, `GOMAXPROCS`, `GOTOOLCHAIN`, `CARGO_TARGET_DIR`, `GOTMPDIR`) and `--tick-path`, which reach only the commands that tick starts. For the full picture, including `koto init --legacy-environment` (this release only) and what the fixed environment does and doesn't protect against, see [What a command's environment is](../../../../../docs/guides/default-action-authoring.md#what-a-commands-environment-is).

### `review_vocabulary:` — seats and sections a review may record

`koto review record` records a document review's per-seat verdicts as telemetry (see [review record](../../../../../docs/guides/cli-usage.md#review-record)). A verdict names a seat and a section, and koto stores either one as given only when the session's template declares it; any other value is stored as `other`, so a caller can't put an arbitrary string into telemetry. A template that runs document reviews declares the names it allows:

```yaml
review_vocabulary:
  seats: [clarity, scope, feasibility]
  sections: [problem-statement, goals, scope-boundary, frontmatter, document]
```

Each name must be 1 to 128 characters from `A-Z a-z 0-9 . _ : / @ -`, not starting with `/` or `~`, appear once in its list, and each list holds at most 100 names; anything else is a compile error. A template that declares no vocabulary gets `other` for every seat and section, and compiles to the same hash as before the field existed.

### skip_if — automatic transitions

`skip_if` lets a state advance automatically when certain conditions hold, without waiting for evidence from the agent. The engine evaluates `skip_if` before asking for evidence. If the conditions match, the engine fires the matching transition and loops — consecutive `skip_if` states chain within a single `koto next` call.

#### Field syntax

`skip_if` is a flat dict of dot-path keys and expected values. The key format is the same as `when` clauses:

```yaml
states:
  check_context:
    skip_if:
      gates.context_check.exists: true
    transitions:
      - target: already_done
        when:
          gates.context_check.exists: true
      - target: do_work
```

The engine evaluates all `skip_if` keys against a merged map of gate outputs and workflow variables. If all keys match, the engine resolves the matching transition (the one whose `when` clause the `skip_if` values satisfy) and advances.

#### Motivating condition types

**Gate output** — skip if a gate already produced a particular result:

```yaml
states:
  await_file:
    gates:
      file_check:
        type: context-exists
        key: output.md
    skip_if:
      gates.file_check.exists: true
    transitions:
      - target: process
        when:
          gates.file_check.exists: true
      - target: await_file
        when:
          gates.file_check.exists: false
```

This is the idiomatic workaround when a `context-exists` gate would otherwise block indefinitely: the self-loop keeps the agent polling, and `skip_if` fires as soon as the key appears.

**Template variable existence** — skip based on whether an optional variable was provided at init time:

```yaml
variables:
  SHARED_BRANCH:
    description: Shared branch to use if pre-created
    required: false
    default: ""

states:
  branch_setup:
    skip_if:
      vars.SHARED_BRANCH:
        is_set: true
    transitions:
      - target: use_shared_branch
        when:
          vars.SHARED_BRANCH:
            is_set: true
      - target: create_branch
```

**Template variable value** — skip based on the value a variable holds (see [Routing on a variable's value](#routing-on-a-variables-value)):

```yaml
states:
  confirm:
    skip_if:
      vars.MODE: auto
    transitions:
      - target: proceed
        when:
          vars.MODE: auto
      - target: ask_author
        when:
          vars.MODE: interactive
```

**Direct evidence value** — skip when a specific piece of evidence is already present in the workflow's merged state:

```yaml
states:
  check_result:
    skip_if:
      result: pass
    transitions:
      - target: done
        when:
          result: pass
      - target: retry
```

#### Compile-time rules

| Rule | Type | Condition |
|------|------|-----------|
| `E-SKIP-TERMINAL` | Error | `skip_if` declared on a terminal state |
| `E-SKIP-NO-TRANSITIONS` | Error | State has `skip_if` but no transitions declared |
| `E-SKIP-AMBIGUOUS` | Error | `skip_if` values match zero or more than one conditional transition |
| `W-SKIP-GATE-ABSENT` | Warning | A `gates.NAME.*` key in `skip_if` references a gate not declared on the same state |

`E-SKIP-AMBIGUOUS` identifies which transitions matched and which values caused the conflict. Fix it by ensuring the `skip_if` values uniquely satisfy exactly one `when` clause.

`W-SKIP-GATE-ABSENT` is a warning — compilation succeeds but the gate output will be absent at runtime, so the condition will never match. Add the missing gate or correct the key.

#### Chaining behavior

When the engine fires a `skip_if` transition, it immediately re-evaluates the new state. If that state also has a matching `skip_if`, the engine advances again — all within the same `koto next` call. The response always reflects the final landing state. `advanced: true` appears in the response whenever at least one `skip_if` fired during the call.

### `context_assignments` — context writes on a transition

A transition can write context keys when it fires. Values are literals, `{{VAR}}`, `${evidence.<field>}`, or `${gates.<gate>.<path>}`, and references can sit inside a string literal:

```yaml
transitions:
  - target: done_blocked
    when:
      status: blocked
    context_assignments:
      outcome: blocked
      failure_reason: "blocked: ${evidence.detail}"
      ci_exit: "${gates.ci.exit_code}"
```

Compile-time rules: keys must be usable context keys, outside the reserved `koto/` area (a first component of `koto`, in any case) that only koto writes; values must be strings (numbers and booleans are written as text, mappings and lists are errors); `${evidence.<field>}` must name an `accepts` field of the source state; `${gates.<gate>...}` must name a gate on the source state; `{{VAR}}` must be a declared variable or capture; any other `${...}` (for example `${context.key}`) is an error.

Runtime rules: only the edge that fires writes. It writes on every kind of transition: evidence-resolved, gate-resolved auto-advance, and `skip_if`. An evidence field not submitted, or a gate path absent from that tick's output, resolves to `""` and the transition still happens. Evidence belongs to the state it was submitted to: when a submission moves the session into a state that auto-advances in the same tick, `${evidence.<field>}` on that state's outgoing edge resolves to `""` even though the field was in the submission, and it overwrites any value an earlier edge stored under the key. Put the assignment on the edge out of the state that takes the evidence. A gate path walks any nesting (`${gates.leg.payload.pr}`). Values are stored as resolved and never expanded again. A later write to the same key replaces the earlier one. The values are recorded on the `transitioned` event. If the store write fails, `koto context get`, `koto context exists` and `koto context list` answer the value from the log without storing it, and the session's next tick restores it in the store before its context gates read it.

A command gate's output is only `exit_code` and `error`. To put what a script printed into context, have a `default_action` run `koto context add`. That command refuses keys under `koto/` too (exit 2), so pick action keys outside it as well.

### `clear_on_entry` — keys cleared when a state is entered again

A state whose gate asks whether a key exists passes the moment the key is
there, including a key left over from the previous attempt. List the keys an
attempt of the state produces, and koto removes them whenever the workflow
enters the state again:

```yaml
states:
  implementation:
    clear_on_entry: [scrutiny_results.json, review_results.json, qa_results.json, summary.md]
```

Every entry clears except the session's first: a return from another state, a
self-transition, `koto next --to`, and `koto rewind`. A gate override is not
an entry. koto clears before the state's `default_action` and gates run, and a
key written after the entry is kept, so an agent that writes a key and then
ticks keeps its write. Each clearing is one `context_cleared` event in the log.

Declare a key on the state whose re-entry makes it stale, typically the state
a retry loop returns to, even when a later state's gate reads it; don't list a
key the state reads as input from before it was entered. Compile-time rules:
literal keys only (no `{{VAR}}`), each a usable context key outside the
reserved `koto/` area (a first component of `koto`, in any case), no
duplicates, not
on a terminal state, not an empty list, and not a key any transition writes
through `context_assignments`.

### `wait` — what the session waits on while it sits in a state

A state where the session stops on something outside it (CI on a pull
request, child sessions, an owner's answer) can say so with `wait:`. koto
records the wait itself, so the agent doesn't have to run `koto wait set` from
the directive:

```yaml
states:
  await_ci:
    wait:
      - kind: checks
        ref: "{{PR_URL}}"
        checks: [build, test]
        signal: { kind: watcher, name: ci-relay }
      - kind: task
        task: "context:ci_task.id"
  await_children:
    wait:
      - kind: session
        children: true
```

Each item takes the fields `koto wait set --items` takes: `kind` (`checks`,
`session`, `need`, `event`, `time`, `task` or `next-instruction`), the
kind's target (`ref` and `checks`, `sessions`, `needs`, `event`, `at`,
`task`) and an optional `signal`. Two things are template-only. A string
target can carry `{{VAR}}`, resolved from the session's variables, or be
`context:<key>` as the whole value, read from the context store with trailing
newlines trimmed. And a `session` item can say `children: true` in place of
`sessions`, which resolves to every session whose parent is this one, at the
time of the tick.

When koto records it: every `koto next` that ends in the state, after the
tick's own writes (children it spawned included), records the state's wait as
a `wait_recorded` event with `source: {state: <name>}`, and under
`KOTO_ANCHOR` writes the harness pointer and raises the flag, as
`koto wait set` does. A tick that only looks keeps a wait already in effect:
the state's own with the same items, or one the agent declared with
`koto wait set` since entering the state. A tick that submits evidence ends
the agent's declared wait (evidence is activity) and records the state's in
its place. Leaving the state, by a transition, `koto next --to` or
`koto rewind`, ends the state's wait as `transition` before the move is
written; reaching a terminal state ends whatever wait is in effect as
`session-ended`. A tick that fails writes nothing. If a target can't be
resolved (an unset context key, for one), koto records nothing for that tick
and prints a warning on stderr; the workflow still moves. A `children: true`
item with no children yet is left out, and a wait left with no items isn't
recorded.

Between ticks the state's wait behaves like a declared one. The agent's next
tool call that isn't exempt ends it as `activity` (the koto plugin's tool-call
hook does this; see koto-user's "Declaring what you're waiting on"), and the
next `koto next` that ends in the state records it again. So write the
state's directive for an agent that stops right after the tick that lands it
there: work the directive asks for after that tick ends the wait. A subagent's
tool calls don't end it.

A `need` item does more than the wait. The question it names reads
`blocking: true` from the first tick that records the wait until it is answered
or withdrawn or the workflow leaves the state, also after a tool call has ended
the wait. A transition from the state to itself doesn't count as leaving, and a
`koto wait set` or `koto wait clear` by the agent takes the marker's naming back
until a tick records the state's wait again. When the marker reads the identity
from a context key and the key comes to hold another question while the workflow
stays in the state, both read blocking: a tick that stays only adds to what the
marker named there. A question the agent named with its
own `koto wait set` before it entered the state stays blocking through the
state's wait. koto names a question on stderr when it newly becomes blocking,
not on every tick.

A `session`
item, `children: true` included, also writes the links that make each named
session's terminal tick ring the waiting session's wake file.

Compile-time rules: not on a terminal state, not an empty list, no unknown
field on an item, and each item must pass the same checks as
`koto wait set` with references left unresolved (a known kind, its target
present and well formed, `next-instruction` alone, `children` only on a
`session` item, only as `true`, and never beside `sessions`). Every error
names the state. A state without `wait:` compiles to exactly what it did
before the field existed.

### `directive_rules` — rules a directive carries, recorded as telemetry

A directive can carry a rule the agent must follow, in place of (or before) a
check's finding that would hand it back. `directive_rules` names those rules so
koto records each delivery the way it records a check's: as a
`rule_delivered` event with `via: directive`, which the run journal relays as
telemetry. Nothing routes on it and the response is unchanged.

```yaml
states:
  open_pr:
    directive_rules:
      - rule_id: release/changelog-entry
        check: changelog
        extent: full
        when_set: CHANGELOG_RULE
```

Each time `koto next` prints the state's directive (an advance into it, a tick
that holds there, a `--to` move), it appends one event per entry whose
`when_set` value is non-empty (whether or not the directive interpolates it), after the response prints. Each event
carries the state, `check` as the check name, `rule_id`, `extent`,
`via: directive` and `delivery: printed`; it never carries the rule's text or a
`unit_count`. A re-print records again, an entry whose value is empty records
nothing, and `koto status` records nothing. Pair `when_set` with a capture
that uses `capture_allow_empty` when the rule is carried in some runs and not
others: the empty run renders nothing and records nothing.

| Field | Required | Meaning |
|---|---|---|
| `rule_id` | Yes | The rule's id: not blank, at most 128 bytes |
| `check` | Yes | The check the rule belongs to: 1 to 128 letters, digits and `. _ : / @ -`, not starting with `/` or `~` |
| `extent` | Yes | `summary` or `full`, exactly (the case matters) |
| `when_set` | Yes | A declared variable or a `capture_stdout_as` name whose value carries the rule; a runtime name is refused |

Compile-time rules, each with its own code: a value that isn't a non-empty
list of maps, an unknown key or a non-string value
(`E-DIRECTIVE-RULE-SHAPE`); a missing field, named in the message
(`E-DIRECTIVE-RULE-MISSING`); `rule_id` out of bounds (`E-DIRECTIVE-RULE-ID`);
`check` out of shape (`E-DIRECTIVE-RULE-CHECK`); another `extent`
(`E-DIRECTIVE-RULE-EXTENT`); and a `when_set` that names neither a variable
nor a capture (`E-DIRECTIVE-RULE-WHEN-SET`). A template without the field
compiles to the same bytes and hash as before it existed.

### Self-loops

A transition whose target is its own state creates a retry loop. The agent (or the engine via gate routing) stays in the state until conditions change:

```yaml
transitions:
  - target: proceed
    when:
      gates.doc_check.exists: true
  - target: await_doc           # self-loop: re-evaluate until the key appears
    when:
      gates.doc_check.exists: false
```

A self-loop is a lap, not an arrival, so the state's `details` are not repeated on
it — see the `<!-- details -->` section above. Write the directive so it stands on
its own across iterations, and point an agent that has lost the procedure at
`koto status <session-name>` rather than expecting the next lap to hand it back.

### Terminal `result:` maps

A terminal state can declare the result the workflow reports when it lands there. koto resolves the map once, on that tick, into the result's `payload`, and the same value appears on the terminal `koto next` response, `koto status`, a bound request leg, and the `ChildCompleted` event a batch parent appends to its own log when it collects the child.

```yaml
done_error:
  terminal: true
  failure: true
  result:
    outcome: error
    step: "${context.step}"
    topic: "{{TOPIC}}"
    state: "merge-state:${context.state}"
```

- Values are strings mixing literal text, `{{VAR}}`, and `${context.<key>}` (the content stored with `koto context add`). Resolution is single-pass: resolved content holding `{{X}}` is not expanded again.
- At most 32 keys; keys follow the context-key grammar; `missing` is reserved.
- Only on terminal states. A nested map or list value, an undeclared `{{VAR}}`, an invalid context key, or any other `${...}` form (`${evidence.x}`, `${gates.g.x}`) fails compilation.
- A context key that is absent or not UTF-8 resolves to `""` and its result key is listed in `payload.missing`; the tick still succeeds.
- The map replaces the evidence-derived payload entirely. `status` still comes from `failure`/`skipped_marker`.
- Resolved once: a later `koto context add` does not change the recorded result.

### Split topology

A state with multiple outbound `when` transitions is a split point. The mutual exclusivity constraint from Layer 2 applies -- the transition conditions must be unambiguous. Gate-only splits (no agent evidence) are mutually exclusive naturally as long as the gate field values differ across transitions.

## Parent-child template pair

A parent template fans out work to child workflows and waits for them. The child template is a normal template — it doesn't know or care that it has a parent.

**Parent template** (`research-coordinator.md`):

```yaml
---
name: research-coordinator
version: "1.0"
description: Fan out research to agents, then synthesize
initial_state: fan_out

states:
  fan_out:
    gates:
      children-done:
        type: children-complete
        name_filter: "research."
    transitions:
      - target: synthesize
        when:
          gates.children-done.all_complete: true
          gates.children-done.needs_attention: false
      - target: note_gaps
        when:
          gates.children-done.all_complete: true
          gates.children-done.needs_attention: true
  note_gaps:
    accepts:
      gaps:
        type: string
        required: true
    transitions:
      - target: synthesize
  synthesize:
    accepts:
      summary:
        type: string
        required: true
    transitions:
      - target: done
  done:
    terminal: true
---

## fan_out

Spawn child workflows for each research topic. Use `koto init <name> --parent {{SESSION_NAME}} --template <child-template>` for each child. Name them with a `research.` prefix (e.g., `research.topic-1`).

<!-- details -->

After spawning children, call `koto next {{SESSION_NAME}}` to check progress. The `children-done` gate will block until all `research.*` children reach a terminal state. You don't need to do anything to unblock it — just wait for the children to finish, then call `koto next` again.

## note_gaps

At least one research child failed or was skipped. Read `blocking_conditions[0].output.children` to see which ones and why, then submit a short `gaps` note describing what the synthesis will be missing.

## synthesize

All research agents have finished. Read their results with `koto context get <child-name> findings` for each child, then synthesize a summary.

## done

Research complete.
```

**Child template** (`research-agent.md`):

```yaml
---
name: research-agent
version: "1.0"
description: Research a single topic
initial_state: research

variables:
  TOPIC:
    description: The topic to research
    required: true

states:
  research:
    accepts:
      findings:
        type: string
        required: true
    transitions:
      - target: done
  done:
    terminal: true
---

## research

Research {{TOPIC}} and submit your findings.

## done

Research complete.
```

The parent creates children with `koto init research.topic-1 --parent coordinator --template research-agent.md --var TOPIC="memory safety"`. Each child runs independently. The parent's `children-done` gate passes once every `research.*` child reaches a terminal state.

## Mermaid previews

Every template ships with a `.mermaid.md` preview file alongside it. This preview renders as a state diagram on GitHub and is validated by CI -- if it's missing or stale, the build fails.

Generate it with:

```bash
koto template export <template>.md --format mermaid --output <template>.mermaid.md
```

For a template at `koto-templates/my-skill.md`, the preview goes at `koto-templates/my-skill.mermaid.md`. Regenerate after every template change.

## Security note

Koto performs `{{VARIABLE}}` substitution in `command` gate strings before passing them to `sh -c`. Values supplied via `--var` are validated at init time against an allowlist (letters, digits, `. _ - /`, `:`, `@`, `+`, and spaces); shell metacharacters such as `;` `|` `&` `$` `(` `)` `<` `>` `*` `?`, quotes, backticks, and newlines are rejected, so a value cannot inject a command.

The allowlist guarantees the shell reads the value as a word, not that the program receiving the word reads it as literal text: a `+` or `.` handed to `grep -E` as a pattern is regex syntax there, and a `+` in a URL query string decodes as a space.

The allowlist blocks command injection, not word splitting. A value may contain spaces (for structured names like a calendar title), and an unquoted interpolation splits it into multiple shell arguments. Quote the reference when a value must stay a single argument:

```yaml
# A value like "Weekly Planning" splits into two arguments here:
command: mytool --calendar {{CALENDAR}}
# Quote it to keep it one argument:
command: mytool --calendar "{{CALENDAR}}"
```

Prefer `context-exists` gates over `command` gates when checking paths or files that come from variable interpolation. The `context-exists` and `context-matches` gate types don't invoke a shell and aren't vulnerable to injection.

## Batch template primitives

The batch child-spawning release added a small set of template primitives. The summary here is deliberately thin — see [batch-authoring.md](batch-authoring.md) for the authoring walkthrough, compile rules, and worked examples.

### New accepts field type and state fields

| Primitive | Where | Purpose |
|---|---|---|
| `type: tasks` on an accepts field | state's `accepts` block | Structured task-list field consumed by `materialize_children`. The compiler auto-generates `item_schema` on the response so agents don't hand-write the entry shape. |
| `materialize_children` | `TemplateState` | Binds a `tasks` accepts field to a child template and declares the batch `failure_policy` (`skip_dependents` default, or `continue`). |
| `failure: true` | terminal `TemplateState` | Marks a terminal state as a failure outcome. `children-complete` counts these in `failed` and flips `any_failed` / `needs_attention`. |
| `skipped_marker: true` | terminal `TemplateState` | The target the scheduler writes directly when `failure_policy: skip_dependents` materializes a skip for a dependent. `children-complete` counts these in `skipped`. |

### The `present` matcher in `when` clauses

A `when` clause value of the string `"present"` fires when the named field exists in the evidence map, regardless of value. It's only valid under the `evidence.<field>` namespace:

```yaml
transitions:
  - target: handle_retry
    when:
      evidence.retry_failed: present
```

The compiler emits **W6** (non-fatal) when `"present"` appears against any other path (a flat agent-evidence key, a `gates.*` path, `context.*`, etc.) — it almost always means the author meant presence matching but used the wrong prefix.

### The `is_set` matcher for template variables in `when` clauses

A `when` clause can check whether a template variable was provided at init time using the `vars.<VARIABLE_NAME>: {is_set: true/false}` syntax. This lets templates branch based on whether an optional variable was set:

```yaml
variables:
  SHARED_BRANCH:
    description: "Shared branch name"
    required: false
    default: ""

states:
  start:
    transitions:
      - target: use_shared_branch
        when:
          vars.SHARED_BRANCH:
            is_set: true
      - target: create_branch
        when:
          vars.SHARED_BRANCH:
            is_set: false
```

A variable counts as "set" when its value is a non-empty string. Variables that are absent or have an empty string default are "not set".

The compiler enforces:
- A `vars.*` key takes `{is_set: true}`, `{is_set: false}`, or a string value. A string is a value route, with its own checks: see [Routing on a variable's value](#routing-on-a-variables-value).
- The variable name after `vars.` must be declared in the template's `variables` block (or, for `is_set`, be a capture).
- `{is_set: true}` and `{is_set: false}` on the same field are disjoint (no mutual exclusivity conflict). Two identical `{is_set: true}` conditions on different transitions are flagged as conflicting.

### `deny_unknown_fields` narrowed to source templates

`#[serde(deny_unknown_fields)]` applies only to `SourceState` (the YAML-frontmatter surface). Compiled template JSON files no longer reject unknown fields, so adding a new compiled-template field in a release doesn't brick state files created by earlier versions. Template authors still get strict rejection at compile time.

Transitions are strict too: a key other than `target`, `when` and `context_assignments` on a transition fails compilation with a message naming the state, the target and the field. Before koto#204 such keys were dropped silently.

### Compile and runtime rule vocabulary

Batch authoring introduces error (E), warning (W), and runtime (R) rule IDs used in compiler and `koto next` error messages.

| Prefix | Range | Scope | Details |
|---|---|---|---|
| E | E1-E10 | Compile-time errors on `materialize_children` | See [batch-authoring.md](batch-authoring.md) for the full table |
| E | E-SKIP-TERMINAL | Compile-time error on `skip_if` | `skip_if` declared on a terminal state — remove it or remove `terminal: true` |
| E | E-SKIP-NO-TRANSITIONS | Compile-time error on `skip_if` | State has `skip_if` but no transitions — add at least one transition |
| E | E-SKIP-AMBIGUOUS | Compile-time error on `skip_if` | `skip_if` values match zero or more than one conditional transition — ensure values satisfy exactly one `when` clause |
| W | W1-W5 | Compile-time warnings on `materialize_children` / `failure` / `skipped_marker` | See [batch-authoring.md](batch-authoring.md) |
| W | W6 | Compile-time warning on `present` matcher misuse | Fires when `"present"` appears outside `evidence.<field>` paths |
| W | W7 | Compile-time warning on `pass_env:` | A declared name is one koto sets itself (`PATH`, `HOME`, `XDG_CONFIG_HOME`, `KOTO_TICK_SESSION`, `KOTO_SESSIONS_BASE`), so the declaration has no effect -- remove it |
| W | W-SKIP-GATE-ABSENT | Compile-time warning on `skip_if` | A `gates.NAME.*` key references a gate not declared on the state — add the gate or fix the key |
| F | F5 | Compile-time warning on child template reachability | Child template has no reachable `skipped_marker: true` terminal. See [batch-authoring.md](batch-authoring.md) |
| R | R0-R9 | Pre-append runtime rules on a submitted task list | Validated in `koto next`. See [batch-workflows.md](../../koto-user/references/batch-workflows.md) |

## References

- **Evidence routing example**: [evidence-routing-workflow.md](examples/evidence-routing-workflow.md) -- branching with accepts/when
- **Advanced example**: [complex-workflow.md](examples/complex-workflow.md) -- gates, self-loops, split topology
- **Batch authoring**: [batch-authoring.md](batch-authoring.md) -- `materialize_children`, E/W/F/R rules, worked examples
- **`default_action` authoring**: [default-action-authoring.md](../../../../../docs/guides/default-action-authoring.md) -- which commands the engine may run, the failure path, output capture, and execution anchoring
- **SKILL.md conventions**: [Custom skill authoring guide](../../../../../docs/guides/custom-skill-authoring.md)
