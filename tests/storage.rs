//! Contract tests for M-SCHEDULE storage (C-SCHEDULE-RINGS / T-003).
//!
//! Every test owns an isolated directory under the system temp directory and
//! never reads or writes the real LocalAppData state. The tests exercise the
//! save/load boundary only: round trips (including the empty list), restart,
//! corruption and recovery warnings, read errors, and write failures that keep
//! the previous working copy intact.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{json, Value};
use w_clock::schedule::{Schedule, ScheduleList, DEEPSEEK_SCHEDULE_JSON};
use w_clock::storage::{
    default_storage_dir, LoadOutcome, LoadSource, Storage, StorageError, BACKUP_FILE_NAME,
    STATE_FILE_NAME, STORAGE_DIR_NAME, WEEK_ARC_FILE_NAME,
};

/// A unique directory for one test; removed even when the test fails.
struct Sandbox {
    root: PathBuf,
    storage: Storage,
}

impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "w-clock-storage-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create the sandbox root");
        let storage = Storage::in_dir(root.join("w-clock"));
        Self { root, storage }
    }

    /// Simulate a restart: a fresh Storage value over the same directory.
    fn restart(&self) -> Storage {
        Storage::in_dir(self.storage.dir().to_path_buf())
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// A valid schedule whose identity and seeded view fields are controllable.
fn schedule(name: &str, color: &str, enabled: bool, countdown: bool) -> Schedule {
    let mut value: Value =
        serde_json::from_str(DEEPSEEK_SCHEDULE_JSON).expect("embedded export is JSON");
    value["name"] = json!(name);
    value["color"] = json!(color);
    value["enabled"] = json!(enabled);
    value["countdown"] = json!(countdown);
    let bytes = serde_json::to_vec(&value).expect("fixture serializes");
    Schedule::from_json(&bytes).expect("fixture schedule validates")
}

/// A list with order, hidden state, edited colors, thicknesses and a countdown
/// that no longer points at the ring that seeded it.
fn rich_list() -> ScheduleList {
    let mut list = ScheduleList::new();
    list.add(schedule("Alpha", "#112233", true, false)).unwrap();
    list.add(schedule("Beta", "#445566", true, true)).unwrap();
    list.add(schedule("Gamma", "#778899", true, false)).unwrap();
    assert_eq!(list.countdown, Some(1), "Beta seeded the countdown");
    assert!(list.move_up(2), "Gamma moves to the middle");
    assert_eq!(list.countdown, Some(2), "the countdown follows Beta");
    assert!(list.set_visible(0, false), "Alpha is hidden");
    list.set_countdown(Some(1)).unwrap();
    list.set_color(0, "#0a0b0c").unwrap();
    list.set_color(1, "#a1b2c3").unwrap();
    list.set_thickness(0, 8).unwrap();
    list.set_thickness(1, 1).unwrap();
    list.set_thickness(2, 5).unwrap();
    list.validate().expect("the rich fixture is valid");
    assert_eq!(
        list.rings
            .iter()
            .map(|ring| ring.schedule.name.as_str())
            .collect::<Vec<_>>(),
        ["Alpha", "Gamma", "Beta"]
    );
    list
}

fn stored_list(bytes: &[u8]) -> ScheduleList {
    serde_json::from_slice(bytes).expect("stored bytes are a valid ScheduleList")
}

/// Names of temporary entries left in the storage directory (any instance).
fn temp_entries(storage: &Storage) -> Vec<String> {
    let Ok(entries) = fs::read_dir(storage.dir()) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    names.sort();
    names
}

// ---- first run, the empty list and a full round trip -----------------------

#[test]
fn first_run_returns_the_starter_and_creates_nothing() {
    let sandbox = Sandbox::new();
    assert!(!sandbox.storage.dir().exists());

    let outcome: LoadOutcome = sandbox.storage.load().expect("a first run is not an error");
    assert_eq!(outcome.source, LoadSource::FirstRun);
    assert!(outcome.is_first_run());
    assert!(outcome.warning.is_none());
    assert_eq!(outcome.list, ScheduleList::starter());
    assert_eq!(outcome.list.countdown, Some(0));

    // load is read-only: the directory and its files do not exist yet.
    assert!(!sandbox.storage.dir().exists());
    assert!(!sandbox.storage.state_path().exists());
    assert!(!sandbox.storage.backup_path().exists());
    assert!(temp_entries(&sandbox.storage).is_empty());
}

#[test]
fn an_empty_list_round_trips_and_is_not_replaced_by_the_starter() {
    let sandbox = Sandbox::new();
    sandbox.storage.save(&ScheduleList::new()).unwrap();

    let restarted = sandbox.restart().load().unwrap();
    assert_eq!(restarted.source, LoadSource::Primary);
    assert!(restarted.warning.is_none());
    assert!(restarted.list.is_empty());
    assert_eq!(restarted.list.countdown, None);
    assert_ne!(restarted.list, ScheduleList::starter());

    let stored: Value =
        serde_json::from_slice(&fs::read(sandbox.storage.state_path()).unwrap()).unwrap();
    assert_eq!(stored["rings"], json!([]));
    assert_eq!(stored["countdown"], Value::Null);
    assert!(temp_entries(&sandbox.storage).is_empty());

    // A second restart still reads the persisted empty list, not the starter.
    let again = sandbox.restart().load().unwrap();
    assert_eq!(again.source, LoadSource::Primary);
    assert!(again.list.is_empty());
}

#[test]
fn rich_list_round_trips_through_a_restart() {
    let sandbox = Sandbox::new();
    let list = rich_list();
    sandbox.storage.save(&list).unwrap();
    assert!(temp_entries(&sandbox.storage).is_empty());

    let restarted = sandbox.restart().load().unwrap();
    assert_eq!(restarted.source, LoadSource::Primary);
    assert!(restarted.warning.is_none());
    assert_eq!(restarted.list, list);

    let loaded = &restarted.list;
    assert_eq!(loaded.rings.len(), 3);
    assert_eq!(loaded.countdown, Some(1));
    assert!(!loaded.rings[0].visible, "hidden rings stay hidden");
    assert_eq!(loaded.rings[0].thickness, 8);
    assert_eq!(loaded.rings[1].color, "#a1b2c3");
    assert_eq!(loaded.rings[1].thickness, 1);
    assert_eq!(loaded.rings[2].thickness, 5);
    assert_eq!(loaded.rings[1].schedule.name, "Gamma");
    assert_eq!(loaded.countdown_ring().unwrap().schedule.name, "Gamma");
}

#[test]
fn a_later_save_replaces_the_primary_and_keeps_the_previous_copy_as_backup() {
    let sandbox = Sandbox::new();
    let first = rich_list();
    sandbox.storage.save(&first).unwrap();
    assert_eq!(
        fs::read(sandbox.storage.state_path()).unwrap(),
        fs::read(sandbox.storage.backup_path()).unwrap(),
        "the first save seeds the reserve with the only working copy"
    );
    assert_eq!(stored_list(&fs::read(sandbox.storage.backup_path()).unwrap()), first);

    let mut second = first.clone();
    second.set_thickness(1, 6).unwrap();
    second.set_color(2, "#010203").unwrap();
    sandbox.storage.save(&second).unwrap();

    let primary = sandbox.restart().load().unwrap();
    assert_eq!(primary.source, LoadSource::Primary);
    assert_eq!(primary.list, second);
    let backup = stored_list(&fs::read(sandbox.storage.backup_path()).unwrap());
    assert_eq!(backup, first, "the reserve is the previous working copy");
    assert_ne!(backup, second);
    assert!(temp_entries(&sandbox.storage).is_empty());
}

// ---- damage, missing files and warnings ------------------------------------

#[test]
fn a_damaged_primary_falls_back_to_the_backup_with_a_warning() {
    let sandbox = Sandbox::new();
    let first = rich_list();
    sandbox.storage.save(&first).unwrap();
    let mut second = first.clone();
    second.set_thickness(2, 2).unwrap();
    sandbox.storage.save(&second).unwrap();
    assert_eq!(stored_list(&fs::read(sandbox.storage.backup_path()).unwrap()), first);

    let damaged = b"{ this is not a schedule list".to_vec();
    fs::write(sandbox.storage.state_path(), &damaged).unwrap();
    let backup_bytes = fs::read(sandbox.storage.backup_path()).unwrap();

    let outcome = sandbox.restart().load().unwrap();
    assert_eq!(outcome.source, LoadSource::Backup);
    assert!(outcome.is_recovered());
    assert!(!outcome.is_first_run());
    assert_eq!(outcome.list, first, "the last working copy is loaded");
    let warning = outcome.warning.expect("a recovery must carry a warning");
    assert!(warning.message.contains("could not be used"), "{}", warning.message);
    assert!(warning.message.contains(STATE_FILE_NAME), "{}", warning.message);
    assert!(warning.message.contains(BACKUP_FILE_NAME), "{}", warning.message);
    assert_eq!(warning.to_string(), warning.message);

    // load is read-only: it does not replace the damaged file or the backup.
    assert_eq!(fs::read(sandbox.storage.state_path()).unwrap(), damaged);
    assert_eq!(fs::read(sandbox.storage.backup_path()).unwrap(), backup_bytes);
    assert!(temp_entries(&sandbox.storage).is_empty());
}

#[test]
fn a_semantically_invalid_primary_falls_back_to_the_backup_with_a_warning() {
    let sandbox = Sandbox::new();
    let only = rich_list();
    sandbox.storage.save(&only).unwrap();
    let backup_bytes = fs::read(sandbox.storage.backup_path()).unwrap();

    // Valid JSON whose list violates the countdown invariant.
    let invalid = b"{\"rings\": [], \"countdown\": 0}".to_vec();
    fs::write(sandbox.storage.state_path(), &invalid).unwrap();

    let outcome = sandbox.restart().load().unwrap();
    assert_eq!(outcome.source, LoadSource::Backup);
    assert_eq!(outcome.list, only);
    let warning = outcome.warning.expect("semantic damage must warn too");
    assert!(warning.message.contains("could not be used"), "{}", warning.message);
    assert!(warning.message.contains("out of range"), "{}", warning.message);
    assert_eq!(fs::read(sandbox.storage.state_path()).unwrap(), invalid);
    assert_eq!(fs::read(sandbox.storage.backup_path()).unwrap(), backup_bytes);
}

#[test]
fn a_missing_primary_is_recovered_from_the_backup_with_a_warning() {
    let sandbox = Sandbox::new();
    let list = rich_list();
    sandbox.storage.save(&list).unwrap();
    let backup_bytes = fs::read(sandbox.storage.backup_path()).unwrap();
    fs::remove_file(sandbox.storage.state_path()).unwrap();

    let outcome = sandbox.restart().load().unwrap();
    assert_eq!(outcome.source, LoadSource::Backup);
    assert_eq!(outcome.list, list);
    let warning = outcome.warning.expect("a missing primary must warn");
    assert!(warning.message.contains("is missing"), "{}", warning.message);
    assert!(warning.message.contains(BACKUP_FILE_NAME), "{}", warning.message);

    assert!(!sandbox.storage.state_path().exists(), "load must not recreate the primary");
    assert_eq!(fs::read(sandbox.storage.backup_path()).unwrap(), backup_bytes);
}

#[test]
fn damage_without_a_valid_backup_is_an_explained_error_not_a_first_run() {
    let sandbox = Sandbox::new();
    fs::create_dir_all(sandbox.storage.dir()).unwrap();
    let damaged = b"not json at all".to_vec();
    fs::write(sandbox.storage.state_path(), &damaged).unwrap();

    let error = sandbox.storage.load().expect_err("damage must not be a first run");
    match &error {
        StorageError::Unreadable {
            state_path,
            state_problem,
            backup_path,
            backup_problem,
        } => {
            assert_eq!(state_path, &sandbox.storage.state_path());
            assert!(state_problem.contains("not a valid saved schedule list"), "{state_problem}");
            assert_eq!(backup_path, &sandbox.storage.backup_path());
            assert!(backup_problem.contains("does not exist"), "{backup_problem}");
        }
        other => panic!("expected StorageError::Unreadable, got {other:?}"),
    }
    let text = error.to_string();
    assert!(text.contains(STATE_FILE_NAME), "{text}");
    assert!(text.contains(BACKUP_FILE_NAME), "{text}");
    assert_eq!(fs::read(sandbox.storage.state_path()).unwrap(), damaged);
    assert!(!sandbox.storage.backup_path().exists());

    // A damaged backup is reported with its own problem, not hidden.
    fs::write(sandbox.storage.backup_path(), b"{}").unwrap();
    let error = sandbox.storage.load().expect_err("both files are unusable");
    match &error {
        StorageError::Unreadable { backup_problem, .. } => {
            assert!(backup_problem.contains("not a valid saved schedule list"), "{backup_problem}")
        }
        other => panic!("expected StorageError::Unreadable, got {other:?}"),
    }
    assert_eq!(fs::read(sandbox.storage.state_path()).unwrap(), damaged);
    assert_eq!(fs::read(sandbox.storage.backup_path()).unwrap(), b"{}");
}

#[test]
fn a_read_error_is_explained_and_is_not_a_first_run() {
    let sandbox = Sandbox::new();
    fs::create_dir_all(sandbox.storage.dir()).unwrap();
    // A directory where the primary file should be makes fs::read fail.
    fs::create_dir(sandbox.storage.state_path()).unwrap();

    let error = sandbox.storage.load().expect_err("a read error must not be a first run");
    match &error {
        StorageError::Unreadable {
            state_problem,
            backup_problem,
            ..
        } => {
            assert!(state_problem.starts_with("cannot read the file"), "{state_problem}");
            assert!(backup_problem.contains("does not exist"), "{backup_problem}");
        }
        other => panic!("expected StorageError::Unreadable, got {other:?}"),
    }
    assert!(fs::metadata(sandbox.storage.state_path()).unwrap().is_dir());

    // The same empty directory without that entry is a clean first run.
    fs::remove_dir(sandbox.storage.state_path()).unwrap();
    let outcome = sandbox.restart().load().unwrap();
    assert_eq!(outcome.source, LoadSource::FirstRun);
    assert_eq!(outcome.list, ScheduleList::starter());
}

#[test]
fn a_read_error_of_the_primary_falls_back_to_the_backup() {
    let sandbox = Sandbox::new();
    let list = rich_list();
    sandbox.storage.save(&list).unwrap();
    fs::remove_file(sandbox.storage.state_path()).unwrap();
    fs::create_dir(sandbox.storage.state_path()).unwrap();

    let outcome = sandbox.restart().load().unwrap();
    assert_eq!(outcome.source, LoadSource::Backup);
    assert_eq!(outcome.list, list);
    let warning = outcome.warning.expect("a read error must warn");
    assert!(warning.message.contains("cannot read the file"), "{}", warning.message);
}

#[test]
fn a_storage_directory_that_is_a_file_is_an_error_not_a_first_run() {
    let sandbox = Sandbox::new();
    fs::write(sandbox.storage.dir(), b"I am not a directory").unwrap();

    let error = sandbox.storage.load().expect_err("a file at the directory path is an error");
    match &error {
        StorageError::Io { action, path, .. } => {
            assert_eq!(*action, "read the storage directory");
            assert_eq!(path, sandbox.storage.dir());
        }
        other => panic!("expected StorageError::Io, got {other:?}"),
    }
    assert_eq!(fs::read(sandbox.storage.dir()).unwrap(), b"I am not a directory");
}

// ---- failed saves keep the previous working copy ---------------------------

#[test]
fn a_failed_write_leaves_the_previous_working_copy_intact() {
    let sandbox = Sandbox::new();
    let first = rich_list();
    sandbox.storage.save(&first).unwrap();
    let state_before = fs::read(sandbox.storage.state_path()).unwrap();
    let backup_before = fs::read(sandbox.storage.backup_path()).unwrap();

    // Block the next temporary-file candidate with a directory owned by
    // "someone else": opening it with create_new fails before anything is
    // replaced, and the failed open must not delete the blocking entry.
    let blocked = sandbox.storage.temp_path();
    fs::create_dir(&blocked).unwrap();
    let mut second = first.clone();
    second.set_color(1, "#ff0000").unwrap();
    let error = sandbox.storage.save(&second).expect_err("the temp path is blocked");
    match &error {
        StorageError::Io { action, path, .. } => {
            assert_eq!(*action, "create the temporary state file");
            assert_eq!(path, &blocked);
        }
        other => panic!("expected StorageError::Io, got {other:?}"),
    }
    assert!(error.to_string().contains("cannot create the temporary state file"));
    assert!(blocked.is_dir(), "a failed open must not delete an entry it did not create");

    assert_eq!(fs::read(sandbox.storage.state_path()).unwrap(), state_before);
    assert_eq!(fs::read(sandbox.storage.backup_path()).unwrap(), backup_before);
    let reloaded = sandbox.restart().load().unwrap();
    assert_eq!(reloaded.source, LoadSource::Primary);
    assert!(reloaded.warning.is_none());
    assert_eq!(reloaded.list, first, "the previous working copy is untouched");

    // The obstruction goes away: the next save succeeds cleanly.
    fs::remove_dir(&blocked).unwrap();
    sandbox.storage.save(&second).unwrap();
    assert_eq!(sandbox.restart().load().unwrap().list, second);
    assert!(temp_entries(&sandbox.storage).is_empty());
}

#[test]
fn another_instances_temporary_file_is_neither_overwritten_nor_removed() {
    let sandbox = Sandbox::new();
    let list = rich_list();
    fs::create_dir_all(sandbox.storage.dir()).unwrap();
    // The next candidate name is already occupied by another instance.
    let foreign = sandbox.storage.temp_path();
    let foreign_bytes = b"the other instance is still writing this".to_vec();
    fs::write(&foreign, &foreign_bytes).unwrap();

    sandbox.storage.save(&list).unwrap();

    assert_eq!(
        fs::read(&foreign).unwrap(),
        foreign_bytes,
        "create_new must skip a foreign temporary file, never truncate it"
    );
    assert_eq!(sandbox.restart().load().unwrap().list, list);
    let after = temp_entries(&sandbox.storage);
    assert_eq!(after.len(), 1, "only the foreign temp file is left: {after:?}");
    assert_eq!(after[0], foreign.file_name().unwrap().to_string_lossy());
    fs::remove_file(&foreign).unwrap();
    assert!(temp_entries(&sandbox.storage).is_empty(), "our own temp file was consumed");

    // A second Storage over the same directory saves normally afterwards.
    let other = Storage::in_dir(sandbox.storage.dir().to_path_buf());
    let mut other_list = list.clone();
    other_list.set_thickness(1, 7).unwrap();
    other.save(&other_list).unwrap();
    assert_eq!(sandbox.restart().load().unwrap().list, other_list);
    assert!(temp_entries(&sandbox.storage).is_empty());
}

#[test]
fn a_blocked_backup_after_commit_is_a_warning_and_the_primary_is_saved() {
    let sandbox = Sandbox::new();
    let list = rich_list();
    // A directory where the backup should be: the first save can commit the
    // primary, but the reserve cannot be written.
    fs::create_dir_all(sandbox.storage.dir()).unwrap();
    fs::create_dir(sandbox.storage.backup_path()).unwrap();

    let warning = sandbox
        .storage
        .save_with_warning(&list)
        .expect("the primary commits: a backup problem must not be Err")
        .expect("the unwritten backup must be reported");
    assert!(warning.message.contains("could not be updated"), "{}", warning.message);
    assert!(warning.message.contains(BACKUP_FILE_NAME), "{}", warning.message);
    assert!(warning.message.contains("os error"), "the real OS error must be surfaced: {}", warning.message);
    assert!(warning.message.contains("The saved list is intact"), "{}", warning.message);
    assert!(sandbox.storage.backup_path().is_dir(), "the blocking entry is left alone");

    // The primary really is committed, so it loads without any load warning.
    let outcome = sandbox.restart().load().unwrap();
    assert_eq!(outcome.source, LoadSource::Primary);
    assert!(outcome.warning.is_none());
    assert_eq!(outcome.list, list);
    assert_eq!(
        stored_list(&fs::read(sandbox.storage.state_path()).unwrap()),
        list
    );
    assert!(temp_entries(&sandbox.storage).is_empty(), "the failed backup temp was cleaned up");

    // A later save still works while the backup destination stays blocked: it
    // reports a warning again and never turns the committed save into Err.
    let mut second = list.clone();
    second.set_thickness(2, 3).unwrap();
    let again = sandbox.storage.save_with_warning(&second).unwrap();
    assert!(again.is_some(), "the backup is still blocked and still reported");
    assert_eq!(sandbox.restart().load().unwrap().list, second);

    // The compatibility wrapper also keeps Ok for the committed primary.
    let compat = Sandbox::new();
    fs::create_dir_all(compat.storage.dir()).unwrap();
    fs::create_dir(compat.storage.backup_path()).unwrap();
    compat
        .storage
        .save(&list)
        .expect("save() maps the backup warning to Ok after the commit");
    assert_eq!(compat.restart().load().unwrap().list, list);

    // Once the destination is free again the next save refreshes the reserve.
    fs::remove_dir(sandbox.storage.backup_path()).unwrap();
    let mut third = second.clone();
    third.set_thickness(2, 4).unwrap();
    assert!(sandbox.storage.save_with_warning(&third).unwrap().is_none());
    assert_eq!(stored_list(&fs::read(sandbox.storage.backup_path()).unwrap()), second);
    assert_eq!(sandbox.restart().load().unwrap().list, third);
}

#[cfg(windows)]
#[test]
fn a_failed_replace_leaves_the_previous_working_copy_intact() {
    use std::os::windows::fs::OpenOptionsExt;

    let sandbox = Sandbox::new();
    let first = rich_list();
    sandbox.storage.save(&first).unwrap();
    let state_before = fs::read(sandbox.storage.state_path()).unwrap();
    let backup_before = fs::read(sandbox.storage.backup_path()).unwrap();

    let mut second = first.clone();
    second.set_thickness(0, 3).unwrap();

    // No sharing: the primary cannot be replaced while this handle is open.
    let locked = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(sandbox.storage.state_path())
        .unwrap();
    let error = sandbox.storage.save(&second).expect_err("the locked primary blocks the replace");
    drop(locked);
    match &error {
        StorageError::Io { action, .. } => assert_eq!(*action, "replace the saved schedule list"),
        other => panic!("expected StorageError::Io, got {other:?}"),
    }

    assert_eq!(fs::read(sandbox.storage.state_path()).unwrap(), state_before);
    assert_eq!(fs::read(sandbox.storage.backup_path()).unwrap(), backup_before);
    assert!(temp_entries(&sandbox.storage).is_empty(), "a failed commit leaves no temp file");
    assert_eq!(sandbox.restart().load().unwrap().list, first);

    sandbox.storage.save(&second).unwrap();
    assert_eq!(sandbox.restart().load().unwrap().list, second);
}

#[test]
fn an_invalid_list_is_refused_without_touching_the_saved_state() {
    let sandbox = Sandbox::new();
    let good = rich_list();
    sandbox.storage.save(&good).unwrap();
    let state_before = fs::read(sandbox.storage.state_path()).unwrap();
    let backup_before = fs::read(sandbox.storage.backup_path()).unwrap();

    let mut invalid = good.clone();
    invalid.countdown = Some(99);
    let error = sandbox.storage.save(&invalid).expect_err("an invalid countdown is refused");
    match &error {
        StorageError::InvalidList(problem) => {
            assert!(problem.to_string().contains("countdown"), "{problem}");
        }
        other => panic!("expected StorageError::InvalidList, got {other:?}"),
    }
    assert_eq!(fs::read(sandbox.storage.state_path()).unwrap(), state_before);
    assert_eq!(fs::read(sandbox.storage.backup_path()).unwrap(), backup_before);
    assert!(temp_entries(&sandbox.storage).is_empty());
    assert_eq!(sandbox.restart().load().unwrap().list, good);

    // An invalid list before any save creates nothing at all.
    let fresh = Sandbox::new();
    let mut invalid = rich_list();
    invalid.rings[0].thickness = 0;
    assert!(matches!(
        fresh.storage.save(&invalid),
        Err(StorageError::InvalidList(_))
    ));
    assert!(!fresh.storage.dir().exists(), "validation happens before any write");
}

#[test]
fn saving_after_recovery_does_not_overwrite_the_good_backup_with_the_damaged_primary() {
    let sandbox = Sandbox::new();
    let first = rich_list();
    sandbox.storage.save(&first).unwrap();
    let mut second = first.clone();
    second.set_thickness(2, 2).unwrap();
    sandbox.storage.save(&second).unwrap();
    let good_backup = fs::read(sandbox.storage.backup_path()).unwrap();
    assert_eq!(stored_list(&good_backup), first);

    let damaged = b"{\"rings\": [], \"countdown\": \"oops\"}".to_vec();
    fs::write(sandbox.storage.state_path(), &damaged).unwrap();
    let recovered = sandbox.restart().load().unwrap();
    assert_eq!(recovered.source, LoadSource::Backup);
    assert_eq!(recovered.list, first);

    // Saving after the recovery must replace the damaged primary without
    // feeding those damaged bytes to the reserve.
    let mut third = first.clone();
    third.set_color(1, "#00ff00").unwrap();
    sandbox.storage.save(&third).unwrap();
    assert_eq!(sandbox.restart().load().unwrap().list, third);
    assert!(sandbox.restart().load().unwrap().warning.is_none());
    assert_eq!(
        fs::read(sandbox.storage.backup_path()).unwrap(),
        good_backup,
        "the working reserve is left untouched by a recovery save"
    );
    assert_ne!(fs::read(sandbox.storage.backup_path()).unwrap(), damaged);

    // Only a later save over a valid primary advances the reserve to the
    // state that was working immediately before it.
    let mut fourth = third.clone();
    fourth.set_thickness(1, 4).unwrap();
    sandbox.storage.save(&fourth).unwrap();
    assert_eq!(stored_list(&fs::read(sandbox.storage.backup_path()).unwrap()), third);
    assert_eq!(sandbox.restart().load().unwrap().list, fourth);
}

// ---- compare-and-save under the interprocess lock --------------------------

#[test]
fn save_if_unchanged_saves_when_the_loaded_list_is_still_current() {
    let sandbox = Sandbox::new();
    let base = rich_list();
    sandbox.storage.save(&base).unwrap();

    let mut draft = base.clone();
    draft.set_color(1, "#ff0000").unwrap();
    let warning = sandbox
        .storage
        .save_if_unchanged(&base, &draft)
        .expect("the unchanged list lets the draft through");
    assert!(warning.is_none());
    assert_eq!(sandbox.restart().load().unwrap().list, draft);
    assert_eq!(stored_list(&fs::read(sandbox.storage.backup_path()).unwrap()), base);
    assert!(
        sandbox.storage.lock_path().is_file(),
        "the lock file lives in the storage directory"
    );
    assert!(temp_entries(&sandbox.storage).is_empty());

    // The lock was released on return: the next compare-and-save works immediately.
    let mut next = draft.clone();
    next.set_thickness(1, 8).unwrap();
    assert!(sandbox.storage.save_if_unchanged(&draft, &next).unwrap().is_none());
    assert_eq!(sandbox.restart().load().unwrap().list, next);
}

#[test]
fn save_if_unchanged_refuses_the_second_writer_of_a_stale_list_with_a_russian_conflict() {
    let sandbox = Sandbox::new();
    let base = rich_list();
    sandbox.storage.save(&base).unwrap();

    // Two instances opened the same S0 (a color and a thickness both start from S0).
    let alice = Storage::in_dir(sandbox.storage.dir().to_path_buf());
    let bob = Storage::in_dir(sandbox.storage.dir().to_path_buf());
    let seen_by_alice = alice.load().unwrap().list;
    let seen_by_bob = bob.load().unwrap().list;
    assert_eq!(seen_by_alice, base);
    assert_eq!(seen_by_bob, base);

    let mut alice_draft = base.clone();
    alice_draft.set_color(1, "#ff0000").unwrap();
    let mut bob_draft = base.clone();
    bob_draft.set_thickness(1, 8).unwrap();

    assert!(alice
        .save_if_unchanged(&seen_by_alice, &alice_draft)
        .unwrap()
        .is_none());

    let error = bob
        .save_if_unchanged(&seen_by_bob, &bob_draft)
        .expect_err("Bob's expected list is stale: the update must be refused");
    assert!(matches!(&error, StorageError::Conflict));
    assert!(error.is_conflict());
    let message = error.to_string();
    assert!(message.contains("Конфликт"), "{message}");
    assert!(message.contains("другом окне"), "{message}");
    assert!(message.contains("Перезапустите"), "{message}");

    // Alice's color survives; Bob's thickness was not written from his stale draft.
    let after = sandbox.restart().load().unwrap();
    assert!(after.warning.is_none());
    assert_eq!(after.list, alice_draft);
    assert_eq!(after.list.rings[1].color, "#ff0000");
    assert_eq!(after.list.rings[1].thickness, 1);
}

#[test]
fn save_if_unchanged_on_the_first_run_compares_with_the_starter() {
    let sandbox = Sandbox::new();
    let starter = ScheduleList::starter();
    let mut draft = starter.clone();
    draft.set_color(0, "#101010").unwrap();

    // A different expectation must not turn into a silent first save.
    let error = sandbox
        .storage
        .save_if_unchanged(&ScheduleList::new(), &draft)
        .expect_err("the empty expected list is not the first-run starter");
    assert!(matches!(&error, StorageError::Conflict));
    assert!(!sandbox.storage.state_path().exists(), "the conflict wrote nothing");

    let warning = sandbox.storage.save_if_unchanged(&starter, &draft).unwrap();
    assert!(warning.is_none());
    let after = sandbox.restart().load().unwrap();
    assert_eq!(after.source, LoadSource::Primary);
    assert_eq!(after.list, draft);
    assert!(sandbox.storage.lock_path().is_file());
}

#[cfg(windows)]
#[test]
fn a_held_lock_file_makes_save_if_unchanged_conflict_and_releases_on_close() {
    use std::os::windows::fs::OpenOptionsExt;

    let sandbox = Sandbox::new();
    let base = rich_list();
    sandbox.storage.save(&base).unwrap();
    let lock_path = sandbox.storage.lock_path();

    // Another instance holds the exclusive lock file (share_mode(0)).
    let held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .share_mode(0)
        .open(&lock_path)
        .unwrap();

    let mut draft = base.clone();
    draft.set_thickness(1, 8).unwrap();
    let start = std::time::Instant::now();
    let error = sandbox
        .storage
        .save_if_unchanged(&base, &draft)
        .expect_err("a busy lock refuses the save");
    assert!(matches!(&error, StorageError::Conflict));
    assert!(error.to_string().contains("Перезапустите"));
    assert!(
        start.elapsed() >= std::time::Duration::from_millis(50),
        "the lock was given a short chance to clear"
    );
    assert_eq!(
        sandbox.restart().load().unwrap().list,
        base,
        "nothing was written while the lock was held"
    );

    // Closing the handle frees the lock: the same call then succeeds.
    drop(held);
    assert!(sandbox.storage.save_if_unchanged(&base, &draft).unwrap().is_none());
    assert_eq!(sandbox.restart().load().unwrap().list, draft);
}

#[test]
fn save_if_unchanged_returns_the_backup_warning_after_committing_the_primary() {
    let sandbox = Sandbox::new();
    let base = rich_list();
    sandbox.storage.save(&base).unwrap();
    fs::remove_file(sandbox.storage.backup_path()).unwrap();
    fs::create_dir(sandbox.storage.backup_path()).unwrap();

    let mut draft = base.clone();
    draft.set_thickness(1, 7).unwrap();
    let warning = sandbox
        .storage
        .save_if_unchanged(&base, &draft)
        .unwrap()
        .expect("the primary was committed; only the backup failed");
    assert!(warning.message.contains("could not be updated"), "{}", warning.message);
    assert_eq!(sandbox.restart().load().unwrap().list, draft);
}

// ---- the independent week-arc toggle (C-INNER-RINGS / T-002) ---------------

#[test]
fn week_arc_defaults_to_true_without_a_file_and_loading_creates_nothing() {
    let sandbox = Sandbox::new();
    assert_eq!(
        sandbox.storage.week_arc_path(),
        sandbox.storage.dir().join(WEEK_ARC_FILE_NAME)
    );
    assert!(sandbox.storage.load_week_arc().unwrap());
    assert!(!sandbox.storage.dir().exists(), "loading is read-only");

    // Old settings with only a ring list and no week-arc.json keep the enabled default.
    sandbox.storage.save(&rich_list()).unwrap();
    assert!(sandbox.storage.load_week_arc().unwrap());
    assert!(!sandbox.storage.week_arc_path().exists());
    assert!(temp_entries(&sandbox.storage).is_empty());
}

#[test]
fn week_arc_round_trips_both_booleans_through_a_restart() {
    let sandbox = Sandbox::new();
    sandbox.storage.save_week_arc_if_unchanged(true, false).unwrap();
    assert!(!sandbox.storage.load_week_arc().unwrap());
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(sandbox.storage.week_arc_path()).unwrap())
            .unwrap(),
        json!(false)
    );
    assert!(!sandbox.storage.state_path().exists(), "the toggle writes no ring list");
    assert!(!sandbox.storage.backup_path().exists(), "the toggle writes no ring-list backup");
    assert!(temp_entries(&sandbox.storage).is_empty());

    // The toggle is independent: a week arc alone is still a ring-list first run.
    let outcome = sandbox.storage.load().unwrap();
    assert_eq!(outcome.source, LoadSource::FirstRun);
    assert!(!sandbox.storage.load_week_arc().unwrap());

    // A restart over the same directory reads the stored false.
    assert!(!sandbox.restart().load_week_arc().unwrap());

    sandbox.storage.save_week_arc_if_unchanged(false, true).unwrap();
    assert!(sandbox.restart().load_week_arc().unwrap());
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(sandbox.storage.week_arc_path()).unwrap())
            .unwrap(),
        json!(true)
    );
    assert!(temp_entries(&sandbox.storage).is_empty());
}

#[test]
fn saving_the_week_arc_never_writes_the_ring_list_or_its_backup() {
    let sandbox = Sandbox::new();
    let list = rich_list();
    sandbox.storage.save(&list).unwrap();
    let state_before = fs::read(sandbox.storage.state_path()).unwrap();
    let backup_before = fs::read(sandbox.storage.backup_path()).unwrap();

    sandbox.storage.save_week_arc_if_unchanged(true, false).unwrap();
    sandbox.storage.save_week_arc_if_unchanged(false, true).unwrap();
    sandbox.storage.save_week_arc_if_unchanged(true, false).unwrap();

    assert_eq!(fs::read(sandbox.storage.state_path()).unwrap(), state_before);
    assert_eq!(fs::read(sandbox.storage.backup_path()).unwrap(), backup_before);
    assert_eq!(sandbox.restart().load().unwrap().list, list);
    assert!(!sandbox.restart().load_week_arc().unwrap());

    // A stale expectation is refused without touching either ring-list file.
    let conflict = sandbox
        .storage
        .save_week_arc_if_unchanged(true, true)
        .expect_err("the stored false is not the expected true");
    assert!(matches!(conflict, StorageError::WeekArcConflict));
    assert_eq!(fs::read(sandbox.storage.state_path()).unwrap(), state_before);
    assert_eq!(fs::read(sandbox.storage.backup_path()).unwrap(), backup_before);
    assert!(!sandbox.storage.load_week_arc().unwrap());
    assert!(temp_entries(&sandbox.storage).is_empty());
}

#[test]
fn week_arc_optimistic_check_treats_an_absent_file_as_true() {
    let sandbox = Sandbox::new();
    let error = sandbox
        .storage
        .save_week_arc_if_unchanged(false, false)
        .expect_err("an absent file is true, not false");
    assert!(matches!(error, StorageError::WeekArcConflict));
    assert!(error.is_conflict());
    assert!(error.to_string().contains("Перезапустите"), "{error}");
    assert!(!sandbox.storage.week_arc_path().exists(), "the conflict wrote nothing");
    assert!(sandbox.storage.load_week_arc().unwrap());

    sandbox.storage.save_week_arc_if_unchanged(true, false).unwrap();
    assert!(!sandbox.storage.load_week_arc().unwrap());
    let error = sandbox
        .storage
        .save_week_arc_if_unchanged(true, true)
        .expect_err("the stored false is not the expected true");
    assert!(matches!(error, StorageError::WeekArcConflict));
    assert!(!sandbox.storage.load_week_arc().unwrap());
    assert!(temp_entries(&sandbox.storage).is_empty());
}

#[test]
fn week_arc_second_writer_with_a_stale_toggle_is_refused_without_a_write() {
    let sandbox = Sandbox::new();
    let alice = Storage::in_dir(sandbox.storage.dir().to_path_buf());
    let bob = Storage::in_dir(sandbox.storage.dir().to_path_buf());
    let seen_by_alice = alice.load_week_arc().unwrap();
    let seen_by_bob = bob.load_week_arc().unwrap();
    assert!(seen_by_alice, "both instances loaded the enabled default");
    assert!(seen_by_bob);

    alice.save_week_arc_if_unchanged(seen_by_alice, false).unwrap();
    let bytes = fs::read(sandbox.storage.week_arc_path()).unwrap();
    let error = bob
        .save_week_arc_if_unchanged(seen_by_bob, false)
        .expect_err("Bob's expected true is stale");
    assert!(matches!(error, StorageError::WeekArcConflict));
    assert!(error.is_conflict());
    assert_eq!(fs::read(sandbox.storage.week_arc_path()).unwrap(), bytes);
    assert!(!bob.load_week_arc().unwrap());

    bob.save_week_arc_if_unchanged(false, true).unwrap();
    assert!(alice.load_week_arc().unwrap());
}

#[test]
fn invalid_week_arc_content_is_an_explained_error_and_is_never_replaced() {
    let sandbox = Sandbox::new();
    fs::create_dir_all(sandbox.storage.dir()).unwrap();
    let invalid_contents: [&[u8]; 6] = [
        b"not json",
        b"1",
        b"\"true\"",
        b"null",
        b"{}",
        b"true false",
    ];
    for bytes in invalid_contents {
        fs::write(sandbox.storage.week_arc_path(), bytes).unwrap();
        let error = sandbox
            .storage
            .load_week_arc()
            .expect_err("non-boolean content must not default to true");
        match &error {
            StorageError::InvalidWeekArc { path, problem } => {
                assert_eq!(path, &sandbox.storage.week_arc_path());
                assert!(problem.contains("expected true or false"), "{problem}");
            }
            other => panic!("expected StorageError::InvalidWeekArc, got {other:?}"),
        }
        let message = error.to_string();
        assert!(message.contains(WEEK_ARC_FILE_NAME), "{message}");

        let refused = sandbox
            .storage
            .save_week_arc_if_unchanged(true, true)
            .expect_err("invalid content must not be overwritten");
        assert!(matches!(refused, StorageError::InvalidWeekArc { .. }));
        assert_eq!(fs::read(sandbox.storage.week_arc_path()).unwrap(), bytes);
    }
    assert!(!sandbox.storage.state_path().exists());
    assert!(!sandbox.storage.backup_path().exists());
    assert!(temp_entries(&sandbox.storage).is_empty());

    // Like the ring list, a leading UTF-8 BOM is tolerated.
    let mut bom_false = vec![0xEF, 0xBB, 0xBF];
    bom_false.extend_from_slice(b"false\n");
    fs::write(sandbox.storage.week_arc_path(), &bom_false).unwrap();
    assert!(!sandbox.storage.load_week_arc().unwrap());
}

#[test]
fn a_week_arc_read_error_is_explained_and_does_not_default_to_true() {
    let sandbox = Sandbox::new();
    fs::create_dir_all(sandbox.storage.dir()).unwrap();
    fs::create_dir(sandbox.storage.week_arc_path()).unwrap();

    let error = sandbox
        .storage
        .load_week_arc()
        .expect_err("a directory is not a readable toggle");
    match &error {
        StorageError::Io { action, path, .. } => {
            assert_eq!(*action, "read the week arc setting");
            assert_eq!(path, &sandbox.storage.week_arc_path());
        }
        other => panic!("expected StorageError::Io, got {other:?}"),
    }
    let refused = sandbox
        .storage
        .save_week_arc_if_unchanged(true, false)
        .expect_err("an unreadable toggle must not be overwritten");
    assert!(matches!(refused, StorageError::Io { .. }));
    assert!(sandbox.storage.week_arc_path().is_dir(), "the entry is left untouched");

    fs::remove_dir(sandbox.storage.week_arc_path()).unwrap();
    assert!(sandbox.storage.load_week_arc().unwrap());
    sandbox.storage.save_week_arc_if_unchanged(true, false).unwrap();
    assert!(!sandbox.storage.load_week_arc().unwrap());
}

#[test]
fn a_week_arc_storage_directory_that_is_a_file_is_explained() {
    let sandbox = Sandbox::new();
    fs::write(sandbox.storage.dir(), b"not a directory").unwrap();
    let error = sandbox
        .storage
        .load_week_arc()
        .expect_err("a file at the storage directory path is an error");
    match &error {
        StorageError::Io { action, path, .. } => {
            assert_eq!(*action, "read the storage directory");
            assert_eq!(path, sandbox.storage.dir());
        }
        other => panic!("expected StorageError::Io, got {other:?}"),
    }
    assert_eq!(fs::read(sandbox.storage.dir()).unwrap(), b"not a directory");
}

#[test]
fn a_failed_week_arc_write_leaves_the_previous_value_intact() {
    let sandbox = Sandbox::new();
    sandbox.storage.save_week_arc_if_unchanged(true, false).unwrap();
    let before = fs::read(sandbox.storage.week_arc_path()).unwrap();

    // Block the next week-arc temp candidate with a directory owned by
    // "someone else": create_new fails before anything is replaced, and the
    // failed open must not delete the blocking entry.
    let blocked = sandbox.storage.week_arc_temp_path();
    assert!(
        blocked
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(WEEK_ARC_FILE_NAME),
        "{}",
        blocked.display()
    );
    fs::create_dir(&blocked).unwrap();
    let error = sandbox
        .storage
        .save_week_arc_if_unchanged(false, true)
        .expect_err("the temp path is blocked");
    match &error {
        StorageError::Io { action, path, .. } => {
            assert_eq!(*action, "create the temporary week arc file");
            assert_eq!(path, &blocked);
        }
        other => panic!("expected StorageError::Io, got {other:?}"),
    }
    assert!(blocked.is_dir(), "a failed open must not delete an entry it did not create");
    assert_eq!(fs::read(sandbox.storage.week_arc_path()).unwrap(), before);
    assert!(!sandbox.storage.load_week_arc().unwrap());
    assert!(!sandbox.storage.state_path().exists());
    assert!(!sandbox.storage.backup_path().exists());

    fs::remove_dir(&blocked).unwrap();
    sandbox.storage.save_week_arc_if_unchanged(false, true).unwrap();
    assert!(sandbox.storage.load_week_arc().unwrap());
    assert!(temp_entries(&sandbox.storage).is_empty());
}

#[cfg(windows)]
#[test]
fn a_held_lock_file_blocks_the_week_arc_save_and_the_previous_value_survives() {
    use std::os::windows::fs::OpenOptionsExt;

    let sandbox = Sandbox::new();
    sandbox.storage.save_week_arc_if_unchanged(true, false).unwrap();
    let before = fs::read(sandbox.storage.week_arc_path()).unwrap();

    // Another instance holds the shared lock file (share_mode(0)).
    let held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .share_mode(0)
        .open(sandbox.storage.lock_path())
        .unwrap();

    let start = std::time::Instant::now();
    let error = sandbox
        .storage
        .save_week_arc_if_unchanged(false, true)
        .expect_err("a busy lock refuses the save");
    assert!(matches!(error, StorageError::WeekArcConflict));
    assert!(error.is_conflict());
    assert!(error.to_string().contains("Перезапустите"));
    assert!(
        start.elapsed() >= std::time::Duration::from_millis(50),
        "the lock was given a short chance to clear"
    );
    assert_eq!(fs::read(sandbox.storage.week_arc_path()).unwrap(), before);
    assert!(!sandbox.storage.load_week_arc().unwrap());

    // Closing the handle frees the lock: the same call then succeeds.
    drop(held);
    sandbox.storage.save_week_arc_if_unchanged(false, true).unwrap();
    assert!(sandbox.storage.load_week_arc().unwrap());
}


#[cfg(windows)]
#[test]
fn a_failed_week_arc_replace_keeps_the_previous_value() {
    use std::os::windows::fs::OpenOptionsExt;

    let sandbox = Sandbox::new();
    sandbox.storage.save_week_arc_if_unchanged(true, false).unwrap();
    let before = fs::read(sandbox.storage.week_arc_path()).unwrap();

    // Allow reading but not deleting the toggle: load_week_arc succeeds while
    // the atomic replacement cannot replace the open file.
    let locked = fs::OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2)
        .open(sandbox.storage.week_arc_path())
        .unwrap();
    let error = sandbox
        .storage
        .save_week_arc_if_unchanged(false, true)
        .expect_err("the open toggle blocks the replace");
    drop(locked);
    match &error {
        StorageError::Io { action, .. } => assert_eq!(*action, "replace the week arc setting"),
        other => panic!("expected StorageError::Io, got {other:?}"),
    }
    assert_eq!(fs::read(sandbox.storage.week_arc_path()).unwrap(), before);
    assert!(!sandbox.storage.load_week_arc().unwrap());
    assert!(temp_entries(&sandbox.storage).is_empty(), "a failed commit leaves no temp file");

    sandbox.storage.save_week_arc_if_unchanged(false, true).unwrap();
    assert!(sandbox.storage.load_week_arc().unwrap());
}

// ---- the real per-user location -------------------------------------------



#[test]
fn default_storage_dir_is_local_app_data_w_clock() {
    let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|value| !value.is_empty()) else {
        return; // non-Windows or a stripped test environment
    };
    let expected = PathBuf::from(&local).join(STORAGE_DIR_NAME);
    assert_eq!(default_storage_dir().unwrap(), expected);
    let storage = Storage::for_user().unwrap();
    assert_eq!(storage.dir(), expected.as_path());
    assert_eq!(storage.state_path(), expected.join(STATE_FILE_NAME));
    assert_eq!(storage.backup_path(), expected.join(BACKUP_FILE_NAME));
    let candidate = storage.temp_path();
    assert_eq!(candidate.parent(), Some(expected.as_path()));
    assert!(candidate.file_name().unwrap().to_string_lossy().ends_with(".tmp"));
    assert_eq!(STORAGE_DIR_NAME, "w-clock");
}
