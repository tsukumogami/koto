use super::*;
use tempfile::TempDir;

/// A store under a temporary directory, with sessions written the way koto
/// lays them out.
struct Store {
    _tmp: TempDir,
    base: PathBuf,
    workspace: PathBuf,
}

impl Store {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let base = root.join("sessions");
        let workspace = root.join("work");
        fs::create_dir_all(&base).unwrap();
        fs::create_dir_all(&workspace).unwrap();
        Store {
            _tmp: tmp,
            base,
            workspace,
        }
    }

    /// Session `name`, created at `at`, with its `ctx/koto/` directory.
    fn session(&self, name: &str, at: &str) {
        let dir = self.base.join(name);
        fs::create_dir_all(dir.join("ctx").join("koto")).unwrap();
        let header = serde_json::json!({
            "schema_version": 1,
            "workflow": "w",
            "template_hash": "0",
            "created_at": at,
            "session_id": format!("id-{name}"),
            "execution_dir": self.workspace,
        });
        fs::write(dir.join(state_file_name(name)), format!("{header}\n")).unwrap();
    }

    /// `succ` holds a continues relation naming `pred`.
    fn relation(&self, succ: &str, pred: &str) {
        let dir = self
            .base
            .join(succ)
            .join("ctx")
            .join(crate::session::links::continues_prefix());
        fs::create_dir_all(&dir).unwrap();
        let body = serde_json::json!({
            "v": 1,
            "session": pred,
            "session_id": format!("id-{pred}"),
            "at": "2026-01-01T00:00:00Z",
        });
        fs::write(dir.join(pred), body.to_string()).unwrap();
        fs::write(dir.join(format!("{pred}.lock")), b"").unwrap();
    }

    fn prefix(&self) -> String {
        crate::session::local::prefix_for_workspace(&self.workspace).unwrap()
    }

    fn pointer(&self, pred: &str, succ: &str) -> PathBuf {
        self.base
            .join(pred)
            .join("ctx")
            .join("koto")
            .join("continued-by")
            .join(self.prefix())
            .join(succ)
    }

    fn stamp(&self) -> PathBuf {
        self.base.join(CONTINUED_BY_SINCE_NAME)
    }

    fn owed(&self, name: &str) -> bool {
        self.base.join(name).join(OWED_MARK).exists()
    }
}

const CONTINUED_BY_SINCE_NAME: &str = koto_session_reader::chain::CONTINUED_BY_SINCE;

fn json(path: &Path) -> serde_json::Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn a_write_records_the_pointer_and_the_stamp_and_a_rerun_changes_nothing() {
    let store = Store::new();
    store.session("p", "2026-01-01T00:00:00Z");
    store.session("s", "2026-02-01T00:00:00Z");
    store.relation("s", "p");

    record(&store.base, "s", "p");
    let pointer = store.pointer("p", "s");
    assert_eq!(
        json(&pointer),
        serde_json::json!({"v": 1, "holder_session_id": "id-s"})
    );
    assert_eq!(
        json(&store.stamp()),
        serde_json::json!({"v": 1, "at": "2026-02-01T00:00:00Z"})
    );
    assert!(!store.owed("s"));

    let before = fs::read(&pointer).unwrap();
    record(&store.base, "s", "p");
    assert_eq!(fs::read(&pointer).unwrap(), before);
    let area = pointer.parent().unwrap();
    let names: Vec<String> = fs::read_dir(area)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names, ["s"], "no temporary file is left behind");

    // A second successor keeps the stamp it found.
    store.session("t", "2026-03-01T00:00:00Z");
    store.relation("t", "s");
    record(&store.base, "t", "s");
    assert!(store.pointer("s", "t").is_file());
    assert_eq!(json(&store.stamp())["at"], "2026-02-01T00:00:00Z");
}

#[test]
fn a_missing_predecessor_creates_nothing_and_owes_nothing() {
    let store = Store::new();
    store.session("s", "2026-02-01T00:00:00Z");
    store.relation("s", "gone");
    record(&store.base, "s", "gone");
    assert!(!store.base.join("gone").exists());
    assert!(!store.stamp().exists());
    assert!(!store.owed("s"));
}

#[test]
fn a_missing_ctx_is_not_made_again_and_the_pointer_is_owed() {
    let store = Store::new();
    store.session("p", "2026-01-01T00:00:00Z");
    store.session("s", "2026-02-01T00:00:00Z");
    store.relation("s", "p");
    fs::remove_dir_all(store.base.join("p").join("ctx")).unwrap();
    record(&store.base, "s", "p");
    assert!(!store.base.join("p").join("ctx").exists());
    assert!(!store.stamp().exists());
    assert!(store.owed("s"));

    // The predecessor gone from the store clears what was owed.
    fs::remove_dir_all(store.base.join("p")).unwrap();
    ensure(&store.base, "s");
    assert!(!store.owed("s"));
}

#[test]
fn a_failed_write_is_owed_and_the_next_tick_repairs_it() {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: a plain syscall with no arguments.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let store = Store::new();
    store.session("p", "2026-01-01T00:00:00Z");
    store.session("s", "2026-02-01T00:00:00Z");
    store.relation("s", "p");
    let koto = store.base.join("p").join("ctx").join("koto");
    fs::set_permissions(&koto, fs::Permissions::from_mode(0o500)).unwrap();
    record(&store.base, "s", "p");
    fs::set_permissions(&koto, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!store.pointer("p", "s").exists());
    assert!(store.owed("s"));

    ensure(&store.base, "s");
    assert!(store.pointer("p", "s").is_file());
    assert!(!store.owed("s"));
    // Nothing owed: ensure reads nothing more and changes nothing.
    ensure(&store.base, "s");
    assert!(store.pointer("p", "s").is_file());
}

#[test]
fn the_cloud_backends_pointer_is_still_owed_after_a_local_record() {
    let store = Store::new();
    store.session("p", "2026-01-01T00:00:00Z");
    store.session("s", "2026-02-01T00:00:00Z");
    store.relation("s", "p");
    record(&store.base, "s", "p");
    assert!(store.pointer("p", "s").is_file());
    let owed =
        crate::session::continues_bucket::owed_pointer(&store.base.join("s"), &store.prefix(), "s");
    assert!(owed.is_some());
}

#[test]
fn removal_drops_the_pointer_and_a_rename_moves_it() {
    let store = Store::new();
    store.session("p", "2026-01-01T00:00:00Z");
    store.session("s", "2026-02-01T00:00:00Z");
    store.relation("s", "p");
    record(&store.base, "s", "p");

    fs::rename(store.base.join("s"), store.base.join("s_r1")).unwrap();
    after_rename(&store.base, "s", "s_r1");
    assert!(!store.pointer("p", "s").exists());
    assert_eq!(
        json(&store.pointer("p", "s_r1")),
        serde_json::json!({"v": 1, "holder_session_id": "id-s"})
    );

    drop_own(&store.base, "s_r1");
    assert!(!store.pointer("p", "s_r1").exists());
    assert!(store.base.join("s_r1").exists(), "only the pointer goes");
}

#[test]
fn a_symlinked_area_is_never_written_through() {
    let store = Store::new();
    store.session("p", "2026-01-01T00:00:00Z");
    store.session("s", "2026-02-01T00:00:00Z");
    store.relation("s", "p");
    let elsewhere = store.base.parent().unwrap().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    std::os::unix::fs::symlink(
        &elsewhere,
        store
            .base
            .join("p")
            .join("ctx")
            .join("koto")
            .join("continued-by"),
    )
    .unwrap();
    record(&store.base, "s", "p");
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
    assert!(store.owed("s"));
}
