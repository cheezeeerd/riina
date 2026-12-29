//! Write changed history on a background thread, so a slow disk cannot delay playback.
use super::{PlaybackHistoryState, SHARED_PLAYBACK_HISTORIES};
use crate::{background, playback_history_store};
use riina_core::{playback_history::Entry, sync::lock};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

type Archive = Arc<Mutex<PlaybackHistoryState>>;

#[derive(Debug, Default)]
pub(super) struct Progress {
    unsaved: bool,
    writing: bool,
    // Only the final replacement competes with a direct edit. The background
    // writer must not hold the history lock across file system calls.
    superseded: Arc<Mutex<bool>>,
    writer: Option<background::TaskHandle<()>>,
}

impl Progress {
    pub(super) fn request(&mut self) {
        self.unsaved = true;
    }

    /// Once Clear or Remove succeeds, no older snapshot may replace it.
    pub(super) fn write_directly<T, E>(
        &mut self,
        save: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        let mut superseded = lock(&self.superseded);
        let result = save()?;
        *superseded = true;
        self.unsaved = false;
        Ok(result)
    }
}

impl PlaybackHistoryState {
    pub(super) fn save_now(&mut self) {
        if std::mem::take(&mut self.saving.unsaved)
            && let Some(path) = &self.persistence_path
            && let Err(error) = playback_history_store::save(path, &self.entries)
        {
            self.persistence_error = Some(error.into());
        }
    }
}

pub(crate) fn save_in_background(archive: &Archive) {
    let mut state = lock(archive);
    if !state.saving.unsaved || state.saving.writing {
        return;
    }
    let shared = archive.clone();
    match background::spawn_named("riina-history-save", move || write_changes(&shared)) {
        Ok(writer) => {
            state.saving.writing = true;
            state.saving.writer = Some(writer);
        }
        Err(error) => {
            crate::diagnostics::warn!("Could not save playback history in background: {error}");
            state.save_now();
        }
    }
}

fn write_changes(archive: &Archive) {
    while let Some(snapshot) = Snapshot::take(archive) {
        if let Err(error) = snapshot.save() {
            lock(archive).persistence_error = Some(error.into());
        }
    }
}

struct Snapshot {
    path: PathBuf,
    entries: Vec<Entry>,
    superseded: Arc<Mutex<bool>>,
}

impl Snapshot {
    fn take(archive: &Archive) -> Option<Self> {
        let mut state = lock(archive);
        let unsaved = std::mem::take(&mut state.saving.unsaved);
        let Some(path) = state.persistence_path.clone().filter(|_| unsaved) else {
            state.saving.writing = false;
            return None;
        };
        // There is only one background writer per archive.
        *lock(&state.saving.superseded) = false;
        Some(Self {
            path,
            entries: state.entries.clone(),
            superseded: state.saving.superseded.clone(),
        })
    }

    fn save(self) -> Result<(), playback_history_store::HistoryStoreError> {
        playback_history_store::save_if(&self.path, &self.entries, || {
            let stale = lock(&self.superseded);
            (!*stale).then_some(stale)
        })
    }
}

/// Complete every pending save before the process exits.
pub(crate) fn finish_saves() {
    let Some(histories) = SHARED_PLAYBACK_HISTORIES.get() else {
        return;
    };
    let archives = lock(histories).values().cloned().collect::<Vec<_>>();
    for archive in archives {
        finish(&archive);
    }
}

fn finish(archive: &Archive) {
    let writer = lock(archive).saving.writer.take();
    if let Some(writer) = writer {
        // A panicking writer has already been reported.
        let _ = writer.join();
    }
    let mut state = lock(archive);
    state.save_now();
    if let Some(error) = state.take_persistence_error() {
        crate::diagnostics::warn!("Could not save playback history: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use riina_test_support::TempDir;

    fn archive(directory: &TempDir) -> (Archive, std::path::PathBuf) {
        let path = directory.path().join("playback-history.json");
        let state = PlaybackHistoryState::with_persistence(Vec::new(), Some(path.clone()), None);
        (Arc::new(Mutex::new(state)), path)
    }

    fn record(archive: &Archive, name: String) {
        let mut state = lock(archive);
        state.entries.insert(
            0,
            Entry {
                path: name,
                title: None,
                watch_later_key: None,
                date_ms: 1,
                progress: None,
                duration: 0.0,
            },
        );
        state.save_change();
    }

    #[test]
    fn changes_made_during_a_write_reach_the_disk_before_exit() {
        let directory = TempDir::new("riina-history-background").unwrap();
        let (archive, path) = archive(&directory);
        for index in 0..20 {
            record(&archive, format!("{index}.mkv"));
            save_in_background(&archive);
        }
        finish(&archive);
        let saved = playback_history_store::load(&path).unwrap();
        assert_eq!(saved, lock(&archive).entries());
        assert_eq!(saved.len(), 20);
    }

    #[test]
    fn a_late_write_cannot_restore_cleared_history() {
        let directory = TempDir::new("riina-history-cleared").unwrap();
        let (archive, path) = archive(&directory);
        record(&archive, "private.mkv".into());
        lock(&archive).saving.writing = true;
        let old = Snapshot::take(&archive).unwrap();
        lock(&archive)
            .clear(&directory.path().join("preferences.json"))
            .unwrap();
        old.save().unwrap();
        // The clear must hold even if the process stops before a second write.
        assert!(playback_history_store::load(&path).unwrap().is_empty());
        write_changes(&archive);
        assert!(playback_history_store::load(&path).unwrap().is_empty());
        assert!(!lock(&archive).saving.writing);
    }

    #[test]
    fn a_late_write_cannot_restore_removed_rows_or_drop_later_visits() {
        let directory = TempDir::new("riina-history-removed").unwrap();
        let (archive, path) = archive(&directory);
        record(&archive, "keep.mkv".into());
        record(&archive, "remove.mkv".into());
        lock(&archive).saving.writing = true;
        let old = Snapshot::take(&archive).unwrap();
        lock(&archive).remove_paths(["remove.mkv"]).unwrap();
        record(&archive, "later.mkv".into());
        old.save().unwrap();
        let disk = playback_history_store::load(&path).unwrap();
        assert_eq!(disk.len(), 1);
        assert_eq!(disk[0].path, "keep.mkv");
        write_changes(&archive);
        assert_eq!(
            playback_history_store::load(&path).unwrap(),
            lock(&archive).entries()
        );
        assert_eq!(lock(&archive).entries()[0].path, "later.mkv");
    }
}
