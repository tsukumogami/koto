//! A state's `title`: the readable words a template gives a state, and the
//! outputs that hand them out beside the state's name.
//!
//! Every case drives the built `koto` in a scratch home. A state without a
//! title reads `state_title: null` in `koto status`, `koto session list` and
//! `koto session workflows`, so a program tells it from an older koto, whose
//! output has no such field.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;

use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, SystemTime};

use serde_json::{json, Value};
use tempfile::TempDir;

/// `collect` and `finished` have a title, `check_totals` has none.
const TITLED: &str = r#"---
name: monthly-report
version: "1.0"
initial_state: collect
states:
  collect:
    title: Collect the month's numbers
    accepts:
      go:
        type: enum
        required: true
        values: ["yes"]
    transitions:
      - target: check_totals
        when:
          go: "yes"
  check_totals:
    accepts:
      go:
        type: enum
        required: true
        values: ["yes"]
    transitions:
      - target: finished
        when:
          go: "yes"
  finished:
    title: Report is out
    terminal: true
---

## collect

Collect the numbers.

## check_totals

Check them.

## finished

Done.
"#;

/// The hash koto 0.65.0 gives [`untitled`]'s compiled template. A template
/// without titles keeps it, so its open runs still match their template.
const UNTITLED_HASH: &str = "5f896f8eb65421e11e58a230fa21a4659ea7c65030615476b6634b225cc819b2";

/// [`TITLED`] without its `title` lines.
fn untitled() -> String {
    TITLED
        .lines()
        .filter(|l| !l.trim_start().starts_with("title:"))
        .map(|l| format!("{l}\n"))
        .collect()
}

struct Env {
    _tmp: TempDir,
    root: PathBuf,
    template: PathBuf,
}

impl Env {
    fn new(template: &str) -> Self {
        let tmp = TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for d in ["home", "cache", "work", "phases"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let path = root.join("monthly-report.md");
        std::fs::write(&path, template).unwrap();
        Env {
            _tmp: tmp,
            root,
            template: path,
        }
    }

    fn work(&self) -> PathBuf {
        self.root.join("work")
    }

    fn sessions(&self) -> PathBuf {
        self.root.join("home/.koto/sessions")
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn command(&self, args: &[&str]) -> assert_cmd::Command {
        let mut command = koto_command::koto();
        command
            .current_dir(self.work())
            .env("HOME", self.root.join("home"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("KOTO_SESSIONS_BASE")
            .env_remove("KOTO_HOME")
            .env_remove("KOTO_DISPATCHER_ANCHOR")
            .env("KOTO_WORKFLOWS_DIR", self.root.join("phases"))
            .env_remove("KOTO_ANCHOR")
            .args(args);
        command
    }

    fn ok(&self, args: &[&str]) -> Value {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "koto {args:?} failed: {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap_or(Value::Null)
    }

    /// Open run `report`, held by the agent session `h1`.
    fn open(&self) {
        self.ok(&[
            "session",
            "anchor",
            "open",
            "--harness-session",
            "h1",
            "--source",
            "startup",
        ]);
        let template = self.template.to_str().unwrap();
        let init = self
            .command(&["init", "report", "--template", template])
            .env("KOTO_ANCHOR", "anchor-h1")
            .output()
            .unwrap();
        assert!(init.status.success(), "{init:?}");
    }

    fn go(&self) {
        let data = self.root.join("go.json");
        std::fs::write(&data, r#"{"go": "yes"}"#).unwrap();
        let data = format!("@{}", data.display());
        self.ok(&["next", "report", "--with-data", &data, "--no-cleanup"]);
    }

    fn status(&self) -> Value {
        self.ok(&["status", "report"])
    }

    /// Run `name`'s row of `koto session list --steps`.
    fn row_of(&self, name: &str) -> Value {
        let dir = self.work();
        let list = self.ok(&[
            "session",
            "list",
            "--execution-dir",
            dir.to_str().unwrap(),
            "--steps",
        ]);
        let rows = list["sessions"].as_array().unwrap();
        let row = rows.iter().find(|r| r["id"] == name);
        row.unwrap_or_else(|| panic!("no row {name}: {list}"))
            .clone()
    }

    fn row(&self) -> Value {
        self.row_of("report")
    }

    /// Run `report`'s entry of `koto session workflows`.
    fn entry(&self) -> Value {
        let read = self.ok(&["session", "workflows", "--harness-session", "h1", "--json"]);
        let entries = read["workflows"].as_array().unwrap();
        assert_eq!(entries.len(), 1, "{read}");
        entries[0].clone()
    }

    /// The phase list koto wrote for Claude Code's `/workflows` screen.
    fn phase_file(&self) -> Value {
        let files = self.phase_files();
        assert_eq!(files.len(), 1, "{files:?}");
        read_json(&files[0])
    }

    fn phase_files(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.root.join("phases"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect()
    }

    /// Take away the link that says an agent session holds the run: koto
    /// keeps a held run when it finishes and removes one nothing holds.
    fn let_go(&self) {
        let ctx = self.sessions().join("report/ctx");
        std::fs::remove_dir_all(ctx.join("koto/links/held-by")).unwrap();
        let path = ctx.join("manifest.json");
        let mut manifest = read_json(&path);
        let keys = manifest["keys"].as_object_mut().unwrap();
        keys.retain(|key, _| !key.starts_with("koto/links/held-by/"));
        std::fs::write(&path, manifest.to_string()).unwrap();
    }

    /// The compiled template run `report` recorded.
    fn compiled(&self) -> PathBuf {
        PathBuf::from(self.status()["template_path"].as_str().unwrap())
    }
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// Each step's state and title.
fn steps(row: &Value) -> Vec<(Value, Value)> {
    pairs(&row["steps"]["entries"], "state")
}

/// Each history entry's `name` field and its `state_title`, which every
/// entry must carry.
fn pairs(entries: &Value, name: &str) -> Vec<(Value, Value)> {
    entries
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            let title = e.get("state_title");
            let title = title.unwrap_or_else(|| panic!("no state_title in {e}"));
            (e[name].clone(), title.clone())
        })
        .collect()
}

/// `value` with every `state_title` removed. Panics on one that isn't null.
fn without_null_titles(mut value: Value) -> Value {
    fn strip(value: &mut Value) {
        match value {
            Value::Object(map) => {
                if let Some(title) = map.remove("state_title") {
                    assert!(title.is_null(), "{title}");
                }
                map.values_mut().for_each(strip);
            }
            Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    strip(&mut value);
    value
}

fn keys(value: &Value) -> Vec<&str> {
    let mut keys: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort();
    keys
}

// ===== The key =====

/// `koto template compile` on [`TITLED`] with `collect`'s title line
/// replaced by `title: <yaml>`.
fn compile_with(yaml: &str) -> (Env, Output) {
    let line = "title: Collect the month's numbers";
    let env = Env::new(&TITLED.replace(line, &format!("title: {yaml}")));
    let out = env.run(&["template", "compile", env.template.to_str().unwrap()]);
    (env, out)
}

#[test]
fn a_bad_title_is_refused_at_compile_naming_the_state() {
    let long = format!("\"{}\"", "x".repeat(61));
    let cases = [
        ("\"\"", "title is empty"),
        ("\"   \"", "title is empty"),
        ("", "title is empty"),
        (long.as_str(), "title is 61 characters long"),
        (r#""two\nlines""#, "U+000A"),
        (r#""ring\a""#, "U+0007"),
        (r#""back\u202Ewards""#, "U+202E"),
        (r#""line\u2028break""#, "U+2028"),
        (r#""hid\u200Bden""#, "U+200B"),
        (r#""tag\U000E0041""#, "U+E0041"),
        ("7", "title must be text"),
        ("[a, b]", "title must be text"),
    ];
    for (yaml, wants) in cases {
        let (_env, out) = compile_with(yaml);
        let text = String::from_utf8_lossy(&out.stdout).to_string()
            + &String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "title: {yaml} compiled\n{text}");
        assert!(
            text.contains(wants),
            "title: {yaml} wants {wants:?}\n{text}"
        );
        // The state, whatever the output's own quoting does to it.
        assert!(text.contains("collect"), "title: {yaml}\n{text}");
    }
}

/// Compile [`TITLED`] with `title: <yaml>`, which must be refused with
/// `wants` in the message, beside the state's name. Returns what is wrong.
fn not_refused(yaml: &str, wants: &str) -> Option<String> {
    let (_env, out) = compile_with(yaml);
    let text =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    let refused = !out.status.success() && text.contains(wants) && text.contains("collect");
    (!refused).then(|| format!("title: {yaml} wants {wants:?}, got {}", text.trim()))
}

/// The first and last character of each range that has Unicode's property
/// Default_Ignorable_Code_Point, and the blank Braille pattern, which draws
/// nothing without having it.
#[test]
fn a_title_of_one_character_that_draws_nothing_is_empty() {
    let ranges = [
        (0x00AD, 0x00AD),
        (0x034F, 0x034F),
        (0x061C, 0x061C),
        (0x115F, 0x1160),
        (0x17B4, 0x17B5),
        (0x180B, 0x180F),
        (0x200B, 0x200F),
        (0x202A, 0x202E),
        (0x2060, 0x206F),
        (0x2800, 0x2800),
        (0x3164, 0x3164),
        (0xFE00, 0xFE0F),
        (0xFEFF, 0xFEFF),
        (0xFFA0, 0xFFA0),
        (0xFFF0, 0xFFF8),
        (0x1BCA0, 0x1BCA3),
        (0x1D173, 0x1D17A),
        (0xE0000, 0xE0FFF),
    ];
    let wrong: Vec<String> = ranges
        .iter()
        .flat_map(|(first, last)| [first, last])
        .filter_map(|c| not_refused(&format!(r#""\U{c:08X}""#), "title is empty"))
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Joiners included, which joined emoji and Persian are written with.
#[test]
fn a_character_the_phase_list_escapes_is_refused_inside_a_word() {
    let wrong: Vec<String> = [0x00AD, 0x180E, 0x200B, 0x200C, 0x200D, 0xFFF9, 0xFFFB]
        .iter()
        .flat_map(|c| {
            let yaml = format!(r#""re\u{c:04X}port""#);
            let named = format!("U+{c:04X}, which a reader can't see");
            [
                not_refused(&yaml, &named),
                not_refused(&yaml, "leave the character out"),
            ]
        })
        .flatten()
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_tab_and_a_line_break_inside_a_title_are_refused() {
    let wrong: Vec<String> = [
        (r#""two\twords""#, "U+0009, which a reader can't see"),
        (r#""two\nlines""#, "U+000A, a line break"),
    ]
    .iter()
    .filter_map(|(yaml, wants)| not_refused(yaml, wants))
    .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// One selector from each of the four ranges, with and without spaces.
#[test]
fn a_title_of_only_variation_selectors_is_empty() {
    let wrong: Vec<String> = [
        r#""\uFE0F\U000E0100\u180B\u180F""#,
        r#"" \uFE0F \U000E0100 \u180B \u180F ""#,
    ]
    .iter()
    .filter_map(|yaml| not_refused(yaml, "title is empty"))
    .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_title_of_60_characters_is_kept_as_written() {
    // Characters, not bytes: each of these takes two.
    assert_kept(&"\u{e9}".repeat(60));
}

/// Emoji and several scripts are written with characters that draw nothing on
/// their own, so a title that shows something else may hold them.
#[test]
fn a_visible_title_keeps_the_ignorable_characters_inside_it() {
    assert_kept("Ship it \u{2708}\u{FE0F}");
    assert_kept("\u{845B}\u{E0100}"); // an ideograph and its variant
    assert_kept("\u{182D}\u{180B}"); // a Mongolian letter and its variant
}

#[test]
fn the_phase_list_prints_a_visible_title_with_ignorable_characters_unchanged() {
    let title = "re\u{034F}port a\u{3164}b \u{2708}\u{FE0F}";
    let env = Env::new(&TITLED.replace("Collect the month's numbers", title));
    env.open();
    assert_eq!(env.phase_file()["phases"][0]["title"], title);
}

/// `title` compiles and stands in the compiled template unchanged.
fn assert_kept(title: &str) {
    let (_env, out) = compile_with(&format!("\"{title}\""));
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        out.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let compiled = read_json(Path::new(text.trim()));
    assert_eq!(compiled["states"]["collect"]["title"], title);
}

// ===== The outputs =====

#[test]
fn a_title_is_given_out_beside_the_state_name() {
    let env = Env::new(TITLED);
    env.open();
    let collect = json!("Collect the month's numbers");

    let status = env.status();
    assert_eq!(status["current_state"], "collect");
    assert_eq!(status["state_title"], collect);
    let row = env.row();
    assert_eq!(row["state"], "collect");
    assert_eq!(row["state_title"], collect);
    let entry = env.entry();
    assert_eq!(entry["current_state"], "collect");
    assert_eq!(entry["state_title"], collect);

    // A state of the same template without a title: the field, null.
    env.go();
    for (value, name) in [
        (env.status(), "current_state"),
        (env.row(), "state"),
        (env.entry(), "current_state"),
    ] {
        assert_eq!(value[name], "check_totals", "{value}");
        assert_eq!(value.get("state_title"), Some(&Value::Null), "{value}");
    }

    // The history names each state entered, with that state's own title.
    env.go();
    let history = vec![
        (json!("collect"), collect),
        (json!("check_totals"), Value::Null),
        (json!("finished"), json!("Report is out")),
    ];
    assert_eq!(steps(&env.row()), history);
    assert_eq!(pairs(&env.entry()["transitions"], "to"), history);
    assert_eq!(env.status()["state_title"], "Report is out");
}

#[test]
fn the_phase_list_shows_the_title_and_keeps_the_state_name() {
    let env = Env::new(TITLED);
    env.open();
    let file = env.phase_file();

    let titles: Vec<&Value> = file["phases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| &p["title"])
        .collect();
    assert_eq!(
        titles,
        [
            "Collect the month's numbers",
            "Check totals",
            "Report is out"
        ]
    );
    // Which words are the template's, in the order of `phases`.
    assert_eq!(
        file["koto"]["phaseStates"],
        json!([
            {"state": "collect", "stateTitle": "Collect the month's numbers"},
            {"state": "check_totals", "stateTitle": null},
            {"state": "finished", "stateTitle": "Report is out"},
        ])
    );
    assert_eq!(file["koto"]["currentState"], "collect");
    assert_eq!(file["koto"]["contractVersion"], 7);
    // The step under the phase takes the same words.
    assert_eq!(
        file["workflowProgress"][1]["label"],
        "Collect the month's numbers"
    );
}

#[test]
fn a_quiet_runs_phase_file_keeps_its_titles_and_version() {
    let env = Env::new(TITLED);
    env.open();
    let before = env.phase_file();
    let path = env.phase_files().remove(0);
    let three_hours_ago = SystemTime::now() - Duration::from_secs(3 * 60 * 60);
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(three_hours_ago).unwrap();
    drop(file);

    // Another run's write sweeps the directory and rewrites the quiet entry.
    let template = env.template.to_str().unwrap();
    env.ok(&["init", "other", "--template", template]);
    assert_eq!(env.phase_files().len(), 2);
    let after = read_json(&path);
    assert_eq!(after["status"], "killed");
    assert!(after["koto"]["staleSince"].is_u64());
    assert_eq!(after["koto"]["contractVersion"], 7);
    assert!(before["koto"]["phaseStates"].is_array());
    assert_eq!(after["koto"]["phaseStates"], before["koto"]["phaseStates"]);
    assert_eq!(after["phases"], before["phases"]);
}

#[test]
fn a_removed_run_keeps_its_last_states_title() {
    let env = Env::new(TITLED);
    env.open();
    env.let_go();
    env.go();
    let data = env.root.join("go.json");
    let data = format!("@{}", data.display());
    // Without --no-cleanup koto removes the finished session.
    env.ok(&["next", "report", "--with-data", &data]);
    assert!(!env.sessions().join("report").exists());

    let status = env.status();
    assert_eq!(status["removed"], true);
    assert_eq!(status["current_state"], "finished");
    assert_eq!(status["state_title"], "Report is out");
    let entry = env.entry();
    assert_eq!(entry["read"], "removed");
    assert_eq!(entry["state_title"], "Report is out");

    // A record an older koto wrote has no title in it, and still answers.
    let record = env.sessions().join(".finished/report.json");
    let mut old = read_json(&record);
    assert!(old.as_object_mut().unwrap().remove("state_title").is_some());
    std::fs::write(&record, old.to_string()).unwrap();
    let status = env.status();
    assert_eq!(status["current_state"], "finished");
    assert_eq!(status.get("state_title"), Some(&Value::Null));
    let entry = env.entry();
    assert_eq!(entry["current_state"], "finished");
    assert_eq!(entry.get("state_title"), Some(&Value::Null));
}

#[test]
fn a_cancelled_child_removed_with_its_parent_keeps_its_states_title() {
    let env = Env::new(TITLED);
    // The parent has no titles, so the title can only be the child's own.
    let parent = env.root.join("parent.md");
    std::fs::write(&parent, untitled()).unwrap();
    let parent = parent.to_str().unwrap();
    let child = env.template.to_str().unwrap();
    env.ok(&["init", "report", "--template", parent]);
    env.ok(&["init", "child", "--template", child, "--parent", "report"]);
    env.ok(&["cancel", "child"]);
    env.go();
    let data = format!("@{}", env.root.join("go.json").display());
    env.ok(&["next", "report", "--with-data", &data]);

    // Past the retention, replacing the parent removes it and its child.
    std::thread::sleep(Duration::from_millis(1300));
    let replace = env
        .command(&["init", "report", "--template", parent, "--replace-terminal"])
        .env("KOTO_RETENTION_KEEP", "1s")
        .output()
        .unwrap();
    assert!(replace.status.success(), "{replace:?}");
    assert!(!env.sessions().join("child").exists());

    let status = env.ok(&["status", "child"]);
    assert_eq!(status["removed"], true);
    assert_eq!(status["status"], "cancelled");
    assert_eq!(status["current_state"], "collect");
    assert_eq!(status["state_title"], "Collect the month's numbers");
}

// ===== No title to give =====

#[test]
fn a_template_without_titles_reads_as_before_apart_from_the_null_field() {
    let env = Env::new(&untitled());
    env.open();
    env.go();

    let status = env.status();
    assert_eq!(status["template_hash"], UNTITLED_HASH);
    assert_eq!(status.get("state_title"), Some(&Value::Null));
    assert_eq!(
        keys(&without_null_titles(status)),
        [
            "current_state",
            "directive",
            "expects",
            "is_terminal",
            "name",
            "template_hash",
            "template_path",
        ]
    );

    let row = env.row();
    assert_eq!(row.get("state_title"), Some(&Value::Null));
    assert_eq!(steps(&row).len(), 2);
    let row = without_null_titles(row);
    assert_eq!(keys(&row["steps"]["entries"][0]), ["entered_at", "state"]);

    let entry = env.entry();
    assert_eq!(entry.get("state_title"), Some(&Value::Null));
    assert_eq!(pairs(&entry["transitions"], "to").len(), 2);
    let entry = without_null_titles(entry);
    assert_eq!(
        keys(&entry),
        [
            "anchor",
            "current_state",
            "finished_at",
            "first_held_at",
            "name",
            "position",
            "read",
            "session_id",
            "terminal",
            "transitions",
            "unreadable",
        ]
    );
    assert_eq!(keys(&entry["transitions"][0]), ["at", "from", "kind", "to"]);
}

/// The phase list's file is, byte for byte, what koto wrote before states
/// could have a title: the fixture holds for a koto without the key too. The
/// ids, sizes and paths that differ from run to run are blanked.
fn assert_phase_file_as_before(env: &Env) {
    let path = env.phase_files().remove(0);
    let id = path.file_stem().unwrap().to_str().unwrap();
    let id = id.strip_prefix("koto-").unwrap();
    let text = std::fs::read_to_string(&path)
        .unwrap()
        .replace(id, "<id>")
        .replace(env.root.to_str().unwrap(), "<root>");
    let blanked: String = text
        .split_inclusive('\n')
        .map(|line| {
            let key = line.trim_start();
            let varies = ["\"startTime\": ", "\"totalBytes\": ", "\"size\": "];
            if !varies.iter().any(|k| key.starts_with(k)) {
                return line.to_string();
            }
            let start = line.find(": ").unwrap() + 2;
            let rest = line[start..].trim_start_matches(|c: char| c.is_ascii_digit());
            format!("{}0{rest}", &line[..start])
        })
        .collect();
    assert_eq!(
        blanked,
        include_str!("fixtures/state-titles/phase-file-without-titles.json")
    );
}

#[test]
fn the_phase_file_of_a_template_without_titles_is_the_same_bytes_as_before() {
    let env = Env::new(&untitled());
    env.open();
    env.go();
    assert_phase_file_as_before(&env);
}

#[test]
fn a_run_already_open_shows_no_titles_when_its_source_gains_them() {
    // The compiled template of `untitled` is byte for byte what koto 0.65.0
    // compiles (UNTITLED_HASH), so this is a run opened before the key
    // existed.
    let env = Env::new(&untitled());
    env.open();
    assert_eq!(env.status()["template_hash"], UNTITLED_HASH);
    std::fs::write(&env.template, TITLED).unwrap();
    env.go();

    assert_eq!(env.status()["current_state"], "check_totals");
    assert_eq!(env.status().get("state_title"), Some(&Value::Null));
    let none = vec![
        (json!("collect"), Value::Null),
        (json!("check_totals"), Value::Null),
    ];
    assert_eq!(steps(&env.row()), none);
    assert_eq!(pairs(&env.entry()["transitions"], "to"), none);
    assert_eq!(env.phase_file()["koto"].get("phaseStates"), None);
}

#[test]
fn a_state_the_template_does_not_hold_has_no_title() {
    let env = Env::new(TITLED);
    env.open();
    env.go();
    let compiled = env.compiled();
    let mut template = read_json(&compiled);
    template["states"]
        .as_object_mut()
        .unwrap()
        .remove("collect");
    std::fs::write(&compiled, template.to_string()).unwrap();

    let row = env.row();
    assert_eq!(
        steps(&row),
        vec![
            (json!("collect"), Value::Null),
            (json!("check_totals"), Value::Null)
        ]
    );
    assert_eq!(pairs(&env.entry()["transitions"], "to"), steps(&row));
}

#[test]
fn a_listing_keeps_a_run_whose_template_is_gone() {
    let env = Env::new(TITLED);
    env.open();
    std::fs::remove_file(env.compiled()).unwrap();

    let row = env.row();
    assert_eq!(row.get("state_title"), Some(&Value::Null));
    assert_eq!(steps(&row), vec![(json!("collect"), Value::Null)]);
    let entry = env.entry();
    assert_eq!(entry["current_state"], "collect");
    assert_eq!(entry.get("state_title"), Some(&Value::Null));
    assert_eq!(
        pairs(&entry["transitions"], "to"),
        vec![(json!("collect"), Value::Null)]
    );
}

#[test]
fn a_replaced_run_keeps_the_titles_of_its_own_template() {
    let env = Env::new(TITLED);
    env.open();
    let other = env.root.join("other.md");
    std::fs::write(
        &other,
        TITLED.replace("Collect the month's numbers", "Gather the figures"),
    )
    .unwrap();
    let dir = env.work();
    env.ok(&[
        "session",
        "replace",
        "report",
        "--restart",
        "--template",
        other.to_str().unwrap(),
        "--execution-dir",
        dir.to_str().unwrap(),
    ]);

    // The successor's log starts afresh on its own template, and the
    // replaced run still reads from the one it was opened with.
    assert_eq!(env.status()["state_title"], "Gather the figures");
    assert_eq!(steps(&env.row())[0].1, "Gather the figures");
    assert_eq!(
        steps(&env.row_of("report_r1"))[0].1,
        "Collect the month's numbers"
    );
}
