# Declaring decisions a decider can answer

Some workflow states stop only to ask the agent a closed question: is this
issue a bug or a feature, does this change need a design first, is this plan
item clear enough to start. The agent reads a few stored inputs, picks one
value, and submits it. A typed decision model can often answer that kind of
question faster and more cheaply than an agent turn.

A **decider declaration** marks one of those questions in a template. It lives
inside an `accepts` field, says what each value means, and names the inputs
the answer depends on. For users who opt in, koto can send the question to a
decider before stopping the workflow, record what came back, and, only for
values the template has promoted to `auto`, apply the answer and move on
without asking the agent.

This guide covers writing a declaration, how users opt in, what leaves the
machine and what's recorded, and how a value earns promotion to `auto`. The
field-level syntax is also in the koto-author skill's
`plugins/koto-skills/skills/koto-author/references/template-format.md`, and
every compile error is in `docs/reference/error-codes.md`.

## Status of the Jev client

The only decider koto ships is Jev, from TypeSafe
([docs.typesafe.ai](https://docs.typesafe.ai/)). Its default endpoint is
Jev's decision URL, `https://api.typesafe.ai/v1/systemone`.

The client has been run against the live API. On 2026-09-26, koto 0.13.0
answered every case of a synthetic fixture set, both `choice` and `noul`
questions, on the default endpoint, with a p95 latency under 400 ms against
the 2000 ms default timeout. Jev's `choice` answers carry `probabilities`,
which the client requires. The `decider-live` workflow repeats that check on
demand and on every push to `main` that touches the decider. It sends only the
synthetic sentences in `test/decider-live/` and checks the transport and the
answer schema, not which value won. So a passing run says the client and the
API still agree, not that Jev judges any particular question well. That is
what the fixture and ledger evidence in [Promoting a value to
`auto`](#promoting-a-value-to-auto) is for.

## When a decision qualifies

A decision is a good candidate when all of these hold:

- The answer is **one value from a closed set**: an `enum` field or a
  `boolean` field. Free text, numbers, and task lists can't be declared.
- The answer can be judged **from inputs koto already holds**: context-store
  keys and template variables (declared ones or `capture_stdout_as` names).
  A declaration can't read files, environment variables, or runtime names
  like `SESSION_DIR`.
- The state asks **one question**. koto sends every declared field on a state
  in a single consultation and applies an answer only when every declared
  field qualifies, so a state that mixes one easy question with a hard one
  gets no help on either. Give each question its own state. A state with a
  declared field can't also have a required field without a declaration;
  make such a field optional (like a free-text `notes` field) or declare it
  too.

If the agent needs to do work first (run tests, read a diff, investigate),
the question isn't ready for a decider. Have an earlier state produce the
facts, store them under a context key, and ask about the stored facts.

## A complete example

The template below fetches an issue into the context store, asks what kind of
change it is (an `enum` declaration), then asks whether it needs a design
document (a `boolean` declaration). It compiles as written.

```yaml
---
name: triage
version: "1.0"
description: Classify an issue, then decide whether it needs a design first
initial_state: fetch
variables:
  ISSUE:
    description: Issue number to triage
    required: true
states:
  fetch:
    default_action:
      command: "gh issue view {{ISSUE}} --json title,body --jq '.title + \"\\n\\n\" + .body' | koto context add {{SESSION_NAME}} issue.md"
    gates:
      issue:
        type: context-exists
        key: issue.md
    transitions:
      - target: classify
        when:
          gates.issue.exists: true
  classify:
    accepts:
      kind:
        type: enum
        values: [bug, feature, chore]
        required: true
        description: What kind of change does this issue ask for?
        decider:
          answers:
            bug:     {description: "Reports behavior that differs from what's documented or intended."}
            feature: {description: "Asks for behavior that doesn't exist yet."}
            chore:   {description: "Maintenance with no user-visible change, such as dependencies, CI, or refactoring.", mode: never}
          escape: {value: unclear, description: "The text is empty, truncated, or fits none of the kinds."}
          inputs:
            - {context: issue.md, label: issue, max_bytes: 6000}
      notes:
        type: string
        required: false
    transitions:
      - target: reproduce
        when:
          kind: bug
      - target: scope
        when:
          kind: feature
      - target: scope
        when:
          kind: chore
  reproduce:
    transitions:
      - target: scope
  scope:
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
    transitions:
      - target: design
        when:
          needs_design: true
      - target: implement
        when:
          needs_design: false
  design:
    transitions:
      - target: done
  implement:
    transitions:
      - target: done
  done:
    terminal: true
---
```

The directive sections (`## fetch`, `## classify`, and so on) are left out
here; a real template needs one per state.

### The enum declaration

The field's `description` is the question. The `decider` block has three keys:

- `answers` has exactly one entry per value in `values`, keyed by value. Each
  entry has a `description` (required), a `mode`, and a `threshold`.
- `escape` is required on an enum: a `value` and a `description` for the
  answer "this can't be judged from the inputs". The escape value must not be
  in `values`, no `when` clause may route on it, and an agent can't submit
  it. It exists so the decider has somewhere to go besides a wrong guess.
- `inputs` lists at least one input. Each names exactly one of `context: <key>`
  or `var: <NAME>`, a `label` that's unique within the field, and an optional
  `max_bytes`.

A `context` input has to be a key that some `context-exists` or
`context-matches` gate in the template checks. The compiler can't see what a
`default_action` writes, so the usual pattern is the one in `fetch` above: the
state that produces the key gates on it, and a run can't reach the question
without it.

A `var` input can't carry free text. `koto init --var` accepts only letters,
digits, spaces, and `._/:@+-`, so a value with a comma or a newline is refused
before the session starts. Put prose, such as an issue body, in a context key.

### The boolean declaration

A boolean field works the same way, with two differences. Its `answers` keys
are `true` and `false` (bare YAML `true:` and `false:` are fine), and it takes
no `escape`. The escape is implied: `true` wins when P(true) meets the `true`
threshold, `false` wins when P(false) meets the `false` threshold, and
anything else, including both or neither meeting their thresholds, counts as
the escape.

### Defaults

Defaults are resolved when the template compiles. Writing one explicitly
compiles to the same thing as leaving it out.

| Setting | Default | Allowed |
|---------|---------|---------|
| an answer's `mode` | `shadow` | `off`, `shadow`, `auto`, `never` |
| an answer's `threshold` | `0.9` | 0.5 to 1.0 inclusive |
| an input's `max_bytes` | `8192` | above 0 |

An input over its budget isn't truncated. koto skips the provider call for
that visit, records the consultation as `input_unavailable`, and the state
stops for the agent as usual. Pick a budget that fits the real content.

## Modes

Each value has its own mode:

- `off`: the value is never consulted for. If every value on a state is
  `off`, koto doesn't consult on that state at all.
- `shadow`: koto consults and records the answer but never applies it. The
  agent answers as if nothing happened.
- `auto`: when the decider picks this value at or above its threshold, and
  every other condition holds, koto applies it and advances.
- `never`: like `shadow`, but it can't be promoted by config. It says "ask,
  record, never act", and it's the mode for a value whose wrong outcome would
  cost more than an agent turn.

The mode that actually applies is the lowest of three, in the order
`off` < `shadow` < `auto`:

1. the user's global mode, from `KOTO_DECIDER` or else `decider.mode` in
   `~/.koto/config.toml` (default `off`);
2. the project's `decider.mode` in `.koto/config.toml`, when it sets one;
3. the template's mode for that value (`never` counts as `shadow` here and is
   never applied).

So a template can't turn a decider on for anyone, and a project can only turn
it down.

### When koto applies an answer

A value in `auto` is applied only when all of these hold on the visit:

- every declared field on the state has a winning value in `auto` at or above
  its threshold, and none of them is the escape;
- the combined answer matches exactly one conditional transition, and its
  target hasn't already been visited in this `koto next` call;
- that transition passes the floor (below) at run time as well as at compile
  time.

Anything short of that applies nothing, and the agent gets exactly the
response it would have got without a decider. koto consults only when the
state would otherwise stop for evidence and no gate on it failed, at most once
per visit, and at most four times per `koto next`. The agent never sees the
decider's answer, and evidence the agent submits always wins.

### The floor

Some routes should never be taken on a model's word. An answer in `auto` can't
take a transition that:

- targets a terminal state;
- targets a state whose `default_action` has `requires_confirmation: true`; or
- has a `when` clause that also tests a `gates.*` key.

The compiler checks every transition whose `when` tests the field at an `auto`
value, and refuses the template with `E-DECIDER-FLOOR` if one breaks the rule.
Nothing in the template relaxes it. Here's a declaration that promotes both
values of a duplicate check:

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
    - target: closed
      when:
        verdict: duplicate
    - target: work
      when:
        verdict: new
```

`closed` is terminal, so compiling fails:

```
E-DECIDER-FLOOR: state "dedupe" field "verdict" value "duplicate": mode auto is not allowed on the transition to "closed": the target is a terminal state
  remedy: set this value's mode to shadow or never; an auto answer can't route to a terminal state, to a state whose default_action requires confirmation, or along a when clause that tests a gate
```

Setting `duplicate` to `never` fixes it. `new` can stay in `auto`, because
`work` isn't terminal. If you want `duplicate` to be promotable later, route
it through a non-terminal state (a `close_duplicate` state that does the
closing, say) instead.

## Opting in

The decider is off by default. A user opts in with three things, and a
project can't supply any of them except a lower mode.

| Key | Env override | Default | Set in project config? |
|-----|--------------|---------|------------------------|
| `decider.mode` | `KOTO_DECIDER` | `off` | yes, and it can only lower the mode |
| `decider.api_key` | `KOTO_DECIDER_API_KEY` | none | no |
| `decider.endpoint` | `KOTO_DECIDER_ENDPOINT` | `https://api.typesafe.ai/v1/systemone` | no |
| `decider.timeout_ms` | none | `2000` (1 to 10000) | no |

```bash
koto config set --user decider.api_key "$JEV_API_KEY"
koto config set --user decider.mode shadow
```

The rules that decide whether a user is opted in:

- **A key alone opts nobody in.** The effective mode has to be `shadow` or
  `auto` as well, and with no key there's no consultation, whatever the mode.
- **Project config can only lower the mode.** A checked-in
  `.koto/config.toml` may set `decider.mode`, and the lower of it and the
  user's mode wins. koto ignores `api_key`, `endpoint`, and `timeout_ms` in
  project config and prints a warning, so a repository can't supply a key or
  point your key at its own server. `koto config set` refuses those keys
  without `--user`.
- **The key and the endpoint come from the same place.** A key from
  `KOTO_DECIDER_API_KEY` is sent only to an endpoint from
  `KOTO_DECIDER_ENDPOINT` or the default. A key from user config is sent only
  to an endpoint from user config or the default. Any other pairing leaves
  the user opted out, with a warning. That stops a command like
  `KOTO_DECIDER_ENDPOINT=<host> koto next` from carrying a stored key to
  another host.
- **Endpoints must be https.** Plain `http` is accepted only for a loopback
  host: an IP in 127.0.0.0/8, `::1`, or exactly `localhost`. koto never
  resolves a name to decide it's loopback. An endpoint with a username or
  password in it is refused.
- `decider.mode` in config takes `off`, `shadow`, or `auto`. `never` is
  template-only. An unrecognized mode means `off`, with a warning.
- An empty env variable counts as unset. `KOTO_DECIDER=off` turns the decider
  off for one command.

`koto config get decider.api_key` and `koto config list` print `<set>` instead
of the key. `koto config set` writes `~/.koto/config.toml` with mode 0600.

## What leaves the machine

For an opted-in user, one consultation is one HTTPS `POST` to the endpoint,
authenticated with the API key. It carries:

- each declared field's name and question;
- each value's name and description, and the escape's;
- each input's label and content, already within its `max_bytes`.

Nothing else from the session is sent: no other context keys, no directive
text, no environment, no file contents. Opting in applies to every template
the user runs that carries a declaration, not just yours, which is why the
authoring guidance below asks for narrow inputs.

## What's recorded

Each consultation appends a `decider_consulted` event to the session log. It
holds the state and visit, the provider and model, a SHA-256 of the assembled
inputs, each field's declaration hash, effective modes, probabilities, winning
value, confidence, threshold, and outcome, plus the overall outcome, latency,
and where the endpoint came from. A consultation that stopped at
`input_unavailable` also names why, as `reason`: `unset` (the input's context
key or variable isn't set), `over_budget` (it's longer than its `max_bytes`)
or `not_text` (the context key holds bytes that aren't UTF-8), with the
input's `input_label` and, when it was read, its size as `input_bytes`. A
routing input that keeps going over budget shows up as `over_budget` on the
same label. An applied answer is followed by an
`evidence_submitted` event marked `source: "decider"`. The event format is in
`docs/reference/session-feed.md`.

koto also appends a `consulted` record to `~/.koto/_decider_ledger.jsonl`,
and, when the agent later answers a visit koto didn't settle, an `answered`
record with the agent's declared values. When the agent leaves such a visit
with `koto next --to` instead of answering, koto appends a `directed_exit`
record naming the target state. The `consulted` record carries the same
`reason`, `input_label` and `input_bytes`, and `koto decider report` counts each
question's `input_unavailable` consultations by reason. A `--to` back into the same state is a lap,
not an exit, and records nothing. A directed exit isn't an answer, so it never
counts as a paired observation, but it is the evidence that matters most:
`--to` is how an agent overrides a routing decision, so these are the visits
where it most likely disagreed with the decider. The ledger is created with mode
0600, is never synced to the cloud backend, and survives session cleanup and
`koto workspace prune`; see `docs/workspace-layout.md`. If a ledger write
fails, koto prints a warning and carries on.

Neither the event nor the ledger holds input content, the API key, or the
provider's response body. Inputs appear only as their hash.

The run journal (`docs/reference/run-journal.md`) carries what the decider
answered, so its export can compute agreement and coverage across hosts. Each
`decider_consulted` record names the field (`koto.decider.field`), the
decider's answer (`koto.decider.answer`: the winning declared value, or
`below_threshold`, `escape` or `no_answer`), the declared mode for it
(`koto.decider.mode`), whether it met its threshold
(`koto.decider.threshold_met`), and, for `input_unavailable`, the reason, label
and size (`koto.decider.reason`, `koto.decider.input_label`,
`koto.decider.input_bytes`). A state with several decider fields gets one
`decider_field` record per field instead. When the agent answers a visit koto
didn't settle, a `decider_answered` record carries its value
(`koto.decider.agent_answer`) and the consultation's `koto.seq`
(`koto.decider.consulted_seq`). Every one of these is a name the template
declares or a word koto defines: an agent's value that isn't one of the
field's declared values is written `other`, and no probability is copied.

## Promoting a value to `auto`

Every value ships in `shadow` or `never`. A value moves to `auto` only when a
maintainer edits its `mode` in the template, and only after the report says
the evidence supports it. Nothing promotes a value automatically, and
`koto decider report` never changes a mode.

1. **Ship in shadow.** Release the template with every value in `shadow` (or
   `never` for values you'll never promote). Opted-in users build up paired
   observations in their ledgers: what the decider said, and what the agent
   then chose.
2. **Write a golden fixture file.** One JSON object per line, with `inputs`
   (each declared input label mapped to its text), `expected` (a value, the
   escape, or JSON `true`/`false` for a boolean), and an optional `id`:

   ```
   {"id": "k1", "inputs": {"issue": "Crash on empty config\n\nkoto panics when config.toml is empty."}, "expected": "bug"}
   {"id": "k2", "inputs": {"issue": "Add --dry-run to sync\n\nShow what would change without writing."}, "expected": "feature"}
   ```

   Aim for real cases, labelled by someone who knows the right answer.
3. **Run the report**, opted in:

   ```bash
   koto decider report --fixtures triage.classify.kind.jsonl --template triage.md --state classify
   ```

   Add `--field <field>` when the state declares more than one field. The
   fixture run needs an opted-in decider and network access; without opt-in
   it says so, sends nothing, and exits 2.
4. **Promote what's eligible.** If the report marks a value
   promotion-eligible, change that value's `mode` to `auto`, recompile (the
   floor still applies), and send the change for review like any other.

A value is eligible when all of these hold:

- the fixture file has at least 10 cases labelled with that value (the escape
  needs none; a boolean needs 10 each for `true` and `false`) and at least 40
  cases in total;
- every fixture case got an answer;
- no fixture labelled with another value was answered with this value at or
  above its threshold, so there are no false positives for it;
- macro recall across the values beats always guessing the most frequent
  label;
- the ledger holds at least 30 paired observations under the current
  declaration hash, with at most one disagreement where the decider chose
  this value;
- no ledger visit where the decider chose this value at or above its
  threshold was left with `koto next --to` instead of answered (see below:
  this one only resets with the declaration);
- the fixture run and the counted consultations used the default endpoint
  (pass `--include-custom-endpoints` to count others, for example when you're
  testing against a stub).

The ledger is append-only and every count is kept per declaration hash, so
the directed-exit condition is a one-way ratchet: once a `--to` has left a
visit where the decider confidently chose a value, that value stays
ineligible until the declaration changes and its counts start over under a
new hash. An agent that used `--to` to route around an unrelated failure
counts the same as one that overruled the decider, so read the report's
`directed_to` for each listed exit before deciding whether the declaration
needs to change.

The full report, its JSON shape, and its exit codes are in
[cli-usage.md](cli-usage.md#decider-report).

### What resets the evidence

The ledger groups evidence by a **declaration hash**, computed per field
from:

- the question (the field's `description`);
- the values;
- every value's description;
- the escape's value and description;
- the inputs: each one's source, label, and `max_bytes`, in order.

Modes and thresholds aren't part of it. That's deliberate: promoting a value
from `shadow` to `auto`, or tightening its threshold, keeps the evidence that
justified the change. Rewording a description, adding a value, or widening an
input's budget does change the hash, and the report treats it as a new
question with no history. Reordering `values` doesn't. Settle the wording
before you start collecting, and expect a reworded question to start over.

## Authoring guidance

- **Put `auto` only on answers whose wrong outcome costs a reversible step.**
  A misrouted issue that someone moves back later is fine. Closing,
  publishing, or anything a user can't undo isn't, and the floor only catches
  the structural cases.
- **Inputs carrying externally authored text are weaker promotion
  candidates.** An issue body, a PR description, or a comment can contain
  text written to steer the decider. In `shadow` and `never` the worst case is
  misleading data; in `auto` a steered answer routes the workflow. Agreement
  with agents doesn't prove resistance, since both read the same text. Prefer
  inputs your own tooling produced, like a list of changed paths or a
  computed fact.
- **Declare the narrowest context key that answers the question.** Opted-in
  users send declared inputs to a third-party provider. If the question needs
  an issue's title and first paragraph, store those under their own key
  instead of the whole thread, and set `max_bytes` to fit.
- **Write value descriptions for both readers.** The agent sees them in
  `expects.fields.<field>.value_descriptions` and the decider receives them as
  its criteria. A description that helps one helps the other.

## Checking the agent's work

Everything above is about a decider answering a routing question. A
`decider-check` gate asks it something else: whether a slice of what the
agent produced meets a few closed criteria, such as "every comment this
change adds gives a reason". It can only object. A criterion in veto blocks
the state and tells the agent which rule it broke; a pass never advances
anything. The design is `docs/designs/current/DESIGN-koto-decider-checks.md`.

### Declaring a check

```yaml
states:
  review:
    gates:
      comment_reasons:
        type: decider-check
        command: "git diff --unified=2 --no-color {{BASE}} -- ':(exclude)*.md'"
        timeout: 20
        max_bytes: 2560
        label: change
        criteria:
          comment_reason:
            rule_ref: "https://github.com/tsukumogami/shirabe/blob/main/skills/work-on/references/phases/phase-4-implementation.md"
            question: "Does every comment this change adds record why the code is shaped this way, rather than restating what the code does?"
            pass: "Each added comment gives a reason, constraint, or rejected alternative that the code can't show."
            fail: "At least one added comment restates what the code does, or its reason is only a restatement."
            escape: "The change adds no comment, or it can't be judged."
            mode: shadow
    transitions:
      - target: done
```

- `command` prints the slice to grade. It runs like a command gate's (the
  session's working directory, its fixed environment, `timeout` seconds,
  30 by default, and the same variable substitution), and its output passes
  through koto's capture redactor before anything reads it. Print the narrow
  text a criterion judges, never whole files: the redactor replaces known
  credentials, not a secret that happens to be in the text.

  With `classifier.stability` set to `experimental`, koto also runs the
  command of a check that has no criterion marked `stability: stable`. Write
  such a command so that it only reads: what it prints is graded, and nothing
  else it does belongs to the run. A background process it leaves runs on when
  the command ends in time. One that keeps the command's output open stops it
  from ending in time. Everything one `koto next` does on trial shares about two
  seconds, and a command still running when they are up is ended, even if its
  `timeout` is longer. When koto ends the command, it ends its processes too,
  within these limits:

  - On macOS koto ends only the command's own process group, so a process that
    has left the group can go on running after the limit.
  - On Linux, a command whose processes leave its group and keep starting new
    ones faster than koto can look may leave some of them behind; the result
    says so, unless koto had other processes below it before the command
    started. Those can be left over from an earlier command in the same koto
    process that koto couldn't fully end.
  - On Linux, exited processes that an experimental check's extraction command
    leaves without a parent keep their place in the process table until the
    command is over, about two seconds at most, and a few until `koto next`
    ends. If a process limit is reached during that time, the command, and
    anything else under the same limit, can't start new processes until koto
    has cleared them.
- `max_bytes` (1 to 8,192, default 2,560) bounds the redacted slice. A slice
  over it is never truncated: nothing is sent, the criterion is
  unanswered, and it falls back to the agent (see [When the decider can't
  answer](#when-the-decider-cant-answer)). The default is the range the
  accuracy evidence was measured on.
- `label` (default `artifact`) names the slice in the request.
- Each criterion is keyed by its `rule_id`, an opaque id unique on the
  state, and needs a `rule_ref` pointing at the rule's text, the `question`,
  and what `pass`, `fail` and `escape` mean. `threshold` defaults to 0.9;
  `mode` is `shadow` (the default) or `veto`. A state holds at most four
  criteria across its checks.

Every word the decider reads as a question comes from the template. The
slice is sent only as a labelled input, and nothing the agent submitted as
evidence is sent. Each criterion is asked in its own request, the
configuration the accuracy evidence measured.

A decider check never routes: no `when` clause, `skip_if` condition or
context assignment may read its output. It is always overridable, and it
can't `poll:`. The compile errors are the `E-DECIDER-CHECK-*` codes in
`docs/reference/error-codes.md`.

### What each outcome does

| Outcome | Veto | Shadow |
|---------|------|--------|
| `pass`: pass is strictly the most likely and at least the threshold | doesn't block, advances nothing | the same |
| `fail`: likewise for fail | blocks; a finding names the criterion | recorded only |
| `escape`: anything else, a tie included | doesn't block | recorded only |
| unanswered: no usable answer after one retry, over budget, the command failed, the per-call cap spent, or another `koto next` holding the lock past the wait | falls back to the agent: the check is `pending` and the state waits for the agent's answer, which then decides it as below | the same: it waits for the agent's answer |
| the agent answered `pass` or `unclear` | doesn't block | the same |
| the agent answered `fail` | blocks; a finding says the agent answered fail | recorded only |
| not graded: the slice is empty or only whitespace | doesn't block | recorded only |

A criterion acts in veto only when the template says `veto` and the user's
effective decider mode is `auto`; under `shadow`, or when a project's
`.koto/config.toml` lowers the mode to `shadow`, every criterion runs in
shadow. Users who aren't opted in never run the command: the state behaves
as if the check weren't declared.

Only a `fail` blocks, and a missing or malformed answer is never read as a
pass: the criterion falls back to the agent, as the next section says. A
check that can't read the session log can't grade or record anything: it
is `pending` with every criterion waiting and `output.error`
`log_unreadable`, and the state stays stopped until the log can be read
again. A compiled template
whose check has lost its spec never gets that far: koto refuses to load it
(`E-DECIDER-CHECK-SPEC`), so no session starts or resumes on it. When another `koto next` holds the session's decider lock, the
evaluation waits for it, up to 17 seconds at the default timeout and never
more than 60, so running two ticks at once doesn't get past a check.

A blocking check stops the state even when it accepts evidence, so the
agent's own evidence can't route around a veto on its own work. The way past
a wrong verdict is `koto overrides record <session> --gate <check>
--rationale <why>`, which holds for the rest of the visit. The ledger has two
kinds of override record. koto writes a `candidate_false_fail` against each
criterion that failed in the current visit, the only kind that blocks. The
other, `overridden_unanswered`, marked an override of a criterion that got no
verdict; koto no longer writes it, since an unanswered criterion waits on
the agent rather than blocking as a fail, but ledgers from older builds hold
it and it still reads. A criterion the agent answered `fail` gets no
candidate false fail either: that's the agent's judgment, not the
decider's. Within one
visit an unchanged slice reuses its verdict without asking again; a changed
slice, or a new visit, is asked afresh.

### When the decider can't answer

A criterion that gets no verdict, for any of the reasons in the table,
isn't passed and doesn't block as a fail: it falls back to the agent doing
the work (docs/designs/current/DESIGN-decider-fallback.md). The check's gate is
`pending`, which stops the state without counting a judgment, and the
response carries one `warning` finding per waiting criterion. The finding
names the criterion, the reason, the command that records the answer, and
then the criterion's own `question` and its `pass`, `fail` and `escape`
descriptions, so write those for an agent to read as well as for the
decider. The command comes first because a finding's message is capped at
1,000 bytes and a long description is cut at its end.

The check's output lists the criterion under `awaiting`, which holds every
criterion waiting on the agent, veto or shadow; a veto criterion is also
listed under `unanswered` until an answer is recorded. The agent answers
with:

```bash
koto decider answer <session> --gate <check> --criterion <rule_id> --answer <pass|fail|unclear>
```

The answer binds to the slice the check was judging and decides that
criterion on the next evaluation of the same slice in the same visit: `pass`
and `unclear` let it through, and `fail` blocks in veto (in shadow it's
recorded and doesn't block). The decider isn't asked again about a slice
the agent answered for, but a verdict the decider already gave for that same
slice still comes first: an answer only decides a criterion the decider
couldn't. When the work changes, the next evaluation asks the
decider about the new slice, and falls back again if it still can't
answer. With `extraction_failed` there's no slice to bind to, so the answer
stands for the rest of the visit while the extraction keeps failing; the
agent can answer again, and the latest answer wins.

The agent grades its own work here, as it did before a decider existed. The
answer is recorded as an agent answer, never as a decider verdict: it adds
no `decider_checked` event and no ledger line, so nothing that measures a
criterion's accuracy counts it as the decider's. Its
`decider_check_answered` event reaches the run journal with the check, the
criterion, the answer and the reason the criterion fell back
(`koto.decider.answer`, `koto.decider.reason`, `koto.decider.fallback_seq`),
so the agent's answer can be set beside the decider's when it later grades
the same slice. An agent can push its own slice over budget
or break the extraction to reach the fallback on purpose. The
`decider_fallback` records make that visible: count them per check and
criterion, by reason, and a criterion whose fallbacks are mostly
`over_budget` or `extraction_failed` needs its slice or budget looked at.

`koto overrides record` still moves past a waiting check, as it moves past a
failing one, but it isn't how a waiting criterion is meant to be resolved:
an override skips the judgment, while an answer records it.

### Grading units one at a time

A slice that holds a list (a PRD's acceptance criteria, a design's
decisions) is better graded item by item: the spike measured one item at a
time, and a single verdict over twenty items can't say which one broke the
rule. Declare `units: jsonl` and have the command print one JSON object per
line:

```yaml
      acceptance:
        type: decider-check
        command: "cat units.jsonl"
        max_bytes: 512
        units: jsonl
        max_units: 8
        unit_document: prd
        unit_section: acceptance-criteria
        criteria:
          ac_binary:
            # rule_ref, question, pass, fail, escape and mode as above
            summary: "State one observable outcome per criterion."
            rule_text: "Each acceptance criterion names one observable outcome a tester can check without judgment."
```

```text
{"key": "ac-1", "text": "The export finishes within a minute.", "document": "prd", "section": "acceptance-criteria"}
{"key": "ac-2", "text": "The export feels fast."}
```

`key` and `text` are required; `document` and `section` are optional. Keys
are names (letters, digits and `._:@/-`, up to 128 bytes, not starting with
`/` or `-`) and must be unique. A line that breaks either rule fails the
extraction, with every criterion `unanswered` and no unit named.

Each unit is asked about each criterion in its own request, with only that
unit's text as input, and `max_bytes` now bounds one unit. A unit over it,
or one the decider gives no verdict for, falls back to the agent on its own
while the others keep their verdicts; an empty unit isn't graded. The
check's output gains `units`, one entry per printed unit in print order with
its `key` and the criteria it `failed`, is `awaiting` on, or that the agent
answered. Each failing unit is an error finding with a `unit` field naming
it, and each waiting unit is a warning finding whose command carries
`--unit <key>`:

```bash
koto decider answer <session> --gate <check> --criterion <rule_id> --unit <key> --answer <pass|fail|unclear>
```

The answer applies to that unit only. `koto decider answer` refuses a unit
check's answer without `--unit` (`unit_required`), a `--unit` on a check
that isn't waiting on one (`unit_not_expected`), and a key the latest
evaluation didn't print (`unknown_unit`).

Unit consultations draw on their own budget of 32 per `koto next`, apart
from the four-consultation cap routing questions and single-slice checks
share, so grading a list never starves a routing question. The compiler
holds a state to it: `max_units` times criteria, summed over the state's
unit-mode checks, may not pass 32 (`E-DECIDER-CHECK-UNITS`). A check that
doesn't declare `max_units` is given an equal share of what's left: 32
divided by the criteria across the state's unit-mode checks, rounded down.
Units past a check's cap fall back with `unit_limit`.

`unit_document` and `unit_section` are the labels the run journal exports
for the check's units. The journal never holds what the extraction printed:
a unit's key goes out as a digest, and so do its document and section when
the check declares no label. The labels don't change the declaration hash.

### Handing the rule back

A finding that only says a criterion failed leaves the agent guessing at
the rule. A criterion can carry the rule itself: `summary` (1 to 300 bytes)
and `rule_text` (1 to 4,096 bytes), each optional, refused outside those
bounds with `E-DECIDER-CHECK-RULE`. When a veto criterion fails, the
blocking condition in `koto next` carries `rules`, one entry per failing
criterion that declares either text:

```json
"rules": [
  {"rule_id": "ac_binary", "level": "summary", "text": "State one observable outcome per criterion.", "units": ["ac-2"]}
]
```

The first failing evaluation of a check and rule in a visit gets the
`summary`; every one after it gets the `rule_text` (`level` `full`), so an
agent that didn't fix the problem from the short form reads the whole rule.
A new visit starts at the summary again. A criterion that declares only one
text always gets that one, and one that declares neither adds no entry.
`units` lists the failing units' keys in unit mode and is absent otherwise.
Shadow criteria hand nothing back. Each entry appends a `rule_delivered`
event, which never holds the text.

### What's recorded for a check

Each consultation appends a `decider_checked` event just before the gate's
`gate_evaluated`, and a `checked` line to `~/.koto/_decider_ledger.jsonl`:
the criterion, its declaration hash, the effective mode, the probabilities,
the outcome, the model, a hash and length of the slice, the token counts, and
the attempts. An override of a failed check adds one `check_overridden`
line per failed criterion. None of them holds the slice. In unit mode each
unit's consultation is its own event and its own `checked` line, carrying the
unit's key and the check's declared labels. `koto decider
report` tallies them per criterion; a criterion that escapes or goes
unanswered on everything shows as a no-op there, not as silent approval.
Unanswered consultations are split by reason and grouped by cause:
`provider` (an error, a timeout or an unreadable answer), `not_asked` (a
spent cap or a busy lock) and `input` (over budget, or a failed
extraction). The field lists are in
`docs/reference/session-feed.md`.

The declaration hash covers the `rule_id`, the question, the three
descriptions, and the check's command (as written, before substitution),
budget and label. Changing a mode, a threshold or a `rule_ref` keeps it.

### The two demonstrated criteria

`tests/fixtures/decider_checks/` ships two checks in shadow, from shirabe's
Jev accuracy spike: `comment_reason` (a comment gives a reason, not a
restatement) and `ac_binary` (an acceptance criterion can be answered yes or
no). In the spike's choice-form runs, neither let a bad or adversarial
fixture through. Two cautions carry over. The spike asked about one item at
a time, and graded a comment with its code as two inputs; these fixtures ask
about every item a change adds in one slice, so the measured numbers are a
guide rather than a guarantee. And the numbers belong to one model build on
inputs under about 2.5 KB. Keep criteria in shadow and read the report
before any goes to veto.

A template that declares a decider check needs a koto that knows the gate
type; older koto refuses it at compile time. Templates without one are
unaffected.

## Compatibility with older koto

Everything a declaration adds lives inside the field, and koto v0.12.2 drops
the `decider` block when it parses a field. A template with declarations
compiles and runs there exactly as it does with the blocks removed, so you
can add declarations without raising the koto version your users need. A
template with no `decider` block compiles byte for byte as before and keeps
its `template_hash`.
