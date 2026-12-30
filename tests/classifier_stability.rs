//! Uses of the classifier that name a stability level, driven through the
//! real `koto` binary against the `std::net` stand-in.
//!
//! With a key and nothing else set, a stable question or criterion is asked
//! and its confident answer acts, and an experimental one is left to the
//! agent with no request; `experimental` asks such a use on trial, records the
//! answer and changes nothing else. One small workflow carries both kinds: `review`
//! holds the stable question `verdict`, `scope` the experimental question
//! `size`, and `work` a check with the stable criterion `reasons` and the
//! experimental `tone`.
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

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use decider_session::*;
use decider_stub::Reply;
use serde_json::{json, Value};

const SETTING: &str = "KOTO_CLASSIFIER_STABILITY";

/// Replaces the time, in milliseconds, that a debug build gives the trials of
/// one command.
#[cfg(unix)]
const LIMIT: &str = "KOTO_TEST_TRIAL_LIMIT_MS";

/// For a trial that has to run its command and then not get the lock.
#[cfg(unix)]
const SHORT_LIMIT: &str = "5000";

/// Builds a `koto` command with the settings a case is about.
type Settings = fn(&Harness) -> Command;

// ---------------------------------------------------------------------------
// templates
// ---------------------------------------------------------------------------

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

/// A state whose action needs a person's confirmation.
const GUARDED: &str = r#"  guarded:
    default_action:
      command: "echo ok"
      requires_confirmation: true
    transitions:
      - target: finished
"#;

/// A gate for a `when` to test beside a field.
const CI_GATE: &str = "    gates:\n      ci:\n        type: command\n        command: \"true\"\n";

/// A transition to `target`, unconditional when `when` is empty.
fn to(target: &str, when: &str) -> String {
    let when = match when {
        "" => String::new(),
        w => format!("        when: {{{w}}}\n"),
    };
    format!("      - target: {target}\n{when}")
}

/// A template whose first state `review` has `gates`, `fields` and `routes`;
/// `work`, `rework`, `guarded` and `finished` are there to route to.
fn reviewed(gates: &str, fields: &str, routes: &str) -> String {
    let states = format!(
        "  review:\n{gates}    accepts:\n{fields}    transitions:\n{routes}{OTHER_STATES}{GUARDED}"
    );
    template("review", &states, &["review", "work", "rework", "guarded"])
}

/// The field `verdict` with no answer marked `never`.
fn both_act(level: Option<&str>) -> String {
    verdict_field(level, "").replace(", mode: never", "")
}

/// The field `verdict` with `never` on `proceed` only, so `stop` may act.
fn only_stop_acts(level: Option<&str>) -> String {
    let proceed = "\"The change is ready.\"";
    both_act(level).replace(proceed, &format!("{proceed}, mode: never"))
}

/// The boolean field `ready`, with `mode` on both answers when given.
fn ready_field(stability: Option<&str>, mode: &str) -> String {
    format!(
        r#"      ready:
        type: boolean
        required: true
        description: Is it ready?
        decider:
{}          answers:
            true: {{description: "Yes."{mode}}}
            false: {{description: "No."{mode}}}
          inputs:
            - {{var: PLAN_DOC, label: plan_path}}
"#,
        level("          ", stability)
    )
}

// ---------------------------------------------------------------------------
// replies and harness helpers
// ---------------------------------------------------------------------------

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
    h.user_config(LONGEST_TIMEOUT);
    h.init();
    h
}

/// The agent's work in `work`: something to grade, and the key it waits for.
fn do_the_work(h: &Harness) {
    write_slice(h);
    h.context_add("change.md", "done");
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

/// The states the log entered, in order.
fn states(h: &Harness) -> Vec<String> {
    h.events_of("transitioned")
        .iter()
        .map(|e| e["payload"]["to"].as_str().unwrap().to_string())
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
/// the questions asked and the states entered. `first` is what the first
/// `koto next` asks, one question a request. Where that includes `size`, on
/// trial, the last one also asks `tone`, which fails.
fn walk(cmd: impl Fn(&Harness) -> Command, first: &[[&str; 1]]) -> (Harness, Vec<Value>) {
    let h = harness(&workflow());
    let on_trial = first.contains(&["size"]);
    h.stub.push(proceed(0.95));
    if on_trial {
        h.stub
            .push(answers(choice("size", ("large", 0.97), "small")));
    }
    h.stub.set_default(everything_ready("fail"));
    let at_scope = next(&h, cmd(&h), None);
    assert_eq!(state(&at_scope), "scope", "{at_scope}");
    assert_eq!(asked(&h), first);

    let at_work = next(&h, cmd(&h), Some(r#"{"size": "small"}"#));
    assert_eq!(state(&at_work), "work", "{at_work}");
    assert_eq!(h.stub.request_count(), first.len(), "nothing more to ask");

    do_the_work(&h);
    h.stub.push(reasons_only("fail"));
    let last: &[[&str; 1]] = match on_trial {
        true => &[["reasons"], ["tone"]],
        false => &[["reasons"]],
    };
    h.stub.push(grade("tone", "fail"));
    let held = next(&h, cmd(&h), None);
    assert_eq!(asked(&h), [first, last].concat());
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
    let (h, responses) = walk(|h| h.koto_key(), &[["verdict"]]);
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
    let (_h, unset) = walk(|h| h.koto_key(), &[["verdict"]]);
    let (h, stable) = walk(|h| h.koto_setting("stable"), &[["verdict"]]);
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
    let (_h, stable) = walk(|h| h.koto_setting("stable"), &[["verdict"]]);
    let (h, experimental) = walk(experimental, &[["verdict"], ["size"]]);
    assert_eq!(states(&h), ["review", "scope", "work"]);
    assert_eq!(experimental, stable, "experimental");
    let (h, auto) = walk(|h| h.koto_mode("auto"), &[["verdict"]]);
    assert_eq!(states(&h), ["review", "scope", "work"]);
    assert_eq!(auto, stable, "KOTO_DECIDER=auto");
}

#[test]
fn the_agent_is_asked_the_experimental_question_with_its_descriptions() {
    let (h, responses) = walk(|h| h.koto_key(), &[["verdict"]]);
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
    // The gates of `review`, the target of the route that matches at run time
    // and what else that route tests. `proceed` compiles because it also has
    // a route that breaks no rule; that one is closed, the variable being set.
    let cases = [
        ("a terminal target", "", "finished", ""),
        ("a confirmed target", "", "guarded", ""),
        (
            "a gate in the when",
            CI_GATE,
            "work",
            ", gates.ci.exit_code: 0",
        ),
        ("an ordinary target", "", "work", ""),
    ];
    for (name, gates, target, tested) in cases {
        let states = format!(
            r#"  review:
{gates}    accepts:
{}    transitions:
      - target: {target}
        when: {{evidence.verdict: present, vars.PLAN_DOC: {{is_set: true}}{tested}}}
      - target: rework
        when: {{verdict: proceed, vars.PLAN_DOC: {{is_set: false}}}}
      - target: rework
        when: {{verdict: stop, vars.PLAN_DOC: {{is_set: false}}}}
{OTHER_STATES}{GUARDED}"#,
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

#[test]
fn an_answer_never_acts_through_an_unconditional_transition() {
    // `stop` may act and one `when` accepts it, but the variable is set, so
    // that route never matches and only the unconditional one is left.
    let routes = to("work", "verdict: proceed, vars.PLAN_DOC: {is_set: true}")
        + &to("work", "vars.PLAN_DOC: {is_set: false}")
        + &to("rework", "");
    let tpl = reviewed("", &both_act(Some("stable")), &routes);
    let h = harness(&tpl);
    h.stub.set_default(stop(0.95));
    assert_waits_in_review(&h, 1);
    let out = next(&h, h.koto_key(), Some(r#"{"verdict": "stop"}"#));
    assert_eq!(state(&out), "rework", "the agent's own answer: {out}");
}

#[test]
fn an_answer_that_matches_no_transition_at_run_time_is_left_to_the_agent() {
    // Each answer has a `when` that could accept it, so this compiles, but
    // the variable is set and only `stop` has a route then. An answer that
    // matches two is covered in the engine's own tests: the compiler refuses
    // two transitions that could both match.
    let routes = to("work", "verdict: stop, vars.PLAN_DOC: {is_set: true}")
        + &to(
            "rework",
            "evidence.verdict: present, vars.PLAN_DOC: {is_set: false}",
        );
    let h = harness(&reviewed("", &both_act(Some("stable")), &routes));
    h.stub.set_default(proceed(0.95));
    assert_waits_in_review(&h, 1);
    assert_eq!(h.consultations()[0]["outcome"], "not_applied");
    let out = next(&h, h.koto_key(), Some(r#"{"verdict": "stop"}"#));
    assert_eq!(state(&out), "work", "the agent's own answer: {out}");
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

/// `koto decider answer`: the agent passes the criterion `id` of `comments`.
fn pass_as_agent(h: &Harness, id: &str) -> Output {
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

    let refused = pass_as_agent(&h, "tone");
    assert_eq!(refused.status.code(), Some(2), "{}", describe(&refused));
    assert_eq!(json_out(&refused)["error"]["code"], "no_fallback");
    let taken = pass_as_agent(&h, "reasons");
    assert!(taken.status.success(), "{}", describe(&taken));

    let out = next(&h, h.koto_key(), None);
    assert_eq!(state(&out), "finished", "{out}");
    assert_eq!(h.stub.request_count(), 3, "the answer stands in for a call");
}

/// A run on `tpl`, whose first state holds only a check with the criterion
/// `id`, goes past it. The criterion is asked, and fails, only when `asked`;
/// otherwise there is no request and no extraction.
fn assert_check_holds_nothing(tpl: &str, id: &str, cmd: Settings, asked: bool) {
    let h = harness(tpl);
    write_slice(&h);
    h.stub.set_default(grade(id, "fail"));
    let out = next(&h, cmd(&h), None);
    assert_eq!(state(&out), "finished", "{out}");
    assert_eq!(extracted(&h), asked, "whether the extraction command ran");
    assert_eq!(h.stub.request_count(), usize::from(asked));
}

#[test]
fn a_check_with_only_an_experimental_criterion_does_not_run() {
    let work = check_state("work", ("", ""), &criterion("tone", Some("experimental")));
    let tpl = template("work", &work, &["work"]);
    assert_check_holds_nothing(&tpl, "tone", |h| h.koto_key(), false);
}

// ---------------------------------------------------------------------------
// switched off, and the exported record
// ---------------------------------------------------------------------------

#[test]
fn none_and_an_old_off_ask_nothing_and_still_show_the_descriptions() {
    let cases: [(&str, Settings); 2] = [
        ("none", |h| h.koto_setting("none")),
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

/// The stand-in's answer that `verdict` can't be told.
fn cannot_tell() -> Reply {
    answers(json!({"verdict": {"type": "choice", "choice": "unclear",
        "probabilities": {"proceed": 0.02, "stop": 0.02, "unclear": 0.96}}}))
}

#[test]
fn the_agents_answer_stands_beside_the_stable_answer_that_did_not_act() {
    for (reply, answer) in [
        (stop(0.95), "stop"),
        (proceed(0.85), "below_threshold"),
        (cannot_tell(), "escape"),
        (Reply::status(503), "no_answer"),
    ] {
        let h = harness(&workflow());
        h.stub.set_default(reply);
        let out = next(&h, h.koto_key(), None);
        assert_eq!(state(&out), "review", "{answer}: {out}");
        let out = next(&h, h.koto_key(), Some(r#"{"verdict": "proceed"}"#));
        assert_eq!(state(&out), "scope", "{answer}: {out}");

        let consulted = journal_of(&h, "decider_consulted");
        assert_eq!(consulted.len(), 1, "{consulted:?}");
        let answered = journal_of(&h, "decider_answered");
        assert_eq!(answered.len(), 1, "{answered:?}");
        let (c, a) = (&consulted[0], &answered[0]);
        assert_eq!(a["koto.decider.answer"], answer, "{a}");
        assert_eq!(a["koto.decider.answer"], c["koto.decider.answer"], "{c}");
        assert_eq!(a["koto.decider.agent_answer"], "proceed", "{a}");
        assert_eq!(a["koto.classifier.stability"], "stable", "{a}");
        assert_eq!(a["koto.decider.consulted_seq"], c["koto.seq"], "{a}");
    }
}

#[test]
fn every_record_of_two_stable_questions_on_one_state_shows_the_level() {
    let fields = verdict_field(Some("stable"), "") + &size_field(Some("stable"), "");
    let h = harness(&one_state(&fields));
    let mut both = choice("verdict", ("stop", 0.95), "proceed");
    let size = choice("size", ("small", 0.97), "large");
    both["size"] = size["size"].clone();
    h.stub.push(answers(both));
    let out = next(&h, h.koto_key(), None);
    assert_eq!(state(&out), "review", "`stop` may not act: {out}");

    let consulted = journal_of(&h, "decider_consulted");
    assert_eq!(consulted.len(), 1, "{consulted:?}");
    let c = &consulted[0];
    assert_eq!(c["koto.decider.field_count"], 2, "{c}");
    assert_eq!(c["koto.classifier.stability"], "stable", "{c}");
    assert!(c.get("koto.decider.answer").is_none(), "{c}");
    let fields = journal_of(&h, "decider_field");
    assert_eq!(fields.len(), 2, "{fields:?}");
    for f in &fields {
        assert_eq!(f["koto.classifier.stability"], "stable", "{f}");
    }
}

#[test]
fn a_stable_criterions_verdict_shows_its_level() {
    for verdict in ["pass", "fail"] {
        let h = at_work();
        h.stub.push(reasons_only(verdict));
        next(&h, h.koto_key(), None);
        let checked = journal_of(&h, "decider_checked");
        // The first was written on arrival, with nothing to grade yet.
        let outcomes: Vec<&Value> = checked.iter().map(|r| &r["koto.decider.outcome"]).collect();
        assert_eq!(outcomes, ["not_graded", verdict]);
        for r in &checked {
            assert_eq!(r["koto.classifier.stability"], "stable", "{r}");
        }
    }
}

#[test]
fn a_stable_criterion_handed_to_the_agent_shows_its_level_there_and_on_the_answer() {
    let h = at_work();
    h.stub.push(Reply::status(503));
    h.stub.push(Reply::status(503));
    next(&h, h.koto_key(), None);
    let taken = pass_as_agent(&h, "reasons");
    assert!(taken.status.success(), "{}", describe(&taken));

    for kind in ["decider_fallback", "decider_check_answered"] {
        let records = journal_of(&h, kind);
        assert_eq!(records.len(), 1, "{kind}: {records:?}");
        let r = &records[0];
        assert_eq!(r["koto.rule.id"], "reasons", "{r}");
        assert_eq!(r["koto.classifier.stability"], "stable", "{r}");
    }
}

#[test]
fn an_answer_that_acted_has_no_record_of_an_agents_answer() {
    let h = harness(&workflow());
    h.stub.push(proceed(0.95));
    let out = next(&h, h.koto_key(), None);
    assert_eq!(state(&out), "scope", "{out}");
    assert_eq!(journal_of(&h, "decider_consulted").len(), 1);
    next(&h, h.koto_key(), Some(r#"{"size": "small"}"#));
    let answered = journal_of(&h, "decider_answered");
    assert!(answered.is_empty(), "{answered:?}");
}

#[test]
fn an_answer_to_a_question_nobody_asked_the_classifier_says_nothing_about_it() {
    let names_the_classifier = |r: &Value| {
        let kind = r["kind"].as_str().unwrap().starts_with("decider_");
        let mut names = r.as_object().unwrap().keys();
        kind || names.any(|n| n.starts_with("koto.decider.") || n.starts_with("koto.classifier."))
    };
    // The agent's answer as `cmd`, and the records it added.
    let answer = |h: &Harness, cmd: Command, data: &str, reached: &str| {
        let before = journal(h).len();
        let out = next(h, cmd, Some(data));
        assert_eq!(state(&out), reached, "{out}");
        let added = journal(h).split_off(before);
        assert!(added.iter().any(|r| r["kind"] == "evidence_field"));
        for r in &added {
            assert!(!names_the_classifier(r), "{r}");
        }
    };

    let h = harness(&workflow());
    h.stub.push(proceed(0.95));
    next(&h, h.koto_setting("stable"), None);
    assert!(journal(&h).iter().any(names_the_classifier));
    // To `rework`, which has no check whose own records would be added.
    let large = r#"{"size": "large"}"#;
    answer(&h, h.koto_setting("stable"), large, "rework");

    let h = harness(&workflow());
    let ready = r#"{"verdict": "proceed"}"#;
    answer(&h, h.koto_setting("none"), ready, "scope");
    let small = r#"{"size": "small"}"#;
    answer(&h, h.koto_setting("none"), small, "work");
    assert!(!journal(&h).iter().any(names_the_classifier));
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

const NEVER_ACTS: &str = "E-CLASSIFIER-NEVER-ACTS";

/// Assert that `tpl` doesn't compile and that koto reports one error, `code`,
/// whose text holds every one of `parts`; the text is returned.
fn refused(tpl: &str, code: &str, parts: &[&str]) -> String {
    let err = compile(tpl).expect_err("the template compiled");
    assert!(err.contains(code), "{code}: {err}");
    let codes = err.matches("E-CLASSIFIER-").count() + err.matches("E-DECIDER-").count();
    assert_eq!(codes, 1, "{err}");
    for part in parts {
        assert!(err.contains(part), "{part:?} is missing: {err}");
    }
    err
}

#[test]
fn a_mode_beside_a_level_does_not_compile() {
    let mut refusals = 0;
    for level in ["stable", "experimental"] {
        for mode in ["off", "shadow", "auto"] {
            let fields = verdict_field(Some(level), &format!(", mode: {mode}"));
            let parts = [
                "review",
                "verdict",
                "proceed",
                &format!("mode {mode} beside a stability"),
                "remove the mode",
                "stable lets the answers act",
                "experimental doesn't",
                "never keeps a single answer from acting",
            ];
            refused(&one_state(&fields), "E-CLASSIFIER-STABILITY", &parts);
            refusals += 1;
        }
        for mode in ["shadow", "veto"] {
            let moded = criterion("tone", Some(level)) + &format!("            mode: {mode}\n");
            let work = check_state("work", ("", ""), &moded);
            let parts = [
                "work",
                "comments",
                "tone",
                &format!("mode {mode} beside a stability"),
                "remove the mode",
                "stable lets a fail block",
                "experimental doesn't",
            ];
            let tpl = template("work", &work, &["work"]);
            refused(&tpl, "E-CLASSIFIER-STABILITY", &parts);
            refusals += 1;
        }
        compile(&one_state(&verdict_field(Some(level), "")))
            .unwrap_or_else(|e| panic!("never beside {level}: {e}"));
    }
    assert_eq!(refusals, 10);
}

#[test]
fn a_stable_answer_that_no_transition_accepts_does_not_compile() {
    let named = to("work", "verdict: proceed");
    let says = [
        "review",
        "verdict",
        "stop",
        "no transition with a when accepts",
        "mode to never",
        "add a transition",
        "call the question experimental",
    ];
    for (name, routes) in [
        ("no route", named.clone()),
        (
            "only an unconditional one",
            named.clone() + &to("rework", ""),
        ),
    ] {
        let tpl = |fields: &str| reviewed("", fields, &routes);
        let err = refused(&tpl(&both_act(Some("stable"))), NEVER_ACTS, &says);
        assert!(!err.contains("proceed"), "{name}: {err}");
        compile(&tpl(&verdict_field(Some("stable"), ""))).expect("`stop` marked never");
        compile(&tpl(&both_act(Some("experimental")))).expect("an experimental question");
        compile(&tpl(&both_act(None))).expect("a question without a level");
    }
    let routed = named + &to("rework", "verdict: stop");
    compile(&reviewed("", &both_act(Some("stable")), &routed)).expect("a route for each");
}

#[test]
fn a_when_that_does_not_name_the_field_accepts_every_answer() {
    let fields = both_act(Some("stable"))
        + "      note:\n        type: enum\n        values: [short, long]\n        required: false\n";
    for when in [
        "evidence.verdict: present",
        "vars.PLAN_DOC: {is_set: true}",
        "note: short",
    ] {
        compile(&reviewed("", &fields, &to("work", when)))
            .unwrap_or_else(|e| panic!("{when}: {e}"));
    }
}

#[test]
fn a_stable_answer_whose_every_route_breaks_a_safety_rule_does_not_compile() {
    let set = "vars.PLAN_DOC: {is_set: true}";
    let unset = "vars.PLAN_DOC: {is_set: false}";
    let by_evidence = format!("evidence.verdict: present, {set}");
    let by_gate = format!("{set}, gates.ci.exit_code: 0");
    for (gates, target, when, rule) in [
        (
            "",
            "finished",
            by_evidence.as_str(),
            "the target is a terminal state",
        ),
        ("", "guarded", set, "has requires_confirmation: true"),
        (CI_GATE, "work", by_gate.as_str(), "gates.ci.exit_code"),
    ] {
        let only = to(target, when) + &to("rework", &format!("verdict: stop, {unset}"));
        let tpl = |fields: &str, routes: &str| reviewed(gates, fields, routes);
        let says = [
            "review",
            "verdict",
            "proceed",
            "every transition that accepts this answer breaks a safety rule",
            target,
            rule,
            "mode to never",
            "a transition that breaks no safety rule",
            "call the question experimental",
        ];
        let stable = both_act(Some("stable"));
        let err = refused(&tpl(&stable, &only), NEVER_ACTS, &says);
        assert!(!err.contains("no transition"), "{err}");

        let good = to("work", &format!("verdict: proceed, {unset}"));
        for routes in [only.clone() + &good, good + &only] {
            compile(&tpl(&stable, &routes)).expect("another route that breaks no rule");
        }
        compile(&tpl(&only_stop_acts(Some("stable")), &only)).expect("`proceed` marked never");
        compile(&tpl(&both_act(Some("experimental")), &only)).expect("an experimental question");
    }

    // A route that names the field may break no rule, whatever else there is.
    let routes = to("finished", &format!("verdict: proceed, {set}"))
        + &to("work", &format!("verdict: proceed, {unset}"))
        + &to("rework", "verdict: stop");
    let tpl = reviewed("", &both_act(Some("stable")), &routes);
    refused(&tpl, "E-DECIDER-FLOOR", &["proceed", "finished"]);
}

#[test]
fn a_boolean_answer_is_accepted_only_by_a_when_that_holds_a_boolean() {
    let routes = |yes: &str, no: &str| {
        to("work", &format!("ready: {yes}")) + &to("rework", &format!("ready: {no}"))
    };
    let stable = ready_field(Some("stable"), "");
    compile(&reviewed("", &stable, &routes("true", "false"))).expect("a boolean for each");
    let unrouted = reviewed("", &stable, &to("work", "ready: true"));
    let err = refused(&unrouted, NEVER_ACTS, &["ready", "false"]);
    assert!(!err.contains("the when value"), "{err}");

    for (yes, no, unmet) in [
        ("\"true\"", "\"false\"", "false"),
        ("\"true\"", "false", "true"),
        ("true", "\"false\"", "false"),
    ] {
        let why = format!(r#"the when value \"{unmet}\" is not the boolean {unmet}"#);
        let says = ["ready", "no transition with a when accepts", &why];
        let routes = routes(yes, no);
        refused(&reviewed("", &stable, &routes), NEVER_ACTS, &says);
        for (level, mode) in [
            (Some("experimental"), ""),
            (None, ""),
            (None, ", mode: auto"),
        ] {
            compile(&reviewed("", &ready_field(level, mode), &routes))
                .unwrap_or_else(|e| panic!("{yes} and {no} at {level:?}{mode}: {e}"));
        }
    }

    // The safety rules count both forms.
    for yes in ["true", "\"true\""] {
        let ends = to("finished", &format!("ready: {yes}")) + &to("rework", "ready: false");
        let tpl = reviewed("", &stable, &ends);
        refused(&tpl, "E-DECIDER-FLOOR", &["ready", "finished"]);
    }
}

#[test]
fn an_enum_answer_is_accepted_only_by_a_when_that_holds_a_string() {
    let fields = both_act(Some("stable"))
        .replace("[proceed, stop]", "[\"1\", \"2\"]")
        .replace("proceed:", "\"1\":")
        .replace("stop:", "\"2\":");
    let tpl = |one: &str| {
        reviewed(
            "",
            &fields,
            &(to("work", one) + &to("rework", "verdict: \"2\"")),
        )
    };
    compile(&tpl("verdict: \"1\"")).expect("a string");
    let says = [r#"the when value 1 is not the string \"1\""#];
    refused(&tpl("verdict: 1"), NEVER_ACTS, &says);
}

#[test]
fn a_boolean_answer_does_not_take_a_route_of_the_same_text_at_run_time() {
    let yes = Some(r#"{"ready": true}"#);
    for (when, reached) in [("ready: \"true\"", "review"), ("ready: true", "work")] {
        // The classifier can't act on a question without a level, so here
        // the agent answers.
        let h = harness(&reviewed(
            "",
            &ready_field(None, ", mode: auto"),
            &to("work", when),
        ));
        let out = next(&h, h.koto_key(), yes);
        assert_eq!(state(&out), reached, "the agent, {when}: {out}");
        assert_eq!(out["action"], "evidence_required", "{when}: {out}");

        // The classifier's own answer. The first route, which lets the
        // template compile, is closed because the variable is set.
        let fields = ready_field(Some("stable"), "").replace("\"No.\"", "\"No.\", mode: never");
        let routes = to("rework", "ready: true, vars.PLAN_DOC: {is_set: false}")
            + &to("work", &format!("{when}, vars.PLAN_DOC: {{is_set: true}}"));
        let h = harness(&reviewed("", &fields, &routes));
        h.stub
            .set_default(answers(json!({"ready": {"type": "noul", "noul": 0.97}})));
        let out = next(&h, h.koto_key(), None);
        assert_eq!(state(&out), reached, "the classifier, {when}: {out}");
        assert_eq!(h.stub.request_count(), 1, "{when}");
    }
}

#[test]
fn a_stable_question_whose_every_answer_is_never_does_not_compile() {
    let fields = |level| verdict_field(Some(level), ", mode: never");
    let says = [
        "review",
        "verdict",
        "every answer is marked never",
        "call the question experimental",
    ];
    let err = refused(&one_state(&fields("stable")), NEVER_ACTS, &says);
    assert!(!err.contains("add a transition"), "{err}");
    compile(&one_state(&fields("experimental"))).expect("an experimental question");
}

#[test]
fn of_several_faults_one_is_reported_and_it_is_a_correct_one() {
    let verdict_never = verdict_field(Some("stable"), ", mode: never");
    let size = size_field(Some("stable"), "");

    // Questions are checked in the order of their names, so `size` comes
    // before `verdict`, and the first fault found is the one reported.

    // No answer of `verdict` may act, and `size: large` has no route.
    let small = to("work", "size: small, verdict: proceed");
    let tpl = reviewed("", &(verdict_never.clone() + &size), &small);
    let err = refused(&tpl, NEVER_ACTS, &["size", "large", "no transition"]);
    assert!(!err.contains("every answer"), "{err}");

    // No answer of `verdict` may act, and `size: small` reaches a terminal
    // state. Both answers of `size` have a route.
    let ends = to("finished", "size: small") + &to("rework", "size: large");
    let tpl = reviewed("", &(verdict_never + &size), &ends);
    refused(&tpl, "E-DECIDER-FLOOR", &["size", "small", "finished"]);

    // No answer of `size` may act, and `verdict: stop` has no route.
    let fields = both_act(Some("stable")) + &size_field(Some("stable"), ", mode: never");
    let tpl = reviewed("", &fields, &small);
    let err = refused(&tpl, NEVER_ACTS, &["size", "every answer"]);
    assert!(!err.contains("no transition"), "{err}");
}

/// Assert that a stable `proceed` that goes to `target` along `when` doesn't
/// compile because of the safety rule koto describes as `rule`, and that the
/// same transition compiles once the answer may not act.
fn assert_floor(gates: &str, target: &str, when: &str, rule: &str) {
    let routes = to(target, when) + &to("rework", "verdict: stop");
    let tpl = |fields: &str| reviewed(gates, fields, &routes);
    let says = [
        "review",
        "verdict",
        "proceed",
        target,
        rule,
        "mode to never",
        "call the question experimental",
    ];
    refused(&tpl(&both_act(Some("stable"))), "E-DECIDER-FLOOR", &says);
    compile(&tpl(&only_stop_acts(Some("stable")))).expect("`proceed` marked never");
    compile(&tpl(&both_act(Some("experimental")))).expect("an experimental question");
}

#[test]
fn a_stable_answer_can_not_reach_a_terminal_state() {
    let rule = "the target is a terminal state";
    assert_floor("", "finished", "verdict: proceed", rule);
}

#[test]
fn a_stable_answer_can_not_reach_a_state_that_needs_confirmation() {
    let rule = "the target's default_action has requires_confirmation: true";
    assert_floor("", "guarded", "verdict: proceed", rule);
}

#[test]
fn a_stable_answer_can_not_go_along_a_when_that_tests_a_gate() {
    let when = "verdict: proceed, gates.ci.exit_code: 0";
    assert_floor(CI_GATE, "work", when, "gates.ci.exit_code");
}

#[test]
fn a_compiled_template_with_an_answer_that_never_acts_is_refused_when_loaded() {
    let routes = to("work", "verdict: proceed");
    let good = compile(&reviewed("", &verdict_field(Some("stable"), ""), &routes)).unwrap();
    let load = |compiled: &Value| {
        let h = Harness::new("");
        std::fs::write(h.dir.join("compiled.json"), compiled.to_string()).unwrap();
        let mut cmd = h.koto();
        cmd.args(["template", "validate", "compiled.json"]);
        cmd.output().unwrap()
    };
    let out = load(&good);
    assert!(out.status.success(), "{}", describe(&out));

    let answers = "/states/review/accepts/verdict/classifier/answers";
    let mut unrouted = good.clone();
    let stop = unrouted.pointer_mut(&format!("{answers}/stop")).unwrap();
    stop.as_object_mut().unwrap().remove("never").unwrap();
    let mut all_never = good;
    let proceed = all_never.pointer_mut(&format!("{answers}/proceed"));
    proceed.unwrap()["never"] = json!(true);
    for (compiled, reason) in [(unrouted, "no transition"), (all_never, "every answer")] {
        let out = load(&compiled);
        let said = describe(&out);
        assert!(!out.status.success(), "{said}");
        assert!(said.contains(NEVER_ACTS) && said.contains(reason), "{said}");
    }
}

#[test]
fn a_stable_question_shares_its_state_with_no_other_kind_of_question() {
    for (size, mode) in [(Some("experimental"), ""), (None, ", mode: auto")] {
        let fields = verdict_field(Some("stable"), "") + &size_field(size, mode);
        let err = compile(&one_state(&fields)).expect_err("mixed questions compiled");
        assert!(err.contains("E-CLASSIFIER-STABILITY"), "{err}");
        assert!(err.contains("verdict") && err.contains("size"), "{err}");
    }
    let fields = verdict_field(Some("experimental"), "") + &size_field(None, "");
    compile(&one_state(&fields)).expect("an experimental question and one without a level");
}

#[test]
fn a_check_may_mix_criteria_of_every_kind() {
    let criteria = criterion("reasons", Some("stable"))
        + &criterion("tone", Some("experimental"))
        + &criterion("plain", None);
    let work = check_state("work", ("", ""), &criteria);
    compile(&template("work", &work, &["work"])).expect("three kinds in one check");
}

// ---------------------------------------------------------------------------
// uses that name no level
// ---------------------------------------------------------------------------

/// The settings on which koto asks something.
const ASKING: [(&str, Settings); 4] = [
    ("a key alone", |h| h.koto_key()),
    ("stable", |h| h.koto_setting("stable")),
    ("experimental", |h| h.koto_setting("experimental")),
    ("KOTO_DECIDER=auto", |h| h.koto_mode("auto")),
];

#[test]
fn a_use_without_a_level_is_experimental_and_never_acts() {
    for (name, cmd) in ASKING {
        for modes in [", mode: auto", ", mode: shadow", ""] {
            let h = harness(&one_state(&verdict_field(None, modes)));
            h.stub.set_default(proceed(0.95));
            let out = next(&h, cmd(&h), None);
            assert_eq!(state(&out), "review", "{name}{modes}: {out}");
            let requests = usize::from(name == "experimental");
            assert_eq!(h.stub.request_count(), requests, "{name}{modes}");
        }
        for mode in ["", "            mode: veto\n"] {
            let plain = criterion("plain", None) + mode;
            let work = check_state("work", ("", ""), &plain);
            let tpl = template("work", &work, &["work"]);
            assert_check_holds_nothing(&tpl, "plain", cmd, name == "experimental");
        }
    }
}

#[test]
fn a_mixed_check_asks_the_unnamed_criterion_only_on_experimental() {
    let criteria = unnamed() + &criterion("reasons", Some("stable"));
    let tpl = template("work", &check_state("work", ("", ""), &criteria), &["work"]);
    for (name, cmd) in ASKING {
        let h = harness(&tpl);
        write_slice(&h);
        h.stub.push(reasons_only("fail"));
        h.stub.push(grade("plain", "fail"));
        let out = next(&h, cmd(&h), None);
        let expected: &[&str] = match name {
            "experimental" => &["reasons", "plain"],
            _ => &["reasons"],
        };
        assert_eq!(asked(&h).concat(), expected, "{name}: {out}");
        assert_eq!(state(&out), "work", "{name}: {out}");
        let failed = &out["blocking_conditions"][0]["output"]["failed"];
        assert_eq!(failed, &json!(["reasons"]), "{name}: {out}");
    }
}

// ---------------------------------------------------------------------------
// on trial: asked and recorded while the agent decides
// ---------------------------------------------------------------------------

const VAR_INPUT: &str = "- {var: PLAN_DOC, label: plan_path}";
const NOTES_INPUT: &str = "- {context: notes.md, label: notes}";
const BOTH_LEVELS: [Option<&str>; 2] = [Some("experimental"), None];
const STOP: Option<&str> = Some(r#"{"verdict": "stop"}"#);
const SHORT_TIMEOUT: &str = "[decider]\ntimeout_ms = 200\n";

/// The field `verdict` on trial. Without a level its answers say `auto`, so
/// nothing but the level keeps them from acting.
fn on_trial(level: Option<&str>) -> String {
    match level {
        None => verdict_field(None, ", mode: auto").replace("mode: never", "mode: auto"),
        named => both_act(named),
    }
}

/// One state with `verdict` on trial, judged from `inputs`. The gates in
/// `work` are there because koto refuses an input no gate checks.
fn judged_from(inputs: &str, level: Option<&str>) -> String {
    let gates = r#"  work:
    gates:
      notes: {type: context-exists, key: notes.md}
      more: {type: context-exists, key: more.md}
"#;
    one_state(&on_trial(level).replace(VAR_INPUT, inputs)).replace("  work:\n", gates)
}

/// `verdict` and `size` in one answer.
fn both_answers() -> Reply {
    let mut both = choice("verdict", ("proceed", 0.95), "stop");
    both["size"] = choice("size", ("small", 0.97), "large")["size"].clone();
    answers(both)
}

fn experimental(h: &Harness) -> Command {
    h.koto_setting("experimental")
}

/// Like [`experimental`], without a way to keep a trial's records.
fn dropping(h: &Harness) -> Command {
    let mut cmd = experimental(h);
    cmd.env_remove("KOTO_TEST_HELD_RECORDS");
    cmd
}

fn types(h: &Harness) -> Vec<String> {
    let name = |e: &Value| e["type"].as_str().unwrap().to_string();
    h.events().iter().map(name).collect()
}

/// The lines of the ledger under the harness's home.
fn ledger(h: &Harness) -> Vec<Value> {
    let path = h.home().join(".koto/_decider_ledger.jsonl");
    let body = std::fs::read_to_string(path).unwrap_or_default();
    body.lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// The questions `koto decider report` counts.
fn reported(h: &Harness) -> Vec<Value> {
    let mut cmd = h.koto();
    cmd.args(["decider", "report", "--json"]);
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{}", describe(&out));
    json_out(&out)["questions"].as_array().unwrap().clone()
}

#[test]
fn an_experimental_and_an_unnamed_question_are_asked_together_on_experimental() {
    let two = on_trial(None) + &size_field(Some("experimental"), "");
    let cases = [
        (on_trial(BOTH_LEVELS[0]), proceed(0.95), vec!["verdict"]),
        (on_trial(BOTH_LEVELS[1]), proceed(0.95), vec!["verdict"]),
        (two, both_answers(), vec!["size", "verdict"]),
    ];
    let none: (&str, Settings) = ("none", |h| h.koto_setting("none"));
    for (fields, reply, names) in cases {
        for (setting, cmd) in ASKING.into_iter().chain([none]) {
            let h = harness(&one_state(&fields));
            h.stub.set_default(reply.clone());
            for _ in 0..2 {
                let out = next(&h, cmd(&h), None);
                assert_eq!(state(&out), "review", "{setting}: {out}");
                assert_eq!(out["action"], "evidence_required", "{setting}: {out}");
            }
            let expected = match setting {
                "experimental" => vec![names.clone()],
                _ => vec![],
            };
            assert_eq!(asked(&h), expected, "{setting}");
        }
    }
}

#[test]
fn a_trial_gives_the_same_states_and_responses_as_stable() {
    let cases = [
        (
            "a confident answer",
            LONGEST_TIMEOUT,
            proceed(0.95),
            "not_applied",
        ),
        (
            "below the threshold",
            LONGEST_TIMEOUT,
            proceed(0.6),
            "not_applied",
        ),
        ("a timeout", SHORT_TIMEOUT, proceed(0.95).hold(), "error"),
        ("an error", LONGEST_TIMEOUT, Reply::status(500), "error"),
    ];
    for level in BOTH_LEVELS {
        for (name, config, reply, outcome) in &cases {
            let run = |setting: &str| {
                let h = harness(&one_state(&on_trial(level)));
                h.user_config(config);
                h.stub.set_default(reply.clone());
                let responses = [None, STOP, None].map(|d| next(&h, h.koto_setting(setting), d));
                let evidence = h.events_of("evidence_submitted");
                assert_eq!(evidence.len(), 1, "{name}, {level:?}");
                assert!(evidence[0]["payload"]["source"].is_null(), "{name}");
                (h, responses)
            };
            let (stable, expected) = run("stable");
            let (trial, responses) = run("experimental");
            assert_eq!(responses, expected, "{name}, {level:?}");
            assert_eq!(states(&trial), ["review", "rework"], "{name}, {level:?}");
            assert_eq!(states(&stable), states(&trial), "{name}, {level:?}");
            assert_eq!(stable.stub.request_count(), 0, "{name}, {level:?}");
            let consulted = trial.consultations();
            assert_eq!(consulted.len(), 1, "{name}, {level:?}");
            assert_eq!(consulted[0]["outcome"], *outcome, "{name}, {level:?}");
        }
    }
}

#[test]
fn the_agents_record_holds_the_trials_answer() {
    let too_big = "x".repeat(9000);
    // The input, the content of `notes.md`, and what the record says.
    let cases = [
        (VAR_INPUT, None, "proceed"),
        (NOTES_INPUT, None, "no_answer"),
        (NOTES_INPUT, Some(&too_big), "no_answer"),
    ];
    for level in BOTH_LEVELS {
        for (input, notes, answer) in &cases {
            let run = |setting: &str| {
                let h = harness(&judged_from(input, level));
                if let Some(notes) = notes {
                    h.context_add("notes.md", notes);
                }
                h.stub.set_default(proceed(0.95));
                next(&h, h.koto_setting(setting), None);
                let out = next(&h, h.koto_setting(setting), STOP);
                assert_eq!(state(&out), "rework", "{out}");
                h
            };
            let h = run("experimental");
            let consulted = journal_of(&h, "decider_consulted");
            assert_eq!(consulted.len(), 1, "{level:?}, {answer}: {consulted:?}");
            let answered = journal_of(&h, "decider_answered");
            assert_eq!(answered.len(), 1, "{level:?}, {answer}: {answered:?}");
            for r in [&consulted[0], &answered[0]] {
                assert_eq!(r["koto.decider.answer"], *answer, "{level:?}: {r}");
                assert_eq!(r["koto.classifier.stability"], "experimental", "{r}");
            }
            assert_eq!(answered[0]["koto.decider.agent_answer"], "stop");
            let sent = h.stub.request_count() > 0;
            assert_eq!(sent, *input == VAR_INPUT, "{level:?}, {answer}");
            for setting in ["stable", "none"] {
                let h = run(setting);
                assert!(!journal(&h).is_empty(), "the journal is on");
                assert!(journal_of(&h, "decider_consulted").is_empty(), "{setting}");
                assert!(journal_of(&h, "decider_answered").is_empty(), "{setting}");
            }
        }
    }
}

#[test]
fn a_trial_that_timed_out_is_recorded_as_asked() {
    for level in BOTH_LEVELS {
        let h = harness(&one_state(&on_trial(level)));
        h.user_config(SHORT_TIMEOUT);
        h.stub.set_default(proceed(0.95).hold());
        next(&h, experimental(&h), None);
        let consulted = journal_of(&h, "decider_consulted");
        assert_eq!(consulted.len(), 1, "{level:?}: {consulted:?}");
        let c = &consulted[0];
        assert_eq!(c["koto.decider.outcome"], "error", "{level:?}: {c}");
        assert_eq!(c["koto.decider.error_class"], "timeout", "{level:?}: {c}");

        let out = next(&h, experimental(&h), STOP);
        assert_eq!(state(&out), "rework", "{out}");
        assert_eq!(journal_of(&h, "decider_consulted").len(), 1, "{level:?}");
        let answered = journal_of(&h, "decider_answered");
        assert_eq!(answered.len(), 1, "{level:?}: {answered:?}");
        assert_eq!(answered[0]["koto.decider.answer"], "no_answer");
        assert_eq!(answered[0]["koto.decider.agent_answer"], "stop");
        for r in [c, &answered[0]] {
            assert_eq!(r["koto.classifier.stability"], "experimental", "{r}");
        }
    }
}

#[test]
fn two_questions_in_one_trial_leave_one_consulted_record() {
    for level in BOTH_LEVELS {
        let h = harness(&one_state(&(on_trial(level) + &size_field(level, ""))));
        h.stub.push(both_answers());
        next(&h, experimental(&h), None);
        let consulted = journal_of(&h, "decider_consulted");
        assert_eq!(consulted.len(), 1, "{level:?}: {consulted:?}");
        let fields = journal_of(&h, "decider_field");
        assert_eq!(fields.len(), 2, "{level:?}: {fields:?}");
        for r in fields.iter().chain(&consulted) {
            assert_eq!(r["koto.classifier.stability"], "experimental", "{r}");
        }
    }
}

#[test]
fn a_question_switched_off_is_left_out_beside_one_that_is_asked() {
    let fields = on_trial(Some("experimental")) + &size_field(None, ", mode: off");
    let h = harness(&one_state(&fields));
    h.stub.push(proceed(0.95));
    let out = next(&h, experimental(&h), None);
    assert_eq!(state(&out), "review", "{out}");
    assert_eq!(asked(&h), [["verdict"]]);
    let consulted = h.consultations();
    assert_eq!(consulted.len(), 1);
    assert!(consulted[0]["fields"].get("size").is_none());
}

#[test]
fn a_stable_question_acts_the_same_on_experimental() {
    for reply in [proceed(0.95), stop(0.95), proceed(0.85), Reply::status(500)] {
        let run = |setting: &str| {
            let h = harness(&one_state(&verdict_field(Some("stable"), "")));
            h.stub.set_default(reply.clone());
            let out = next(&h, h.koto_setting(setting), None);
            let mut consulted = h.consultations();
            assert_eq!(consulted.len(), 1, "{setting}: {out}");
            consulted[0]["latency_ms"].take();
            (out, consulted, types(&h), h.stub.request_count())
        };
        assert_eq!(run("experimental"), run("stable"));
    }
}

#[test]
fn without_a_way_to_write_a_trial_is_dropped_and_asked_again() {
    for level in BOTH_LEVELS {
        let tpl = judged_from(NOTES_INPUT, level);
        let tick = |h: &Harness, mut cmd: Command| {
            let out = cmd.args(["next", WF]).output().unwrap();
            (json_out(&out), stderr(&out), types(h))
        };
        let (trial, stable) = (harness(&tpl), harness(&tpl));
        trial.stub.set_default(proceed(0.95));
        for h in [&trial, &stable] {
            h.context_add("notes.md", "a note");
        }
        for n in 1..=2 {
            // No `decider_consulted` and no `context_read` either: both
            // logs hold the same events.
            let expected = tick(&stable, stable.koto_setting("stable"));
            let dropped = tick(&trial, dropping(&trial));
            assert_eq!(dropped, expected, "{level:?}, tick {n}");
            assert_eq!(dropped.1, "", "{level:?}, tick {n}");
            assert_eq!(trial.stub.request_count(), n, "{level:?}");
        }
        assert!(ledger(&trial).is_empty(), "{level:?}");
    }
}

#[test]
fn a_run_that_stops_at_a_trial_has_its_record() {
    for level in BOTH_LEVELS {
        let h = harness(&one_state(&on_trial(level)));
        h.stub.push(proceed(0.95));
        next(&h, experimental(&h), None);
        assert_eq!(h.consultations().len(), 1, "{level:?}");
        let lines = ledger(&h);
        assert_eq!(lines.len(), 1, "{level:?}: {lines:?}");
        assert_eq!(lines[0]["kind"], "consulted");
        let questions = reported(&h);
        assert_eq!(questions.len(), 1, "{level:?}: {questions:?}");
        assert_eq!(questions[0]["consultations"], 1);
        assert_eq!(questions[0]["paired"], 0, "no answer beside it");
    }
}

/// Produces the name that [`unreadable`]'s first directive reads.
const DETECT: &str = r#"  detect:
    default_action: {command: "echo x", capture_stdout_as: TOKEN}
    transitions:
      - target: review
"#;

/// A template that stops at a trial in `review`, whose directive can't be
/// given before `detect` ran: the tick asks and then ends in an error.
fn unreadable(level: Option<&str>) -> String {
    let field = on_trial(level);
    let routes = to("work", "verdict: proceed") + &to("rework", "verdict: stop");
    let others = OTHER_STATES.replace("target: review", "target: detect");
    let states =
        format!("  review:\n    accepts:\n{field}    transitions:\n{routes}{others}{DETECT}");
    let names = ["review", "work", "rework", "detect"];
    template("review", &states, &names).replace("of review.", "of review for {{TOKEN}}.")
}

#[test]
fn a_lost_trial_is_never_counted() {
    for level in BOTH_LEVELS {
        let cases: [(String, Settings, bool); 2] = [
            (unreadable(level), experimental, false),
            (one_state(&on_trial(level)), dropping, true),
        ];
        for (tpl, cmd, succeeds) in cases {
            let (h, stable) = (harness(&tpl), harness(&tpl));
            h.stub.set_default(proceed(0.95));
            let out = h.next(cmd(&h));
            let on_stable = stable.next(stable.koto_setting("stable"));
            assert_eq!(out.status.success(), succeeds, "{}", describe(&out));
            let warned = if succeeds { "" } else { LOST };
            let expected = describe(&on_stable) + warned;
            assert_eq!(describe(&out), expected, "{level:?}");
            assert_eq!(h.stub.request_count(), 1, "{level:?}: it was asked");

            let answered = next(&h, cmd(&h), STOP);
            assert_eq!(state(&answered), "rework", "{answered}");
            let evidence = journal_of(&h, "evidence_field");
            assert!(!evidence.is_empty(), "the agent's answer is exported");
            for r in journal(&h) {
                assert!(r.get("koto.decider.answer").is_none(), "{r}");
            }
            assert!(ledger(&h).is_empty(), "{level:?}");
            assert_eq!(reported(&h), Vec::<Value>::new(), "{level:?}");
        }
    }
}

#[test]
fn held_records_come_before_the_event_they_go_with() {
    let inputs = format!("{NOTES_INPUT}\n            - {{context: more.md, label: more}}");
    let plain = judged_from(&inputs, None);
    let rules = "  review:\n    directive_rules:\n      - \
                 {rule_id: a/rule, check: g, extent: full, when_set: PLAN_DOC}\n";
    let with_a_rule = plain.replace("  review:\n", rules);
    let run = |tpl: &str, setting: &str| {
        let h = harness(tpl);
        h.context_add("notes.md", "a note");
        h.context_add("more.md", "another");
        h.stub.push(proceed(0.95));
        let before = types(&h).len();
        let out = next(&h, h.koto_setting(setting), None);
        (out, types(&h).split_off(before))
    };
    let delivered = "instructions_delivered";
    for (tpl, events) in [
        (plain, vec![delivered]),
        (with_a_rule, vec!["rule_delivered", delivered]),
    ] {
        let (expected, alone) = run(&tpl, "none");
        assert_eq!(alone, events);
        let (out, written) = run(&tpl, "experimental");
        assert_eq!(out, expected);
        let trial = ["context_read", "context_read", "decider_consulted"];
        assert_eq!(written, [&trial[..], &events].concat());
    }
}

#[test]
fn a_held_record_keeps_its_time() {
    let h = harness(&judged_from(NOTES_INPUT, None));
    h.context_add("notes.md", "a note");
    h.user_config("[decider]\ntimeout_ms = 10000\n");
    h.stub.push(proceed(0.95).hold());
    let mut cmd = experimental(&h);
    cmd.args(["next", WF]).stdout(Stdio::null());
    let mut child = cmd.spawn().unwrap();
    assert!(h.stub.wait_for_requests(1, Duration::from_secs(60)));
    // The provider has the question and hasn't answered yet.
    let asked_at = koto::engine::types::now_iso8601();
    std::thread::sleep(Duration::from_millis(5));
    h.stub.release();
    assert!(child.wait().unwrap().success());
    let time = |kind: &str| {
        let events = h.events_of(kind);
        assert_eq!(events.len(), 1, "{kind}");
        events[0]["timestamp"].as_str().unwrap().to_string()
    };
    let (read, consulted) = (time("context_read"), time("decider_consulted"));
    assert!(read <= asked_at, "{read} is after {asked_at}");
    assert!(asked_at < consulted, "{consulted} is before {asked_at}");
    assert!(consulted <= time("instructions_delivered"));
}

/// A session in the batch state `plan`, whose one child has finished since the
/// last tick. The next one completes the batch and goes on to `review`, with
/// `verdict` on trial.
fn at_a_finished_batch() -> Harness {
    let plan = r#"  plan:
    accepts:
      tasks: {type: tasks, required: true}
    gates:
      done: {type: children-complete}
    materialize_children: {from_field: tasks, default_template: child.md}
    transitions:
      - target: review
        when: {gates.done.all_complete: true}
"#;
    let tpl = one_state(&on_trial(None))
        .replace("initial_state: review", "initial_state: plan")
        .replace("\nstates:\n", &format!("\nstates:\n{plan}"))
        + "\n## plan\n\nPlan.\n";
    let h = Harness::new(&tpl);
    let child = r#"---
name: child
version: "1.0"
initial_state: work
states:
  work:
    accepts:
      done: {type: boolean, required: true}
    transitions:
      - target: finished
        when: {done: true}
  finished:
    terminal: true
---

## work

Work.

## finished

Finished.
"#;
    std::fs::write(h.dir.join("child.md"), child).unwrap();
    h.init();
    let tasks = r#"{"tasks": [{"name": "t1", "waits_on": []}]}"#;
    let out = next(&h, experimental(&h), Some(tasks));
    assert_eq!(state(&out), "plan", "{out}");
    let mut finish = h.koto();
    finish.args(["next", &format!("{WF}.t1"), "--no-cleanup"]);
    let finish = finish.args(["--with-data", r#"{"done": true}"#]);
    let out = finish.output().unwrap();
    assert!(out.status.success(), "{}", describe(&out));
    assert_eq!(state(&json_out(&out)), "finished");
    h
}

#[test]
fn a_trial_beside_a_finished_batch_is_still_paired() {
    let h = at_a_finished_batch();
    let before = h.events().len();
    h.stub.push(proceed(0.95));
    let out = next(&h, experimental(&h), None);
    assert_eq!(state(&out), "review", "{out}");

    for kind in ["batch_finalized", "decider_consulted"] {
        assert_eq!(h.events_of(kind).len(), 1, "{kind}");
    }
    let tick = h.events().split_off(before);
    let written = |kind: &str| {
        let at = tick.iter().position(|e| e["type"] == kind);
        let at = at.unwrap_or_else(|| panic!("this tick wrote no {kind}: {tick:?}"));
        (at, tick[at]["timestamp"].as_str().unwrap())
    };
    let (finalized, finalized_at) = written("batch_finalized");
    let (consulted, consulted_at) = written("decider_consulted");
    // The record stands after the batch's event and keeps its earlier time.
    assert!(finalized < consulted, "{tick:?}");
    assert!(consulted_at <= finalized_at, "{tick:?}");
    let entered = h.events_of("transitioned").pop().unwrap();
    assert_eq!(h.consultations()[0]["visit_seq"], entered["seq"]);
    let out = next(&h, experimental(&h), STOP);
    assert_eq!(state(&out), "rework", "{out}");
    let answered = journal_of(&h, "decider_answered");
    assert_eq!(answered.len(), 1, "{answered:?}");
    assert_eq!(answered[0]["koto.decider.answer"], "proceed");
}

// ---------------------------------------------------------------------------
// criteria on trial: graded and recorded beside the gates
// ---------------------------------------------------------------------------

/// A stable criterion beside an experimental one.
fn mixed() -> String {
    criterion("reasons", Some("stable")) + &criterion("tone", Some("experimental"))
}

/// The criterion `plain` without a level. It says `veto`, so nothing but the
/// missing level keeps it from blocking.
fn unnamed() -> String {
    criterion("plain", None) + "            mode: veto\n"
}

/// Both criteria that may only be asked on trial, by name.
fn trial_criteria() -> [(&'static str, String); 2] {
    let tone = criterion("tone", Some("experimental"));
    [("tone", tone), ("plain", unnamed())]
}

/// The gate `name`: a check of what `command` prints.
fn check(name: &str, command: &str, criteria: &str) -> String {
    format!(
        "      {name}:\n        type: decider-check\n        command: \"{command}\"\n        \
         label: {name}\n        criteria:\n{criteria}"
    )
}

/// `state`, made by [`check_state`], stopping for the agent's `done`.
fn asking_done(state: &str) -> String {
    let accepts = "    accepts:\n      done: {type: boolean, required: true, description: Done?}\n";
    state.replace(
        "    transitions:\n      - target: finished\n",
        &format!(
            "{accepts}    transitions:\n      - target: finished\n        when: {{done: true}}\n"
        ),
    )
}

/// A run in the state `work` of `states`, with something to grade.
fn checking(states: &str) -> Harness {
    let h = harness(&template("work", states, &["work"]));
    write_slice(&h);
    h
}

/// The answer to the criterion `id` alone.
fn grade(id: &str, verdict: &str) -> Reply {
    answers(json!({id: graded(verdict)}))
}

/// Take the lock file `path` as another `koto next` would: `operation` says
/// whether to wait for it. `None` when somebody has it.
#[cfg(unix)]
fn lock_file(path: &Path, operation: i32) -> Option<std::fs::File> {
    use std::os::unix::io::AsRawFd as _;
    let mut open = std::fs::OpenOptions::new();
    let f = open.create(true).truncate(false).write(true);
    let f = f.open(path).unwrap();
    // SAFETY: the descriptor belongs to `f`, which outlives the call.
    let taken = unsafe { libc::flock(f.as_raw_fd(), operation) };
    (taken == 0).then_some(f)
}

#[cfg(unix)]
fn try_lock(path: &Path) -> Option<std::fs::File> {
    lock_file(path, libc::LOCK_EX | libc::LOCK_NB)
}

#[cfg(unix)]
fn wait_for_lock(path: &Path) -> Option<std::fs::File> {
    lock_file(path, libc::LOCK_EX)
}

fn checks(h: &Harness) -> Vec<Value> {
    let events = h.events_of("decider_checked");
    events.into_iter().map(|e| e["payload"].clone()).collect()
}

/// How often the check's command ran.
fn extractions(h: &Harness) -> usize {
    let marks = std::fs::read_to_string(h.dir.join("extracted.txt")).unwrap_or_default();
    marks.lines().count()
}

#[test]
fn a_mixed_check_blocks_on_its_stable_criterion_alone() {
    let h = checking(&check_state("work", ("", ""), &mixed()));
    h.stub.push(grade("reasons", "fail"));
    h.stub.push(grade("tone", "fail"));
    let out = next(&h, experimental(&h), None);
    assert_eq!(state(&out), "work", "{out}");
    let output = &out["blocking_conditions"][0]["output"];
    assert_eq!(output["failed"], json!(["reasons"]), "{out}");
    assert_eq!(asked(&h), [["reasons"], ["tone"]]);
    assert_eq!(extractions(&h), 1);
    let said = checks(&h);
    let said: Vec<Value> = said
        .iter()
        .map(|c| json!([c["rule_id"], c["outcome"], c["mode"], c["blocked"]]))
        .collect();
    let expected = json!([
        ["reasons", "fail", "veto", true],
        ["tone", "fail", "shadow", false]
    ]);
    assert_eq!(Value::Array(said), expected);
}

#[test]
fn a_checks_record_goes_in_before_the_next_event() {
    let alone = criterion("tone", Some("experimental"));
    let gate = "      change:\n        type: context-exists\n        key: change.md\n";
    let gated = (
        "        when: {gates.change.exists: true}\n",
        "gate_evaluated",
    );
    let moves_on = check_state("work", ("", ""), &alone);
    let stops = asking_done(&moves_on);
    let blocked = check_state("work", (gate, gated.0), &alone);
    for (states, before, after) in [
        (moves_on, "intent_updated", "transitioned"),
        (stops, "intent_updated", "instructions_delivered"),
        (blocked, gated.1, "instructions_delivered"),
    ] {
        let h = checking(&states);
        h.stub.push(grade("tone", "fail"));
        let out = next(&h, experimental(&h), None);
        let events = h.events();
        let at = events.iter().position(|e| e["type"] == "decider_checked");
        let at = at.unwrap_or_else(|| panic!("{after}: no record, {out}"));
        assert_eq!(events[at - 1]["type"], before, "{out}");
        assert_eq!(events[at + 1]["type"], after, "{out}");
        assert_eq!(checks(&h).len(), 1, "{after}");
        let entered = &events[..at];
        let entered = entered.iter().rfind(|e| e["payload"]["to"] == "work");
        let visit = &events[at]["payload"]["visit_seq"];
        assert_eq!(
            visit,
            &entered.unwrap()["seq"],
            "{after}: the visit that ends"
        );
    }
}

#[test]
fn a_trial_criterion_is_asked_only_on_experimental() {
    let [(_, tone), (_, plain)] = trial_criteria();
    let work = check_state("work", ("", ""), &(tone + &plain));
    let none: (&str, Settings) = ("none", |h| h.koto_setting("none"));
    for (setting, cmd) in ASKING.into_iter().chain([none]) {
        let h = checking(&asking_done(&work));
        h.stub.push(grade("plain", "fail"));
        h.stub.push(grade("tone", "fail"));
        let out = next(&h, cmd(&h), None);
        assert_eq!(out["action"], "evidence_required", "{setting}: {out}");
        if setting != "experimental" {
            assert_eq!(h.stub.request_count(), 0, "{setting}");
            assert_eq!(extractions(&h), 0, "{setting}");
            assert!(checks(&h).is_empty(), "{setting}");
            continue;
        }
        assert_eq!(asked(&h), [["plain"], ["tone"]]);
        assert_eq!(extractions(&h), 1);
        let said = checks(&h);
        assert_eq!(said.len(), 2, "{said:?}");
        for (c, (id, level)) in said
            .iter()
            .zip([("plain", None), ("tone", Some("experimental"))])
        {
            assert_eq!(c["rule_id"], id, "{c}");
            assert_eq!(c["mode"], "shadow", "{c}");
            assert_eq!(c["blocked"], false, "{c}");
            assert_eq!(c.get("stability").and_then(Value::as_str), level, "{c}");
        }
    }
}

#[test]
fn a_trial_check_gives_the_same_states_and_responses_as_stable() {
    // Neither side is sure enough.
    let below = |id: &str| {
        let mut unsure = graded("pass");
        unsure["probabilities"] = json!({"pass": 0.6, "fail": 0.38, "unclear": 0.02});
        answers(json!({id: unsure}))
    };
    // What the criterion on trial gets, and what its record says.
    let cases = [
        ("a pass", LONGEST_TIMEOUT, None, "pass"),
        ("a fail", LONGEST_TIMEOUT, None, "fail"),
        ("below the threshold", LONGEST_TIMEOUT, None, "escape"),
        (
            "a timeout",
            SHORT_TIMEOUT,
            Some(reasons_only("pass").hold()),
            "unanswered",
        ),
        (
            "an error",
            LONGEST_TIMEOUT,
            Some(Reply::status(500)),
            "unanswered",
        ),
    ];
    for (id, trial) in trial_criteria() {
        for beside in [false, true] {
            let stable = criterion("reasons", Some("stable"));
            let criteria = if beside {
                stable + &trial
            } else {
                trial.clone()
            };
            let tpl = asking_done(&check_state("work", ("", ""), &criteria));
            for (name, config, every, outcome) in &cases {
                let case = format!("{name}, {id}, beside a stable one: {beside}");
                let run = |setting: &str| {
                    let h = checking(&tpl);
                    h.user_config(config);
                    if let Some(reply) = every {
                        h.stub.set_default(reply.clone());
                    } else {
                        if beside {
                            h.stub.push(reasons_only("fail"));
                        }
                        h.stub.push(match *outcome {
                            "escape" => below(id),
                            verdict => grade(id, verdict),
                        });
                    }
                    let done = Some(r#"{"done": true}"#);
                    let responses =
                        [None, None, done].map(|d| next(&h, h.koto_setting(setting), d));
                    (h, responses)
                };
                let (stable, expected) = run("stable");
                let (trial, responses) = run("experimental");
                assert_eq!(responses, expected, "{case}");
                assert_eq!(states(&trial), states(&stable), "{case}");
                let reached = if beside { "work" } else { "finished" };
                assert_eq!(state(&responses[2]), reached, "{case}");
                if beside && every.is_none() {
                    let attempts = &responses[1]["attempts"]["rules"]["comments"];
                    assert!(attempts["reasons"].is_object(), "{case}: {attempts}");
                }
                for kind in ["gate_evaluated", "decider_fallback", "rule_delivered"] {
                    let written = |h: &Harness| h.events_of(kind).len();
                    assert_eq!(written(&trial), written(&stable), "{case}: {kind}");
                }
                let said = checks(&trial);
                let said: Vec<&Value> = said.iter().filter(|c| c["rule_id"] == id).collect();
                assert_eq!(said.len(), 1, "{case}: {said:?}");
                assert_eq!(said[0]["outcome"], *outcome, "{case}");
                assert_eq!(said[0]["blocked"], false, "{case}");
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn each_reason_is_recorded_and_holds_nothing_on_trial() {
    let units = (1..=33).map(|n| json!({"key": format!("u-{n}"), "text": "a"}).to_string() + "\n");
    let (units, slice) = (units.collect::<String>(), "// add a and b\n".to_string());
    let pass = || grade("c1", "pass");
    for (reason, slice, reply) in [
        ("provider_error", &slice, Reply::status(401)),
        ("unreadable_response", &slice, answers(json!({}))),
        ("over_budget", &"x".repeat(2561), pass()),
        ("extraction_failed", &slice, pass()),
        ("cap_spent", &slice, pass()),
        ("busy", &slice, pass()),
        ("unit_limit", &units, pass()),
    ] {
        for level in ["stable", "experimental"] {
            let mut work = check_state("work", ("", ""), &criterion("c1", Some(level)));
            if reason == "extraction_failed" {
                work = work.replace("cat slice.txt", "exit 3");
            }
            if reason == "unit_limit" {
                let label = "        label: comments\n";
                work = work.replace(label, &format!("{label}        units: jsonl\n"));
            }
            // A state may declare four criteria, so four calls are spent in
            // one before.
            let before = ["c2", "c3", "c4", "c5"];
            let mut initial = "work";
            if reason == "cap_spent" {
                let four: String = before.map(|id| criterion(id, Some(level))).concat();
                let first = check_state("first", ("", ""), &four);
                work = first.replace("target: finished", "target: work") + &work;
                initial = "first";
            }
            let h = harness(&template(initial, &work, &["first", "work"]));
            std::fs::write(h.dir.join("slice.txt"), slice).unwrap();
            if reason == "cap_spent" {
                for id in before {
                    h.stub.push(grade(id, "pass"));
                }
            }
            h.stub.set_default(reply.clone());
            let lock = (reason == "busy").then(|| {
                // How long a stable use waits for it goes by this limit.
                h.user_config("[decider]\ntimeout_ms = 50\n");
                let path = match level {
                    "stable" => h.lock_path(),
                    _ => h.trial_lock_path(),
                };
                try_lock(&path).expect("nobody else has the lock")
            });
            let mut cmd = experimental(&h);
            if lock.is_some() {
                cmd.env(LIMIT, SHORT_LIMIT);
            }
            let out = next(&h, cmd, None);
            drop(lock);
            let said = checks(&h);
            let without: Vec<&Value> = said
                .iter()
                .filter(|c| c["outcome"] == "unanswered")
                .collect();
            assert_eq!(without.len(), 1, "{reason}, {level}: {said:?}");
            assert_eq!(without[0]["reason"], reason, "{level}");
            let fallbacks = h.events_of("decider_fallback").len();
            if level == "stable" {
                assert_eq!(state(&out), "work", "{reason}: {out}");
                let status = &out["blocking_conditions"][0]["status"];
                assert_eq!(status, "pending", "{reason}: {out}");
                assert_eq!(fallbacks, 1, "{reason}");
            } else {
                assert_eq!(state(&out), "finished", "{reason}: {out}");
                assert_eq!(fallbacks, 0, "{reason}");
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn a_trial_criterion_is_asked_and_recorded_once_for_an_input() {
    for (id, trial) in trial_criteria() {
        let tpl = asking_done(&check_state("work", ("", ""), &trial));
        // Three ticks on an unchanged input: the requests and records so far.
        let three_with = |cmd: Settings, h: &Harness, requests: usize, records: usize| {
            for n in 1..=3 {
                next(h, cmd(h), None);
                assert_eq!(h.stub.request_count(), requests, "{id}, tick {n}");
                assert_eq!(checks(h).len(), records, "{id}, tick {n}");
            }
        };
        let three = |h: &Harness, requests, records| three_with(experimental, h, requests, records);
        for reply in [grade(id, "fail"), Reply::status(401)] {
            let h = checking(&tpl);
            h.stub.set_default(reply);
            three(&h, 1, 1);
            std::fs::write(h.dir.join("slice.txt"), "// why a and b add up\n").unwrap();
            three(&h, 2, 2);
        }

        let h = checking(&tpl);
        h.stub.set_default(grade(id, "fail"));
        std::fs::write(h.dir.join("slice.txt"), "x".repeat(2561)).unwrap();
        three(&h, 0, 1);
        std::fs::write(h.dir.join("slice.txt"), "y".repeat(2561)).unwrap();
        three(&h, 0, 2);

        // An attempt nobody made doesn't stand in the way of a later one.
        let h = checking(&tpl);
        h.stub.set_default(grade(id, "fail"));
        let lock = try_lock(&h.trial_lock_path()).expect("nobody else has the lock");
        let short = |h: &Harness| {
            let mut cmd = experimental(h);
            cmd.env(LIMIT, SHORT_LIMIT);
            cmd
        };
        three_with(short, &h, 0, 1);
        drop(lock);
        three(&h, 1, 2);
        let said: Vec<Value> = checks(&h).iter().map(|c| c["outcome"].clone()).collect();
        assert_eq!(said, ["unanswered", "fail"]);
    }
}

#[test]
fn a_trial_check_that_cannot_run_changes_nothing_for_a_stable_one() {
    let reasons = check(
        "comments",
        "cat slice.txt",
        &criterion("reasons", Some("stable")),
    );
    let tick = |command: &str, level: &str, setting: &str| {
        let lint = check("lint", command, &criterion("tone", Some(level)));
        // `detect` gives the name TOKEN its value, and hasn't run yet.
        let states = format!(
            "  work:\n    gates:\n{reasons}{lint}    accepts:\n      \
             done: {{type: boolean, required: true, description: Done?}}\n    transitions:\n      \
             - target: finished\n        when: {{done: true}}\n      \
             - target: detect\n        when: {{done: false}}\n{}",
            DETECT.replace("target: review", "target: work")
        );
        let h = harness(&template("work", &states, &["work", "detect"]));
        write_slice(&h);
        h.stub.set_default(reasons_only("fail"));
        let out = h.next(h.koto_setting(setting));
        (h, out)
    };
    let missing = "no-such-command-7c1e";
    for command in ["cat {{TOKEN}}", missing] {
        let (_, expected) = tick(command, "experimental", "stable");
        assert_eq!(state(&json_out(&expected)), "work");
        let (h, out) = tick(command, "experimental", "experimental");
        assert_eq!(describe(&out), describe(&expected), "{command}");
        assert_eq!(asked(&h), [["reasons"]], "{command}");
        let said = checks(&h);
        assert_eq!(said.len(), 2, "{command}: {said:?}");
        assert_eq!(said[0]["outcome"], "fail", "{command}");
        assert_eq!(said[1]["rule_id"], "tone", "{command}");
        assert_eq!(said[1]["reason"], "extraction_failed", "{command}");
        assert!(!describe(&out).contains("recorded PATH"), "{command}");
    }
    // A gate with that command does bring the note.
    let (_, noted) = tick(missing, "stable", "stable");
    let said = describe(&noted);
    assert!(said.contains("gate 'lint' failed"), "{said}");
    assert!(said.contains("recorded PATH"), "{said}");
}

#[test]
fn the_exported_check_names_the_level_and_the_visit() {
    for (id, trial) in trial_criteria() {
        for (reply, outcome, reason) in [
            (grade(id, "fail"), "fail", None),
            (Reply::status(401), "unanswered", Some("provider_error")),
        ] {
            let h = checking(&asking_done(&check_state("work", ("", ""), &trial)));
            h.stub.set_default(reply);
            next(&h, experimental(&h), None);
            let out = next(&h, experimental(&h), Some(r#"{"done": true}"#));
            assert_eq!(state(&out), "finished", "{out}");
            let records = journal_of(&h, "decider_checked");
            assert_eq!(records.len(), 1, "{id}: {records:?}");
            let r = &records[0];
            assert_eq!(r["koto.rule.id"], id, "{r}");
            assert_eq!(r["koto.classifier.stability"], "experimental", "{r}");
            assert_eq!(r["koto.decider.outcome"], outcome, "{r}");
            let said = r.get("koto.decider.reason").and_then(Value::as_str);
            assert_eq!(said, reason, "{r}");
            assert_eq!(r["koto.decider.blocked"], false, "{r}");
            let entered = &h.events_of("transitioned")[0];
            assert_eq!(entered["payload"]["to"], "work");
            assert_eq!(r["koto.visit.seq"], entered["seq"], "{r}");
            for kind in [
                "decider_fallback",
                "decider_check_answered",
                "decider_answered",
            ] {
                assert!(journal_of(&h, kind).is_empty(), "{id}: {kind}");
            }
        }
    }
}

#[test]
fn only_a_written_check_reaches_the_ledger() {
    for (id, trial) in trial_criteria() {
        let tpl = asking_done(&check_state("work", ("", ""), &trial));
        let tick = |cmd: Settings| {
            let h = checking(&tpl);
            h.stub.set_default(grade(id, "fail"));
            let out = h.next(cmd(&h));
            (h, describe(&out))
        };
        let (_, expected) = tick(|h| h.koto_setting("stable"));
        let (h, out) = tick(experimental);
        assert_eq!(out, expected, "{id}");
        let lines = ledger(&h);
        assert_eq!(lines.len(), 1, "{id}: {lines:?}");
        assert_eq!(lines[0]["kind"], "checked");
        assert_eq!(lines[0]["rule_id"], id);
        assert_eq!(lines[0]["visit_seq"], checks(&h)[0]["visit_seq"]);

        let (h, out) = tick(dropping);
        assert_eq!(out, expected, "{id}");
        assert_eq!(h.stub.request_count(), 1, "{id}: it was asked");
        assert!(checks(&h).is_empty(), "{id}");
        assert!(ledger(&h).is_empty(), "{id}");
    }
}

/// Like [`unreadable`], stopping in `work` at a check of `criteria`: the tick
/// grades and then ends in an error.
fn unreadable_check(criteria: &str) -> String {
    let work = check_state("work", ("", ""), criteria);
    let work = asking_done(&work) + "      - target: detect\n        when: {done: false}\n";
    let states = work + &DETECT.replace("target: review", "target: work");
    template("work", &states, &["work", "detect"]).replace("of work.", "of work for {{TOKEN}}.")
}

#[test]
fn a_lost_check_is_never_counted() {
    for (id, trial) in trial_criteria() {
        let tpl = unreadable_check(&trial);
        let tick = |setting: &str| {
            let h = harness(&tpl);
            write_slice(&h);
            h.stub.set_default(grade(id, "fail"));
            let out = h.next(h.koto_setting(setting));
            assert!(!out.status.success(), "{}", describe(&out));
            (h, describe(&out))
        };
        let (h, out) = tick("experimental");
        assert_eq!(out, tick("stable").1 + LOST, "{id}");
        assert_eq!(h.stub.request_count(), 1, "{id}: it was asked");
        assert!(checks(&h).is_empty(), "{id}");
        assert!(ledger(&h).is_empty(), "{id}");
    }
}

/// A state `review` with a check of `criteria` and the question `fields`.
fn checked_question(criteria: &str, fields: &str, routes: &str) -> String {
    let gate = check("comments", "cat slice.txt", criteria);
    reviewed(&format!("    gates:\n{gate}"), fields, routes)
}

#[test]
fn a_stable_question_beside_a_trial_check_is_still_asked() {
    let routes = to("work", "verdict: proceed") + &to("rework", "verdict: stop");
    for (id, trial) in trial_criteria() {
        let tpl = checked_question(&trial, &verdict_field(Some("stable"), ""), &routes);
        let run = |setting: &str| {
            let h = harness(&tpl);
            write_slice(&h);
            if setting == "experimental" {
                h.stub.push(grade(id, "fail"));
            }
            h.stub.push(proceed(0.95));
            let out = next(&h, h.koto_setting(setting), None);
            (h, out)
        };
        let (_, expected) = run("stable");
        assert_eq!(state(&expected), "work", "{expected}");
        let (h, out) = run("experimental");
        assert_eq!(out, expected, "{id}");
        assert_eq!(asked(&h), [[id], ["verdict"]]);
        assert_eq!(h.consultations()[0]["outcome"], "applied", "{id}");
        let types = types(&h);
        let at = types.iter().position(|t| t == "decider_checked").unwrap();
        assert_eq!(types[at + 1], "decider_consulted", "{id}: {types:?}");
    }
}

/// A check with a stable and an experimental criterion and an experimental
/// question, in one state.
fn check_and_question(criteria: &str) -> String {
    let routes = to("work", "size: small") + &to("rework", "size: large");
    checked_question(criteria, &size_field(Some("experimental"), ""), &routes)
}

/// The most a test allows something to take; only a hung run gets there.
const HUNG: Duration = Duration::from_secs(60);

#[cfg(unix)]
#[test]
fn a_trial_holding_its_lock_leaves_another_commands_stable_check_answered() {
    let h = harness(&check_and_question(&mixed()));
    write_slice(&h);
    h.stub.push(reasons_only("pass"));
    let lock = try_lock(&h.trial_lock_path()).expect("nobody else has the lock");
    let mut cmd = experimental(&h);
    cmd.env(LIMIT, "300");
    let out = next(&h, cmd, None);
    drop(lock);
    assert_eq!(out["action"], "evidence_required", "{out}");
    assert_eq!(asked(&h), [["reasons"]]);
    let said = checks(&h);
    assert_eq!(said.len(), 2, "{said:?}");
    assert_eq!(said[0]["outcome"], "pass");
    assert_eq!(said[1]["reason"], "busy");
    assert!(h.consultations().is_empty(), "the question isn't asked");

    // While a trial waits for its answer, only its own lock is taken.
    let tone = criterion("tone", Some("experimental"));
    let question = one_state(&on_trial(Some("experimental")));
    let of_check = template("work", &check_state("work", ("", ""), &tone), &["work"]);
    for (tpl, reply) in [(of_check, grade("tone", "fail")), (question, proceed(0.95))] {
        let h = harness(&tpl);
        write_slice(&h);
        h.stub.set_default(reply.hold());
        let mut cmd = experimental(&h);
        cmd.args(["next", WF, "--no-cleanup"]).stdout(Stdio::null());
        let started = Instant::now();
        let mut child = cmd.spawn().unwrap();
        assert!(h.stub.wait_for_requests(1, HUNG));
        let stable_free = try_lock(&h.lock_path()).is_some();
        let trial_free = try_lock(&h.trial_lock_path()).is_some();
        let in_time = started.elapsed() < Duration::from_secs(10);
        h.stub.release();
        assert!(child.wait().unwrap().success());
        assert!(stable_free, "the trial holds decider.lock");
        if trial_free {
            assert!(in_time, "koto's 10 seconds ran out before the test looked");
            panic!("the trial doesn't hold its lock");
        }
    }
}

#[test]
fn trial_checks_leave_stable_uses_their_calls() {
    let ids = ["t1", "t2", "t3", "t4"];
    let four: String = ids
        .iter()
        .map(|id| criterion(id, Some("experimental")))
        .collect();
    let expect = |h: &Harness, last: &str, reached: &str| {
        for id in ids {
            h.stub.push(grade(id, "fail"));
        }
        h.stub.push(match last {
            "verdict" => proceed(0.95),
            id => grade(id, "pass"),
        });
        let out = next(h, experimental(h), None);
        assert_eq!(state(&out), reached, "{out}");
        assert_eq!(asked(h), [["t1"], ["t2"], ["t3"], ["t4"], [last]]);
    };
    let routes = to("work", "verdict: proceed") + &to("rework", "verdict: stop");
    let question = verdict_field(Some("stable"), "");
    let h = harness(&checked_question(&four, &question, &routes));
    write_slice(&h);
    expect(&h, "verdict", "work");

    let two_states = |first: &str, second: &str| {
        let states = format!(
            "  first:\n    gates:\n{first}    transitions:\n      - target: work\n  \
             work:\n    gates:\n{second}    transitions:\n      - target: finished\n"
        );
        let h = harness(&template("first", &states, &["first", "work"]));
        write_slice(&h);
        h
    };
    let stable = criterion("reasons", Some("stable"));
    let h = two_states(
        &check("trial", "cat slice.txt", &four),
        &check("comments", "cat slice.txt", &stable),
    );
    expect(&h, "reasons", "finished");

    let in_units = |check: String| {
        check.replace(
            "        criteria:",
            "        units: jsonl\n        criteria:",
        )
    };
    let tone = criterion("tone", Some("experimental"));
    let h = two_states(
        &in_units(check("trial", "cat units.jsonl", &tone)),
        &in_units(check("comments", "tail -n 1 units.jsonl", &stable)),
    );
    let unit = |n: usize| json!({"key": format!("u-{n}"), "text": "a"}).to_string() + "\n";
    let units: String = (1..=32).map(unit).collect();
    std::fs::write(h.dir.join("units.jsonl"), units).unwrap();
    for _ in 0..32 {
        h.stub.push(grade("tone", "fail"));
    }
    h.stub.push(reasons_only("pass"));
    let out = next(&h, experimental(&h), None);
    assert_eq!(state(&out), "finished", "{out}");
    let asked = asked(&h).concat();
    assert_eq!(asked.iter().filter(|q| *q == "tone").count(), 32);
    assert_eq!(asked.last().unwrap(), "reasons");
    let said = checks(&h);
    assert_eq!(said.len(), 33);
    assert!(
        said.iter().all(|c| c["outcome"] != "unanswered"),
        "{said:?}"
    );
}

#[cfg(unix)]
#[test]
fn two_trials_in_one_command_are_both_recorded_in_order() {
    let tone = criterion("tone", Some("experimental"));
    let h = harness(&check_and_question(&tone));
    write_slice(&h);
    h.stub.push(grade("tone", "fail").hold());
    h.stub
        .push(answers(choice("size", ("small", 0.97), "large")));
    let mut cmd = experimental(&h);
    cmd.args(["next", WF, "--no-cleanup"]).stdout(Stdio::null());
    let mut child = cmd.spawn().unwrap();
    assert!(h.stub.wait_for_requests(1, HUNG));
    // Another command that waits for the lock gets it as soon as it's free.
    // Were that between the two trials, the question couldn't be asked.
    let path = h.trial_lock_path();
    let waiting = std::thread::spawn(move || wait_for_lock(&path));
    std::thread::sleep(Duration::from_millis(100));
    h.stub.release();
    assert!(child.wait().unwrap().success());
    drop(waiting.join().unwrap());

    assert_eq!(asked(&h), [["tone"], ["size"]]);
    let recorded: Vec<String> = types(&h)
        .into_iter()
        .filter(|t| t.starts_with("decider_"))
        .collect();
    assert_eq!(recorded, ["decider_checked", "decider_consulted"]);
}

// ---------------------------------------------------------------------------
// what trials may cost a command
// ---------------------------------------------------------------------------

/// The most that its trials may add to a command.
#[cfg(unix)]
const MOST: Duration = Duration::from_millis(2500);

/// What a command takes at least when its trial waited for its time to pass.
#[cfg(unix)]
const WAITED: Duration = Duration::from_millis(1500);

/// A first state with the experimental criterion `tone` on what `command`
/// prints, and then `review` with the experimental question `verdict`.
#[cfg(unix)]
fn check_then_question(command: &str) -> String {
    let gate = check(
        "comments",
        command,
        &criterion("tone", Some("experimental")),
    );
    behind(&one_state(&on_trial(Some("experimental"))), "review", &gate)
}

/// `tpl` with a state `first` before its initial one, `next`, that holds
/// `gate`.
#[cfg(unix)]
fn behind(tpl: &str, next: &str, gate: &str) -> String {
    let first = format!("  first:\n    gates:\n{gate}    transitions:\n      - target: {next}\n");
    let initial = format!("initial_state: {next}");
    tpl.replace(&initial, "initial_state: first")
        .replace("\nstates:\n", &format!("\nstates:\n{first}"))
        + "\n## first\n\nFirst.\n"
}

/// The processes whose command line names the harness's directory and `word`.
#[cfg(unix)]
fn running(h: &Harness, word: &str) -> Vec<i32> {
    let ps = Command::new("ps")
        .args(["-axww", "-o", "pid=,args="])
        .output();
    let dir = h.dir.to_string_lossy();
    String::from_utf8_lossy(&ps.unwrap().stdout)
        .lines()
        .filter(|l| l.contains(&*dir) && l.contains(word))
        .map(|l| l.split_whitespace().next().unwrap().parse().unwrap())
        .collect()
}

/// The run on `experimental` of one try, and the time on each setting.
#[cfg(unix)]
struct Try {
    h: Harness,
    stable: Duration,
    experimental: Duration,
    /// Why the try counts as missed whatever its times are.
    spoiled: Option<String>,
}

#[cfg(unix)]
impl Try {
    /// Whether the trials added no more than they may. The times are printed
    /// for a run that shows its output.
    fn in_time(&self) -> bool {
        println!("{}", self.times());
        self.experimental.saturating_sub(self.stable) <= MOST
    }

    fn times(&self) -> String {
        let (stable, experimental) = (self.stable.as_millis(), self.experimental.as_millis());
        let added = experimental as i128 - stable as i128;
        let times = format!("stable {stable} ms, experimental {experimental} ms, added {added} ms");
        match &self.spoiled {
            Some(why) => format!("{times}; {why}"),
            None => times,
        }
    }
}

/// How long to look for a lock that the test itself let go. A process that
/// another test starts just then shares it until its program runs.
#[cfg(unix)]
const LET_GO: Duration = Duration::from_millis(1000);

/// `None` once `path` can be locked, or that it stayed taken for [`LET_GO`].
#[cfg(unix)]
fn still_taken(path: &Path) -> Option<String> {
    let since = Instant::now();
    while try_lock(path).is_none() {
        let waited = since.elapsed();
        if waited >= LET_GO {
            let (path, ms) = (path.display(), waited.as_millis());
            return Some(format!("{path} stayed taken, polled for {ms} ms"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

/// Run `tpl` once on each setting with koto's own limit for trials and the
/// provider's longest. `run` runs the command it gets; `holds` says that it
/// takes the trial lock itself and lets it go. What has to hold however slow
/// the machine is, is asserted here.
#[cfg(unix)]
fn try_once(
    tpl: &str,
    reply: &Reply,
    holds: bool,
    run: impl Fn(&Harness, Command) -> Output,
) -> Try {
    let on = |setting: &str| {
        let h = harness(tpl);
        write_slice(&h);
        h.stub.set_default(reply.clone());
        let mut cmd = h.koto_setting(setting);
        cmd.env_remove(LIMIT).args(["next", WF, "--no-cleanup"]);
        let started = Instant::now();
        let out = run(&h, cmd);
        let took = started.elapsed();
        assert!(out.status.success(), "{}", describe(&out));
        assert!(try_lock(&h.lock_path()).is_some(), "decider.lock is held");
        let trial_lock = h.trial_lock_path();
        let spoiled = match holds {
            true => still_taken(&trial_lock),
            false => {
                assert!(try_lock(&trial_lock).is_some(), "the trial lock is held");
                None
            }
        };
        // A killed process can take a moment to exit.
        let since = Instant::now();
        while !running(&h, "extraction").is_empty() {
            assert!(since.elapsed() < HUNG, "the command left a process");
            std::thread::sleep(Duration::from_millis(10));
        }
        (h, json_out(&out), took, spoiled)
    };
    let (on_stable, expected, stable, first) = on("stable");
    let (h, out, experimental, second) = on("experimental");
    assert_eq!(out, expected);
    assert_eq!(states(&h), states(&on_stable));
    assert_eq!(on_stable.stub.request_count(), 0);
    Try {
        h,
        stable,
        experimental,
        spoiled: first.or(second),
    }
}

/// `try_it` up to five times, until a try is as good as `good` asks.
#[cfg(unix)]
fn one_of_five(try_it: impl Fn() -> Try, good: impl Fn(&Try) -> bool) {
    let mut missed = Vec::new();
    while missed.len() < 5 {
        let tried = try_it();
        if tried.spoiled.is_none() && good(&tried) {
            return;
        }
        println!("missed: {}", tried.times());
        missed.push(tried.times());
    }
    panic!("five tries missed: {missed:#?}");
}

#[cfg(unix)]
fn just_run(_: &Harness, mut cmd: Command) -> Output {
    cmd.output().unwrap()
}

#[cfg(unix)]
#[test]
fn a_provider_that_never_replies_adds_at_most_2500_ms() {
    let tpl = check_then_question("cat slice.txt");
    let silent = proceed(0.95).hold();
    let try_it = || {
        let tried = try_once(&tpl, &silent, false, just_run);
        assert!(tried.experimental >= WAITED, "{}", tried.times());
        tried
    };
    one_of_five(try_it, Try::in_time);
}

#[cfg(unix)]
#[test]
fn a_held_trial_lock_adds_at_most_2500_ms() {
    let tpl = check_then_question("cat slice.txt");
    let try_it = || {
        let tried = try_once(&tpl, &proceed(0.95), true, |h, mut cmd| {
            let _lock = try_lock(&h.trial_lock_path()).expect("nobody else has the lock");
            cmd.output().unwrap()
        });
        assert!(tried.experimental >= WAITED, "{}", tried.times());
        assert_eq!(tried.h.stub.request_count(), 0);
        tried
    };
    one_of_five(try_it, Try::in_time);
}

/// Runs the command it's given with a server and its child below it, which
/// were there before.
#[cfg(unix)]
const SERVED: &str = r#"perl -e 'fork or open F, ">", "up"; sleep 120' server "$PWD" \
    > /dev/null 2>&1 & until [ -e up ]; do sleep 0.01; done; exec "$@""#;

#[cfg(unix)]
#[test]
fn a_slow_extraction_adds_at_most_2500_ms_and_leaves_no_process() {
    // macOS has no way to reach a process that left the group.
    let left_the_group = match cfg!(target_os = "linux") {
        true => "perl -MPOSIX -e 'POSIX::setsid(); sleep 120' extraction $PWD & ",
        false => "",
    };
    let sleeps = "perl -e 'sleep 120' extraction $PWD";
    let tpl = check_then_question(&format!("{left_the_group}{sleeps} & {sleeps}"));
    let below_a_server = |h: &Harness, cmd: Command| {
        let mut sh = Command::new("sh");
        sh.args(["-c", SERVED, "sh"]).arg(cmd.get_program());
        sh.args(cmd.get_args()).current_dir(&h.dir);
        koto_command::scrub(&mut sh);
        for (name, value) in cmd.get_envs() {
            match value {
                Some(value) => sh.env(name, value),
                None => sh.env_remove(name),
            };
        }
        let out = sh.output().unwrap();
        let servers = running(h, "server");
        for pid in &servers {
            // SAFETY: SIGKILL to a process whose command line says that this
            // test started it.
            unsafe { libc::kill(*pid, libc::SIGKILL) };
        }
        assert_eq!(servers.len(), 2, "{}", describe(&out));
        out
    };
    for served in [false, true] {
        let run = |h: &Harness, cmd: Command| match served {
            true => below_a_server(h, cmd),
            false => just_run(h, cmd),
        };
        let try_it = || {
            let tried = try_once(&tpl, &proceed(0.95), false, run);
            assert!(tried.experimental >= WAITED, "{}", tried.times());
            tried
        };
        one_of_five(try_it, Try::in_time);
    }
}

#[cfg(unix)]
#[test]
fn three_waits_in_one_command_share_one_limit() {
    let tone = criterion("tone", Some("experimental"));
    let tpl = asking_done(&check_state("work", ("", ""), &tone));
    let tpl = tpl.replace("cat slice.txt", "sleep 0.8; cat slice.txt; touch printed");
    let tpl = template("work", &tpl, &["work"]);
    let silent = grade("tone", "fail").hold();
    let try_it = || {
        try_once(&tpl, &silent, true, |h, mut cmd| {
            let lock = try_lock(&h.trial_lock_path()).expect("nobody else has the lock");
            let cmd = cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
            let mut child = cmd.spawn().unwrap();
            // On `stable` the command never runs.
            let printed = h.dir.join("printed");
            while !printed.exists() && child.try_wait().unwrap().is_none() {
                std::thread::sleep(Duration::from_millis(5));
            }
            if printed.exists() {
                std::thread::sleep(Duration::from_millis(800));
            }
            drop(lock);
            child.wait_with_output().unwrap()
        })
    };
    one_of_five(try_it, |t| t.in_time() && t.h.stub.request_count() == 1);
}

#[cfg(unix)]
#[test]
fn an_answer_after_1500_ms_is_recorded() {
    let tpl = one_state(&on_trial(Some("experimental")));
    let late = proceed(0.95).delay(Duration::from_millis(1500));
    let answered = |t: &Try| {
        let said = t.h.consultations();
        assert!(said.len() <= 1, "{said:?}");
        match said.first() {
            Some(c) if c["outcome"] == "not_applied" => {
                assert_eq!(c["fields"]["verdict"]["winning"], "proceed", "{c}");
                true
            }
            Some(c) => {
                assert_eq!(c["error_class"], "timeout", "{c}");
                false
            }
            None => false,
        }
    };
    one_of_five(|| try_once(&tpl, &late, false, just_run), answered);
}

#[cfg(unix)]
#[test]
fn a_trial_waits_for_the_trial_lock() {
    for (id, trial) in trial_criteria() {
        let h = checking(&asking_done(&check_state("work", ("", ""), &trial)));
        h.stub.set_default(grade(id, "fail"));
        let lock = try_lock(&h.trial_lock_path()).expect("nobody else has the lock");
        let mut cmd = experimental(&h);
        cmd.args(["next", WF, "--no-cleanup"]).stdout(Stdio::null());
        let mut child = cmd.spawn().unwrap();
        std::thread::sleep(Duration::from_millis(800));
        drop(lock);
        assert!(child.wait().unwrap().success());
        assert_eq!(asked(&h), [[id]]);
        let said = checks(&h);
        assert_eq!(said.len(), 1, "{said:?}");
        assert_eq!(said[0]["outcome"], "fail", "{said:?}");
    }
}

/// The other lines of standard error stay as they are; this one comes after.
const LOST: &str = "warning: koto next ended before it could record what the classifier was asked \
                    on trial; the next one may ask again\n";

#[test]
fn a_lost_trial_gives_one_warning() {
    let level = Some("experimental");
    let tone = criterion("tone", level);
    let gate = check("comments", "cat slice.txt", &tone);
    let both =
        unreadable(level).replacen("  review:\n", &format!("  review:\n    gates:\n{gate}"), 1);
    // The question alone, the check alone, and both in one tick.
    let (check, question) = (["tone"].as_slice(), ["verdict"].as_slice());
    for (tpl, asks) in [
        (unreadable(level), question),
        (unreadable_check(&tone), check),
        (both, &["tone", "verdict"]),
    ] {
        let tick = |h: &Harness, setting: &str| {
            let out = h.next(h.koto_setting(setting));
            assert!(!out.status.success(), "{}", describe(&out));
            describe(&out)
        };
        let start = || {
            let h = harness(&tpl);
            write_slice(&h);
            for id in [asks, asks].concat() {
                h.stub.push(match id {
                    "tone" => grade(id, "fail"),
                    _ => proceed(0.95),
                });
            }
            h
        };
        let (h, stable) = (start(), start());
        for n in 1..=2 {
            let expected = tick(&stable, "stable");
            assert_eq!(tick(&h, "experimental"), expected + LOST, "tick {n}");
            assert_eq!(h.stub.request_count(), n * asks.len(), "asked again");
            assert_eq!(types(&h), types(&stable), "tick {n}");
            assert!(ledger(&h).is_empty(), "tick {n}");
        }
    }
}

/// The event that should take the record along fails, and the command with it.
#[cfg(unix)]
#[test]
fn a_trial_lost_with_its_event_gives_one_warning() {
    let tpl = behind(
        &template(
            "work",
            &check_state("work", ("", ""), &criterion("reasons", Some("stable"))),
            &["work"],
        ),
        "work",
        &check(
            "before",
            "cat slice.txt",
            &criterion("tone", Some("experimental")),
        ),
    );
    let tick = |cmd: Settings| {
        let h = harness(&tpl);
        write_slice(&h);
        h.stub.set_default(grade("tone", "fail"));
        let mut cmd = cmd(&h);
        cmd.env("KOTO_TEST_LOG_SYNC_FAULT", "1");
        let out = h.next(cmd);
        assert_eq!(out.status.code(), Some(3), "{}", describe(&out));
        assert!(ledger(&h).is_empty());
        let said = String::from_utf8(out.stderr).unwrap();
        (h.stub.request_count(), said)
    };
    let (_, stable) = tick(|h| h.koto_setting("stable"));
    let lost = tick(dropping);
    assert_eq!(lost, (1, stable + LOST));
    // A store that tried to write the record has said why it's missing.
    let (_, tried) = tick(experimental);
    let own = "warning: failed to record what the classifier was asked on trial: ";
    assert_eq!(tried.matches(own).count(), 1, "{tried}");
    assert!(!tried.contains(LOST), "{tried}");
}

/// `cmd` run to its end, which it has to reach however long its trials or
/// locks could be waited for.
#[cfg(unix)]
fn ends(mut cmd: Command) -> Output {
    let cmd = cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    let since = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if since.elapsed() > HUNG {
            let _ = child.kill();
            panic!("koto next still waits");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child.wait_with_output().unwrap()
}

/// A koto that runs beside the test. It's ended with the test, so also when an
/// assertion fails.
#[cfg(unix)]
struct Beside(std::process::Child);

#[cfg(unix)]
impl Beside {
    fn runs(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }

    /// Waits for its end, but not for one that hangs.
    fn succeeds(&mut self) -> bool {
        let since = Instant::now();
        while self.runs() {
            assert!(since.elapsed() < HUNG, "koto next still waits");
            std::thread::sleep(Duration::from_millis(10));
        }
        self.0.wait().unwrap().success()
    }
}

#[cfg(unix)]
impl Drop for Beside {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for_file(path: &Path) {
    let since = Instant::now();
    while !path.exists() {
        assert!(since.elapsed() < HUNG, "no {}", path.display());
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(unix)]
#[test]
fn a_held_trial_lock_costs_nothing_on_stable() {
    let tpl = check_then_question("cat slice.txt");
    let run = |h: &Harness| {
        let mut cmd = h.koto_setting("stable");
        cmd.env(LIMIT, "600000").args(["next", WF, "--no-cleanup"]);
        let out = ends(cmd);
        assert_eq!(state(&json_out(&out)), "review", "{}", describe(&out));
        assert_eq!(h.stub.request_count(), 0);
    };
    let h = harness(&tpl);
    let lock = try_lock(&h.trial_lock_path()).expect("nobody else has the lock");
    let modified = || std::fs::metadata(h.trial_lock_path()).unwrap().modified();
    let before = modified().unwrap();
    run(&h);
    assert_eq!(modified().unwrap(), before);
    drop(lock);

    let h = harness(&tpl);
    run(&h);
    assert!(!h.trial_lock_path().exists(), "a stable run made the file");
}

/// A tick that starts in a batch state holds the lock on the session's log to
/// its end, so also while a trial it comes to waits for the trial lock.
#[cfg(unix)]
#[test]
fn a_batch_tick_goes_on_without_a_trial_whose_lock_is_held() {
    let next_on = |h: &Harness, setting: &str| {
        h.stub.push(proceed(0.95));
        let mut cmd = h.koto_setting(setting);
        cmd.args(["next", WF, "--no-cleanup"]);
        cmd
    };
    let hold = |h: &Harness| try_lock(&h.trial_lock_path()).expect("nobody else has the lock");
    let assert_no_trial = |h: &Harness| {
        assert_eq!(h.stub.request_count(), 0);
        assert!(h.consultations().is_empty(), "{:?}", h.consultations());
        assert_eq!(h.events_of("batch_finalized").len(), 1);
    };

    // On `stable` a wait for the lock would outlast the test.
    let h = at_a_finished_batch();
    let _held = hold(&h);
    let mut cmd = next_on(&h, "stable");
    cmd.env(LIMIT, "600000");
    let expected = json_out(&ends(cmd));
    assert_eq!(state(&expected), "review", "{expected}");
    assert_no_trial(&h);

    // With koto's own limit, and only a bound for a tick that hangs.
    let h = at_a_finished_batch();
    let _held = hold(&h);
    let mut cmd = next_on(&h, "experimental");
    cmd.env_remove(LIMIT);
    let started = Instant::now();
    let out = ends(cmd);
    let took = started.elapsed();
    println!("the tick took {} ms", took.as_millis());
    assert!(out.status.success(), "{}", describe(&out));
    assert_eq!(json_out(&out), expected);
    assert!(took >= WAITED, "it took {} ms", took.as_millis());
    assert_no_trial(&h);

    // Without a holder the same tick records its trial.
    let h = at_a_finished_batch();
    let out = ends(next_on(&h, "experimental"));
    assert_eq!(json_out(&out), expected);
    assert_eq!(h.consultations().len(), 1);

    // It holds the lock on the log while it waits, and asks once it has the
    // trial lock. The test tries the log's lock only after the tick took it.
    let h = at_a_finished_batch();
    let held = hold(&h);
    let mut cmd = next_on(&h, "experimental");
    let mut koto = Beside(cmd.stdout(Stdio::null()).spawn().unwrap());
    let since = Instant::now();
    // Not `states`, which can't read a line that is still being written.
    while !h.raw_log().contains(r#""to":"review""#) {
        assert!(since.elapsed() < HUNG, "the tick never came to `review`");
        std::thread::sleep(Duration::from_millis(10));
    }
    let log = try_lock(&h.state_path());
    assert!(log.is_none(), "nothing holds the log's lock");
    assert!(koto.runs(), "the tick waits");
    drop(held);
    assert!(koto.succeeds());
    assert_eq!(h.consultations().len(), 1);
}

/// `tpl` behind a state whose trial uses up its time waiting for the trial
/// lock, when somebody holds that. The stable criterion `opening` beside it
/// passes, and has the command run on no trial's time.
#[cfg(unix)]
fn behind_a_waiting_trial(tpl: &str, next: &str) -> String {
    let both = criterion("opening", Some("stable")) + &criterion("tone", Some("experimental"));
    behind(tpl, next, &check("before", "cat slice.txt", &both))
}

#[cfg(unix)]
#[test]
fn a_stable_check_retries_and_waits_on_both_settings() {
    let work = check_state("work", ("", ""), &criterion("reasons", Some("stable")));
    let held = "while [ -e hold ]; do sleep 0.05; done; cat slice.txt";
    let work = work.replace("cat slice.txt", held);
    let tpl = behind_a_waiting_trial(&template("work", &work, &["work"]), "work");
    let start = |setting: &str| {
        let h = harness(&tpl);
        write_slice(&h);
        h.stub.push(grade("opening", "pass"));
        let lock = try_lock(&h.trial_lock_path()).expect("nobody else has the lock");
        let mut cmd = h.koto_setting(setting);
        cmd.env(LIMIT, "300").args(["next", WF, "--no-cleanup"]);
        (h, cmd, lock)
    };
    for setting in ["stable", "experimental"] {
        let (h, cmd, _lock) = start(setting);
        h.stub.push(Reply::status(500));
        h.stub.push(reasons_only("pass"));
        let out = ends(cmd);
        assert_eq!(state(&json_out(&out)), "finished", "{setting}");
        assert_eq!(asked(&h), [["opening"], ["reasons"], ["reasons"]]);
        assert_eq!(checks(&h).last().unwrap()["attempts"], 2, "{setting}");

        let (h, mut cmd, _lock) = start(setting);
        h.stub.set_default(reasons_only("pass"));
        // The first state needs `decider.lock` too, so the test takes it while
        // the command of the second one runs.
        std::fs::write(h.dir.join("hold"), "").unwrap();
        let mut child = cmd.stdout(Stdio::null()).spawn().unwrap();
        wait_for_file(&h.dir.join("extracted.txt"));
        let lock = try_lock(&h.lock_path()).expect("the first state let it go");
        std::fs::remove_file(h.dir.join("hold")).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        assert!(child.try_wait().unwrap().is_none(), "{setting}: it waits");
        assert_eq!(h.stub.request_count(), 1, "{setting}: not without the lock");
        drop(lock);
        assert!(child.wait().unwrap().success(), "{setting}");
        assert_eq!(asked(&h), [["opening"], ["reasons"]], "{setting}");
        assert_eq!(states(&h).last().unwrap(), "finished", "{setting}");
    }
}

#[cfg(unix)]
#[test]
fn a_stable_question_is_asked_after_trials_used_up_their_time() {
    let routes = to("work", "verdict: proceed") + &to("rework", "verdict: stop");
    let tone = criterion("tone", Some("experimental"));
    let review = checked_question(&tone, &verdict_field(Some("stable"), ""), &routes);
    let tpl = behind_a_waiting_trial(&review, "review");
    let run = |setting: &str| {
        let h = harness(&tpl);
        write_slice(&h);
        h.stub.push(grade("opening", "pass"));
        h.stub.push(proceed(0.95));
        let _lock = try_lock(&h.trial_lock_path()).expect("nobody else has the lock");
        let mut cmd = h.koto_setting(setting);
        cmd.env(LIMIT, "300");
        let out = next(&h, cmd, None);
        assert_eq!(state(&out), "work", "{setting}: {out}");
        assert_eq!(asked(&h), [["opening"], ["verdict"]], "{setting}");
        assert_eq!(h.consultations()[0]["outcome"], "applied", "{setting}");
        out
    };
    assert_eq!(run("experimental"), run("stable"));
}

#[cfg(unix)]
#[test]
fn a_slow_command_of_a_stable_criterion_is_not_cut_short() {
    let work = check_state("work", ("", ""), &mixed());
    let work = work.replace("cat slice.txt", "cat slice.txt; sleep 3; echo the-end");
    for limit in ["300", "60000"] {
        let h = checking(&work);
        h.stub.push(reasons_only("pass"));
        h.stub.set_default(grade("tone", "fail"));
        let mut cmd = experimental(&h);
        cmd.env(LIMIT, limit);
        let out = next(&h, cmd, None);
        assert_eq!(state(&out), "finished", "{limit}: {out}");
        assert_eq!(extractions(&h), 1, "{limit}");
        for r in h.stub.requests() {
            let said = r.body_str();
            assert!(said.contains("add a and b") && said.contains("the-end"));
        }
        let said = checks(&h);
        assert_eq!(said[0]["rule_id"], "reasons", "{limit}: {said:?}");
        assert_eq!(said[0]["outcome"], "pass", "{limit}");
        let tone = said.iter().filter(|c| c["rule_id"] == "tone");
        for c in tone.clone() {
            assert_ne!(c["reason"], "extraction_failed", "{limit}: {c}");
        }
        if limit == "60000" {
            assert_eq!(asked(&h), [["reasons"], ["tone"]]);
            let sha: Vec<&Value> = said.iter().map(|c| &c["input_sha256"]).collect();
            assert!(sha[0].is_string() && sha[0] == sha[1], "{said:?}");
        }
    }
}

#[test]
fn a_trial_of_a_state_the_session_left_asks_nothing() {
    for (id, trial) in trial_criteria() {
        let work = asking_done(&check_state("work", ("", ""), &trial));
        let held = "touch started; until [ -e go ]; do sleep 0.05; done; cat slice.txt";
        let h = checking(&work.replace("cat slice.txt", held));
        h.stub.set_default(grade(id, "fail"));
        let mut cmd = experimental(&h);
        cmd.args(["next", WF, "--no-cleanup"]);
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
        let mut child = cmd.spawn().unwrap();
        wait_for_file(&h.dir.join("started"));
        let out = next(&h, h.koto_setting("stable"), Some(r#"{"done": true}"#));
        assert_eq!(state(&out), "finished", "{out}");
        std::fs::write(h.dir.join("go"), "").unwrap();
        child.wait().unwrap();
        assert_eq!(h.stub.request_count(), 0, "{id}");
        assert!(checks(&h).is_empty(), "{id}");
    }
}

#[cfg(unix)]
#[test]
fn a_trial_commands_own_timeout_still_ends_it() {
    let work = check_state("work", ("", ""), &criterion("tone", Some("experimental")));
    let label = "        label: comments\n";
    let work = work
        .replace(label, &format!("{label}        timeout: 1\n"))
        .replace("cat slice.txt", "sleep 120; cat slice.txt");
    let h = checking(&work);
    let mut cmd = experimental(&h);
    // Without the timeout the command would come to its end.
    cmd.env(LIMIT, "600000");
    let out = next(&h, cmd, None);
    assert_eq!(state(&out), "finished", "{out}");
    assert_eq!(h.stub.request_count(), 0);
    let said = checks(&h);
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0]["reason"], "extraction_failed", "{said:?}");
}

#[test]
fn koto_next_to_grades_no_trial() {
    let [(_, tone), (_, plain)] = trial_criteria();
    let work = asking_done(&check_state("work", ("", ""), &(tone + &plain)));
    let again = work.replacen("  work:\n", "  again:\n", 1);
    let work = work + "      - target: again\n        when: {done: false}\n";
    let tpl = template("work", &(work + &again), &["work", "again"]);
    let tick = |setting: &str| {
        let h = harness(&tpl);
        write_slice(&h);
        h.stub.push(grade("plain", "fail"));
        h.stub.push(grade("tone", "fail"));
        let mut cmd = h.koto_setting(setting);
        cmd.args(["next", WF, "--no-cleanup", "--to", "again"]);
        let out = cmd.output().unwrap();
        assert_eq!(state(&json_out(&out)), "again", "{}", describe(&out));
        (h, describe(&out))
    };
    let (h, out) = tick("experimental");
    assert_eq!(out, tick("stable").1);
    assert_eq!(extractions(&h), 0);
    assert_eq!(h.stub.request_count(), 0);
    // The next tick does grade the state it went to.
    next(&h, experimental(&h), None);
    assert_eq!((extractions(&h), h.stub.request_count()), (1, 2));
}

// ---------------------------------------------------------------------------
// a fixture run of the report
// ---------------------------------------------------------------------------

#[test]
fn a_fixture_run_judges_a_question_of_any_level_with_only_a_key() {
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
    // `template_mode` is what the template says, so an older mode stays.
    for (level, mode, act) in [
        (Some("stable"), "", "auto"),
        (Some("experimental"), "", "shadow"),
        (None, ", mode: auto", "auto"),
    ] {
        let (out, requests) = run(level, mode, |h| h.koto_key());
        assert!(out.status.success(), "{level:?}: {}", describe(&out));
        assert_eq!(requests, 1, "{level:?}");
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
        assert_eq!(modes, [("proceed", act), ("stop", "never")], "{level:?}");
    }
    // Refused on a setting of `none`, also when an older mode made it so.
    let refused: [(Option<&str>, &str, Settings); 4] = [
        (None, SETTING, |h| h.koto_setting("none")),
        (Some("stable"), SETTING, |h| h.koto_setting("none")),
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
