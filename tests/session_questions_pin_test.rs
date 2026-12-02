//! Pins the copy of koto's question rules that `koto-session-reader`
//! carries in `koto-session-reader/src/session_questions/`.
//!
//! The crate can't depend on koto, so its read of one session's questions
//! runs on a copy of the rules, the decision body types and the store reads
//! they need. Each region of koto the copy was taken from sits between a
//! `// BEGIN koto-session-reader copy: <crate file>` line and a
//! `// END koto-session-reader copy` line. This test hashes every region,
//! grouped by the koto file and the crate file that copies it, and fails
//! when a hash differs from the one recorded below: koto changed code the
//! crate copies, and the copy has to change with it in the same pull
//! request. Once the rules move into the crate and koto uses them from
//! there, the copy, the markers and this test go.
//!
//! The test also fails on a marker without its partner, a region naming a
//! crate file that doesn't exist, a marked pair not recorded below, and a
//! recorded pair whose markers are gone.

#[path = "support/test_home.rs"]
mod test_home;

use std::collections::BTreeMap;
use std::path::Path;

use sha2::{Digest, Sha256};

const BEGIN: &str = "// BEGIN koto-session-reader copy: ";
const END: &str = "// END koto-session-reader copy";

/// The crate's copy, relative to the repository root.
const COPY_DIR: &str = "koto-session-reader/src/";

/// Every koto file holding a copied region.
const KOTO_FILES: [&str; 12] = [
    "src/decisions/body.rs",
    "src/decisions/chain.rs",
    "src/decisions/decider.rs",
    "src/decisions/marker.rs",
    "src/decisions/mod.rs",
    "src/decisions/prompt.rs",
    "src/decisions/questions.rs",
    "src/decisions/read.rs",
    "src/decisions/standing.rs",
    "src/decisions/store.rs",
    "src/discover.rs",
    "src/session/links.rs",
];

/// (koto file, crate file, sha256 of the koto file's regions for it).
const PINNED: [(&str, &str, &str); 14] = [
    (
        "src/decisions/body.rs",
        "session_questions/body.rs",
        "4f8e6116d3f6381c9a7d0f06bb77ee21948d08a8a187e47d851862ba39757406",
    ),
    (
        "src/decisions/chain.rs",
        "session_questions/body.rs",
        "e90ef241023458b13c93691fd8c120ce0156afd1a0c857723e3671038f426261",
    ),
    (
        "src/decisions/chain.rs",
        "session_questions/standing.rs",
        "5b333e7b5210810b5c942cfd40ff8f1e51ef856a514e65ad8a23083d919301e7",
    ),
    (
        "src/decisions/decider.rs",
        "session_questions/body.rs",
        "ab15275c92e65148a91cdcb3c3b53b9fe22ef244fc75487883ce963b8524b8d5",
    ),
    (
        "src/decisions/marker.rs",
        "session_questions/store.rs",
        "7e4b765f641fd55bbd0c7ca1fa6238b673a34fb30537a90d932ae370726cbdb6",
    ),
    (
        "src/decisions/mod.rs",
        "session_questions/body.rs",
        "efa0f18b504c0f84308ae1cac03e1fde575c66154882444b1ddb9cdae18dde7b",
    ),
    (
        "src/decisions/prompt.rs",
        "session_questions/body.rs",
        "ba1c483b8ce2a7dfcdcb32fd81c46396bae68be32114df2b09c39fe937fa849b",
    ),
    (
        "src/decisions/prompt.rs",
        "session_questions/standing.rs",
        "2d2a239e23cb2fea95f0cda52a89af12909b483b3e499ca85e720f94ac418575",
    ),
    (
        "src/decisions/questions.rs",
        "session_questions/rules.rs",
        "f8b5cb6a748c98d9a745eb01f21b9e597ef8e559ab6ccb155cec79fd5d9b1b31",
    ),
    (
        "src/decisions/read.rs",
        "session_questions/store.rs",
        "206cd42dbd24d18e728190fc53e9a612273520bd69d95b03a1a1548d17f22655",
    ),
    (
        "src/decisions/standing.rs",
        "session_questions/standing.rs",
        "0f3ac14476d1e4741113fe42d0eb7686ba0bccae3444484b5360c24651bd186b",
    ),
    (
        "src/decisions/store.rs",
        "session_questions/store.rs",
        "9e8691663fd67362247333aded8917eec9daaffa84b9324958eca7f1ecb46c92",
    ),
    (
        "src/discover.rs",
        "session_questions/body.rs",
        "9f4387cd0847aea7a9f154d713b697152827b3d29afb8a03f665c6f58d0296ec",
    ),
    (
        "src/session/links.rs",
        "session_questions/standing.rs",
        "ad16a95e5790cf6417404f3f346724d21568c64a1a31e128e003d57280468202",
    ),
];

/// The regions of `text`, keyed by the crate file each names, each
/// region's lines between its markers appended in file order.
fn regions(koto_file: &str, text: &str) -> Result<BTreeMap<String, String>, String> {
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    let mut open: Option<(String, usize)> = None;
    for (n, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if let Some(copy) = trimmed.strip_prefix(BEGIN) {
            if let Some((_, at)) = &open {
                return Err(format!(
                    "{koto_file}:{} opens a copied region inside the one opened at line {at}",
                    n + 1
                ));
            }
            open = Some((copy.trim().to_string(), n + 1));
            out.entry(copy.trim().to_string()).or_default();
        } else if trimmed == END {
            if open.take().is_none() {
                return Err(format!(
                    "{koto_file}:{} closes a copied region that was never opened",
                    n + 1
                ));
            }
        } else if let Some((copy, _)) = &open {
            let body = out.get_mut(copy).expect("opened above");
            body.push_str(line);
            body.push('\n');
        }
    }
    if let Some((_, at)) = open {
        return Err(format!(
            "{koto_file}:{at} opens a copied region that is never closed"
        ));
    }
    Ok(out)
}

#[test]
fn the_copied_regions_of_koto_match_the_crate_copy() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let pinned: BTreeMap<(&str, &str), &str> =
        PINNED.iter().map(|(k, c, h)| ((*k, *c), *h)).collect();
    let mut problems: Vec<String> = Vec::new();
    let mut seen: Vec<(String, String)> = Vec::new();
    for koto_file in KOTO_FILES {
        let text = std::fs::read_to_string(root.join(koto_file))
            .unwrap_or_else(|e| panic!("{koto_file} can't be read: {e}"));
        let found = match regions(koto_file, &text) {
            Ok(found) => found,
            Err(e) => {
                problems.push(e);
                continue;
            }
        };
        for (copy, body) in found {
            if !root.join(COPY_DIR).join(&copy).is_file() {
                problems.push(format!(
                    "{koto_file} marks a region copied by {COPY_DIR}{copy}, which doesn't exist"
                ));
            }
            let hash = hex::encode(Sha256::digest(body.as_bytes()));
            match pinned.get(&(koto_file, copy.as_str())) {
                Some(want) if *want == hash => {}
                Some(_) => problems.push(format!(
                    "{koto_file} changed in a region {COPY_DIR}{copy} copies: \
                     update the copy in this PR, then set its hash here to {hash}"
                )),
                None => problems.push(format!(
                    "{koto_file} marks a region copied by {COPY_DIR}{copy} that this \
                     test doesn't pin: update the copy in this PR, then pin it with {hash}"
                )),
            }
            seen.push((koto_file.to_string(), copy));
        }
    }
    for (koto_file, copy) in pinned.keys() {
        if !seen.iter().any(|(k, c)| k == koto_file && c == copy) {
            problems.push(format!(
                "{koto_file} no longer marks a region copied by {COPY_DIR}{copy}: \
                 update the copy in this PR and drop the pin"
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn a_marker_without_its_partner_is_reported() {
    let unclosed = format!("{BEGIN}session_questions/body.rs\nfn a() {{}}\n");
    assert!(regions("x.rs", &unclosed)
        .unwrap_err()
        .contains("never closed"));
    let unopened = format!("fn a() {{}}\n{END}\n");
    assert!(regions("x.rs", &unopened)
        .unwrap_err()
        .contains("never opened"));
    let nested = format!("{BEGIN}a.rs\n{BEGIN}b.rs\n{END}\n{END}\n");
    assert!(regions("x.rs", &nested).unwrap_err().contains("inside"));
}
