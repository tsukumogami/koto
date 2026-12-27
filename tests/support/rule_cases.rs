//! Holds a test-crate rule and `scripts/check-test-crate-rules.sh`, which says
//! the same thing without a build, to one set of cases:
//! `tests/fixtures/test-crate-rules.txt`, whose header has the format.
//!
//! [`agree`] builds each case's tree, asks the caller's rule and the script
//! which files they refuse, and fails unless both name exactly the files the
//! case does. It asks both about the repository too.

use std::collections::BTreeSet;
use std::path::Path;

struct Case {
    name: String,
    /// `<rule> <path>` for each file to refuse.
    refused: BTreeSet<String>,
    files: Vec<(String, String)>,
}

/// The cases of a case file. Any line that can't be placed is an error, so a
/// damaged file is never read as fewer cases.
fn parse(text: &str) -> Result<Vec<Case>, String> {
    let mut cases: Vec<Case> = Vec::new();
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("== case: ") {
            cases.push(Case {
                name: name.to_string(),
                refused: BTreeSet::new(),
                files: Vec::new(),
            });
            continue;
        }
        let Some(case) = cases.last_mut() else {
            if line.starts_with("== ") {
                return Err(format!("before the first case: {line}"));
            }
            continue;
        };
        if let Some(refused) = line.strip_prefix("== refused: ") {
            let rule = refused.split(' ').next().unwrap_or_default();
            if !["test-home", "koto-command"].contains(&rule) || !case.files.is_empty() {
                return Err(format!("{}: {line}", case.name));
            }
            case.refused.insert(refused.to_string());
        } else if let Some(path) = line.strip_prefix("== file: ") {
            case.files.push((path.to_string(), String::new()));
        } else if line.starts_with("== ") {
            return Err(format!("{}: {line}", case.name));
        } else if let Some((_, text)) = case.files.last_mut() {
            text.push_str(line);
            text.push('\n');
        } else if !line.is_empty() {
            return Err(format!("{}: {line}", case.name));
        }
    }
    if cases.is_empty() {
        return Err("no case".to_string());
    }
    Ok(cases)
}

/// The files the script refuses under `root` for `rule`.
fn script_refuses(root: &Path, rule: &str) -> BTreeSet<String> {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/check-test-crate-rules.sh");
    let out = std::process::Command::new("bash")
        .arg(script)
        .arg(root)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        matches!(out.status.code(), Some(0 | 1)) && out.status.success() == stdout.is_empty(),
        "the script didn't check {}: {:?}\n{stdout}\n{}",
        root.display(),
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let tag = format!(": [{rule}] ");
    stdout
        .lines()
        .filter_map(|line| line.split_once(&tag))
        .map(|(path, _)| path.to_string())
        .collect()
}

/// Fails unless `refuses`, the rule the caller enforces on the repository, and
/// the script refuse the same files: those each case names for `rule`, and
/// none in the repository.
pub fn agree(rule: &str, refuses: impl Fn(&Path) -> Vec<String>) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let path = root.join("tests/fixtures/test-crate-rules.txt");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{} can't be read: {e}", path.display()));
    let cases = parse(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));

    let mut wrong = Vec::new();
    let mut compare = |name: &str, root: &Path, want: &BTreeSet<String>| {
        let ours: BTreeSet<String> = refuses(root).into_iter().collect();
        let script = script_refuses(root, rule);
        if ours != *want || script != *want {
            wrong.push(format!(
                "{name}: wanted {want:?}, the test refuses {ours:?}, the script {script:?}"
            ));
        }
    };

    let (mut accepted, mut rejected) = (0, 0);
    for case in &cases {
        let tree = tempfile::tempdir().unwrap();
        for (path, text) in cases[0].files.iter().chain(&case.files) {
            let path = tree.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let want: BTreeSet<String> = case
            .refused
            .iter()
            .filter_map(|refused| refused.strip_prefix(&format!("{rule} ")))
            .map(str::to_string)
            .collect();
        if want.is_empty() {
            accepted += 1;
        } else {
            rejected += 1;
        }
        compare(&case.name, tree.path(), &want);
    }
    compare("the repository", root, &BTreeSet::new());

    assert!(
        accepted > 0 && rejected > 0,
        "{accepted} cases the {rule} rule accepts and {rejected} it refuses; \
         without both, agreement shows nothing"
    );
    assert!(
        wrong.is_empty(),
        "the {rule} rule in this test and scripts/check-test-crate-rules.sh must \
         refuse the files each case of tests/fixtures/test-crate-rules.txt names; \
         change the two patterns together:\n  {}",
        wrong.join("\n  ")
    );
}

/// A damaged case file is an error, not fewer cases.
#[test]
fn a_damaged_case_file_is_an_error() {
    for text in [
        "",
        "# only a comment\n",
        "== file: tests/a.rs\n",
        "== case: a\n== refuse: test-home tests/a.rs\n",
        "== case: a\n== refused: home tests/a.rs\n",
        "== case: a\nstray\n",
    ] {
        assert!(parse(text).is_err(), "{text:?} was read as whole");
    }
}
