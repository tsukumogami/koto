//! `koto owner trust`: this machine's signing key and the machines whose
//! signed answers it trusts.
//!
//! With no flag the command shows this machine's alias and public key,
//! creating the key first when there is none. `--add <alias> --key <hex>`
//! trusts another machine's key, `--remove <alias>` stops trusting it, and
//! `--list` shows the list with each key's fingerprint. Everything lives
//! under the koto root, in `owner/`, and never leaves the machine: the
//! private key is never printed, logged or written anywhere else, and the
//! list is never read from or written to the bucket.
//!
//! Creating the key, adding and removing need a turn the owner typed: the
//! command run without `--prompt` exits 2 with code `owner_turn_required`
//! and the question to ask (`ask`: header, question, options). Ask it with
//! the question tool, then run the command again with `--prompt <harness
//! session id>/<call id>/<position>`. koto checks the reply against the
//! harness's record the way it checks a person's answer, and makes the
//! change only when the owner picked `Yes`. Each call position allows one
//! change. A refused change leaves the files as they were.
//!
//! Output is JSON on stdout. Exit 2 for a caller problem (with `code`),
//! exit 3 when the koto root or the files under it can't be used.

use clap::Args;
use serde_json::{json, Value};

use crate::decisions::attest::{self, Change, KeyState, TrustEntry};

use super::{exit_with_error_code, EXIT_CALLER_ERROR, EXIT_INFRASTRUCTURE};

/// The command name every error body carries.
const COMMAND: &str = "owner trust";

/// The change needs a turn the owner typed.
pub const OWNER_TURN_REQUIRED: &str = "owner_turn_required";

/// An alias or key that can't be used.
pub const INVALID_TRUST: &str = "invalid_trust";

/// `--remove` names a machine that isn't trusted.
pub const NOT_TRUSTED: &str = "not_trusted";

#[derive(Debug, Args)]
#[command(group = clap::ArgGroup::new("op").multiple(false).args(["add", "remove", "list"]))]
pub struct TrustArgs {
    /// Trust the machine with this alias (with --key)
    #[arg(long, value_name = "ALIAS", requires = "key")]
    pub add: Option<String>,

    /// The public key of the machine --add names, 64 hex digits, as
    /// `koto owner trust` prints it there
    #[arg(long, value_name = "HEX", requires = "add")]
    pub key: Option<String>,

    /// Stop trusting the machine with this alias
    #[arg(long, value_name = "ALIAS")]
    pub remove: Option<String>,

    /// List the trusted and removed machines with their fingerprints
    #[arg(long)]
    pub list: bool,

    /// The owner's reply allowing the change:
    /// <harness session id>/<call id>/<position>
    #[arg(long, value_name = "POINTER")]
    pub prompt: Option<String>,
}

fn fail(code: Option<&str>, message: &str, exit: i32) -> ! {
    let mut body = json!({"command": COMMAND, "error": message});
    if let Some(c) = code {
        body["code"] = json!(c);
    }
    exit_with_error_code(body, exit)
}

fn entry_json(e: &TrustEntry) -> Value {
    let fingerprint = attest::parse_public(&e.public_key)
        .map(|k| attest::fingerprint(&k))
        .unwrap_or_default();
    json!({
        "alias": e.alias,
        "public_key": e.public_key,
        "fingerprint": fingerprint,
        "at": e.at,
    })
}

fn own_json(machine: &str, key: &ed25519_dalek::VerifyingKey) -> Value {
    json!({
        "machine": machine,
        "public_key": attest::public_hex(key),
        "fingerprint": attest::fingerprint(key),
    })
}

/// Check the owner's turn for `change`, or exit: 2 with the question to ask.
fn turn(
    home: &std::path::Path,
    machine: &str,
    change: &Change,
    prompt: Option<&str>,
) -> crate::decisions::prompt::UseMarker {
    attest::owner_turn(home, machine, change, prompt).unwrap_or_else(|refusal| {
        exit_with_error_code(
            json!({
                "command": COMMAND,
                "code": OWNER_TURN_REQUIRED,
                "error": refusal.message(),
                "ask": change.ask_json(machine),
            }),
            EXIT_CALLER_ERROR,
        )
    })
}

pub fn handle(args: TrustArgs) -> anyhow::Result<()> {
    let Some(home) = crate::koto_home::koto_home() else {
        fail(None, "the koto root can't be resolved", EXIT_INFRASTRUCTURE)
    };
    let machine = crate::session::version::machine_name();
    let mut trust =
        attest::load_trust(&home).unwrap_or_else(|e| fail(None, &e, EXIT_INFRASTRUCTURE));
    let own = match attest::load_key(&home) {
        KeyState::Ready(k) => Some(k.verifying_key()),
        KeyState::Missing => None,
        KeyState::Unusable(why) => fail(None, why, EXIT_INFRASTRUCTURE),
    };
    let now = crate::engine::types::now_iso8601();
    let out = if args.list {
        json!({
            "v": 1,
            "machine": machine,
            "own": own.as_ref().map(|k| own_json(&machine, k)),
            "trusted": trust.trusted.iter().map(entry_json).collect::<Vec<_>>(),
            "removed": trust.removed.iter().map(entry_json).collect::<Vec<_>>(),
        })
    } else if let Some(alias) = args.add {
        if let Err(e) = koto_session_reader::session::version::validate_machine_name(&alias) {
            fail(
                Some(INVALID_TRUST),
                &format!("--add: {e}"),
                EXIT_CALLER_ERROR,
            );
        }
        if alias == machine {
            fail(
                Some(INVALID_TRUST),
                "--add names this machine, whose own key is always trusted",
                EXIT_CALLER_ERROR,
            );
        }
        let key =
            attest::parse_public(args.key.as_deref().unwrap_or_default()).unwrap_or_else(|e| {
                fail(
                    Some(INVALID_TRUST),
                    &format!("--key: {e}"),
                    EXIT_CALLER_ERROR,
                )
            });
        let hex = attest::public_hex(&key);
        let already = trust
            .trusted
            .iter()
            .any(|e| e.alias == alias && e.public_key == hex);
        if !already {
            let marker = turn(
                &home,
                &machine,
                &Change::Add {
                    alias: alias.clone(),
                    key,
                },
                args.prompt.as_deref(),
            );
            trust.trusted.retain(|e| e.alias != alias);
            trust.removed.retain(|e| e.public_key != hex);
            trust.trusted.push(TrustEntry {
                alias: alias.clone(),
                public_key: hex,
                at: now,
            });
            trust.v = 1;
            attest::save_trust(&home, &trust).unwrap_or_else(|e| {
                fail(
                    None,
                    &format!("the trust list can't be written: {e}"),
                    EXIT_INFRASTRUCTURE,
                )
            });
            marker.keep();
        }
        json!({
            "v": 1,
            "machine": machine,
            "added": alias,
            "changed": !already,
            "trusted": trust.trusted.iter().map(entry_json).collect::<Vec<_>>(),
        })
    } else if let Some(alias) = args.remove {
        let Some(found) = trust.trusted.iter().find(|e| e.alias == alias).cloned() else {
            fail(
                Some(NOT_TRUSTED),
                &format!("no machine named '{alias}' is on this machine's trust list"),
                EXIT_CALLER_ERROR,
            )
        };
        let key = attest::parse_public(&found.public_key).unwrap_or_else(|e| {
            fail(
                None,
                &format!("the trust list's key for '{alias}' can't be read: {e}"),
                EXIT_INFRASTRUCTURE,
            )
        });
        let marker = turn(
            &home,
            &machine,
            &Change::Remove {
                alias: alias.clone(),
                key,
            },
            args.prompt.as_deref(),
        );
        trust.trusted.retain(|e| e.alias != alias);
        trust.removed.retain(|e| e.public_key != found.public_key);
        trust.removed.push(TrustEntry { at: now, ..found });
        trust.v = 1;
        attest::save_trust(&home, &trust).unwrap_or_else(|e| {
            fail(
                None,
                &format!("the trust list can't be written: {e}"),
                EXIT_INFRASTRUCTURE,
            )
        });
        marker.keep();
        json!({
            "v": 1,
            "machine": machine,
            "removed": alias,
            "trusted": trust.trusted.iter().map(entry_json).collect::<Vec<_>>(),
        })
    } else {
        let (key, created) = match own {
            Some(k) => (k, false),
            None => {
                let marker = turn(&home, &machine, &Change::Create, args.prompt.as_deref());
                let k = attest::create_key(&home).unwrap_or_else(|e| {
                    fail(
                        None,
                        &format!("the signing key can't be created: {e}"),
                        EXIT_INFRASTRUCTURE,
                    )
                });
                marker.keep();
                (k.verifying_key(), true)
            }
        };
        let mut v = own_json(&machine, &key);
        v["v"] = json!(1);
        v["created"] = json!(created);
        v
    };
    println!("{}", serde_json::to_string(&out)?);
    Ok(())
}
