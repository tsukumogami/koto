//! A `koto context add` refused because other writers held the state log past
//! its bounded wait, and what a test does about it.
//!
//! An add waits ten seconds for its turn at the session's manifest and state
//! log, then gives up having written nothing. Whether many concurrent adds all
//! get their turn in that time depends on how busy the machine is, so a test
//! that needs every add runs a refused one again. It does so once every other
//! writer has ended: nothing is left to hold a lock, so the rerun can't be
//! refused however slow the machine is, and one that is refused is a real
//! failure.
//!
//! Only this refusal is run again. One over the session's version record
//! isn't, and fails the test.
//!
//! An add that reported success is never run again either, so a write lost
//! after success is still missing when the test counts. Nor is a refused add
//! that did write something: running it again would cover up a broken promise,
//! so it is handed back for the test to fail on.

use std::process::Output;

/// Whether `out` is a `koto context add` that found the state log busy past
/// its wait and says it wrote nothing.
///
/// koto prints that as JSON on stdout. In a cloud session, another writer's
/// pending push can take its place there (koto#1199): stdout then says
/// `push_owed` and `applied: true`, and the refusal is a line of its own on
/// stderr, after `koto: `. An ordinary full run on a Mac met that answer
/// (<https://github.com/tsukumogami/koto/issues/1197#issuecomment-8016165726>).
/// The same words later in a line, as in a `warning:` about a failed upload,
/// come after a write and aren't a refusal.
pub fn refused(out: &Output) -> bool {
    if out.status.code() != Some(3) {
        return false;
    }
    let Ok(answer) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
        return false;
    };
    if answer["code"] == "push_owed" && answer["applied"] == true {
        return String::from_utf8_lossy(&out.stderr)
            .lines()
            .filter_map(|line| line.strip_prefix("koto: "))
            .any(is_busy_refusal);
    }
    answer["command"] == "context add" && answer["error"].as_str().is_some_and(is_busy_refusal)
}

fn is_busy_refusal(message: &str) -> bool {
    message.starts_with("state log ")
        && message.contains(" is busy: another koto process is writing it ")
        && message.ends_with("; nothing was written, run the command again")
}

/// Runs each refused add among `outs` once more through `rerun` and puts the
/// new result in its place, after `wrote` finds nothing of it. Both get the
/// add's index. Call it only when every writer has ended.
///
/// Returns the refused adds `wrote` found something of. Those are left
/// refused, and the test must fail on them.
#[must_use]
pub fn rerun_refused(
    outs: &mut [Output],
    wrote: impl Fn(usize) -> bool,
    rerun: impl Fn(usize) -> Output,
) -> Vec<usize> {
    let mut broken = Vec::new();
    for (i, out) in outs.iter_mut().enumerate() {
        if !refused(out) {
            continue;
        }
        if wrote(i) {
            broken.push(i);
        } else {
            *out = rerun(i);
        }
    }
    broken
}

/// How many `context_added` events of `key` the state log text `log` holds.
/// It looks at the text, so it also counts on a log with a damaged line.
pub fn times_added(log: &str, key: &str) -> usize {
    let key = format!("\"key\":\"{key}\"");
    log.lines()
        .flat_map(|l| l.split("\"type\":").skip(1))
        .filter(|event| event.starts_with("\"context_added\"") && event.contains(&key))
        .count()
}
