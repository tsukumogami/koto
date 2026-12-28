//! A command in koto's verification map may name, under `hosted`, the CI
//! jobs that run it, and a run may then leave the command to those jobs. A
//! job named wrongly would let a run skip a suite nobody ran, so these tests
//! hold every declaration to the workflow file and the suite list it reads.
//!
//! For each declared job, by the name GitHub reports:
//!
//! - its workflow runs on every pull request to `main` that selects the
//!   command, and nothing (a condition, a needed job) can skip the job;
//! - the job's plan has the `runs` line. The plan is the job's one-line
//!   `run:` steps, with the matrix leg filled in, plus the pull-request
//!   entries of each `scripts/ci/*.list` file a step runs;
//! - that line runs the whole map command (`covers` has the rules). The
//!   test partitions each run a share, so a command they cover names all of
//!   them.
//!
//! A command's first job runs on Linux, and so does every partition: a run
//! places the command on the first job alone, and a macOS job builds none of
//! the Linux-only code. `clippy` names the macOS job second, as an addition.
//!
//! The hosted tests differ from the map's commands in three ways that leave
//! what is checked alone. nextest runs each test in its own process, as
//! `scripts/run-tests.sh` does, and its configuration filters none out;
//! coverage only instruments the build; and
//! `--all-features` only adds tests, for the reason
//! `all_features_only_adds_the_cloud_integration_tests` holds.
//!
//! The negative tests run the same check on altered copies of the files.

#[path = "support/test_home.rs"]
mod test_home;

use serde_json::Value;
use std::path::Path;

const MAP: &str = ".claude/shirabe-extensions/verification-map.json";
const VALIDATE: &str = ".github/workflows/validate.yml";
const RUN_EVALS: &str = ".github/workflows/run-evals.yml";
const STATIC_CHECKS: &str = "scripts/ci/static-checks.list";
const NEXTEST: &str = ".config/nextest.toml";
const WRAPPER: &str = "scripts/without-session-env.sh";

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// The committed files, with one of them optionally replaced or removed.
#[derive(Default)]
struct Files {
    altered: Option<(&'static str, Option<String>)>,
}

impl Files {
    fn read(&self, path: &str) -> Option<String> {
        match &self.altered {
            Some((altered, text)) if *altered == path => text.clone(),
            _ => std::fs::read_to_string(root().join(path)).ok(),
        }
    }

    /// The committed files with `from` replaced by `to` in `path`.
    fn replacing(path: &'static str, from: &str, to: &str) -> Files {
        let text = Files::default().read(path).unwrap();
        assert!(text.contains(from), "{path} no longer contains {from:?}");
        Files {
            altered: Some((path, Some(text.replace(from, to)))),
        }
    }

    fn without(path: &'static str) -> Files {
        Files {
            altered: Some((path, None)),
        }
    }
}

fn strings(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

fn words(line: &str) -> Vec<&str> {
    line.split_whitespace().collect()
}

/// The argv a map command runs once its wrapper and its known `env` settings
/// are set aside. The wrapper clears variables a hosted runner doesn't have,
/// and the known settings only trim cargo's build output. Any other setting
/// stays in the argv, where no hosted line matches it.
fn local_argv(command: &Value) -> Vec<&str> {
    const TRIMS_OUTPUT: [&str; 3] = [
        "CARGO_INCREMENTAL",
        "CARGO_PROFILE_DEV_DEBUG",
        "CARGO_PROFILE_TEST_DEBUG",
    ];
    let run = strings(&command["run"]);
    let argv = run.strip_prefix(&["bash", WRAPPER][..]).unwrap_or(&run);
    match argv.split_first() {
        Some((&"env", rest)) => rest
            .iter()
            .copied()
            .skip_while(|arg| {
                arg.split_once('=')
                    .is_some_and(|(name, _)| TRIMS_OUTPUT.contains(&name))
            })
            .collect(),
        _ => argv.to_vec(),
    }
}

/// The values of every `-p` in an argv.
fn packages<'a>(argv: &[&'a str]) -> Vec<&'a str> {
    argv.windows(2)
        .filter(|pair| pair[0] == "-p")
        .map(|pair| pair[1])
        .collect()
}

/// One leg of a job: the name GitHub reports, and its matrix values.
struct Leg {
    name: String,
    matrix: Vec<(String, String)>,
    total: usize,
}

impl Leg {
    fn fill(&self, text: &str) -> String {
        let mut text = text.replace("${{ strategy.job-total }}", &self.total.to_string());
        for (key, value) in &self.matrix {
            text = text.replace(&format!("${{{{ matrix.{key} }}}}"), value);
        }
        text
    }

    /// Whether a step's `if` lets it run on this leg. Only `matrix.<key> ==
    /// <value>` is understood; any other condition counts as not running.
    fn runs_step(&self, step: &Value) -> bool {
        let Some(condition) = step.get("if") else {
            return true;
        };
        self.matrix.iter().any(|(key, value)| {
            condition.as_str() == Some(format!("matrix.{key} == {value}").as_str())
        })
    }
}

fn scalar(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// The legs of a job. A matrix with anything but one plain list of values is
/// not understood and yields none, so a job naming it fails.
fn legs(id: &str, job: &Value) -> Vec<Leg> {
    let name = job["name"].as_str().unwrap_or(id);
    let Some(matrix) = job["strategy"].get("matrix") else {
        return vec![Leg {
            name: name.to_string(),
            matrix: Vec::new(),
            total: 1,
        }];
    };
    let Some((key, values)) = matrix
        .as_object()
        .filter(|matrix| matrix.len() == 1)
        .and_then(|matrix| matrix.iter().next())
        .and_then(|(key, values)| Some((key, values.as_array()?)))
    else {
        return Vec::new();
    };
    values
        .iter()
        .map(|value| {
            let mut leg = Leg {
                name: String::new(),
                matrix: vec![(key.clone(), scalar(value))],
                total: values.len(),
            };
            leg.name = leg.fill(name);
            leg
        })
        .collect()
}

/// The commands `scripts/ci/run-suites.sh --list <list>` runs on every pull
/// request, a draft included, whatever paths it changes.
fn list_plan(files: &Files, list: &str) -> Vec<String> {
    files
        .read(list)
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .filter_map(|line| {
            let fields: Vec<&str> = line.splitn(5, " | ").map(str::trim).collect();
            let [_, events, paths, flags, command] = fields[..] else {
                return None;
            };
            let on_pull_requests = events.split(',').any(|event| event == "pr");
            let on_drafts = !flags.split(',').any(|flag| flag == "ready-only");
            (on_pull_requests && on_drafts && paths == "*").then(|| command.to_string())
        })
        .collect()
}

/// The variables a workflow, job or step sets that aren't known to leave its
/// commands alone. Any other could change what a command checks (`RUSTFLAGS`
/// can turn a lint off), so it has to be read and added here first.
fn unknown_env(scope: &Value) -> Vec<&str> {
    const KNOWN: [&str; 3] = [
        // Read by the download steps' retry test.
        "CI_INJECT_DOWNLOAD_FAILURE",
        // Read by scripts/ci/run-suites.sh; `plan` and `list_plan` account
        // for both.
        "SUITE_EVENT",
        "SUITE_READY",
    ];
    scope["env"]
        .as_object()
        .into_iter()
        .flat_map(|env| env.keys())
        .map(String::as_str)
        .filter(|name| !KNOWN.contains(name))
        .collect()
}

/// Why a job's own steps might change what its later ones check: by setting a
/// variable or the path for them, or by checking out something other than the
/// pull request. Only what the workflow file itself says is read, not what a
/// script it runs does.
fn step_problems(job: &Value) -> Vec<String> {
    let mut found = Vec::new();
    for step in job["steps"].as_array().into_iter().flatten() {
        let run = step["run"].as_str().unwrap_or_default();
        for file in ["GITHUB_ENV", "GITHUB_PATH"] {
            if run.contains(file) {
                found.push(format!(
                    "a step writes {file}, which may change what later steps run"
                ));
            }
        }
        let uses = step["uses"].as_str().unwrap_or_default();
        if uses.starts_with("actions/checkout@") {
            for key in ["ref", "repository"] {
                if step["with"].get(key).is_some() {
                    found.push(format!(
                        "its checkout sets `{key}`, so it may not test the pull request"
                    ));
                }
            }
        }
    }
    found
}

/// Whether nextest's configuration sets a filter that leaves tests out of a
/// run that names none. No profile may: `ci` inherits from `default`.
fn nextest_filters(files: &Files) -> bool {
    files
        .read(NEXTEST)
        .unwrap_or_default()
        .lines()
        .any(|line| !line.trim_start().starts_with('#') && line.contains("default-filter"))
}

/// Every line a leg of a job is sure to run on a pull request.
fn plan(files: &Files, job: &Value, leg: &Leg) -> Vec<String> {
    let mut lines = Vec::new();
    for step in job["steps"].as_array().into_iter().flatten() {
        let Some(run) = step["run"].as_str() else {
            continue;
        };
        let altered = ["continue-on-error", "working-directory", "shell"]
            .iter()
            .any(|key| step.get(key).is_some())
            || !unknown_env(step).is_empty();
        if altered || !leg.runs_step(step) || run.trim().lines().count() != 1 {
            continue;
        }
        let line = leg.fill(run.trim());
        if let Some(list) = line.strip_prefix("bash scripts/ci/run-suites.sh --list ") {
            let event = step["env"]["SUITE_EVENT"].as_str();
            if matches!(
                event,
                Some("pr" | "${{ github.event_name == 'pull_request' && 'pr' || 'push' }}")
            ) {
                lines.extend(list_plan(files, list));
            }
        }
        lines.push(line);
    }
    lines
}

/// The packages a map command runs tests of, when it is one the partitions
/// can cover: `scripts/run-tests.sh` with packages (without arguments it runs
/// the doctests too), or a `cargo test` narrowed only by the flags read here.
/// Any other argument, `--ignored` say, could run a test nextest leaves out.
fn tested_packages<'a>(argv: &[&'a str]) -> Option<Vec<&'a str>> {
    let mut rest = match argv {
        ["bash", "scripts/run-tests.sh", "-p", ..] => &argv[2..],
        ["cargo", "test", "--locked", rest @ ..] => rest,
        _ => return None,
    };
    let mut packages = Vec::new();
    loop {
        rest = match rest {
            // Cargo without `-p` runs the root package.
            [] if packages.is_empty() => return Some(vec!["koto"]),
            [] => return Some(packages),
            ["-p", package, rest @ ..] => {
                packages.push(*package);
                rest
            }
            ["--test", _, rest @ ..] => rest,
            ["--lib", filter, rest @ ..] if !filter.starts_with('-') => rest,
            _ => return None,
        };
    }
}

/// Whether `line`, a line of a job's plan, runs everything `argv` runs. A
/// hosted line may differ from the map's command in four ways:
///
/// - it runs the tests under coverage, split by `--partition`, for a command
///   that runs tests of packages the line names. Any word beyond the
///   expected ones could filter a test out, so none is allowed;
/// - it is the same `cargo test` command with `--all-features` added;
/// - it is the nextest command `scripts/run-tests.sh` runs with the map's
///   arguments, in any order;
/// - it is the same command, with or without a leading `bash`, alone or as
///   one part of an `&&` chain, whose failure fails the chain.
fn covers(line: &str, argv: &[&str], leg: &Leg) -> bool {
    let line_words = words(line);

    if line_words.starts_with(&["cargo", "llvm-cov", "nextest"]) {
        let Some(local) = tested_packages(argv) else {
            return false;
        };
        let hosted = packages(&line_words);
        let mut expected =
            words("cargo llvm-cov nextest --locked --all-features --profile ci").to_vec();
        for package in &hosted {
            expected.extend(["-p", package]);
        }
        let partition = match &leg.matrix[..] {
            [(_, value)] => format!("hash:{value}/{}", leg.total),
            _ => return false,
        };
        expected.extend(["--partition", &partition]);
        expected.extend(["--lcov", "--output-path", "lcov.info"]);
        return line_words == expected && local.iter().all(|package| hosted.contains(package));
    }

    if argv.starts_with(&["cargo", "test"]) {
        let same: Vec<&str> = line_words
            .iter()
            .copied()
            .filter(|word| *word != "--all-features")
            .collect();
        return same == argv;
    }

    if let ["bash", "scripts/run-tests.sh", rest @ ..] = argv {
        if rest.is_empty() {
            return false;
        }
        let mut local = words("cargo nextest run --locked --profile ci");
        local.extend(rest);
        local.sort_unstable();
        let mut hosted = line_words;
        hosted.sort_unstable();
        return hosted == local;
    }

    fn without_bash<'a, 'b>(argv: &'b [&'a str]) -> &'b [&'a str] {
        argv.strip_prefix(&["bash"][..]).unwrap_or(argv)
    }
    !line.contains([';', '|'])
        && line
            .split(" && ")
            .any(|part| without_bash(&words(part)) == without_bash(argv))
}

/// Why the workflow might not run on a pull request that selects `id`.
fn trigger_problem(workflow: &Value, map: &Value, id: &str) -> Option<String> {
    let Some(trigger) = workflow["on"].get("pull_request") else {
        return Some("doesn't run on pull requests".to_string());
    };
    for key in ["paths-ignore", "branches-ignore"] {
        if trigger.get(key).is_some() {
            return Some(format!("skips pull requests by {key}"));
        }
    }
    for key in ["paths", "branches"] {
        if let Some(pattern) = trigger
            .get(key)
            .and_then(|patterns| strings(patterns).into_iter().find(|p| p.starts_with('!')))
        {
            return Some(format!("leaves out {pattern} from its {key}"));
        }
    }
    if let Some(branches) = trigger.get("branches") {
        if !strings(branches).contains(&"main") {
            return Some("doesn't run on pull requests to main".to_string());
        }
    }
    if let Some(types) = trigger.get("types") {
        let types = strings(types);
        for needed in ["opened", "synchronize", "reopened"] {
            if !types.contains(&needed) {
                return Some(format!("doesn't run when a pull request is {needed}"));
            }
        }
    }
    let paths = strings(trigger.get("paths")?);
    if strings(&map["default"]).contains(&id) {
        return Some("filters by path, and the command is a default one".to_string());
    }
    map["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| strings(&entry["commands"]).contains(&id))
        .flat_map(|entry| strings(&entry["paths"]))
        .find(|path| !paths.contains(path))
        .map(|path| format!("doesn't run for {path}, which selects the command"))
}

/// Every way a declared job fails to stand for its command.
fn problems(files: &Files) -> Vec<String> {
    let map: Value = serde_json::from_str(&files.read(MAP).unwrap()).unwrap();
    let mut found = Vec::new();
    for (id, command) in map["commands"].as_object().unwrap() {
        let Some(hosted) = command.get("hosted") else {
            continue;
        };
        let argv = local_argv(command);
        let mut declared = Vec::new();
        let mut partitions: Vec<String> = Vec::new();
        for (position, entry) in hosted.as_array().unwrap().iter().enumerate() {
            let [path, name, runs] =
                ["workflow", "job", "runs"].map(|key| match entry[key].as_str() {
                    Some(text) => text,
                    None => panic!("{id}: hosted entry {position} has no {key:?} string"),
                });
            declared.push(name);
            let mut problem = |text: String| found.push(format!("{id}: {path}: {text}"));

            let Some(text) = files.read(path) else {
                problem("no such workflow".to_string());
                continue;
            };
            let workflow: Value = serde_yaml_ng::from_str(&text)
                .unwrap_or_else(|error| panic!("{path} isn't valid YAML: {error}"));
            if let Some(text) = trigger_problem(&workflow, &map, id) {
                problem(text);
            }
            let jobs = workflow["jobs"].as_object().unwrap();
            let Some((job, all, leg)) = jobs.iter().find_map(|(job_id, job)| {
                let all = legs(job_id, job);
                let at = all.iter().position(|leg| leg.name == name)?;
                Some((job, all, at))
            }) else {
                problem(format!(
                    "no job named {name:?} (a matrix is read only as one plain list of values)"
                ));
                continue;
            };
            for key in ["if", "needs", "continue-on-error"] {
                if job.get(key).is_some() {
                    problem(format!(
                        "{name:?} has `{key}`, so it can skip or pass unrun"
                    ));
                }
            }
            for (scope, at) in [(&workflow, "the workflow"), (job, name)] {
                for key in ["defaults", "container"] {
                    if scope.get(key).is_some() {
                        problem(format!("{at:?} has `{key}`, which changes how it runs"));
                    }
                }
                for variable in unknown_env(scope) {
                    problem(format!(
                        "{at:?} sets {variable}, which may change the command; if it can't, \
                         add it to `KNOWN` in tests/verification_map_hosted.rs"
                    ));
                }
            }
            for text in step_problems(job) {
                problem(format!("{name:?}: {text}"));
            }
            if words(runs).contains(&"nextest") && nextest_filters(files) {
                problem(format!(
                    "{NEXTEST} sets `default-filter`, which leaves tests out of {name:?}"
                ));
            }
            let share = runs.contains(" --partition ");
            let linux = job["runs-on"]
                .as_str()
                .is_some_and(|runner| runner.starts_with("ubuntu-"));
            if !linux && (share || position == 0) {
                problem(format!("{name:?} doesn't run on Linux"));
            }
            if share {
                partitions.extend(all.iter().map(|leg| leg.name.clone()));
            }
            if !plan(files, job, &all[leg]).iter().any(|line| line == runs) {
                problem(format!(
                    "{name:?} doesn't run {runs:?} on every pull request: no one-line step or \
                     pull-request list entry is that line, or the one that is has a condition, \
                     a path filter, `ready-only`, or a setting such as `env` or `shell`"
                ));
            } else if !covers(runs, &argv, &all[leg]) {
                problem(format!("{runs:?} doesn't run the whole command {argv:?}"));
            }
        }
        partitions.sort();
        partitions.dedup();
        for name in partitions {
            if !declared.contains(&name.as_str()) {
                found.push(format!("{id}: {name:?} runs a share of it and isn't named"));
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

fn assert_problem(files: Files, expected: &str) {
    let found = problems(&files);
    assert!(
        found.iter().any(|problem| problem.contains(expected)),
        "expected a problem containing {expected:?}, got {found:#?}"
    );
}

#[test]
fn every_named_job_runs_its_whole_command_on_every_pull_request_that_selects_it() {
    let files = Files::default();
    let map: Value = serde_json::from_str(&files.read(MAP).unwrap()).unwrap();
    assert!(
        map["commands"]
            .as_object()
            .unwrap()
            .values()
            .any(|command| command.get("hosted").is_some()),
        "no map command names a hosted job, so this test checks nothing"
    );
    let found = problems(&files);
    assert!(
        found.is_empty(),
        "{MAP} names hosted jobs that don't stand for their commands; fix the \
         `hosted` entry, or remove it if no job runs the whole command:\n  {}",
        found.join("\n  ")
    );
}

/// The hosted tests pass `--all-features` and the map's commands don't. That
/// adds tests and drops none while the one feature gates the one test file.
#[test]
fn all_features_only_adds_the_cloud_integration_tests() {
    const FEATURE: &str = "cloud-integration-tests";
    const GATED: &str = "tests/cloud_integration_test.rs";

    for manifest in [
        "Cargo.toml",
        "koto-session-reader/Cargo.toml",
        "koto-session-list/Cargo.toml",
    ] {
        let text = std::fs::read_to_string(root().join(manifest)).unwrap();
        let manifest_toml: toml::Value = toml::from_str(&text).unwrap();
        let features: Vec<&str> = manifest_toml
            .get("features")
            .and_then(toml::Value::as_table)
            .map(|table| table.keys().map(String::as_str).collect())
            .unwrap_or_default();
        let expected: &[&str] = if manifest == "Cargo.toml" {
            &[FEATURE]
        } else {
            &[]
        };
        assert!(
            !text.contains("optional = true"),
            "{manifest} has an optional dependency, a feature --all-features turns on"
        );
        assert_eq!(
            features, expected,
            "{manifest}'s features changed; check that a run with --all-features still \
             runs every test a run without it does before a hosted job stands for one"
        );
    }

    let condition = format!("feature = \"{FEATURE}\"");
    let mut gated = Vec::new();
    let mut pending: Vec<_> = [
        "build.rs",
        "src",
        "tests",
        "koto-session-reader",
        "koto-session-list",
    ]
    .iter()
    .map(|path| root().join(path))
    .collect();
    while let Some(path) = pending.pop() {
        if path.is_dir() {
            pending.extend(
                std::fs::read_dir(&path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
        } else if path.extension().is_some_and(|extension| extension == "rs")
            && std::fs::read_to_string(&path).unwrap().contains(&condition)
        {
            gated.push(path.strip_prefix(root()).unwrap().display().to_string());
        }
    }
    assert_eq!(
        gated,
        [GATED],
        "the feature now decides more than {GATED}, so a run with --all-features may \
         not run what a run without it does"
    );
}

/// `covers` stands `scripts/run-tests.sh` for one nextest command, so the
/// script has to keep running that one.
#[test]
fn run_tests_script_runs_the_nextest_command_the_check_assumes() {
    let script = Files::default().read("scripts/run-tests.sh").unwrap();
    let runs: Vec<&str> = script
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("cargo nextest run"))
        .collect();
    assert_eq!(
        runs,
        ["cargo nextest run --locked --profile ci \"$@\""],
        "scripts/run-tests.sh changed what it runs; change `covers` to match"
    );
}

#[test]
fn a_missing_workflow_or_job_is_a_problem() {
    assert_problem(Files::without(RUN_EVALS), "no such workflow");
    assert_problem(
        Files::replacing(VALIDATE, "name: static-checks", "name: checks"),
        "no job named \"static-checks\"",
    );
    assert_problem(
        Files::replacing(VALIDATE, "partition: [1, 2, 3, 4]", "partition: [1]"),
        "no job named \"Tests and Coverage partition 2\"",
    );
}

#[test]
fn a_job_that_no_longer_runs_the_command_is_a_problem() {
    assert_problem(
        Files::replacing(
            RUN_EVALS,
            "run: scripts/run-evals_test.sh",
            "run: scripts/other.sh",
        ),
        "\"Eval Runner Tests\" doesn't run \"scripts/run-evals_test.sh\"",
    );
    assert_problem(
        Files::replacing(
            VALIDATE,
            "run: bash scripts/ci/run-suites.sh --list scripts/ci/debug-suites.list\n",
            "run: true\n",
        ),
        "stability-tests: .github/workflows/validate.yml: \"debug-suites\" doesn't run",
    );
}

#[test]
fn a_suite_list_without_the_entry_is_a_problem() {
    let expected = "fmt: .github/workflows/validate.yml: \"static-checks\" doesn't run";
    let entry = "fmt | pr,push | * | - | cargo fmt --check\n";
    for changed in [
        "",
        "# fmt | pr,push | * | - | cargo fmt --check\n",
        "fmt | push | * | - | cargo fmt --check\n",
        "fmt | pr,push | * | ready-only | cargo fmt --check\n",
        "fmt | pr,push | src/** | - | cargo fmt --check\n",
    ] {
        assert_problem(Files::replacing(STATIC_CHECKS, entry, changed), expected);
    }
}

#[test]
fn a_job_that_can_be_skipped_is_a_problem() {
    assert_problem(
        Files::replacing(
            VALIDATE,
            "name: debug-suites\n",
            "name: debug-suites\n    if: ${{ github.event.pull_request.draft != true }}\n",
        ),
        "\"debug-suites\" has `if`",
    );
    assert_problem(
        Files::replacing(
            RUN_EVALS,
            "      - 'scripts/classify-eval-session.py'\n",
            "",
        ),
        "doesn't run for scripts/classify-eval-session.py",
    );
    assert_problem(
        Files::replacing(
            RUN_EVALS,
            "      - '.github/workflows/run-evals.yml'\n",
            "      - '.github/workflows/run-evals.yml'\n      - '!scripts/run-evals_test.sh'\n",
        ),
        "leaves out !scripts/run-evals_test.sh from its paths",
    );
    assert_problem(
        Files::replacing(
            VALIDATE,
            "converted_to_draft]\n",
            "converted_to_draft]\n    paths: ['src/**']\n",
        ),
        "cargo-test: .github/workflows/validate.yml: filters by path",
    );
}

#[test]
fn a_trigger_or_setting_that_can_leave_the_command_unrun_is_a_problem() {
    let run = "        run: scripts/run-evals_test.sh\n";
    let job = "    name: Eval Runner Tests\n";
    let branches = "    branches: [main]\n";
    for (from, to, expected) in [
        (
            "  pull_request:\n",
            "  push:\n",
            "doesn't run on pull requests",
        ),
        ("    paths:\n", "    paths-ignore:\n", "by paths-ignore"),
        (
            branches,
            "    branches-ignore: [main]\n",
            "by branches-ignore",
        ),
        (branches, "    branches: [dev]\n", "pull requests to main"),
        (
            branches,
            "    branches: [main, '!main']\n",
            "leaves out !main",
        ),
        ("opened, synchronize", "opened", "is synchronize"),
        (
            job,
            "    name: Eval Runner Tests\n    needs: [x]\n",
            "has `needs`",
        ),
        (
            job,
            "    name: Eval Runner Tests\n    container: x\n",
            "has `container`",
        ),
        (
            job,
            "    name: Eval Runner Tests\n    continue-on-error: true\n",
            "has `continue-on-error`",
        ),
        (
            run,
            "        run: scripts/run-evals_test.sh\n        shell: sh\n",
            "doesn't run",
        ),
        (
            run,
            "        run: scripts/run-evals_test.sh\n        working-directory: x\n",
            "doesn't run",
        ),
        (
            run,
            "        run: scripts/run-evals_test.sh\n        continue-on-error: true\n",
            "doesn't run",
        ),
        (
            run,
            "        run: scripts/run-evals_test.sh\n        if: always()\n",
            "doesn't run",
        ),
    ] {
        assert_problem(Files::replacing(RUN_EVALS, from, to), expected);
    }
}

#[test]
fn a_job_that_runs_somewhere_else_is_a_problem() {
    let moved = || Files::replacing(VALIDATE, "runs-on: ubuntu-latest", "runs-on: macos-latest");
    assert_problem(moved(), "\"static-checks\" doesn't run on Linux");
    assert_problem(moved(), "partition 2\" doesn't run on Linux");

    // clippy with the macOS job alone.
    let mut map: Value = serde_json::from_str(&Files::default().read(MAP).unwrap()).unwrap();
    map["commands"]["clippy"]["hosted"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    let files = Files {
        altered: Some((MAP, Some(map.to_string()))),
    };
    assert_problem(files, "\"macOS build and clippy\" doesn't run on Linux");
}

#[test]
fn a_job_that_changes_how_its_lines_run_is_a_problem() {
    assert_problem(
        Files::replacing(
            VALIDATE,
            "\njobs:\n",
            "\ndefaults:\n  run:\n    working-directory: src\njobs:\n",
        ),
        "\"the workflow\" has `defaults`",
    );
    assert_problem(
        Files::replacing(
            VALIDATE,
            "name: static-checks\n",
            "name: static-checks\n    env:\n      RUSTFLAGS: --cap-lints=allow\n",
        ),
        "\"static-checks\" sets RUSTFLAGS",
    );
    assert_problem(
        Files::replacing(
            RUN_EVALS,
            "        run: scripts/run-evals_test.sh\n",
            "        env:\n          ONLY: one\n        run: scripts/run-evals_test.sh\n",
        ),
        "\"Eval Runner Tests\" doesn't run",
    );
}

#[test]
fn a_step_that_changes_what_later_ones_check_is_a_problem() {
    let run = "        run: scripts/run-evals_test.sh\n";
    let checkout = "actions/checkout@";
    let workflow = Files::default().read(RUN_EVALS).unwrap();
    let uses = workflow
        .lines()
        .find(|line| line.contains(checkout))
        .expect("the job checks the pull request out");
    for (from, to, expected) in [
        (
            run.to_string(),
            format!("        run: echo A=b >> \"$GITHUB_ENV\"\n      - name: Test\n{run}"),
            "writes GITHUB_ENV",
        ),
        (
            run.to_string(),
            format!("        run: echo /x >> \"$GITHUB_PATH\"\n      - name: Test\n{run}"),
            "writes GITHUB_PATH",
        ),
        (
            uses.to_string(),
            format!("{uses}\n        with:\n          ref: main"),
            "checkout sets `ref`",
        ),
        (
            uses.to_string(),
            format!("{uses}\n        with:\n          repository: a/b"),
            "checkout sets `repository`",
        ),
    ] {
        assert_problem(Files::replacing(RUN_EVALS, &from, &to), expected);
    }
}

#[test]
fn a_nextest_filter_is_a_problem() {
    let ci = "[profile.ci]\n";
    for filter in [
        "[profile.ci]\ndefault-filter = 'not binary(doc_names)'\n",
        "[profile.default]\ndefault-filter = 'not binary(doc_names)'\n\n[profile.ci]\n",
    ] {
        assert_problem(Files::replacing(NEXTEST, ci, filter), "`default-filter`");
    }
}

#[test]
fn a_setting_the_job_does_not_share_is_a_problem() {
    let known = "\"CARGO_INCREMENTAL=0\"";
    let more = format!("{known}, \"RUSTFLAGS=--cfg=extra\"");
    assert_problem(
        Files::replacing(MAP, known, &more),
        "doesn't run the whole command [\"RUSTFLAGS=--cfg=extra\"",
    );
}

#[test]
fn a_line_that_runs_part_of_the_command_is_a_problem() {
    let leg = Leg {
        name: String::new(),
        matrix: vec![("partition".to_string(), "1".to_string())],
        total: 2,
    };
    let argv = [
        "bash",
        "scripts/run-tests.sh",
        "-p",
        "koto",
        "-p",
        "koto-session-reader",
    ];
    let line = "cargo llvm-cov nextest --locked --all-features --profile ci -p koto \
                -p koto-session-reader --partition hash:1/2 --lcov --output-path lcov.info";
    assert!(covers(line, &argv, &leg));
    assert!(!covers(
        &line.replace(" -p koto-session-reader", ""),
        &argv,
        &leg
    ));
    assert!(!covers(
        &line.replace(" -p koto ", " --lib -p koto "),
        &argv,
        &leg
    ));
    assert!(!covers(&line.replace("1/2", "1/3"), &argv, &leg));
    assert!(!covers(line, &argv[..2], &leg));
    assert!(!covers(
        "cargo nextest run --locked --profile ci",
        &argv[..2],
        &leg
    ));

    let covered = |command: &str| covers(line, &words(command), &leg);
    assert!(covered("cargo test --locked --test doc_names"));
    assert!(covered("cargo test --locked --lib shipped_spec"));
    assert!(!covered("cargo test --locked --lib"));
    assert!(!covered("cargo test --locked --workspace"));
    assert!(!covered("cargo test --locked -p koto-stability-tests"));
    assert!(!covered(
        "cargo test --locked --test doc_names -- --ignored"
    ));
    assert!(!covered("cargo test --locked --doc"));

    let purity = ["bash", "scripts/check-decider-purity.sh"];
    assert!(covers(
        "a.sh && bash scripts/check-decider-purity.sh",
        &purity,
        &leg
    ));
    assert!(!covers(
        "bash scripts/check-decider-purity.sh || true",
        &purity,
        &leg
    ));
}

#[test]
fn a_partition_left_out_of_the_declaration_is_a_problem() {
    // A partition added to the workflow, for every command the tests cover.
    for id in [
        "cargo-test",
        "doc-names",
        "plugin-hooks-shape",
        "shipped-spec",
    ] {
        assert_problem(
            Files::replacing(
                VALIDATE,
                "partition: [1, 2, 3, 4]",
                "partition: [1, 2, 3, 4, 5]",
            ),
            &format!("{id}: \"Tests and Coverage partition 5\" runs a share of it and isn't named"),
        );
    }

    // Two of the four the workflow has, dropped from the map.
    let mut map: Value = serde_json::from_str(&Files::default().read(MAP).unwrap()).unwrap();
    map["commands"]["cargo-test"]["hosted"]
        .as_array_mut()
        .unwrap()
        .truncate(2);
    for partition in [3, 4] {
        assert_problem(
            Files {
                altered: Some((MAP, Some(map.to_string()))),
            },
            &format!(
                "cargo-test: \"Tests and Coverage partition {partition}\" runs a share of it and \
                 isn't named"
            ),
        );
    }
}
