//! M-SCHEDULE storage: the per-user ring list and the first-run template.
//!
//! State lives in `%LOCALAPPDATA%\w-clock\schedules.json`. A save first writes
//! and flushes a fresh `schedules.json.<pid>.<sequence>.tmp` in the same
//! directory (opened with `create_new`, so another instance's temporary file is
//! never touched), then commits it with `ReplaceFileW` (or `MoveFileExW` for
//! the very first save), so a reader never observes a partially written file.
//! `schedules.backup.json` is the reserve of the last working copy: a
//! successful save hands the previous, validated primary to `ReplaceFileW` as
//! its backup file; when no valid backup exists yet, the freshly validated list
//! is copied there instead.
//!
//! `load` is read-only. When the primary is damaged or unreadable but the
//! backup validates, the backup is returned together with a `StorageWarning`.
//! A save after such a recovery replaces the damaged primary without handing
//! it to `ReplaceFileW` as the backup file, so the previous working reserve
//! stays intact. First run is only the complete absence of both state and
//! backup: then, and only then, `ScheduleList::starter()` is returned. Every
//! other load problem is an explained `StorageError`.
//!
//! After the primary is committed, a failure to refresh the backup is not a
//! failed save: `save_with_warning` returns it as a `StorageWarning` (the new
//! list is already the primary), and the compatibility `save` maps that to
//! `Ok(())`. `Err` still means the primary was not replaced.
//!
//! `save_if_unchanged(expected, draft)` is the optimistic-concurrency save:
//! while holding the exclusive interprocess lock file `schedules.lock` it
//! loads the current list, compares it with `expected`, and only then calls
//! `save_with_warning(draft)`. If the saved list differs (another instance
//! saved first) or the lock stays busy, it returns `StorageError::Conflict`
//! with a Russian message asking to restart; no state is touched. On Windows
//! the lock is a handle opened with `share_mode(0)`: closing the handle - by
//! returning, panic or process exit - releases it automatically.
//!
//! `week-arc.json` is the separate boolean switch for the red elapsed-week arc.
//! Its absence means `true`, so older files keep the enabled default. Loading
//! it is read-only; `save_week_arc_if_unchanged(expected, value)` takes the
//! same short interprocess lock, checks the currently stored bool against
//! `expected`, and atomically replaces only `week-arc.json`. It never writes
//! `schedules.json` or its backup.

// START_MODULE_CONTRACT
//   PURPOSE: Persist the local ring list in the user's LocalAppData with atomic replacement, a last-working backup, optimistic interprocess locking and a warned, read-only recovery path.
//   SCOPE: Per-user storage directory, serialization of ScheduleList, safe save, compare-and-save under an exclusive lock file, first-run starter versus damaged/unreadable state, backup recovery and the independent week-arc boolean setting. No scheduling rules, geometry, UI or OS clock.
//   DEPENDS: M-SCHEDULE
//   LINKS: M-SCHEDULE, V-M-SCHEDULE
// END_MODULE_CONTRACT
//
// START_MODULE_MAP
//   STORAGE_DIR_NAME - folder under LocalAppData: w-clock.
//   STATE_FILE_NAME, BACKUP_FILE_NAME, LOCK_FILE_NAME - file names inside the storage folder.
//   WEEK_ARC_FILE_NAME - separate boolean week-arc toggle file: week-arc.json.
//   Storage - explicit storage directory; state/backup/lock paths, per-attempt temp candidate, load, save, save_with_warning and save_if_unchanged.
//   Storage::load_week_arc, Storage::save_week_arc_if_unchanged - read the toggle (absent means true) and compare-and-save it under the shared lock.
//   Storage::week_arc_path, Storage::week_arc_temp_path - week-arc state path and its next temp candidate.
//   LoadSource - FirstRun, Primary or Backup.
//   LoadOutcome - loaded list, where it came from and an optional recovery warning.
//   StorageWarning - human-readable warning: a load recovered the backup, or a committed save could not refresh the backup.
//   StorageError - explained save/load failure (IO, invalid list, unreadable state).
//   default_storage_dir - the per-user directory: %LOCALAPPDATA%\w-clock.
// END_MODULE_MAP

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crate::schedule::{ScheduleError, ScheduleList};

/// Folder under LocalAppData that owns all w-clock user state.
pub const STORAGE_DIR_NAME: &str = "w-clock";
/// The primary saved ring list.
pub const STATE_FILE_NAME: &str = "schedules.json";
/// The reserve: the last ring list that was successfully saved and validated.
pub const BACKUP_FILE_NAME: &str = "schedules.backup.json";
/// The interprocess lock file used by [`Storage::save_if_unchanged`].
pub const LOCK_FILE_NAME: &str = "schedules.lock";
/// The independent red elapsed-week arc toggle; absence means `true`.
pub const WEEK_ARC_FILE_NAME: &str = "week-arc.json";
/// The user's unified ring order (opaque stable tokens, local + calendar).
pub const RING_ORDER_FILE_NAME: &str = "ring-order.json";

/// Attempts to open a busy storage lock before reporting [`StorageError::Conflict`].
const LOCK_ATTEMPTS: u32 = 20;
/// Delay between lock attempts: about 190 ms in total, never a long-lived lock.
const LOCK_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(10);

/// Resolve the per-user storage directory: `%LOCALAPPDATA%\w-clock`.
///
/// `LOCALAPPDATA` is the primary source on Windows; `USERPROFILE` supplies the
/// standard `AppData\Local` fallback. Elsewhere `XDG_DATA_HOME` and `HOME` are
/// accepted so the module still builds and runs.
///
/// START_CONTRACT: default_storage_dir
///   PURPOSE: Resolve the user-owned directory that holds the saved ring list.
///   INPUTS: { }
///   OUTPUTS: { Result<PathBuf, StorageError> - %LOCALAPPDATA%\w-clock, or NoUserDataDir }
///   SIDE_EFFECTS: none
/// END_CONTRACT: default_storage_dir
pub fn default_storage_dir() -> Result<PathBuf, StorageError> {
    let base = nonempty_env("LOCALAPPDATA")
        .or_else(|| {
            nonempty_env("USERPROFILE").map(|profile| PathBuf::from(profile).join("AppData").join("Local"))
        })
        .or_else(|| nonempty_env("XDG_DATA_HOME"))
        .or_else(|| nonempty_env("HOME").map(|home| PathBuf::from(home).join(".local").join("share")));
    match base {
        Some(base) => Ok(base.join(STORAGE_DIR_NAME)),
        None => Err(StorageError::NoUserDataDir),
    }
}

fn nonempty_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Fixed directory that owns the saved ring list.
///
/// The value is explicit so tests and `--demo` can use isolated directories;
/// the real application uses [`Storage::for_user`].
#[derive(Debug, Clone)]
pub struct Storage {
    dir: PathBuf,
    temp_sequence: Arc<AtomicU64>,
}

impl PartialEq for Storage {
    fn eq(&self, other: &Self) -> bool {
        self.dir == other.dir
    }
}

impl Eq for Storage {}

impl Storage {
    // START_CONTRACT: Storage::in_dir
    //   PURPOSE: Root storage at an explicit directory (tests, isolated modes).
    //   INPUTS: { dir: impl Into<PathBuf> - directory that holds the state files }
    //   OUTPUTS: { Storage - directory handle; nothing is created yet }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Storage::in_dir
    /// Store in an explicit directory. The directory is created on the first save.
    pub fn in_dir(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            temp_sequence: Arc::new(AtomicU64::new(0)),
        }
    }

    // START_CONTRACT: Storage::for_user
    //   PURPOSE: Build the real per-user storage boundary.
    //   INPUTS: { }
    //   OUTPUTS: { Result<Storage, StorageError> - %LOCALAPPDATA%\w-clock or NoUserDataDir }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Storage::for_user
    /// The real per-user storage: `%LOCALAPPDATA%\w-clock`.
    pub fn for_user() -> Result<Self, StorageError> {
        Ok(Self::in_dir(default_storage_dir()?))
    }

    /// Directory that holds the state files.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Primary state file: `schedules.json`.
    pub fn state_path(&self) -> PathBuf {
        self.dir.join(STATE_FILE_NAME)
    }

    /// Last-working backup: `schedules.backup.json`.
    pub fn backup_path(&self) -> PathBuf {
        self.dir.join(BACKUP_FILE_NAME)
    }

    /// Interprocess lock file used by [`Storage::save_if_unchanged`]: `schedules.lock`.
    pub fn lock_path(&self) -> PathBuf {
        self.dir.join(LOCK_FILE_NAME)
    }

    /// Separate week-arc toggle: `week-arc.json`.
    pub fn week_arc_path(&self) -> PathBuf {
        self.dir.join(WEEK_ARC_FILE_NAME)
    }

    /// Unified ring order file: `ring-order.json`.
    pub fn ring_order_path(&self) -> PathBuf {
        self.dir.join(RING_ORDER_FILE_NAME)
    }

    /// Candidate path for the next temporary write: `schedules.json.<pid>.<sequence>.tmp`.
    ///
    /// Each attempt opens a fresh name with `create_new`, so two running
    /// instances never share, truncate or delete one another's temporary file.
    pub fn temp_path(&self) -> PathBuf {
        let sequence = self.temp_sequence.load(Ordering::Relaxed);
        self.temp_candidate(sequence)
    }

    /// Candidate path for the next week-arc temporary write: `week-arc.json.<pid>.<sequence>.tmp`.
    pub fn week_arc_temp_path(&self) -> PathBuf {
        let sequence = self.temp_sequence.load(Ordering::Relaxed);
        self.named_temp_candidate(WEEK_ARC_FILE_NAME, sequence)
    }

    fn temp_candidate(&self, sequence: u64) -> PathBuf {
        self.named_temp_candidate(STATE_FILE_NAME, sequence)
    }

    fn named_temp_candidate(&self, file_name: &str, sequence: u64) -> PathBuf {
        self.dir.join(format!(
            "{file_name}.{}.{sequence}.tmp",
            std::process::id()
        ))
    }

    // START_CONTRACT: Storage::load
    //   PURPOSE: Read the saved ring list; return the first-run starter only when no state exists, recover a valid backup with a warning, and explain every other failure.
    //   INPUTS: { self: &Storage }
    //   OUTPUTS: { Result<LoadOutcome, StorageError> - list + source (FirstRun, Primary, Backup) + optional warning; Err for an unusable state without a valid backup }
    //   SIDE_EFFECTS: none; nothing is written, removed or overwritten
    // END_CONTRACT: Storage::load
    /// Load the saved list without modifying anything on disk.
    ///
    /// * no directory, or neither state nor backup exists -> `FirstRun` with
    ///   [`ScheduleList::starter`] and no warning;
    /// * valid primary -> `Primary` and no warning;
    /// * unusable primary (missing, unreadable, not JSON, invalid) and a valid
    ///   backup -> the backup as `Backup` plus a warning;
    /// * anything else -> `StorageError::Unreadable` (never a silent starter).
    pub fn load(&self) -> Result<LoadOutcome, StorageError> {
        match fs::metadata(&self.dir) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(StorageError::Io {
                    action: "read the storage directory",
                    path: self.dir.clone(),
                    source: io::Error::new(
                        io::ErrorKind::NotADirectory,
                        "the storage path is not a directory",
                    ),
                });
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(first_run_outcome());
            }
            Err(error) => {
                return Err(StorageError::Io {
                    action: "inspect the storage directory",
                    path: self.dir.clone(),
                    source: error,
                });
            }
        }

        let state_path = self.state_path();
        let backup_path = self.backup_path();

        let (state_problem, state_missing) = match fs::read(&state_path) {
            Ok(bytes) => match decode_state(&bytes) {
                Ok(list) => {
                    return Ok(LoadOutcome {
                        list,
                        source: LoadSource::Primary,
                        warning: None,
                    });
                }
                Err(problem) => (Some(problem), false),
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => (None, true),
            Err(error) => (Some(format!("cannot read the file: {error}")), false),
        };

        let (backup_problem, backup_missing) = match fs::read(&backup_path) {
            Ok(bytes) => match decode_state(&bytes) {
                Ok(list) => {
                    return Ok(LoadOutcome {
                        list,
                        source: LoadSource::Backup,
                        warning: Some(StorageWarning {
                            message: recovery_warning(
                                &state_path,
                                state_missing,
                                state_problem.as_deref(),
                                &backup_path,
                            ),
                        }),
                    });
                }
                Err(problem) => (Some(problem), false),
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => (None, true),
            Err(error) => (Some(format!("cannot read the file: {error}")), false),
        };

        if state_missing && backup_missing {
            return Ok(first_run_outcome());
        }

        Err(StorageError::Unreadable {
            state_path,
            state_problem: state_problem.unwrap_or_else(|| "the file does not exist".to_owned()),
            backup_path,
            backup_problem: backup_problem.unwrap_or_else(|| "the file does not exist".to_owned()),
        })
    }

    // START_CONTRACT: Storage::save
    //   PURPOSE: Validate and atomically commit the ring list, keeping the previous validated copy as the last-working backup (seeding it only when no valid backup exists yet).
    //   INPUTS: { self: &Storage; list: &ScheduleList - complete local list and appearance }
    //   OUTPUTS: { Result<(), StorageError> - Ok once the primary is saved; Err explains a refused list or a failed primary write. Backup warnings are dropped here; use save_with_warning to receive them. }
    //   SIDE_EFFECTS: creates the directory, writes the temp file, replaces schedules.json and keeps schedules.backup.json as the last working copy; on Err the previous state and backup stay valid
    // END_CONTRACT: Storage::save
    /// Save the complete local list. Compatibility wrapper for callers that do not show backup warnings.
    ///
    /// A failed save never replaces the working copy. If the primary was saved
    /// but the backup could not be refreshed, this returns `Ok(())`; use
    /// [`Storage::save_with_warning`] to receive that warning.
    pub fn save(&self, list: &ScheduleList) -> Result<(), StorageError> {
        self.save_with_warning(list).map(|_| ())
    }

    // START_CONTRACT: Storage::save_with_warning
    //   PURPOSE: Validate and atomically commit the ring list; report a failure to refresh the backup as a warning because the primary is already saved.
    //   INPUTS: { self: &Storage; list: &ScheduleList - complete local list and appearance }
    //   OUTPUTS: { Result<Option<StorageWarning>, StorageError> - Err: the primary was not replaced, the previous state stays; Ok(None): primary and backup are up to date; Ok(Some(warning)): the primary is saved, the backup was not updated }
    //   SIDE_EFFECTS: creates the directory, writes the temp file, replaces schedules.json and keeps schedules.backup.json as the last working copy; on Err the previous state and backup stay valid
    // END_CONTRACT: Storage::save_with_warning
    /// Save and report a backup problem as a warning only after the primary was committed.
    ///
    /// `Err` means the primary was not replaced (validation, temp write or the
    /// atomic replace failed): the caller keeps its previous state. `Ok(Some)`
    /// means the new list is already the primary and only the reserve failed:
    /// apply the list and show the warning, do not roll back.
    pub fn save_with_warning(
        &self,
        list: &ScheduleList,
    ) -> Result<Option<StorageWarning>, StorageError> {
        list.validate().map_err(StorageError::InvalidList)?;
        let mut bytes = serde_json::to_vec_pretty(list)
            .map_err(|error| StorageError::Encode(error.to_string()))?;
        bytes.push(b'\n');
        self.install_state(&bytes)
    }

    // START_CONTRACT: Storage::save_if_unchanged
    //   PURPOSE: Optimistic-concurrency save: under the exclusive interprocess lock file, load the current list, accept the draft only when it still equals the list this instance loaded, otherwise ask the user to restart.
    //   INPUTS: { self: &Storage; expected: &ScheduleList - the list the caller loaded; draft: &ScheduleList - the complete edited list to commit }
    //   OUTPUTS: { Result<Option<StorageWarning>, StorageError> - Err(StorageError::Conflict) if the saved list differs from expected or the lock stayed busy; otherwise save_with_warning(draft): Ok(None), Ok(Some(warning)), or a primary write error }
    //   SIDE_EFFECTS: creates the directory and schedules.lock, holds an exclusive handle only for load + compare + save and closes it on return; saves draft only when the stored list is unchanged
    // END_CONTRACT: Storage::save_if_unchanged
    /// Save `draft` only if the stored list is still exactly `expected`.
    ///
    /// Holds an exclusive interprocess lock file only for the short
    /// load -> compare -> save section. If the stored list differs from
    /// `expected` (another w-clock instance saved first), or the lock stays
    /// busy, the save is refused with [`StorageError::Conflict`] whose
    /// message asks the user to restart; nothing is written.
    pub fn save_if_unchanged(
        &self,
        expected: &ScheduleList,
        draft: &ScheduleList,
    ) -> Result<Option<StorageWarning>, StorageError> {
        // Validate before creating the directory or the lock file: a bad
        // draft must not even leave a lock file behind.
        draft.validate().map_err(StorageError::InvalidList)?;
        fs::create_dir_all(&self.dir).map_err(|error| StorageError::Io {
            action: "create the storage directory",
            path: self.dir.clone(),
            source: error,
        })?;

        // The guard closes the lock-file handle when this function returns
        // (also on an error or a panic): Windows then releases the lock.
        let _lock = self.acquire_lock()?;

        let current = self.load()?.list;
        if &current != expected {
            return Err(StorageError::Conflict);
        }
        self.save_with_warning(draft)
    }

    // START_CONTRACT: Storage::load_week_arc
    //   PURPOSE: Read the independent red elapsed-week arc toggle; absence means the enabled default, while invalid or unreadable content is an explained error.
    //   INPUTS: { self: &Storage }
    //   OUTPUTS: { Result<bool, StorageError> - true when week-arc.json is absent or holds true, false when it holds false; Err for an unreadable or non-boolean setting }
    //   SIDE_EFFECTS: none; nothing is written, removed or overwritten
    // END_CONTRACT: Storage::load_week_arc
    /// Read the separate week-arc toggle without modifying anything on disk.
    ///
    /// * no storage directory or no `week-arc.json` -> `Ok(true)` (the default);
    /// * a file holding the JSON boolean `true` or `false` -> that bool;
    /// * unreadable file or content that is not a JSON boolean -> an
    ///   explained error; the file is left exactly as it was.
    pub fn load_week_arc(&self) -> Result<bool, StorageError> {
        match fs::metadata(&self.dir) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(StorageError::Io {
                    action: "read the storage directory",
                    path: self.dir.clone(),
                    source: io::Error::new(
                        io::ErrorKind::NotADirectory,
                        "the storage path is not a directory",
                    ),
                });
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
            Err(error) => {
                return Err(StorageError::Io {
                    action: "inspect the storage directory",
                    path: self.dir.clone(),
                    source: error,
                });
            }
        }

        let path = self.week_arc_path();
        match fs::read(&path) {
            Ok(bytes) => decode_week_arc(&bytes)
                .map_err(|problem| StorageError::InvalidWeekArc { path, problem }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(error) => Err(StorageError::Io {
                action: "read the week arc setting",
                path,
                source: error,
            }),
        }
    }

    // START_CONTRACT: Storage::save_week_arc_if_unchanged
    //   PURPOSE: Optimistic-concurrency save of the independent week-arc boolean: under the exclusive interprocess lock file, accept value only when the stored setting is still expected (an absent file is true), then atomically replace week-arc.json alone.
    //   INPUTS: { self: &Storage; expected: bool - the toggle this instance loaded; value: bool - the new toggle to store }
    //   OUTPUTS: { Result<(), StorageError> - Ok once week-arc.json is atomically replaced; Err(StorageError::WeekArcConflict) if the stored setting differs from expected or the lock stayed busy; explained Err for read, validation or write failures with the previous value intact }
    //   SIDE_EFFECTS: creates the directory, the existing lock file and week-arc.json; holds the lock only for load + compare + save; never writes schedules.json or schedules.backup.json
    // END_CONTRACT: Storage::save_week_arc_if_unchanged
    /// Save `value` only if the stored week-arc toggle is still `expected`.
    ///
    /// An absent `week-arc.json` counts as `true`. The shared exclusive
    /// interprocess lock is held only for the short load -> compare -> save
    /// section. If the stored toggle differs from `expected` (another w-clock
    /// instance saved first), or the lock stays busy, the save is refused with
    /// [`StorageError::WeekArcConflict`] and nothing is written. A read,
    /// validation or write failure is an explained error and leaves the
    /// previous value exactly as it was. The ring list and its backup are
    /// never touched.
    pub fn save_week_arc_if_unchanged(
        &self,
        expected: bool,
        value: bool,
    ) -> Result<(), StorageError> {
        fs::create_dir_all(&self.dir).map_err(|error| StorageError::Io {
            action: "create the storage directory",
            path: self.dir.clone(),
            source: error,
        })?;

        // The guard closes the lock-file handle when this function returns
        // (also on an error or a panic): Windows then releases the lock.
        let _lock = match self.acquire_lock() {
            Ok(lock) => lock,
            // A busy shared lock is the same optimistic-concurrency conflict
            // for the week-arc toggle, but its message must name this setting.
            Err(StorageError::Conflict) => return Err(StorageError::WeekArcConflict),
            Err(error) => return Err(error),
        };

        if self.load_week_arc()? != expected {
            return Err(StorageError::WeekArcConflict);
        }
        let bytes: &[u8] = if value { b"true\n" } else { b"false\n" };
        self.install_week_arc(bytes)
    }

    /// Take the short interprocess lock, retrying only a busy sharing violation.
    fn acquire_lock(&self) -> Result<StorageLock, StorageError> {
        let path = self.lock_path();
        let mut tries = 0;
        loop {
            tries += 1;
            match open_lock_file(&path) {
                Ok(file) => {
                    return Ok(StorageLock {
                        _file: file,
                        #[cfg(not(windows))]
                        path,
                    });
                }
                Err(error) if is_lock_contention(&error) => {
                    if tries < LOCK_ATTEMPTS {
                        std::thread::sleep(LOCK_RETRY_DELAY);
                    } else {
                        return Err(StorageError::Conflict);
                    }
                }
                Err(error) => {
                    return Err(StorageError::Io {
                        action: "open the storage lock file",
                        path,
                        source: error,
                    });
                }
            }
        }
    }

    fn install_state(&self, bytes: &[u8]) -> Result<Option<StorageWarning>, StorageError> {
        fs::create_dir_all(&self.dir).map_err(|error| StorageError::Io {
            action: "create the storage directory",
            path: self.dir.clone(),
            source: error,
        })?;

        let state_path = self.state_path();
        let backup_path = self.backup_path();

        // Only a primary that validated is allowed to become the backup file
        // handed to ReplaceFileW. A damaged or unreadable primary must never
        // overwrite the last working copy.
        let previous_valid = match fs::read(&state_path) {
            Ok(previous) => decode_state(&previous).is_ok(),
            Err(_) => false,
        };

        // Every save attempt uses its own create_new file: another instance's
        // temporary file is never truncated, reused or removed.
        let (temp_path, mut file) = match self.create_temp() {
            Ok(pair) => pair,
            Err((path, error)) => {
                // The failed path is not ours: leave it exactly as it is.
                return Err(StorageError::Io {
                    action: "create the temporary state file",
                    path,
                    source: error,
                });
            }
        };
        if let Err(error) = write_and_flush(&mut file, bytes) {
            drop(file);
            let _ = fs::remove_file(&temp_path);
            return Err(StorageError::Io {
                action: "write the temporary state file",
                path: temp_path,
                source: error,
            });
        }
        drop(file);

        // ReplaceFileW can only put the old primary into the backup argument
        // when that destination is a regular file or does not exist yet. An
        // unexpected entry there (for example a directory) must not block the
        // primary save: skip the backup argument and let ensure_backup report
        // the problem as a warning after the commit.
        let backup_destination_ok = match fs::metadata(&backup_path) {
            Ok(metadata) => metadata.is_file(),
            Err(error) => error.kind() == io::ErrorKind::NotFound,
        };
        let backup_argument = if previous_valid && backup_destination_ok {
            Some(backup_path.as_path())
        } else {
            None
        };
        if let Err(error) = install_temp(&state_path, &temp_path, backup_argument) {
            let _ = fs::remove_file(&temp_path);
            return Err(StorageError::Io {
                action: "replace the saved schedule list",
                path: state_path,
                source: error,
            });
        }

        // The new state is committed. If the replace produced a validated
        // backup (the previous primary), keep it: that is the reserve of the
        // last working copy, and after a recovery it must stay untouched.
        // Only when no valid backup exists yet (first save, missing or damaged
        // backup) seed it from the freshly validated state. A failure here is
        // not a failed save: the primary already holds the new list.
        Ok(self.ensure_backup(bytes))
    }

    /// Atomically replace only `week-arc.json` with a completed, flushed temp file.
    ///
    /// There is no backup for this small toggle: a failed write removes its own
    /// temp file and leaves the previous `week-arc.json` exactly as it was.
    /// Read the unified ring-order token list. A missing file is the default
    /// order (empty vector). A damaged file is an explicit error and the
    /// caller must fall back to the default order without changing anything.
    pub fn load_ring_order(&self) -> Result<Vec<String>, StorageError> {
        let path = self.ring_order_path();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(StorageError::Io {
                    action: "read the ring order file",
                    path,
                    source: error,
                });
            }
        };
        let order: Vec<String> = serde_json::from_slice(&bytes).map_err(|error| {
            StorageError::InvalidRingOrder { path: path.clone(), problem: error.to_string() }
        })?;
        if order.len() > 4096 || order.iter().any(|token| token.is_empty() || token.len() > 160) {
            return Err(StorageError::InvalidRingOrder {
                path,
                problem: "ring order tokens are malformed".to_owned(),
            });
        }
        Ok(order)
    }

    /// Atomically save the unified ring-order token list.
    pub fn save_ring_order(&self, order: &[String]) -> Result<(), StorageError> {
        let bytes = serde_json::to_vec(order).map_err(|error| StorageError::Encode(error.to_string()))?;
        let target = self.ring_order_path();
        let (temp_path, mut file) = match self.create_named_temp(RING_ORDER_FILE_NAME) {
            Ok(pair) => pair,
            Err((path, error)) => {
                return Err(StorageError::Io {
                    action: "create the temporary ring order file",
                    path,
                    source: error,
                });
            }
        };
        if let Err(error) = write_and_flush(&mut file, &bytes) {
            drop(file);
            let _ = fs::remove_file(&temp_path);
            return Err(StorageError::Io {
                action: "write the temporary ring order file",
                path: temp_path,
                source: error,
            });
        }
        drop(file);
        if let Err(error) = install_temp(&target, &temp_path, None) {
            let _ = fs::remove_file(&temp_path);
            return Err(StorageError::Io {
                action: "replace the ring order file",
                path: target,
                source: error,
            });
        }
        Ok(())
    }

    fn install_week_arc(&self, bytes: &[u8]) -> Result<(), StorageError> {
        let target = self.week_arc_path();
        let (temp_path, mut file) = match self.create_named_temp(WEEK_ARC_FILE_NAME) {
            Ok(pair) => pair,
            Err((path, error)) => {
                return Err(StorageError::Io {
                    action: "create the temporary week arc file",
                    path,
                    source: error,
                });
            }
        };
        if let Err(error) = write_and_flush(&mut file, bytes) {
            drop(file);
            let _ = fs::remove_file(&temp_path);
            return Err(StorageError::Io {
                action: "write the temporary week arc file",
                path: temp_path,
                source: error,
            });
        }
        drop(file);
        if let Err(error) = install_temp(&target, &temp_path, None) {
            let _ = fs::remove_file(&temp_path);
            return Err(StorageError::Io {
                action: "replace the week arc setting",
                path: target,
                source: error,
            });
        }
        Ok(())
    }

    /// Create a brand-new temporary file for this attempt.
    ///
    /// `create_new` never truncates an existing file: a name collision (another
    /// instance got there first) just advances to the next sequence number.
    /// Any other open error is returned with its path and leaves the entry alone.
    fn create_temp(&self) -> Result<(PathBuf, File), (PathBuf, io::Error)> {
        self.create_named_temp(STATE_FILE_NAME)
    }

    /// Create a brand-new temporary file for this attempt of one state file kind.
    fn create_named_temp(&self, file_name: &str) -> Result<(PathBuf, File), (PathBuf, io::Error)> {
        loop {
            let sequence = self.temp_sequence.fetch_add(1, Ordering::Relaxed);
            let path = self.named_temp_candidate(file_name, sequence);
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => return Ok((path, file)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err((path, error)),
            }
        }
    }

    /// Make the backup agree with the committed primary when no valid backup exists yet.
    ///
    /// Returns a warning, never an error: the caller has already replaced the
    /// primary and must not roll the saved list back because the reserve failed.
    fn ensure_backup(&self, bytes: &[u8]) -> Option<StorageWarning> {
        let backup_path = self.backup_path();
        let backup_ok = match fs::read(&backup_path) {
            Ok(previous) => decode_state(&previous).is_ok(),
            Err(_) => false,
        };
        if backup_ok {
            return None;
        }
        let (temp_path, mut file) = match self.create_temp() {
            Ok(pair) => pair,
            Err((path, error)) => {
                return Some(self.backup_warning("create a temporary backup file", &path, &error));
            }
        };
        if let Err(error) = write_and_flush(&mut file, bytes) {
            drop(file);
            let _ = fs::remove_file(&temp_path);
            return Some(self.backup_warning("write the temporary backup file", &temp_path, &error));
        }
        drop(file);
        if let Err(error) = install_temp(&backup_path, &temp_path, None) {
            let _ = fs::remove_file(&temp_path);
            return Some(self.backup_warning("replace the backup file", &backup_path, &error));
        }
        None
    }

    fn backup_warning(&self, action: &str, path: &Path, error: &io::Error) -> StorageWarning {
        StorageWarning {
            message: format!(
                "The schedule list was saved to {}, but its backup {} could not be updated: cannot {action} {}: {error}. The saved list is intact; the previous backup was left unchanged.",
                self.state_path().display(),
                self.backup_path().display(),
                path.display(),
            ),
        }
    }
}

/// Owns the open interprocess lock-file handle for one `save_if_unchanged` section.
///
/// On Windows the file was opened with `share_mode(0)`, so another instance's
/// open fails with a sharing violation while this value is alive; dropping it
/// closes the handle, and Windows releases the lock automatically (also when
/// the process exits or panics). The lock file itself stays in the directory.
struct StorageLock {
    _file: File,
    #[cfg(not(windows))]
    path: PathBuf,
}

#[cfg(not(windows))]
impl Drop for StorageLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Open the lock file exclusively for the lifetime of the returned handle.
#[cfg(windows)]
fn open_lock_file(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;

    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .share_mode(0)
        .open(path)
}

/// Non-Windows fallback: an existing lock file is the lock (removed on drop).
#[cfg(not(windows))]
fn open_lock_file(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

/// Only a busy lock is retried; every other open failure is an explained Io error.
#[cfg(windows)]
fn is_lock_contention(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(32) | Some(33))
}

#[cfg(not(windows))]
fn is_lock_contention(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::AlreadyExists
}

/// Where a loaded list came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadSource {
    /// No state and no backup existed: the list is the first-run starter.
    FirstRun,
    /// The primary state file validated and was loaded.
    Primary,
    /// The primary was unusable; the validated backup was loaded with a warning.
    Backup,
}

/// The result of [`Storage::load`]: the list, its origin and a warning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadOutcome {
    /// Loaded ring list (the starter for [`LoadSource::FirstRun`]).
    pub list: ScheduleList,
    /// Primary, backup or the first-run starter.
    pub source: LoadSource,
    /// `Some` when the primary could not be used and the backup was loaded.
    pub warning: Option<StorageWarning>,
}

impl LoadOutcome {
    /// True only for a genuine first run (no state and no backup existed).
    pub fn is_first_run(&self) -> bool {
        self.source == LoadSource::FirstRun
    }

    /// True when the list was recovered from the backup.
    pub fn is_recovered(&self) -> bool {
        self.source == LoadSource::Backup
    }
}

/// A warning that does not make the primary unusable: either a load recovered
/// the list from the backup, or a save committed the primary but could not
/// refresh the backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageWarning {
    /// Human-readable explanation, suitable for a message box.
    pub message: String,
}

impl fmt::Display for StorageWarning {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

/// Why a load or save failed, with the paths and an explanation.
#[derive(Debug)]
pub enum StorageError {
    /// Neither LOCALAPPDATA nor a fallback home directory was available.
    NoUserDataDir,
    /// The in-memory list failed validation; nothing was written.
    InvalidList(ScheduleError),
    /// The validated list could not be serialized; nothing was written.
    Encode(String),
    /// A filesystem call failed; `action` names it and `path` locates it.
    Io {
        action: &'static str,
        path: PathBuf,
        source: io::Error,
    },
    /// Neither the primary nor the backup could be used.
    Unreadable {
        state_path: PathBuf,
        state_problem: String,
        backup_path: PathBuf,
        backup_problem: String,
    },
    /// The separate week-arc setting exists but its content is not a JSON boolean.
    InvalidWeekArc {
        path: PathBuf,
        problem: String,
    },
    /// The ring-order file exists but its content is not a valid token list.
    InvalidRingOrder {
        path: PathBuf,
        problem: String,
    },
    /// The saved list differs from the list this instance loaded (another
    /// instance saved first), or the storage lock stayed busy. Restart to
    /// load the current list; the save was refused without writing.
    Conflict,
    /// The saved week-arc toggle differs from the toggle this instance loaded
    /// (another instance saved first), or the storage lock stayed busy. Restart
    /// to load the current toggle; the save was refused without writing.
    WeekArcConflict,
}

impl StorageError {
    /// True for the optimistic-concurrency conflict: reload and ask the user to restart.
    pub fn is_conflict(&self) -> bool {
        matches!(self, StorageError::Conflict | StorageError::WeekArcConflict)
    }
}

impl fmt::Display for StorageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StorageError::NoUserDataDir => formatter.write_str(
                "LOCALAPPDATA is not set; the w-clock storage directory cannot be resolved",
            ),
            StorageError::InvalidList(error) => {
                write!(formatter, "the schedule list is invalid and was not saved: {error}")
            }
            StorageError::Encode(error) => {
                write!(formatter, "the schedule list could not be serialized: {error}")
            }
            StorageError::Io {
                action,
                path,
                source,
            } => write!(formatter, "cannot {action} {}: {source}", path.display()),
            StorageError::Unreadable {
                state_path,
                state_problem,
                backup_path,
                backup_problem,
            } => write!(
                formatter,
                "cannot load the saved schedule list: {}: {state_problem}; backup {}: {backup_problem}",
                state_path.display(),
                backup_path.display(),
            ),
            StorageError::InvalidWeekArc { path, problem } => write!(
                formatter,
                "cannot load the saved week arc setting {}: {problem}",
                path.display(),
            ),
            StorageError::InvalidRingOrder { path, problem } => write!(
                formatter,
                "cannot load the saved ring order {}: {problem}",
                path.display(),
            ),
            StorageError::Conflict => formatter.write_str(
                "Конфликт: расписания уже изменены в другом окне. Перезапустите W-Clock, чтобы загрузить свежую копию, и повторите изменение.",
            ),
            StorageError::WeekArcConflict => formatter.write_str(
                "Конфликт: настройка красной дуги уже изменена в другом окне. Перезапустите W-Clock, чтобы загрузить свежую копию, и повторите изменение.",
            ),
        }
    }
}

impl std::error::Error for StorageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            StorageError::InvalidList(error) => Some(error),
            StorageError::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

// ---- internals -------------------------------------------------------------

fn first_run_outcome() -> LoadOutcome {
    LoadOutcome {
        list: ScheduleList::starter(),
        source: LoadSource::FirstRun,
        warning: None,
    }
}

/// Decode one saved list: shape, semantics and the local-list invariants.
fn decode_state(bytes: &[u8]) -> Result<ScheduleList, String> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(bytes);
    let list: ScheduleList = serde_json::from_slice(bytes)
        .map_err(|error| format!("not a valid saved schedule list: {error}"))?;
    list.validate()
        .map_err(|error| format!("invalid saved schedule list: {error}"))?;
    Ok(list)
}

/// Decode the separate week-arc toggle: the file must hold exactly a JSON boolean.
fn decode_week_arc(bytes: &[u8]) -> Result<bool, String> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(bytes);
    serde_json::from_slice::<bool>(bytes).map_err(|error| {
        format!("not a valid saved week arc setting (expected true or false): {error}")
    })
}

fn recovery_warning(
    state_path: &Path,
    state_missing: bool,
    state_problem: Option<&str>,
    backup_path: &Path,
) -> String {
    if state_missing {
        format!(
            "The saved schedule list {} is missing. Loaded the last working copy from {}. The backup was left unchanged.",
            state_path.display(),
            backup_path.display(),
        )
    } else {
        format!(
            "The saved schedule list {} could not be used: {}. Loaded the last working copy from {}. The backup and the damaged file were left unchanged.",
            state_path.display(),
            state_problem.unwrap_or("unknown error"),
            backup_path.display(),
        )
    }
}

/// Write all bytes into an already-open temporary file and flush them to disk.
fn write_and_flush(file: &mut File, bytes: &[u8]) -> io::Result<()> {
    file.write_all(bytes)?;
    file.sync_all()
}

/// Commit a completed temporary file over `target`.
///
/// `backup` is only ever `Some` when `target` was read and validated by the
/// caller; it receives the previous `target` as part of the atomic replace.
fn install_temp(target: &Path, temp: &Path, backup: Option<&Path>) -> io::Result<()> {
    match fs::symlink_metadata(target) {
        Ok(_) => replace_file(target, temp, backup),
        Err(error) if error.kind() == io::ErrorKind::NotFound => move_file_into_place(temp, target),
        Err(error) => Err(error),
    }
}

#[cfg(windows)]
fn wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn replace_file(replaced: &Path, replacement: &Path, backup: Option<&Path>) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{ReplaceFileW, REPLACEFILE_WRITE_THROUGH};

    let replaced_w = wide_path(replaced);
    let replacement_w = wide_path(replacement);
    let backup_w = backup.map(wide_path);
    let backup_ptr = match &backup_w {
        Some(wide) => wide.as_ptr(),
        None => std::ptr::null(),
    };
    retry_unable_to_remove_replaced(|| {
        let ok = unsafe {
            ReplaceFileW(
                replaced_w.as_ptr(),
                replacement_w.as_ptr(),
                backup_ptr,
                REPLACEFILE_WRITE_THROUGH,
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    })
}

/// Retry `ReplaceFileW` only when it reports ERROR_UNABLE_TO_REMOVE_REPLACED.
///
/// Antivirus and search indexers can briefly hold the internal file that
/// `ReplaceFileW` creates while moving the old primary aside, which surfaces
/// as error 1175 (`os error 1175`). Windows documents that 1175 leaves the
/// replaced and replacement files under their original names, so this exact
/// error is safe to retry: up to 11 attempts, 50 ms apart (about half a
/// second), the same schedule Chromium's GN uses. Any other error is returned
/// immediately because the files may already have changed, and an exhausted
/// 1175 is returned as the real OS error - it is never swallowed.
#[cfg(windows)]
fn retry_unable_to_remove_replaced<F>(mut attempt: F) -> io::Result<()>
where
    F: FnMut() -> io::Result<()>,
{
    use std::time::Duration;

    const ATTEMPTS: u32 = 11;
    const PAUSE: Duration = Duration::from_millis(50);
    const ERROR_UNABLE_TO_REMOVE_REPLACED: i32 = 1175;

    let mut tries = 0;
    loop {
        tries += 1;
        match attempt() {
            Ok(()) => return Ok(()),
            Err(error)
                if tries < ATTEMPTS
                    && error.raw_os_error() == Some(ERROR_UNABLE_TO_REMOVE_REPLACED) =>
            {
                std::thread::sleep(PAUSE);
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(windows)]
fn move_file_into_place(temp: &Path, target: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let temp_w = wide_path(temp);
    let target_w = wide_path(target);
    let ok = unsafe {
        MoveFileExW(
            temp_w.as_ptr(),
            target_w.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_file(replaced: &Path, replacement: &Path, backup: Option<&Path>) -> io::Result<()> {
    if let Some(backup) = backup {
        fs::copy(replaced, backup)?;
    }
    fs::rename(replacement, replaced)
}

#[cfg(not(windows))]
fn move_file_into_place(temp: &Path, target: &Path) -> io::Result<()> {
    fs::rename(temp, target)
}

#[cfg(all(test, windows))]
mod retry_tests {
    use super::retry_unable_to_remove_replaced;
    use std::io;

    #[test]
    fn retries_only_the_documented_safe_error_1175() {
        let mut calls = 0;
        let result = retry_unable_to_remove_replaced(|| {
            calls += 1;
            if calls < 3 {
                Err(io::Error::from_raw_os_error(1175))
            } else {
                Ok(())
            }
        });
        assert!(result.is_ok());
        assert_eq!(calls, 3);

        let mut calls = 0;
        let result = retry_unable_to_remove_replaced(|| -> io::Result<()> {
            calls += 1;
            Err(io::Error::from_raw_os_error(32))
        });
        assert_eq!(result.unwrap_err().raw_os_error(), Some(32));
        assert_eq!(calls, 1, "other errors must be returned at once");

        let mut calls = 0;
        let result = retry_unable_to_remove_replaced(|| -> io::Result<()> {
            calls += 1;
            Err(io::Error::from_raw_os_error(1175))
        });
        assert_eq!(result.unwrap_err().raw_os_error(), Some(1175));
        assert_eq!(calls, 11, "after the retries the real OS error is returned");
    }
}
