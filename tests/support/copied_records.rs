//! Changing the records inside a stored decision copy, for tests that need
//! one this koto refuses.

use serde_json::Value;

/// The copy in `bytes`, a bundle or the envelope around a carried one, with
/// `change` made to each record of `kind` it holds: the copied decision
/// itself and the entries aimed at it. `None` when it holds none.
pub fn changed(bytes: &[u8], kind: &str, change: &dyn Fn(&mut Value)) -> Option<Vec<u8>> {
    changed_parts(bytes, kind, &|part| {
        let mut body: Value = serde_json::from_str(part["body"].as_str().unwrap()).unwrap();
        change(&mut body);
        part["body"] = body.to_string().into();
    })
}

/// [`changed`] for the whole of each record as the copy holds it, with the
/// id it was filed under.
pub fn changed_parts(bytes: &[u8], kind: &str, change: &dyn Fn(&mut Value)) -> Option<Vec<u8>> {
    let mut copy: Value = serde_json::from_slice(bytes).ok()?;
    let bundle = match copy.get("bundle") {
        Some(_) => &mut copy["bundle"],
        None => &mut copy,
    };
    let mut found = in_part(&mut bundle["record"], kind, change);
    for part in bundle["aimed"].as_array_mut()? {
        found |= in_part(part, kind, change);
    }
    found.then(|| serde_json::to_vec(&copy).unwrap())
}

fn in_part(part: &mut Value, kind: &str, change: &dyn Fn(&mut Value)) -> bool {
    let body: Value = serde_json::from_str(part["body"].as_str().unwrap()).unwrap();
    if body["kind"] != kind {
        return false;
    }
    change(part);
    true
}
