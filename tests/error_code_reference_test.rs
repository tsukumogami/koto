//! Every failure `code` the cloud write-integrity tests assert must be
//! documented in `docs/reference/error-codes.md`, with a meaning and a next
//! step, and every such failure other than the exit-2 usage error must be
//! asserted at exit 3.
//!
//! The codes are collected from the test sources, not from a list kept here,
//! so a later test in the unit files (`SOURCES`) that asserts a new code fails
//! this check until the reference gains a row for it, and a test in any file
//! under `tests/` that asserts one of the six integrity codes is held to the
//! same row and exit status. Reading the sources rather than running koto
//! keeps this check fast and free of a bucket: the tests it reads already run
//! the binary against the fake bucket, and what this adds is the link between
//! what they assert and what the reference promises.
//!
//! A code counts as asserted where a test compares a JSON object's `"code"`
//! field with a string literal (`v["code"] == "push_owed"`,
//! `assert_eq!(v["code"], "push_owed")`), and where it passes a string literal
//! as the `code: &str` argument of a helper that makes that comparison. The
//! exit status counts as asserted when the function making the comparison, or
//! for a helper either the helper or the function calling it, mentions
//! `Some(3)` (or `Some(2)` for `invalid_usage`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

// Gives this test process a HOME of its own (tests/test_home_env.rs checks
// every test crate does).
#[path = "support/test_home.rs"]
mod test_home;

/// The integration tests of the units that introduced the codes: the
/// configuration fix, the store check, the owed record, the failing command,
/// the version record and the confirmed removal. Every code these assert is
/// checked. Every other file under `tests/` is scanned too, for the six
/// integrity codes only: a test anywhere that asserts one of them is held to
/// the same reference row and exit status, and codes outside this work stay
/// with the files that own them.
const SOURCES: &[&str] = &[
    "tests/config_cloud_fixes_test.rs",
    "tests/store_mismatch_test.rs",
    "tests/owed_record_test.rs",
    "tests/push_owed_test.rs",
    "tests/version_record_test.rs",
    "tests/cloud_removal_test.rs",
];

/// This file: its self-test holds example codes that aren't real.
const THIS_FILE: &str = "tests/error_code_reference_test.rs";

/// The six codes a cloud write can now fail with. Each must be found in the
/// sources above, so the scan can't pass by finding nothing.
const INTEGRITY_CODES: &[&str] = &[
    "store_mismatch",
    "cloud_bucket_unset",
    "push_owed",
    "session_conflict",
    "removal_unconfirmed",
    "session_lookup_failed",
];

/// The usage error both exception flags produce on a verb that doesn't take
/// them. It is the one failure these tests assert at exit 2.
const USAGE_CODE: &str = "invalid_usage";

/// A string literal in a masked source: where it ends and what it holds.
struct Literal {
    end: usize,
    value: String,
}

/// A Rust source with comments and the insides of string and char literals
/// blanked out, so braces, parentheses and commas can be matched on it, and
/// the literals kept aside by the offset of their opening byte.
struct Masked {
    text: Vec<u8>,
    literals: BTreeMap<usize, Literal>,
}

fn mask(src: &str) -> Masked {
    let b = src.as_bytes();
    let mut text = b.to_vec();
    let mut literals = BTreeMap::new();
    let blank = |text: &mut Vec<u8>, from: usize, to: usize| {
        for byte in &mut text[from..to] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    };
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'/' if b.get(i + 1) == Some(&b'/') => {
                let end = b[i..]
                    .iter()
                    .position(|&c| c == b'\n')
                    .map_or(b.len(), |n| i + n);
                blank(&mut text, i, end);
                i = end;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                let end = src[i + 2..].find("*/").map_or(b.len(), |n| i + 2 + n + 2);
                blank(&mut text, i, end);
                i = end;
            }
            b'r' if (b.get(i + 1) == Some(&b'"') || b.get(i + 1) == Some(&b'#'))
                && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_')) =>
            {
                let hashes = b[i + 1..].iter().take_while(|&&c| c == b'#').count();
                if b.get(i + 1 + hashes) != Some(&b'"') {
                    i += 1;
                    continue;
                }
                let open = i + 1 + hashes + 1;
                let close = format!("\"{}", "#".repeat(hashes));
                let inner_end = src[open..].find(&close).map_or(b.len(), |n| open + n);
                let end = (inner_end + close.len()).min(b.len());
                literals.insert(
                    i,
                    Literal {
                        end,
                        value: src[open..inner_end].to_string(),
                    },
                );
                blank(&mut text, open, inner_end);
                i = end;
            }
            b'"' => {
                let mut j = i + 1;
                while j < b.len() && b[j] != b'"' {
                    j += if b[j] == b'\\' { 2 } else { 1 };
                }
                let end = (j + 1).min(b.len());
                literals.insert(
                    i,
                    Literal {
                        end,
                        value: src[i + 1..j.min(b.len())].to_string(),
                    },
                );
                blank(&mut text, i + 1, j.min(b.len()));
                i = end;
            }
            b'\'' => {
                // A char literal ('x', '\n', '\''), or a lifetime ('a), which
                // has no closing quote and is left as it is.
                if b.get(i + 1) == Some(&b'\\') {
                    let end = b[i + 3..]
                        .iter()
                        .position(|&c| c == b'\'')
                        .map_or(b.len(), |n| i + 3 + n + 1);
                    blank(&mut text, i + 1, end - 1);
                    i = end;
                } else if let Some(c) = src[i + 1..].chars().next() {
                    let after = i + 1 + c.len_utf8();
                    if b.get(after) == Some(&b'\'') {
                        blank(&mut text, i + 1, after);
                        i = after + 1;
                    } else {
                        i += 1;
                    }
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    Masked { text, literals }
}

/// The offset just past the bracket that closes the one at `open`.
fn close_of(text: &[u8], open: usize) -> usize {
    let (o, c) = match text[open] {
        b'(' => (b'(', b')'),
        b'{' => (b'{', b'}'),
        b'[' => (b'[', b']'),
        other => panic!("not an opening bracket: {}", other as char),
    };
    let mut depth = 0usize;
    for (n, &byte) in text[open..].iter().enumerate() {
        if byte == o {
            depth += 1;
        } else if byte == c {
            depth -= 1;
            if depth == 0 {
                return open + n + 1;
            }
        }
    }
    text.len()
}

fn skip_space(text: &[u8], mut i: usize) -> usize {
    while i < text.len() && text[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

fn is_ident(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// One function of a source: its name, its parameter list and its body.
struct Function {
    name: String,
    params: String,
    body: (usize, usize),
}

fn functions(m: &Masked) -> Vec<Function> {
    let t = &m.text;
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(n) = find(t, b"fn ", i) {
        i = n + 3;
        if n > 0 && is_ident(t[n - 1]) {
            continue;
        }
        let start = skip_space(t, n + 3);
        let mut end = start;
        while end < t.len() && is_ident(t[end]) {
            end += 1;
        }
        if end == start {
            continue;
        }
        let name = String::from_utf8_lossy(&t[start..end]).to_string();
        let Some(open) = t[end..].iter().position(|&c| c == b'(').map(|p| end + p) else {
            continue;
        };
        let params_end = close_of(t, open);
        let Some(body_open) = t[params_end..]
            .iter()
            .position(|&c| c == b'{' || c == b';')
            .map(|p| params_end + p)
        else {
            continue;
        };
        if t[body_open] == b';' {
            continue;
        }
        let body_end = close_of(t, body_open);
        out.push(Function {
            name,
            params: String::from_utf8_lossy(&t[open + 1..params_end - 1]).to_string(),
            body: (body_open, body_end),
        });
    }
    out
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from >= hay.len() {
        return None;
    }
    hay[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| from + p)
}

/// The innermost function whose body holds `at`.
fn enclosing(fns: &[Function], at: usize) -> Option<&Function> {
    fns.iter()
        .filter(|f| f.body.0 <= at && at < f.body.1)
        .min_by_key(|f| f.body.1 - f.body.0)
}

/// Whether a function's body mentions the exit status `Some(<exit>)`.
fn asserts_exit(m: &Masked, f: &Function, exit: u8) -> bool {
    let needle = format!("Some({exit})");
    find(&m.text[..f.body.1], needle.as_bytes(), f.body.0).is_some()
}

/// The arguments of the call whose `(` is at `open`, split at top-level
/// commas, each as its (start, end) span.
fn call_args(text: &[u8], open: usize) -> Vec<(usize, usize)> {
    let end = close_of(text, open) - 1;
    let mut args = Vec::new();
    let mut depth = 0i32;
    let mut start = open + 1;
    for (i, &byte) in text.iter().enumerate().take(end).skip(open + 1) {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 0 => {
                args.push((start, i));
                start = i + 1;
            }
            _ => {}
        }
    }
    if text[start..end].iter().any(|c| !c.is_ascii_whitespace()) {
        args.push((start, end));
    }
    args
}

/// One place a test asserts a code, and whether it asserts the exit status
/// that goes with it.
struct Asserted {
    code: String,
    file: String,
    line: usize,
    exit_asserted: bool,
}

fn line_of(text: &[u8], at: usize) -> usize {
    text[..at].iter().filter(|&&c| c == b'\n').count() + 1
}

fn expected_exit(code: &str) -> u8 {
    if code == USAGE_CODE {
        2
    } else {
        3
    }
}

fn collect(file: &str, src: &str) -> Vec<Asserted> {
    let m = mask(src);
    let fns = functions(&m);
    let t = &m.text;
    let mut out = Vec::new();

    // Direct comparisons: `["code"]` then `,` or `==`, then a string literal.
    for (&start, lit) in &m.literals {
        if lit.value != "code"
            || start == 0
            || t[start - 1] != b'['
            || t.get(lit.end) != Some(&b']')
        {
            continue;
        }
        let mut i = skip_space(t, lit.end + 1);
        if t.get(i) == Some(&b',') {
            i += 1;
        } else if t.get(i..i + 2) == Some(b"==") {
            i += 2;
        } else {
            continue;
        }
        let i = skip_space(t, i);
        let Some(value) = m.literals.get(&i) else {
            continue;
        };
        let code = value.value.clone();
        let exit = expected_exit(&code);
        let exit_asserted = enclosing(&fns, start).is_some_and(|f| asserts_exit(&m, f, exit));
        out.push(Asserted {
            code,
            file: file.to_string(),
            line: line_of(t, start),
            exit_asserted,
        });
    }

    // Helpers taking `code: &str`: each call's literal argument at that
    // position is a code the helper compares.
    for helper in &fns {
        let params: Vec<&str> = helper.params.split(',').map(str::trim).collect();
        let Some(index) = params
            .iter()
            .position(|p| p.replace(' ', "") == "code:&str")
        else {
            continue;
        };
        let call = format!("{}(", helper.name);
        let mut i = 0;
        while let Some(n) = find(t, call.as_bytes(), i) {
            i = n + call.len();
            if n > 0 && is_ident(t[n - 1]) {
                continue;
            }
            // Skip the definition itself.
            if n >= 3 && &t[n - 3..n] == b"fn " {
                continue;
            }
            let args = call_args(t, n + call.len() - 1);
            let Some(&(a, _)) = args.get(index) else {
                continue;
            };
            let a = skip_space(t, a);
            let Some(value) = m.literals.get(&a) else {
                continue;
            };
            let code = value.value.clone();
            let exit = expected_exit(&code);
            let exit_asserted = asserts_exit(&m, helper, exit)
                || enclosing(&fns, n).is_some_and(|f| asserts_exit(&m, f, exit));
            out.push(Asserted {
                code,
                file: file.to_string(),
                line: line_of(t, n),
                exit_asserted,
            });
        }
    }
    out
}

/// One row of a reference table, by its header's column names.
struct Row {
    meaning: String,
    next_step: String,
}

/// Every table row in the reference whose first cell is a code in code font,
/// for the tables with a `Meaning` and a `Next step` column.
fn reference_rows(doc: &str) -> BTreeMap<String, Vec<Row>> {
    let cells = |line: &str| -> Vec<String> {
        let inner = line.trim().trim_start_matches('|').trim_end_matches('|');
        inner.split('|').map(|c| c.trim().to_string()).collect()
    };
    let mut rows: BTreeMap<String, Vec<Row>> = BTreeMap::new();
    let mut columns: Option<(usize, usize)> = None;
    for line in doc.lines() {
        if !line.trim_start().starts_with('|') {
            columns = None;
            continue;
        }
        let c = cells(line);
        if c.iter()
            .all(|cell| cell.chars().all(|ch| ch == '-' || ch == ':'))
        {
            continue;
        }
        if columns.is_none() {
            let meaning = c.iter().position(|h| h == "Meaning");
            let next = c.iter().position(|h| h == "Next step");
            columns = Some(match (meaning, next) {
                (Some(m), Some(n)) => (m, n),
                _ => (usize::MAX, usize::MAX),
            });
            continue;
        }
        let (mi, ni) = columns.unwrap();
        if mi == usize::MAX {
            continue;
        }
        let Some(code) = c
            .first()
            .and_then(|f| f.strip_prefix('`'))
            .and_then(|f| f.strip_suffix('`'))
        else {
            continue;
        };
        rows.entry(code.to_string()).or_default().push(Row {
            meaning: c.get(mi).cloned().unwrap_or_default(),
            next_step: c.get(ni).cloned().unwrap_or_default(),
        });
    }
    rows
}

fn read(rel: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// Every `.rs` file directly under `tests/`, as repo-relative paths, sorted.
fn test_files() -> Vec<String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut files: Vec<String> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".rs"))
        .map(|n| format!("tests/{n}"))
        .collect();
    files.sort();
    files
}

/// Every code the unit files in `SOURCES` assert, and every integrity code
/// any other test file asserts.
fn asserted() -> Vec<Asserted> {
    let files = test_files();
    for f in SOURCES {
        assert!(files.iter().any(|x| x == f), "{f} is listed but missing");
    }
    files
        .iter()
        .filter(|f| f.as_str() != THIS_FILE)
        .flat_map(|f| {
            let unit = SOURCES.contains(&f.as_str());
            collect(f, &read(f))
                .into_iter()
                .filter(move |a| unit || INTEGRITY_CODES.contains(&a.code.as_str()))
        })
        .collect()
}

#[test]
fn every_asserted_code_has_a_meaning_and_a_next_step_in_the_reference() {
    let rows = reference_rows(&read("docs/reference/error-codes.md"));
    let mut missing = Vec::new();
    for a in asserted() {
        let documented = rows.get(&a.code).is_some_and(|rs| {
            rs.iter()
                .any(|r| !r.meaning.is_empty() && !r.next_step.is_empty())
        });
        if !documented {
            missing.push(format!("{}:{} asserts `{}`", a.file, a.line, a.code));
        }
    }
    assert!(
        missing.is_empty(),
        "these codes have no row in docs/reference/error-codes.md with a non-empty Meaning \
         and Next step; add one to the table for the command that produces it:\n{}",
        missing.join("\n")
    );
}

#[test]
fn the_six_integrity_codes_are_asserted_and_distinct() {
    let distinct: BTreeSet<&str> = INTEGRITY_CODES.iter().copied().collect();
    assert_eq!(
        distinct.len(),
        INTEGRITY_CODES.len(),
        "the six codes must be six different values: {INTEGRITY_CODES:?}"
    );
    let found: BTreeSet<String> = asserted().into_iter().map(|a| a.code).collect();
    let unfound: Vec<&&str> = INTEGRITY_CODES
        .iter()
        .filter(|c| !found.contains(**c))
        .collect();
    assert!(
        unfound.is_empty(),
        "no test under tests/ asserts {unfound:?}; the scan found {found:?}"
    );
}

#[test]
fn every_failing_case_asserts_its_exit_status() {
    let unasserted: Vec<String> = asserted()
        .into_iter()
        .filter(|a| !a.exit_asserted)
        .map(|a| {
            format!(
                "{}:{} asserts `{}` without asserting exit {}",
                a.file,
                a.line,
                a.code,
                expected_exit(&a.code)
            )
        })
        .collect();
    assert!(
        unasserted.is_empty(),
        "every failure other than `{USAGE_CODE}` exits 3, and `{USAGE_CODE}` exits 2; assert \
         the status beside the code:\n{}",
        unasserted.join("\n")
    );
}

/// The scan itself: a comparison and a helper call are both found, a
/// comment or a string that only mentions a code is not, and a case without
/// its exit status is reported.
#[test]
fn the_scan_finds_comparisons_and_helper_calls_and_their_exit_status() {
    let src = r##"
// v["code"] == "in_a_comment"
fn helper(out: &Output, code: &str) {
    assert!(out.status.code() == Some(3) && v["code"] == code);
}
fn direct() {
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(v["code"], "direct_code", "{what}: {v}");
    let s = "v[\"code\"] == \"in_a_string\"";
    let c = '{';
}
fn via_helper() {
    helper(&out, "helper_code");
}
fn no_exit() {
    assert_eq!(only_object(&out)["code"], "unexited_code");
}
fn usage() {
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(v["code"], "invalid_usage");
}
"##;
    let found = collect("example.rs", src);
    let got: Vec<(&str, bool)> = found
        .iter()
        .map(|a| (a.code.as_str(), a.exit_asserted))
        .collect();
    assert_eq!(
        got,
        vec![
            ("direct_code", true),
            ("unexited_code", false),
            ("invalid_usage", true),
            ("helper_code", true),
        ]
    );
}

#[test]
fn the_reference_rows_are_read_by_column_name() {
    let doc = "\
| Code | Exit | Meaning | Extra fields | Next step |
|------|:----:|---------|--------------|-----------|
| `full` | 3 | It failed. | `a` | Run it again. |
| `no_next` | 3 | It failed. | `a` | |

| Code | Meaning |
|------|---------|
| `other_table` | Only a meaning. |
";
    let rows = reference_rows(doc);
    assert_eq!(rows["full"][0].meaning, "It failed.");
    assert_eq!(rows["full"][0].next_step, "Run it again.");
    assert_eq!(rows["no_next"][0].next_step, "");
    assert!(!rows.contains_key("other_table"));
}
