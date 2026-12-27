//! What the user's and the repository's settings let the classifier do,
//! driven through the real `koto` binary against the `std::net` stand-in.
//!
//! docs/plans/PLAN-usage-stability-levels.md, step 2: an old setting, a
//! repository's file or a use without a level never lets more through than
//! it did before.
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
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use decider_session::*;
use decider_stub::Reply;
use serde_json::{json, Value};

const NEW: &str = "KOTO_CLASSIFIER_STABILITY";
const OLD: &str = "KOTO_DECIDER";

/// Every answer acts in the older spelling: `proceed` is `auto`, and so is
/// `stop`, which the shared question marks `never`.
fn unlevelled_question() -> String {
    one_state(&verdict_field(None, ", mode: auto").replace("mode: never", "mode: auto"))
}

fn stable_question() -> String {
    one_state(&verdict_field(Some("stable"), ""))
}

/// A one-state template whose check holds one `veto` criterion that names no
/// level.
fn unlevelled_check() -> String {
    let criteria = criterion("plain", None) + "            mode: veto\n";
    template("work", &check_state("work", ("", ""), &criteria), &["work"])
}

fn stable_check() -> String {
    let criteria = criterion("reasons", Some("stable"));
    template("work", &check_state("work", ("", ""), &criteria), &["work"])
}

/// A confident answer to the one use `tpl` holds, which would change what the
/// run does. koto refuses a reply that also answers something it didn't ask.
fn acting(tpl: &str) -> Reply {
    if tpl.contains("      verdict:\n") {
        return answers(choice("verdict", ("proceed", 0.96), "stop"));
    }
    let id = if tpl.contains("          plain:\n") {
        "plain"
    } else {
        "reasons"
    };
    answers(json!({ id: graded("fail") }))
}

/// A session on `tpl` with something for a check to grade.
fn started(tpl: &str) -> Harness {
    let h = Harness::new(tpl);
    write_slice(&h);
    h.stub.set_default(acting(tpl));
    h.init();
    h
}

/// `koto next` as `cmd`, keeping a finished session.
fn next(mut cmd: Command) -> Value {
    let out = cmd.args(["next", WF, "--no-cleanup"]).output().unwrap();
    assert!(out.status.success(), "{}", describe(&out));
    json_out(&out)
}

/// A key and an old `shadow`, in the environment or in the user's file, ask
/// nothing and change nothing: the run is that of a user who opted out.
#[test]
fn an_old_shadow_asks_nothing_and_nothing_acts() {
    let uses = [
        ("a question without a level", unlevelled_question()),
        ("a criterion without a level", unlevelled_check()),
        ("a stable question", stable_question()),
        ("a stable criterion", stable_check()),
    ];
    let mut wrong = Vec::new();
    for (name, tpl) in &uses {
        let opted_out = {
            let h = started(tpl);
            let out = next(h.koto());
            assert_eq!(h.stub.request_count(), 0, "{name}: opted out");
            out
        };
        for place in ["environment", "user's file"] {
            let h = started(tpl);
            let mut cmd = h.koto_key();
            if place == "environment" {
                cmd.env(OLD, "shadow");
            } else {
                h.user_config("[decider]\nmode = \"shadow\"\n");
            }
            let out = next(cmd);
            let requests = h.stub.request_count();
            if requests != 0 || out != opted_out || extracted(&h) {
                wrong.push(format!(
                    "{name}, shadow in the {place}: {requests} request(s) where 0 are expected, \
                     state {:?} (opted out: {:?})",
                    state(&out),
                    state(&opted_out)
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// ---------------------------------------------------------------------------
// the setting in effect, read two ways
// ---------------------------------------------------------------------------

/// What one place says: `old=<word>`, `new=<word>`, both or neither.
fn words(place: &str) -> Vec<(&str, &str)> {
    place
        .split_whitespace()
        .map(|w| w.split_once('=').unwrap())
        .collect()
}

/// `place` as the text of a config file.
fn file(place: &str) -> String {
    words(place)
        .into_iter()
        .map(|(which, word)| match which {
            "old" => format!("[decider]\nmode = \"{word}\"\n"),
            "new" => format!("[classifier]\nstability = \"{word}\"\n"),
            other => panic!("{other}"),
        })
        .collect()
}

/// A session on a stable question with the user's and the repository's file
/// written, the latter trusted.
fn placed(user: &str, repo: &str) -> Harness {
    let h = started(&stable_question());
    if !user.is_empty() {
        h.user_config(&file(user));
    }
    if !repo.is_empty() {
        h.project_config(&file(repo));
    }
    h
}

/// `koto` with a key and what `env` says.
fn with_env(h: &Harness, env: &str) -> Command {
    let mut cmd = h.koto_key();
    for (which, word) in words(env) {
        cmd.env(if which == "old" { OLD } else { NEW }, word);
    }
    cmd
}

fn config(mut cmd: Command, args: &[&str]) -> Output {
    cmd.arg("config").args(args).output().unwrap()
}

/// What `koto config get classifier.stability` prints as `cmd`.
fn setting(cmd: Command) -> String {
    let out = config(cmd, &["get", "classifier.stability"]);
    assert!(out.status.success(), "{}", describe(&out));
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// `koto config get` prints `want`, and `koto next` on the stable question
/// asks once, or not at all when `want` is `none`. Returns the tick.
fn assert_in_effect(h: &Harness, cmd: impl Fn() -> Command, want: &str, case: &str) -> Output {
    assert_eq!(setting(cmd()), want, "{case}");
    let before = h.stub.request_count();
    let out = cmd().args(["next", WF, "--no-cleanup"]).output().unwrap();
    assert!(out.status.success(), "{case}: {}", describe(&out));
    let (requests, reached) = if want == "none" {
        (0, "review")
    } else {
        (1, "work")
    };
    assert_eq!(h.stub.request_count() - before, requests, "{case}");
    assert_eq!(state(&json_out(&out)), reached, "{case}");
    out
}

/// The warnings a command printed.
fn warnings(out: &Output) -> Vec<String> {
    stderr(out)
        .lines()
        .filter(|l| l.contains("warning"))
        .map(str::to_string)
        .collect()
}

/// One test per row of the table under "Old settings" in
/// docs/prds/PRD-usage-stability-levels.md: the environment, the user's file
/// and the repository's trusted file, and the setting that comes of them.
macro_rules! rows {
    ($($name:ident: $env:literal, $user:literal, $repo:literal => $want:literal;)*) => {$(
        #[test]
        fn $name() {
            let h = placed($user, $repo);
            assert_in_effect(&h, || with_env(&h, $env), $want, stringify!($name));
        }
    )*};
}

rows! {
    row_01_user_old_off: "", "old=off", "" => "none";
    row_02_user_old_shadow: "", "old=shadow", "" => "none";
    row_03_user_old_auto: "", "old=auto", "" => "stable";
    row_04_env_old_shadow: "old=shadow", "", "" => "none";
    row_05_env_old_auto: "old=auto", "", "" => "stable";
    row_06_env_old_auto_user_none: "old=auto", "new=none", "" => "none";
    row_07_env_old_auto_user_experimental: "old=auto", "new=experimental", "" => "stable";
    row_08_env_old_shadow_user_experimental: "old=shadow", "new=experimental", "" => "none";
    row_09_env_old_off_user_experimental: "old=off", "new=experimental", "" => "none";
    row_10_env_experimental_user_old_off: "new=experimental", "old=off", "" => "experimental";
    row_11_user_old_shadow_and_experimental:
        "", "old=shadow new=experimental", "" => "experimental";
    row_12_env_old_shadow_and_experimental:
        "old=shadow new=experimental", "", "" => "experimental";
    row_13_env_old_off_and_experimental: "old=off new=experimental", "", "" => "none";
    row_14_env_old_auto_user_old_off: "old=auto", "old=off", "" => "stable";
    row_15_user_experimental_repo_old_shadow: "", "new=experimental", "old=shadow" => "none";
    row_16_user_experimental_repo_old_off: "", "new=experimental", "old=off" => "none";
    row_17_user_experimental_repo_old_auto: "", "new=experimental", "old=auto" => "experimental";
    row_18_env_experimental_repo_stable: "new=experimental", "", "new=stable" => "stable";
    row_19_user_none_repo_experimental: "", "new=none", "new=experimental" => "none";
    row_20_user_experimental_repo_old_off_and_experimental:
        "", "new=experimental", "old=off new=experimental" => "experimental";
    row_21_repo_experimental: "", "", "new=experimental" => "stable";
    row_22_env_old_misspelled: "old=shadwo", "", "" => "none";
    row_23_env_old_misspelled_and_experimental: "old=shadwo new=experimental", "", "" => "none";
    row_24_user_old_misspelled: "", "old=shadwo", "" => "none";
    row_25_user_experimental_repo_old_misspelled:
        "", "new=experimental", "old=shadwo" => "none";
    row_26_env_old_empty: "old=", "", "" => "stable";
    row_27_env_old_shadow_user_stable: "old=shadow", "new=stable", "" => "none";
    row_28_env_old_auto_user_old_off_and_experimental:
        "old=auto", "old=off new=experimental", "" => "stable";
}

const LEVELS: [&str; 3] = ["none", "stable", "experimental"];

/// How much a setting allows.
fn rank(setting: &str) -> usize {
    LEVELS.iter().position(|l| *l == setting).unwrap()
}

/// `new=<setting>`, or nothing for one that isn't set.
fn new(setting: Option<&str>) -> String {
    setting.map_or(String::new(), |s| format!("new={s}"))
}

#[test]
fn a_repository_only_lowers_the_users_setting() {
    let unset_or_named = [None, Some("none"), Some("stable"), Some("experimental")];
    for user in unset_or_named {
        for repo in unset_or_named {
            let own = user.unwrap_or("stable");
            let want = match repo {
                Some(r) if rank(r) < rank(own) => r,
                _ => own,
            };
            let h = placed(&new(user), &new(repo));
            let case = format!("user {user:?}, repository {repo:?}");
            let out = assert_in_effect(&h, || h.koto_key(), want, &case);
            assert!(warnings(&out).is_empty(), "{case}: {}", describe(&out));
        }
    }
}

#[test]
fn a_repositorys_key_endpoint_and_timeout_are_still_ignored_with_a_warning() {
    let elsewhere = decider_stub::DeciderStub::start();
    let body = format!(
        "[decider]\napi_key = \"repo-key-51d0\"\nendpoint = \"{}\"\ntimeout_ms = 9871\n\
         [classifier]\nstability = \"experimental\"\n",
        elsewhere.url()
    );
    // Without a key of the user's own, the repository's opens nothing.
    let h = placed("", "");
    h.project_config(&body);
    let without_key = next(h.koto());
    assert_eq!(state(&without_key), "review");
    assert_eq!(h.stub.request_count(), 0);

    let out = assert_in_effect(&h, || h.koto_key(), "stable", "beside the user's key");
    let sent = h.stub.last_request().unwrap();
    assert_eq!(
        sent.header("authorization"),
        Some(format!("Bearer {KEY}").as_str())
    );
    assert_eq!(elsewhere.request_count(), 0);
    let warned = warnings(&out);
    assert_eq!(warned.len(), 3, "{warned:?}");
    for key in ["api_key", "endpoint", "timeout_ms"] {
        let text = format!("project config: decider.{key} is ignored in project config");
        assert!(warned.iter().any(|w| w.contains(&text)), "{warned:?}");
    }
    for value in ["repo-key-51d0", &elsewhere.url(), "9871"] {
        assert!(!stderr(&out).contains(value), "{}", stderr(&out));
    }
}

#[test]
fn the_environments_new_value_wins_over_the_users_file() {
    for env in LEVELS {
        for user in LEVELS {
            let h = placed(&new(Some(user)), "");
            let case = format!("environment {env}, user {user}");
            let cmd = || with_env(&h, &new(Some(env)));
            assert_in_effect(&h, cmd, env, &case);
        }
    }
    for user in ["", "new=experimental"] {
        let h = placed(user, "");
        let case = format!("misspelled in the environment, user {user:?}");
        assert_in_effect(&h, || with_env(&h, "new=stabel"), "none", &case);
    }
}

#[test]
fn a_repositorys_file_counts_only_as_the_user_trusted_it() {
    let written = |h: &Harness, body: &str| {
        std::fs::create_dir_all(h.dir.join(".koto")).unwrap();
        std::fs::write(h.dir.join(".koto/config.toml"), body).unwrap();
    };
    let trust = |h: &Harness| {
        let out = config(h.koto(), &["trust"]);
        assert!(out.status.success(), "{}", describe(&out));
    };
    for user in ["stable", "experimental"] {
        // Whether the setting read is also the one koto next follows needs a
        // session that still waits, so each reading has its own.
        for (stage, want) in [
            ("untrusted", user),
            ("trusted", "none"),
            ("edited", user),
            ("trusted again", "none"),
        ] {
            let h = placed(&new(Some(user)), "");
            written(&h, &file("new=none"));
            if stage != "untrusted" {
                trust(&h);
            }
            if stage == "edited" || stage == "trusted again" {
                assert_eq!(setting(h.koto_key()), "none", "{user}, before the edit");
                written(&h, &format!("# edited\n{}", file("new=none")));
            }
            if stage == "trusted again" {
                assert_eq!(setting(h.koto_key()), user, "{user}, after the edit");
                trust(&h);
            }
            assert_in_effect(&h, || h.koto_key(), want, &format!("{user}, {stage}"));
        }
    }
}

// ---------------------------------------------------------------------------
// values koto can't read, and empty ones
// ---------------------------------------------------------------------------

/// `out` holds one warning: it names `place` and the allowed values, and
/// nothing koto printed holds the value.
fn assert_one_warning(out: &Output, place: &str, allowed: &str, value: &str, case: &str) {
    let warned = warnings(out);
    assert_eq!(warned.len(), 1, "{case}: {warned:?}");
    assert!(warned[0].contains(place), "{case}: {warned:?}");
    assert!(warned[0].contains(allowed), "{case}: {warned:?}");
    assert!(!stderr(out).contains(value), "{case}: {}", stderr(out));
}

const OLD_WORDS: &str = "off, shadow, auto";
const NEW_WORDS: &str = "none, stable, experimental";

#[test]
fn a_misspelled_variable_is_none_with_one_warning() {
    for (var, allowed) in [(NEW, NEW_WORDS), (OLD, OLD_WORDS)] {
        for value in ["zqbeta", "never", "Stable"] {
            let h = placed("", "");
            let cmd = || {
                let mut cmd = h.koto_key();
                cmd.env(var, value);
                cmd
            };
            let case = format!("{var}={value}");
            let out = assert_in_effect(&h, cmd, "none", &case);
            assert_one_warning(&out, var, allowed, value, &case);
        }
    }
}

#[cfg(unix)]
#[test]
fn a_variable_that_is_not_unicode_is_none_with_one_warning() {
    use std::os::unix::ffi::OsStrExt as _;
    let value = std::ffi::OsStr::from_bytes(b"stable\xff\xfe");
    for (var, allowed) in [(NEW, NEW_WORDS), (OLD, OLD_WORDS)] {
        let h = placed("", "");
        let cmd = || {
            let mut cmd = h.koto_key();
            cmd.env(var, value);
            cmd
        };
        let out = assert_in_effect(&h, cmd, "none", var);
        assert_one_warning(&out, var, allowed, "stable\u{fffd}", var);
    }
}

/// Every way a file can hold a setting koto can't read, as the file's text,
/// the key or table the warning names, the allowed values and the value.
#[test]
fn a_files_unreadable_setting_is_none_with_one_warning() {
    let bodies = [
        (
            "[classifier]\nstability = \"zqbeta\"\n",
            "classifier.stability",
            NEW_WORDS,
            "zqbeta",
        ),
        (
            "[classifier]\nstability = \"\"\n",
            "classifier.stability",
            NEW_WORDS,
            "\"\"",
        ),
        (
            "[classifier]\nstability = 73915\n",
            "classifier.stability",
            NEW_WORDS,
            "73915",
        ),
        (
            "[classifier.stability]\nzqkey = 73915\n",
            "classifier.stability",
            NEW_WORDS,
            "73915",
        ),
        (
            "classifier = \"zqbeta\"\n",
            "classifier",
            NEW_WORDS,
            "zqbeta",
        ),
        (
            "[decider]\nmode = \"zqbeta\"\n",
            "decider.mode",
            OLD_WORDS,
            "zqbeta",
        ),
        (
            "[decider]\nmode = \"never\"\n",
            "decider.mode",
            OLD_WORDS,
            "never",
        ),
        (
            "[decider]\nmode = 73915\n",
            "decider.mode",
            OLD_WORDS,
            "73915",
        ),
        (
            "[decider.mode]\nzqkey = 73915\n",
            "decider.mode",
            OLD_WORDS,
            "73915",
        ),
        ("decider = [73915]\n", "decider", OLD_WORDS, "73915"),
    ];
    for (body, name, allowed, value) in bodies {
        for place in ["user config", "project config"] {
            let h = placed("", "");
            if place == "user config" {
                h.user_config(body);
            } else {
                h.project_config(body);
            }
            let case = format!("{body:?} in the {place}");
            let out = assert_in_effect(&h, || h.koto_key(), "none", &case);
            assert_one_warning(&out, &format!("{place}: {name}"), allowed, value, &case);
        }
    }
}

#[test]
fn an_empty_variable_counts_as_unset() {
    for user in ["", "new=none", "new=experimental", "old=shadow", "old=auto"] {
        let want = setting(placed(user, "").koto_key());
        for var in [NEW, OLD] {
            for value in ["", "   "] {
                let h = placed(user, "");
                let cmd = || {
                    let mut cmd = h.koto_key();
                    cmd.env(var, value);
                    cmd
                };
                let case = format!("{var}={value:?}, user {user:?}");
                let out = assert_in_effect(&h, cmd, &want, &case);
                assert!(warnings(&out).is_empty(), "{case}: {}", stderr(&out));
            }
        }
    }
    assert_eq!(setting(placed("", "").koto_key()), "stable");
}

// ---------------------------------------------------------------------------
// koto config
// ---------------------------------------------------------------------------

#[test]
fn config_set_writes_the_named_file_and_refuses_other_values() {
    let h = placed("", "");
    let user_file = h.home().join(".koto/config.toml");
    let repo_file = h.dir.join(".koto/config.toml");
    for (flag, written, other) in [
        (Some("--user"), &user_file, &repo_file),
        (None, &repo_file, &user_file),
    ] {
        let run = |args: &[&str]| {
            let args: Vec<&str> = args[..1]
                .iter()
                .copied()
                .chain(flag)
                .chain(args[1..].iter().copied())
                .collect();
            config(h.koto(), &args)
        };
        let before = std::fs::read(other).ok();
        for level in LEVELS {
            let out = run(&["set", "classifier.stability", level]);
            assert!(out.status.success(), "{}", describe(&out));
            let text = std::fs::read_to_string(written).unwrap();
            assert!(text.contains(&format!("stability = \"{level}\"")), "{text}");
        }
        let kept = std::fs::read(written).unwrap();
        for bad in ["beta", "auto", "off", "Stable", ""] {
            let out = run(&["set", "classifier.stability", bad]);
            assert!(!out.status.success(), "{bad:?}: {}", describe(&out));
            assert!(
                stderr(&out).contains(NEW_WORDS),
                "{bad:?}: {}",
                stderr(&out)
            );
            assert_eq!(std::fs::read(written).unwrap(), kept, "{bad:?}");
        }
        let out = run(&["unset", "classifier.stability"]);
        assert!(out.status.success(), "{}", describe(&out));
        let text = std::fs::read_to_string(written).unwrap();
        assert!(!text.contains("stability"), "{text}");
        assert_eq!(std::fs::read(other).ok(), before);
    }
}

#[test]
fn get_list_and_list_json_show_the_setting_in_effect() {
    for (user, repo, want, old) in [
        ("", "", "stable", None),
        ("old=shadow", "", "none", Some("shadow")),
        ("", "new=experimental", "stable", None),
        ("new=experimental", "", "experimental", None),
    ] {
        let case = format!("user {user:?}, repository {repo:?}");
        let h = placed(user, repo);
        assert_eq!(setting(h.koto()), want, "{case}");

        let list = config(h.koto(), &["list"]);
        let shown: toml::Value = String::from_utf8(list.stdout).unwrap().parse().unwrap();
        assert_eq!(
            shown["classifier"]["stability"].as_str(),
            Some(want),
            "{case}"
        );
        let json = json_out(&config(h.koto(), &["list", "--json"]));
        assert_eq!(json["classifier"]["stability"], want, "{case}");

        let shown_old = shown.get("decider").map(|d| d["mode"].as_str().unwrap());
        assert_eq!(shown_old, old, "{case}");
        assert_eq!(
            json.get("decider").map(|d| d["mode"].as_str().unwrap()),
            old,
            "{case}"
        );
        if let Some(old) = old {
            let out = config(h.koto(), &["get", "decider.mode"]);
            assert_eq!(String::from_utf8(out.stdout).unwrap().trim(), old, "{case}");
        }
    }
}

// ---------------------------------------------------------------------------
// uses without a level
// ---------------------------------------------------------------------------

#[test]
fn a_use_without_a_level_asks_nothing_on_any_setting() {
    let uses = [
        (
            "question",
            unlevelled_question(),
            stable_question(),
            "review",
            "work",
        ),
        (
            "criterion",
            unlevelled_check(),
            stable_check(),
            "finished",
            "work",
        ),
    ];
    for (kind, unnamed, stable, waits, acts) in &uses {
        let opted_out = next(started(unnamed).koto());
        assert_eq!(state(&opted_out), *waits, "{kind}");
        for env in ["", "new=stable", "new=experimental", "old=auto"] {
            let h = started(unnamed);
            let out = next(with_env(&h, env));
            assert_eq!(h.stub.request_count(), 0, "{kind}, {env:?}");
            assert_eq!(out, opted_out, "{kind}, {env:?}");
            assert!(!extracted(&h), "{kind}, {env:?}");

            let h = started(stable);
            let out = next(with_env(&h, env));
            assert_eq!(h.stub.request_count(), 1, "stable {kind}, {env:?}");
            assert_eq!(state(&out), *acts, "stable {kind}, {env:?}");
        }
    }
}

// ---------------------------------------------------------------------------
// the shipped template and the fixtures
// ---------------------------------------------------------------------------

/// A template with uses that name no level: its path, the evidence that
/// takes a run through it, and the states that hold a use.
const UNLEVELLED: [(&str, &[&str], &[&str]); 6] = [
    (
        "tests/fixtures/decider/declared.md",
        &[r#"{"verdict":"proceed"}"#],
        &["review", "confirm"],
    ),
    (
        "tests/fixtures/decider_checks/comment-reason.md",
        &[],
        &["review"],
    ),
    (
        "tests/fixtures/decider_checks/acceptance-criteria.md",
        &[],
        &["review"],
    ),
    (
        "test/decider-live/smoke.md",
        &[r#"{"color":"red"}"#],
        &["pick", "check"],
    ),
    (
        "test/compat/fixtures/decider-declared.md",
        &[r#"{"route":"auto"}"#],
        &["triage", "build"],
    ),
    (
        "test/compat/fixtures-decider-checks/decider-routing.md",
        &[],
        &["work"],
    ),
];

/// The fixtures whose job is a check that blocks, so they name a level.
const STABLE_FIXTURES: [&str; 2] = [
    "test/compat/fixtures-decider-checks/decider-checks.md",
    "test/compat/fixtures-decider-checks/decider-units.md",
];

const SHIPPED: &str = "plugins/koto-skills/skills/koto-author/koto-templates/koto-author.md";

fn declares_a_use(text: &str) -> bool {
    text.lines()
        .any(|l| l.trim() == "decider:" || l.trim() == "type: decider-check")
}

fn repo_file(path: &str) -> String {
    let full = Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
    std::fs::read_to_string(&full).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// Every template under `dir`, relative to the repository, that declares a
/// classifier use.
fn templates_with_a_use(dir: &str, found: &mut Vec<String>) {
    let full = Path::new(env!("CARGO_MANIFEST_DIR")).join(dir);
    for entry in std::fs::read_dir(full).unwrap() {
        let entry = entry.unwrap();
        let path = format!("{dir}/{}", entry.file_name().to_string_lossy());
        if entry.file_type().unwrap().is_dir() {
            templates_with_a_use(&path, found);
        } else if std::fs::read_to_string(entry.path())
            .is_ok_and(|t| t.starts_with("---\n") && declares_a_use(&t))
        {
            found.push(path);
        }
    }
}

/// The states a session has been in.
fn visited(h: &Harness) -> Vec<String> {
    h.events_of("transitioned")
        .iter()
        .map(|e| e["payload"]["to"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn the_shipped_template_and_the_fixtures_cause_no_request() {
    let mut found = Vec::new();
    templates_with_a_use("tests/fixtures", &mut found);
    templates_with_a_use("test", &mut found);
    found.sort();
    let mut listed: Vec<&str> = UNLEVELLED.iter().map(|(p, ..)| *p).collect();
    listed.extend(STABLE_FIXTURES);
    listed.sort();
    assert_eq!(
        found, listed,
        "a fixture with a classifier use isn't covered here"
    );

    // The two stable ones ask on the settings that allow it, which is their
    // job. An old `off` or `shadow` still turns them off, and without their
    // levels they ask on no setting, like the rest.
    for path in STABLE_FIXTURES {
        let named = repo_file(path);
        assert!(named.contains("stability: stable"), "{path}");
        let unnamed: String = named
            .lines()
            .filter(|l| l.trim() != "stability: stable")
            .map(|l| format!("{l}\n"))
            .collect();
        assert!(!unnamed.contains("stability:"), "{path}");
        let started = |tpl: &str| {
            let h = started(tpl);
            let unit = "{\"key\":\"ac-1\",\"text\":\"The export finishes.\"}\n";
            std::fs::write(h.dir.join("units.jsonl"), unit).unwrap();
            h
        };

        // Without this the zeros below would also hold for a check that has
        // nothing to send.
        let h = started(&named);
        next(with_env(&h, ""));
        let first = h.stub.requests().first().map(|r| r.body_str());
        assert!(
            first
                .as_deref()
                .is_some_and(|b| b.contains("add a and b") || b.contains("The export finishes.")),
            "{path}: the check asks on `stable`: {first:?}"
        );

        for (tpl, envs) in [
            (&named, &["old=off", "old=shadow"][..]),
            (&unnamed, &["", "old=off", "old=shadow", "old=auto"][..]),
        ] {
            for env in envs {
                let h = started(tpl);
                next(with_env(&h, env));
                let visited = visited(&h);
                for state in ["review", "work"] {
                    assert!(
                        visited.iter().any(|v| v == state),
                        "{path}, {env:?}: {visited:?}"
                    );
                }
                assert_eq!(h.stub.request_count(), 0, "{path}, {env:?}");
            }
        }
    }

    for env in ["", "old=off", "old=shadow", "old=auto"] {
        for (path, evidence, holding) in UNLEVELLED {
            let tpl = repo_file(path);
            assert!(!tpl.contains("stability:"), "{path}");
            let h = started(&tpl);
            next(with_env(&h, env));
            for data in evidence {
                let mut cmd = with_env(&h, env);
                cmd.args(["next", WF, "--no-cleanup", "--with-data", data]);
                let out = cmd.output().unwrap();
                assert!(out.status.success(), "{path}, {env:?}: {}", describe(&out));
            }
            let visited = visited(&h);
            for state in holding {
                assert!(
                    visited.iter().any(|v| v == state),
                    "{path}, {env:?}: {visited:?}"
                );
            }
            assert_eq!(h.stub.request_count(), 0, "{path}, {env:?}");
        }

        // The template koto ships holds no use at all. Its run goes on to the
        // first state that needs the agent.
        let tpl = repo_file(SHIPPED);
        assert!(!declares_a_use(&tpl) && !tpl.contains("stability:"));
        let h = Harness::new(&tpl);
        h.init_with(&["--var", "MODE=new"]);
        assert_eq!(state(&next(with_env(&h, env))), "compile_validation");
        assert_eq!(h.stub.request_count(), 0, "{SHIPPED}, {env:?}");
    }
}

// ---------------------------------------------------------------------------
// no delay
// ---------------------------------------------------------------------------

/// Two questions, each followed by a check that marks its own file, and then
/// a state that waits. `levels` are those of the first and the second pair;
/// a pair without one spells its uses the older, acting way.
fn two_questions_and_two_checks(levels: [Option<&str>; 2]) -> String {
    let older = |level: Option<&str>, text: &'static str| if level.is_some() { "" } else { text };
    let question = |name: &str, field: &str, value: &str, next: &str| {
        format!(
            "  {name}:\n    accepts:\n{field}    transitions:\n      - target: {next}\n        \
             when: {{{value}}}\n"
        )
    };
    let check = |name: &str, id: &str, level: Option<&str>, next: &str| {
        let criteria = criterion(id, level) + older(level, "            mode: veto\n");
        check_state(name, ("", ""), &criteria)
            .replace("extracted.txt", &format!("{name}.marker"))
            .replace("target: finished", &format!("target: {next}"))
    };
    let [a, b] = levels;
    let states = [
        question(
            "ask_one",
            &verdict_field(a, older(a, ", mode: auto")),
            "verdict: proceed",
            "check_one",
        ),
        check("check_one", "plain", a, "ask_two"),
        question(
            "ask_two",
            &size_field(b, older(b, ", mode: auto")),
            "size: small",
            "check_two",
        ),
        check("check_two", "reasons", b, "work"),
        OTHER_STATES.replace("target: review", "target: ask_one"),
    ]
    .concat();
    let names = [
        "ask_one",
        "check_one",
        "ask_two",
        "check_two",
        "work",
        "rework",
    ];
    template("ask_one", &states, &names)
}

const MARKERS: [&str; 2] = ["check_one.marker", "check_two.marker"];

/// Take the session's `decider.lock`, as another `koto next` would.
#[cfg(unix)]
fn hold_lock(h: &Harness) -> std::fs::File {
    use std::os::unix::io::AsRawFd as _;
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(h.lock_path())
        .unwrap();
    // SAFETY: the descriptor belongs to `f`, which outlives the call.
    let taken = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    assert_eq!(taken, 0);
    f
}

/// A held lock makes a consultation wait 17 s on the default timeout, so a
/// tick that returns well before that never waited for it.
#[cfg(unix)]
#[test]
fn stable_setting_with_no_stable_use_waits_for_nothing() {
    let limit = Duration::from_secs(8);
    let run = |env: &str, held: bool| {
        let case = format!("{env:?}, lock held: {held}");
        let h = started(&two_questions_and_two_checks([Some("experimental"), None]));
        let lock = held.then(|| hold_lock(&h));
        let mut outs = Vec::new();
        for (data, reached) in [
            (None, "ask_one"),
            (Some(r#"{"verdict":"proceed"}"#), "ask_two"),
            (Some(r#"{"size":"small"}"#), "work"),
        ] {
            let mut cmd = with_env(&h, env);
            cmd.args(["next", WF, "--no-cleanup"]);
            if let Some(data) = data {
                cmd.args(["--with-data", data]);
            }
            let started = Instant::now();
            let out = cmd.output().unwrap();
            assert!(started.elapsed() < limit, "{case}: {:?}", started.elapsed());
            assert!(out.status.success(), "{case}: {}", describe(&out));
            let out = json_out(&out);
            assert_eq!(state(&out), reached, "{case}");
            outs.push(out);
        }
        drop(lock);
        let visited = visited(&h);
        for state in ["ask_one", "check_one", "ask_two", "check_two", "work"] {
            assert!(visited.iter().any(|v| v == state), "{case}: {visited:?}");
        }
        assert_eq!(h.stub.request_count(), 0, "{case}");
        for marker in MARKERS {
            assert!(!h.dir.join(marker).exists(), "{case}: {marker}");
        }
        outs
    };
    let default = run("", false);
    assert_eq!(run("", true), default, "held, on the default");
    assert_eq!(run("new=none", false), default, "free, on none");
    assert_eq!(run("new=none", true), default, "held, on none");

    // The same workflow with stable uses does ask and does extract.
    let h = started(&two_questions_and_two_checks([Some("stable"); 2]));
    h.stub
        .push(answers(choice("verdict", ("proceed", 0.96), "stop")))
        .push(answers(json!({"plain": graded("pass")})))
        .push(answers(choice("size", ("small", 0.96), "large")))
        .push(answers(json!({"reasons": graded("pass")})));
    assert_eq!(state(&next(h.koto_key())), "work");
    assert_eq!(asked(&h), [["verdict"], ["plain"], ["size"], ["reasons"]]);
    for marker in MARKERS {
        assert!(h.dir.join(marker).exists(), "{marker}");
    }
}
