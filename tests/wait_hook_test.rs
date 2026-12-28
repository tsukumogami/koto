//! A declared wait on an open question, from the plugin's hook to the read a
//! program makes of it: `plugins/koto-skills/hooks/pre-tool-use-wait.sh` gets
//! each tool call's payload through a socket, as Claude Code sends it, and
//! runs this build of koto.
//!
//! The hook's own cases, on a matrix of payloads, are in
//! `plugins/koto-skills/hooks/test/pre-tool-use-agent.test.sh`, and what a
//! wait's end does to a question's `blocking` is in `wait_cli_test.rs`. This
//! file joins the two.

#![cfg(unix)]

#[path = "support/koto_command.rs"]
mod koto_command;
#[path = "support/wait_store.rs"]
mod wait_store;

use std::io::Write as _;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{json, Value};
use wait_store::Store;

const HOOK: &str = "plugins/koto-skills/hooks/pre-tool-use-wait.sh";

/// The payload of one tool call of harness session `h1`.
fn call(tool: &str, input: Value) -> Value {
    json!({
        "session_id": "h1",
        "cwd": "/tmp",
        "hook_event_name": "PreToolUse",
        "tool_name": tool,
        "tool_input": input,
        "tool_use_id": "toolu_1",
    })
}

/// Run the hook on `payload`, sent through a socket. It has to exit 0 and
/// print nothing.
fn hook(store: &Store, payload: &Value) {
    let bin = koto_command::koto_bin();
    let path = std::env::join_paths(std::iter::once(bin.parent().unwrap().to_path_buf()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .unwrap();
    let (mut ours, theirs) = UnixStream::pair().unwrap();
    let mut cmd = Command::new("bash");
    koto_command::scrub(&mut cmd);
    store.setup(&mut cmd);
    let child = cmd
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join(HOOK))
        .env("PATH", path)
        .stdin(Stdio::from(OwnedFd::from(theirs)))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // `cmd` keeps its copy of the other end, and the hook reads to the end
    // of this one.
    ours.write_all(payload.to_string().as_bytes()).unwrap();
    drop(ours);
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success() && out.stdout.is_empty(),
        "the hook on {payload}: {:?}, stdout {}, stderr {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// What a program that knows only the harness session reads.
fn show(store: &Store) -> Value {
    store.run(&["wait", "show", "--harness-session", "h1", "--format", "v1"])
}

/// The question is listed as open and blocking, and nothing else is.
fn assert_blocks(read: &Value, identity: &str, after: &str) {
    let needs = read["needs"].as_array().unwrap();
    assert_eq!(needs.len(), 1, "after {after}: {read}");
    assert_eq!(needs[0]["identity"], identity, "after {after}: {read}");
    assert_eq!(needs[0]["blocking"], true, "after {after}: {read}");
}

/// A session waits on a question it raised, and other calls come in: one of a
/// subagent and one of its own. Neither answers the question, so a reader
/// must still find it blocking. The subagent's call also leaves the wait.
#[test]
fn a_question_the_session_waits_on_stays_blocking_across_the_calls_the_hook_sees() {
    let store = Store::new();
    store.init("wf");
    store.open_anchor("h1");
    let identity = store.raise_typed("wf");
    let items = json!([{"kind": "need", "needs": [identity]}]);

    // The hook sees the declaring call first, as it does every call.
    hook(
        &store,
        &call(
            "Bash",
            json!({"command": "koto wait set wf --items @items.json"}),
        ),
    );
    let set = store.set("wf", &items, Some("anchor-h1"));
    assert_eq!(set["wait"]["activity_hook"], "seen", "{set}");
    assert_blocks(&show(&store), &identity, "the declaration");

    let read = json!({"file_path": "/tmp/x"});
    let mut subagents = call("Read", read.clone());
    subagents["agent_id"] = json!("a51");
    subagents["agent_type"] = json!("Explore");
    hook(&store, &subagents);
    let r = show(&store);
    assert_blocks(&r, &identity, "a subagent's call");
    assert_eq!(r["wait"]["ended_reason"], Value::Null, "{r}");

    hook(&store, &call("Read", read));
    let r = show(&store);
    assert_blocks(&r, &identity, "the session's own call");
    assert_eq!(r["wait"]["ended_reason"], "activity", "{r}");
}
