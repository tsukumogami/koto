//! Uses of the classifier that name a stability level, driven through the
//! real `koto` binary against the `std::net` stand-in.
//!
//! docs/plans/PLAN-usage-stability-levels.md, step 1: with a key and nothing
//! else set, a stable question or criterion is asked and its confident
//! answer acts, and an experimental one is left to the agent with no
//! request. One small workflow carries both kinds: `review` holds the stable
//! question `verdict`, `scope` the experimental question `size`, and `work`
//! a check with the stable criterion `reasons` and the experimental `tone`.
//!
//! The repository's cargo settings force `KOTO_DECIDER=off` on every test,
//! so the harness removes that variable and `KOTO_CLASSIFIER_STABILITY` from
//! each command; a test sets only what it is about.

#[path = "support/decider_stub.rs"]
mod decider_stub;
#[path = "support/host_session.rs"]
mod host_session;

#[path = "support/decider_session.rs"]
mod decider_session;
#[path = "support/koto_command.rs"]
mod koto_command;

use std::process::Command;

use decider_session::*;
use decider_stub::Reply;
use serde_json::{json, Value};

const SETTING: &str = "KOTO_CLASSIFIER_STABILITY";

/// Builds a `koto` command with the settings a case is about.
type Settings = fn(&Harness) -> Command;

// ---------------------------------------------------------------------------
// templates
// ---------------------------------------------------------------------------

/// A template: `states` is the YAML of its states before the terminal
/// `finished`, and every name in `names` gets a directive.
fn template(initial: &str, states: &str, names: &[&str]) -> String {
    let mut out = format!(
        "---\nname: stability\nversion: \"1.0\"\ninitial_state: {initial}\nvariables:\n  \
         PLAN_DOC:\n    description: Plan path\n    default: docs/plan-7c1e.md\nstates:\n\
         {states}  finished:\n    terminal: true\n---\n"
    );
    for name in names.iter().chain(&["finished"]) {
        out.push_str(&format!("\n## {name}\n\nDirective of {name}.\n"));
    }
    out
}

/// A `level` line at `indent`, or nothing for a use that names none.
fn level(indent: &str, level: Option<&str>) -> String {
    level.map_or(String::new(), |l| format!("{indent}stability: {l}\n"))
}

/// The field `verdict`; `proceed` carries `proceed_mode` when given.
fn verdict_field(stability: Option<&str>, proceed_mode: &str) -> String {
    format!(
        r#"      verdict:
        type: enum
        values: [proceed, stop]
        required: true
        description: Is the change ready?
        decider:
{}          answers:
            proceed: {{description: "The change is ready."{proceed_mode}}}
            stop: {{description: "The change isn't ready.", mode: never}}
          escape: {{value: unclear, description: "Can't tell."}}
          inputs:
            - {{var: PLAN_DOC, label: plan_path}}
"#,
        level("          ", stability)
    )
}

/// The field `size`, with `mode` on both answers when given.
fn size_field(stability: Option<&str>, mode: &str) -> String {
    format!(
        r#"      size:
        type: enum
        values: [small, large]
        required: true
        description: How big is the change?
        decider:
{}          answers:
            small: {{description: "One file, one idea."{mode}}}
            large: {{description: "Several parts that need a plan."{mode}}}
          escape: {{value: unclear, description: "Can't tell."}}
          inputs:
            - {{var: PLAN_DOC, label: plan_path}}
"#,
        level("          ", stability)
    )
}

fn criterion(id: &str, stability: Option<&str>) -> String {
    format!(
        r#"          {id}:
            rule_ref: "https://example.org/rules/{id}"
            question: "Is the text good on {id}?"
            pass: "It is."
            fail: "It isn't."
            escape: "Can't tell."
{}"#,
        level("            ", stability)
    )
}

/// The state `name`, with a check over `slice.txt` that marks each
/// extraction in `extracted.txt`, moving on to `finished`. `gates` holds the
/// YAML of any gate beside the check, and `when` what the transition tests.
fn check_state(name: &str, (gates, when): (&str, &str), criteria: &str) -> String {
    format!(
        r#"  {name}:
    gates:
{gates}      comments:
        type: decider-check
        command: "echo x >> extracted.txt; cat slice.txt"
        label: comments
        criteria:
{criteria}    transitions:
      - target: finished
{when}"#
    )
}

/// The two-question workflow, with the levels of its four uses named.
///
/// `work` also waits for the context key `change.md`, and its slice is empty
/// until the agent has written something, as a diff is. An empty slice isn't
/// graded, so arriving in `work` asks nothing and the first `koto next` after
/// [`do_the_work`] asks about it.
fn workflow() -> String {
    let states = format!(
        r#"  review:
    accepts:
{}    transitions:
      - target: scope
        when: {{verdict: proceed}}
      - target: rework
        when: {{verdict: stop}}
  rework:
    accepts:
      again: {{type: boolean, required: true, description: Again?}}
    transitions:
      - target: review
        when: {{again: true}}
  scope:
    accepts:
{}    transitions:
      - target: work
        when: {{size: small}}
      - target: rework
        when: {{size: large}}
{}"#,
        verdict_field(Some("stable"), ""),
        size_field(Some("experimental"), ""),
        check_state(
            "work",
            (
                "      change:\n        type: context-exists\n        key: change.md\n",
                "        when: {gates.change.exists: true}\n",
            ),
            &(criterion("reasons", Some("stable")) + &criterion("tone", Some("experimental")))
        ),
    );
    template("review", &states, &["review", "rework", "scope", "work"])
}

/// A template whose one state holds `fields`; `verdict: proceed` moves on.
fn one_state(fields: &str) -> String {
    let states = format!(
        r#"  review:
    accepts:
{fields}    transitions:
      - target: work
        when: {{verdict: proceed}}
      - target: rework
        when: {{verdict: stop}}
{OTHER_STATES}"#
    );
    template("review", &states, &["review", "work", "rework"])
}

/// Two states that wait for the agent, for a question to route to.
const OTHER_STATES: &str = r#"  work:
    accepts:
      done: {type: boolean, required: true, description: Done?}
    transitions:
      - target: finished
        when: {done: true}
  rework:
    accepts:
      again: {type: boolean, required: true, description: Again?}
    transitions:
      - target: review
        when: {again: true}
"#;

// ---------------------------------------------------------------------------
// replies and harness helpers
// ---------------------------------------------------------------------------

/// The stand-in's answer to a two-value question: `first` at `p`.
fn choice(field: &str, first: (&str, f64), second: &str) -> Value {
    json!({field: {"type": "choice", "choice": first.0,
        "probabilities": {first.0: first.1, second: 0.99 - first.1, "unclear": 0.01}}})
}

fn proceed(p: f64) -> Reply {
    answers(choice("verdict", ("proceed", p), "stop"))
}

fn stop(p: f64) -> Reply {
    answers(choice("verdict", ("stop", p), "proceed"))
}

/// The stand-in's answer to the criterion `reasons` alone.
fn reasons_only(verdict: &str) -> Reply {
    answers(json!({"reasons": graded(verdict)}))
}

/// A confident `verdict` on one criterion.
fn graded(verdict: &str) -> Value {
    let mut p = json!({"pass": 0.02, "fail": 0.02, "unclear": 0.02});
    p[verdict] = json!(0.96);
    json!({"type": "choice", "choice": verdict, "probabilities": p})
}

/// Confident answers to everything the workflow could ask next, so a use
/// that shouldn't be asked would act if it were.
fn everything_ready(reasons: &str) -> Reply {
    let mut all = choice("size", ("large", 0.97), "small");
    all["reasons"] = graded(reasons);
    all["tone"] = graded("fail");
    answers(all)
}

fn harness(tpl: &str) -> Harness {
    let h = Harness::new(tpl);
    std::fs::write(h.dir.join("slice.txt"), "").unwrap();
    h.init();
    h
}

/// The agent's work in `work`: something to grade, and the key it waits for.
fn do_the_work(h: &Harness) {
    write_slice(h);
    h.context_add("change.md", "done");
}

fn write_slice(h: &Harness) {
    std::fs::write(h.dir.join("slice.txt"), "// add a and b\n").unwrap();
}

/// Whether the check's command ran.
fn extracted(h: &Harness) -> bool {
    h.dir.join("extracted.txt").exists()
}

/// A command with the key and `KOTO_CLASSIFIER_STABILITY=setting`.
fn koto_setting(h: &Harness, setting: &str) -> Command {
    let mut cmd = h.koto_key();
    cmd.env(SETTING, setting);
    cmd
}

/// `koto next` as `cmd`, keeping a finished session for the assertions.
fn next(h: &Harness, cmd: Command, data: Option<&str>) -> Value {
    let mut cmd = cmd;
    cmd.args(["next", WF, "--no-cleanup"]);
    if let Some(d) = data {
        cmd.args(["--with-data", d]);
    }
    let out = cmd.current_dir(&h.dir).output().unwrap();
    assert!(out.status.success(), "{}", describe(&out));
    json_out(&out)
}

fn state(out: &Value) -> &str {
    out["state"].as_str().unwrap_or_default()
}

/// The states the log entered, in order.
fn states(h: &Harness) -> Vec<String> {
    h.events_of("transitioned")
        .iter()
        .map(|e| e["payload"]["to"].as_str().unwrap().to_string())
        .collect()
}

/// The names of the questions each request asked.
fn asked(h: &Harness) -> Vec<Vec<String>> {
    h.stub
        .requests()
        .iter()
        .map(|r| {
            r.json()["questions"]
                .as_object()
                .unwrap_or_else(|| panic!("no questions: {}", r.body_str()))
                .keys()
                .cloned()
                .collect()
        })
        .collect()
}

fn journal(h: &Harness) -> Vec<Value> {
    std::fs::read_to_string(h.dir.join("sessions/_run_journal.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn journal_of(h: &Harness, kind: &str) -> Vec<Value> {
    journal(h)
        .into_iter()
        .filter(|r| r["kind"] == kind)
        .collect()
}

/// `koto template compile` on `tpl`: the compiled JSON, or what it printed.
fn compile(tpl: &str) -> Result<Value, String> {
    let h = Harness::new(tpl);
    let out = h
        .koto()
        .args(["template", "compile", "template.md"])
        .output()
        .unwrap();
    if !out.status.success() {
        return Err(describe(&out));
    }
    let path = String::from_utf8(out.stdout).unwrap();
    let body = std::fs::read_to_string(path.trim()).expect("the compiled file");
    Ok(serde_json::from_str(&body).unwrap())
}

/// Everything a run of the workflow with `cmd`'s settings showed: the
/// responses at `scope`, on arrival in `work` and after a fail on `reasons`,
/// the questions asked and the states entered.
fn walk(cmd: impl Fn(&Harness) -> Command) -> (Harness, Vec<Value>) {
    let h = harness(&workflow());
    h.stub.push(proceed(0.95));
    h.stub.set_default(everything_ready("fail"));
    let at_scope = next(&h, cmd(&h), None);
    assert_eq!(state(&at_scope), "scope", "{at_scope}");
    assert_eq!(asked(&h), [["verdict"]]);

    let at_work = next(&h, cmd(&h), Some(r#"{"size": "small"}"#));
    assert_eq!(state(&at_work), "work", "{at_work}");
    assert_eq!(h.stub.request_count(), 1, "`large` was ready, never asked");

    do_the_work(&h);
    h.stub.push(reasons_only("fail"));
    let held = next(&h, cmd(&h), None);
    assert_eq!(asked(&h), [["verdict"], ["reasons"]]);
    (h, vec![at_scope, at_work, held])
}

/// Assert that `verdict` waits for the agent in `review` after `requests`
/// requests, and that asking again sends none.
fn assert_waits_in_review(h: &Harness, requests: usize) {
    for _ in 0..2 {
        let out = next(h, h.koto_key(), None);
        assert_eq!(state(&out), "review", "{out}");
        assert_eq!(out["action"], "evidence_required", "{out}");
        assert_eq!(h.stub.request_count(), requests);
    }
}

// ---------------------------------------------------------------------------
// a stable question acts, an experimental one is the agent's
// ---------------------------------------------------------------------------

#[test]
fn with_only_a_key_a_stable_answer_routes_and_an_experimental_question_is_not_asked() {
    let (h, responses) = walk(|h| h.koto_key());
    assert_eq!(states(&h), ["review", "scope", "work"]);
    let body = h.stub.requests()[0].body_str();
    assert!(!body.contains("size"), "{body}");

    let held = &responses[2];
    assert_eq!(state(held), "work", "{held}");
    assert_eq!(held["action"], "gate_blocked", "{held}");
    let findings = &held["blocking_conditions"][0]["failure"]["findings"];
    assert_eq!(findings.as_array().unwrap().len(), 1, "{held}");
    assert_eq!(findings[0]["rule_id"], "reasons");
    assert_eq!(findings[0]["level"], "error");
}

#[test]
fn stable_named_outright_gives_the_same_run_as_no_setting() {
    let (_h, unset) = walk(|h| h.koto_key());
    let (h, stable) = walk(|h| koto_setting(h, "stable"));
    assert_eq!(states(&h), ["review", "scope", "work"]);
    assert_eq!(unset, stable);
}

#[test]
fn without_a_key_nothing_is_asked_and_the_run_waits_in_review() {
    let h = harness(&workflow());
    h.stub.set_default(proceed(0.95));
    let mut cmd = h.koto();
    cmd.env("KOTO_DECIDER_ENDPOINT", h.stub.url());
    let out = next(&h, cmd, None);
    assert_eq!(state(&out), "review", "{out}");
    assert_eq!(h.stub.request_count(), 0);
}

#[test]
fn experimental_and_an_old_auto_give_the_same_run_as_stable() {
    let (_h, stable) = walk(|h| koto_setting(h, "stable"));
    let (h, experimental) = walk(|h| koto_setting(h, "experimental"));
    assert_eq!(states(&h), ["review", "scope", "work"]);
    assert_eq!(experimental, stable, "experimental");
    let (h, auto) = walk(|h| h.koto_mode("auto"));
    assert_eq!(states(&h), ["review", "scope", "work"]);
    assert_eq!(auto, stable, "KOTO_DECIDER=auto");
}

#[test]
fn the_agent_is_asked_the_experimental_question_with_its_descriptions() {
    let (h, responses) = walk(|h| h.koto_key());
    let field = &responses[0]["expects"]["fields"]["size"];
    assert_eq!(field["description"], "How big is the change?");
    assert_eq!(
        field["value_descriptions"],
        json!({"small": "One file, one idea.", "large": "Several parts that need a plan."})
    );
    let consulted: Vec<Value> = h
        .consultations()
        .iter()
        .map(|c| c["state"].clone())
        .collect();
    assert_eq!(consulted, ["review"], "none for scope");
}

#[test]
fn an_answer_that_may_not_act_leaves_the_agent_to_decide() {
    for (name, reply) in [
        ("a never answer", stop(0.95)),
        ("below threshold", proceed(0.85)),
    ] {
        let h = harness(&workflow());
        h.stub.set_default(reply);
        assert_waits_in_review(&h, 1);
        let out = next(&h, h.koto_key(), Some(r#"{"verdict": "proceed"}"#));
        assert_eq!(state(&out), "scope", "{name}: {out}");
        assert_eq!(h.stub.request_count(), 1, "{name}");
    }
}

#[test]
fn a_confident_stable_answer_never_breaks_a_rule_that_shows_only_at_run_time() {
    let guarded = r#"  guarded:
    default_action:
      command: "echo ok"
      requires_confirmation: true
    transitions:
      - target: finished
"#;
    let gate = "    gates:\n      ci:\n        type: command\n        command: \"true\"\n";
    let present = "vars.PLAN_DOC: {is_set: true}";
    let absent = "vars.PLAN_DOC: {is_set: false}";
    // The gates of `review`, the target of `verdict`, and what its transition
    // and the other one test beside the field.
    let cases = [
        ("a terminal target", "", "finished", present, absent),
        ("a confirmed target", "", "guarded", present, absent),
        (
            "a gate in the when",
            gate,
            "work",
            "gates.ci.exit_code: 0",
            "gates.ci.exit_code: 1",
        ),
        ("an ordinary target", "", "work", present, absent),
    ];
    for (name, gates, target, when, otherwise) in cases {
        let states = format!(
            r#"  review:
{gates}    accepts:
{}    transitions:
      - target: {target}
        when: {{evidence.verdict: present, {when}}}
      - target: rework
        when: {{verdict: stop, {otherwise}}}
{OTHER_STATES}{guarded}"#,
            verdict_field(Some("stable"), "")
        );
        let tpl = template("review", &states, &["review", "work", "rework", "guarded"]);
        let h = harness(&tpl);
        h.stub.set_default(proceed(0.95));
        if name == "an ordinary target" {
            let out = next(&h, h.koto_key(), None);
            assert_eq!(state(&out), "work", "{name}: {out}");
            assert_eq!(h.stub.request_count(), 1, "{name}");
        } else {
            assert_waits_in_review(&h, 1);
        }
    }
}

// ---------------------------------------------------------------------------
// criteria
// ---------------------------------------------------------------------------

/// The workflow with the run in `work` and something to grade.
fn at_work() -> Harness {
    let h = harness(&workflow());
    h.stub.push(proceed(0.95));
    next(&h, h.koto_key(), None);
    let out = next(&h, h.koto_key(), Some(r#"{"size": "small"}"#));
    assert_eq!(state(&out), "work", "{out}");
    do_the_work(&h);
    h
}

#[test]
fn a_stable_criterion_that_passes_lets_the_run_go_on() {
    let h = at_work();
    h.stub.push(reasons_only("pass"));
    let out = next(&h, h.koto_key(), None);
    assert_eq!(state(&out), "finished", "{out}");
    assert_eq!(asked(&h), [["verdict"], ["reasons"]]);
}

#[test]
fn a_stable_criterion_without_a_verdict_waits_for_the_agent_and_an_experimental_one_takes_none() {
    let h = at_work();
    h.stub.push(Reply::status(503));
    h.stub.push(Reply::status(503));
    let out = next(&h, h.koto_key(), None);
    assert_eq!(state(&out), "work", "{out}");
    assert_eq!(asked(&h), [["verdict"], ["reasons"], ["reasons"]]);
    let check = out["blocking_conditions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "comments")
        .unwrap_or_else(|| panic!("{out}"));
    assert_eq!(check["output"]["awaiting"], json!(["reasons"]));

    let answer = |id: &str| {
        let mut cmd = h.koto_key();
        // A pass is a gate pass, which needs an established decider.
        cmd.env(
            "CLAUDE_CODE_SESSION_ID",
            "0f0e0d0c-1111-4222-8333-444455556666",
        );
        cmd.env_remove("KOTO_ANCHOR");
        cmd.args(["decider", "answer", WF, "--gate", "comments"]);
        cmd.args(["--criterion", id, "--answer", "pass"]);
        cmd.output().unwrap()
    };
    let refused = answer("tone");
    assert_eq!(refused.status.code(), Some(2), "{}", describe(&refused));
    assert_eq!(json_out(&refused)["error"]["code"], "no_fallback");
    let taken = answer("reasons");
    assert!(taken.status.success(), "{}", describe(&taken));

    let out = next(&h, h.koto_key(), None);
    assert_eq!(state(&out), "finished", "{out}");
    assert_eq!(h.stub.request_count(), 3, "the answer stands in for a call");
}

/// A run on `tpl`, whose first state holds only a check, goes past it
/// without a request or an extraction.
fn assert_check_left_out(tpl: &str) {
    let h = harness(tpl);
    write_slice(&h);
    h.stub.set_default(everything_ready("fail"));
    let out = next(&h, h.koto_key(), None);
    assert_eq!(state(&out), "finished", "{out}");
    assert!(!extracted(&h), "the extraction command ran");
    assert_eq!(h.stub.request_count(), 0);
}

#[test]
fn a_check_with_only_an_experimental_criterion_does_not_run() {
    let work = check_state("work", ("", ""), &criterion("tone", Some("experimental")));
    assert_check_left_out(&template("work", &work, &["work"]));
}

// ---------------------------------------------------------------------------
// switched off, and the exported record
// ---------------------------------------------------------------------------

#[test]
fn none_and_an_old_off_ask_nothing_and_still_show_the_descriptions() {
    let cases: [(&str, Settings); 2] = [
        ("none", |h| koto_setting(h, "none")),
        ("KOTO_DECIDER=off", |h| h.koto_mode("off")),
    ];
    for (name, cmd) in cases {
        let h = harness(&workflow());
        h.stub.set_default(proceed(0.95));
        let out = next(&h, cmd(&h), None);
        assert_eq!(state(&out), "review", "{name}: {out}");
        assert_eq!(
            out["expects"]["fields"]["verdict"]["value_descriptions"],
            json!({"proceed": "The change is ready.", "stop": "The change isn't ready."}),
            "{name}"
        );
        let out = next(&h, cmd(&h), Some(r#"{"verdict": "proceed"}"#));
        assert_eq!(state(&out), "scope", "{name}: {out}");
        assert_eq!(h.stub.request_count(), 0, "{name}");
        assert!(h.consultations().is_empty(), "{name}");
        assert!(!journal(&h).is_empty(), "{name}: the journal is on");
        assert!(journal_of(&h, "decider_consulted").is_empty(), "{name}");
    }
}

#[test]
fn the_journal_record_of_a_stable_question_names_its_level() {
    for (reply, answer) in [
        (proceed(0.95), "proceed"),
        (stop(0.95), "stop"),
        (proceed(0.85), "below_threshold"),
    ] {
        let h = harness(&workflow());
        h.stub.push(reply);
        next(&h, h.koto_key(), None);
        let records = journal_of(&h, "decider_consulted");
        assert_eq!(records.len(), 1, "{records:?}");
        let r = &records[0];
        assert_eq!(r["koto.decider.field"], "verdict", "{r}");
        assert_eq!(r["koto.decider.answer"], answer, "{r}");
        assert_eq!(r["koto.classifier.stability"], "stable", "{r}");
    }
}

// ---------------------------------------------------------------------------
// compiling
// ---------------------------------------------------------------------------

#[test]
fn the_compiled_form_keeps_uses_that_name_a_level_apart() {
    let c = compile(&workflow()).expect("the workflow compiles");
    for (state, field, level) in [
        ("review", "verdict", "stable"),
        ("scope", "size", "experimental"),
    ] {
        let f = &c["states"][state]["accepts"][field];
        assert_eq!(f["classifier"]["stability"], level, "{f}");
        assert!(f.get("decider").is_none(), "{f}");
        for (value, a) in f["classifier"]["answers"].as_object().unwrap() {
            assert!(a.get("mode").is_none(), "{value}: {a}");
            let never = (value == "stop").then_some(&Value::Bool(true));
            assert_eq!(a.get("never"), never, "{value}: {a}");
        }
    }
    let check = &c["states"]["work"]["gates"]["comments"]["decider_check"];
    let levelled = check["levelled"].as_array().unwrap();
    let named: Vec<(&str, &str)> = levelled
        .iter()
        .map(|u| {
            assert!(u.get("mode").is_none(), "{u}");
            (
                u["rule_id"].as_str().unwrap(),
                u["stability"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(named, [("reasons", "stable"), ("tone", "experimental")]);
    let unnamed = check.get("criteria").and_then(Value::as_array);
    assert!(unnamed.is_none_or(Vec::is_empty), "{check}");
}

#[test]
fn a_level_that_is_not_one_of_the_two_does_not_compile() {
    for bad in ["beta", "", "\"\"", "Stable"] {
        let work = check_state("work", ("", ""), &criterion("tone", Some(bad)));
        for (place, tpl) in [
            ("question", one_state(&verdict_field(Some(bad), ""))),
            ("criterion", template("work", &work, &["work"])),
        ] {
            let err = compile(&tpl).expect_err(&format!("{bad:?} on a {place} compiled"));
            assert!(err.contains("E-CLASSIFIER-STABILITY"), "{place}: {err}");
            let listed = err.contains("stable") && err.contains("experimental");
            assert!(listed, "{place} {bad:?}: {err}");
        }
    }
}

#[test]
fn a_mode_beside_a_level_does_not_compile() {
    let moded = criterion("tone", Some("stable")) + "            mode: veto\n";
    let work = check_state("work", ("", ""), &moded);
    let question = one_state(&verdict_field(Some("stable"), ", mode: auto"));
    for (place, tpl) in [
        ("question", question),
        ("criterion", template("work", &work, &["work"])),
    ] {
        let err = compile(&tpl).expect_err(&format!("a mode beside a {place}'s level compiled"));
        assert!(err.contains("E-CLASSIFIER-STABILITY"), "{place}: {err}");
        assert!(err.contains("beside a stability"), "{place}: {err}");
    }
}

#[test]
fn a_stable_answer_that_reaches_a_terminal_state_compiles_only_when_it_may_not_act() {
    // `verdict` goes straight to the terminal state with `answer`.
    let direct = |level: &str, answer: &str| {
        let fields = verdict_field(Some(level), "");
        let states = format!(
            r#"  review:
    accepts:
{fields}    transitions:
      - target: finished
        when: {{verdict: {answer}}}
"#
        );
        compile(&template("review", &states, &["review"]))
    };
    let err = direct("stable", "proceed").expect_err("a stable answer reached a terminal state");
    assert!(err.contains("E-DECIDER-FLOOR"), "{err}");
    assert!(err.contains("proceed") && err.contains("finished"), "{err}");
    direct("stable", "stop").expect("an answer marked never can't act");
    direct("experimental", "proceed").expect("an experimental answer can't act");
}

#[test]
fn a_stable_question_shares_its_state_with_no_other_kind_of_question() {
    for (size, mode) in [(Some("experimental"), ""), (None, ", mode: auto")] {
        let fields = verdict_field(Some("stable"), "") + &size_field(size, mode);
        let err = compile(&one_state(&fields)).expect_err("mixed questions compiled");
        assert!(err.contains("E-CLASSIFIER-STABILITY"), "{err}");
        assert!(err.contains("verdict") && err.contains("size"), "{err}");
    }
}

#[test]
fn an_experimental_question_beside_one_without_a_level_is_left_out_of_the_request() {
    let fields = verdict_field(None, ", mode: auto") + &size_field(Some("experimental"), "");
    let h = harness(&one_state(&fields));
    h.stub.set_default(proceed(0.95));
    let out = next(&h, h.koto_mode("auto"), None);
    assert_eq!(asked(&h), [["verdict"]], "{out}");
}

// ---------------------------------------------------------------------------
// uses that name no level
// ---------------------------------------------------------------------------

#[test]
fn a_use_without_a_level_still_follows_the_old_mode() {
    let question = one_state(&verdict_field(None, ", mode: auto"));
    let h = harness(&question);
    h.stub.set_default(proceed(0.95));
    let out = next(&h, h.koto_key(), None);
    assert_eq!(state(&out), "review", "{out}");
    assert_eq!(h.stub.request_count(), 0, "a key alone asks nothing");
    let out = next(&h, h.koto_mode("auto"), None);
    assert_eq!(state(&out), "work", "{out}");
    assert_eq!(h.stub.request_count(), 1);

    let work = check_state("work", ("", ""), &criterion("plain", None));
    assert_check_left_out(&template("work", &work, &["work"]));
}

#[test]
fn a_check_that_mixes_named_and_unnamed_criteria_asks_each_by_its_own_setting() {
    let criteria = criterion("plain", None) + &criterion("reasons", Some("stable"));
    let tpl = template("work", &check_state("work", ("", ""), &criteria), &["work"]);
    let cases: [(Settings, &[&str]); 2] = [
        (|h| h.koto_key(), &["reasons"]),
        (|h| h.koto_mode("auto"), &["plain", "reasons"]),
    ];
    for (cmd, expected) in cases {
        let h = harness(&tpl);
        write_slice(&h);
        for id in expected {
            h.stub.push(answers(json!({*id: graded("fail")})));
        }
        let out = next(&h, cmd(&h), None);
        assert_eq!(asked(&h).concat(), expected, "{out}");
        // The unnamed one is in shadow by default, so only `reasons` holds.
        assert_eq!(state(&out), "work", "{out}");
        let failed = &out["blocking_conditions"][0]["output"]["failed"];
        assert_eq!(failed, &json!(["reasons"]), "{out}");
    }
}

// ---------------------------------------------------------------------------
// a fixture run of the report
// ---------------------------------------------------------------------------

#[test]
fn a_fixture_run_judges_a_question_that_names_a_level_with_only_a_key() {
    let case = json!({"id": "one", "inputs": {"plan_path": "docs/plan.md"}, "expected": "proceed"});
    let run = |stability: Option<&str>, mode: &str, cmd: Settings| {
        let h = Harness::new(&one_state(&verdict_field(stability, mode)));
        h.stub.set_default(proceed(0.95));
        std::fs::write(h.dir.join("fx.jsonl"), format!("{case}\n")).unwrap();
        let mut cmd = cmd(&h);
        cmd.args(["decider", "report", "--json", "--fixtures", "fx.jsonl"]);
        cmd.args(["--template", "template.md", "--state", "review"]);
        let out = cmd.output().unwrap();
        (out, h.stub.request_count())
    };
    for (level, act) in [("stable", "auto"), ("experimental", "shadow")] {
        let (out, requests) = run(Some(level), "", |h| h.koto_key());
        assert!(out.status.success(), "{level}: {}", describe(&out));
        assert_eq!(requests, 1, "{level}");
        let values = &json_out(&out)["fixtures"]["values"];
        let modes: Vec<(&str, &str)> = values
            .as_array()
            .unwrap()
            .iter()
            .map(|v| {
                (
                    v["value"].as_str().unwrap(),
                    v["template_mode"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(modes, [("proceed", act), ("stop", "never")], "{level}");
    }
    // Refused: no older mode for a question without a level, and a setting
    // of `none` for one with a level, also when an older mode made it so.
    let refused: [(Option<&str>, &str, Settings); 4] = [
        (None, "KOTO_DECIDER", |h| h.koto_key()),
        (Some("stable"), SETTING, |h| koto_setting(h, "none")),
        (Some("stable"), "KOTO_DECIDER", |h| h.koto_mode("shadow")),
        (Some("stable"), "KOTO_DECIDER", |h| h.koto_mode("off")),
    ];
    for (level, named, cmd) in refused {
        let (out, requests) = run(level, level.map_or(", mode: auto", |_| ""), cmd);
        assert_eq!(out.status.code(), Some(2), "{}", describe(&out));
        assert!(stderr(&out).contains(named), "{}", describe(&out));
        assert_eq!(requests, 0);
    }
}
