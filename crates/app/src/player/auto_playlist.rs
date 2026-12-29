//! Discover playlist neighbors and filename series in the current media folder.

use crate::playlist_metadata::series::Series;
use riina_core::{Command, Phase, Playback, file_selection};
use std::{
    collections::HashSet,
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
};

type ObservedMedia = (u64, String, Options);

#[derive(Default)]
pub(crate) struct FolderDiscovery {
    last_media: Option<Arc<ObservedMedia>>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Options {
    pub(crate) append: bool,
    pub(crate) series: bool,
}

impl Options {
    pub(crate) fn for_playback(mut self, state: &Playback) -> Self {
        self.append &= state.folder_discovery_allowed;
        self
    }
}

#[derive(Clone)]
pub(crate) struct Request {
    pub(crate) generation: u64,
    media_path: PathBuf,
    current_path: String,
    active: Weak<ObservedMedia>,
    pub(crate) options: Options,
}

impl Request {
    fn cancelled(&self) -> bool {
        // Only the player owns a strong reference. Dropping or replacing it
        // retires this scan even if the same settings are enabled again.
        self.active.strong_count() == 0
    }
}

pub(crate) struct Prepared {
    pub(crate) insert: Option<Command>,
    pub(crate) series: Option<Series>,
}

impl FolderDiscovery {
    pub(crate) fn observe(&mut self, state: &Playback, options: Options) -> Option<Request> {
        let options = options.for_playback(state);
        if options == Options::default() || state.explicit_playlist || state.playlist.is_empty() {
            self.last_media = None;
            return None;
        }
        let current = state.playlist.current();
        if let Some((generation, path, previous)) = self.last_media.as_deref()
            && *generation == state.generation
            && *previous == options
            && current.is_none_or(|entry| &entry.filename == path)
        {
            return None;
        }

        // Retire the old scan even while the next file is loading.
        self.last_media = None;
        if !matches!(
            state.phase,
            Phase::Playing | Phase::Paused | Phase::Buffering
        ) {
            return None;
        }
        let current_path = current?.filename.clone();
        let media_path = crate::file_actions::local_media_path(&current_path)?;
        let media_path = std::path::absolute(media_path).ok()?;
        let identity = Arc::new((state.generation, current_path.clone(), options));
        let active = Arc::downgrade(&identity);
        self.last_media = Some(identity);
        Some(Request {
            generation: state.generation,
            media_path,
            current_path,
            active,
            options,
        })
    }
}

pub(crate) fn request_is_current(request: &Request, state: &Playback) -> bool {
    !request.cancelled()
        && !state.explicit_playlist
        && (!request.options.append || state.folder_discovery_allowed)
        && state.generation == request.generation
        && state
            .playlist
            .iter()
            .any(|entry| entry.current && entry.filename == request.current_path)
}

pub(crate) fn prepare(request: &Request, state: &Playback) -> Option<Prepared> {
    if !request_is_current(request, state) {
        return None;
    }
    let folder = request.media_path.parent()?;
    let files = read_media_files(folder, request)?;
    let insert = request
        .options
        .append
        .then(|| insertion(request, state, &files))
        .flatten();
    if request.cancelled() {
        return None;
    }
    let series = request.options.series.then(|| Series::from_files(&files));
    Some(Prepared { insert, series })
}

fn read_media_files(folder: &Path, request: &Request) -> Option<Vec<String>> {
    let mut videos = Vec::new();
    let mut audio = Vec::new();
    let mut seen = HashSet::new();
    for entry in std::fs::read_dir(folder).ok()?.flatten() {
        if request.cancelled() {
            return None;
        }
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_file() && !kind.is_symlink() {
            continue;
        }
        let Some(path) = entry.path().into_os_string().into_string().ok() else {
            continue;
        };
        // A symbolic link keeps its own name and place, as on every desktop.
        // Foundation's alias resolution would also follow it to its target.
        let (path, listed) = if kind.is_symlink() {
            (path, false)
        } else {
            let target = crate::platform::resolve_alias_path(&path);
            let listed = target == path;
            (target, listed)
        };
        // Asking about every file is slow in a large folder on a network drive.
        if !file_selection::is_supported_media(&path) || !listed && !Path::new(&path).is_file() {
            continue;
        }
        if !seen.insert(path.clone()) {
            continue;
        }
        if file_selection::is_supported_video(&path) {
            videos.push(path);
        } else {
            audio.push(path);
        }
    }
    for group in [&mut videos, &mut audio] {
        if request.cancelled() {
            return None;
        }
        sort_media(group);
    }
    Some(videos.into_iter().chain(audio).collect())
}

fn insertion(request: &Request, state: &Playback, files: &[String]) -> Option<Command> {
    let current_path = local_identity(&request.media_path);
    let mut existing = HashSet::new();
    for entry in state.playlist.iter() {
        if request.cancelled() {
            return None;
        }
        if let Some(path) = crate::file_actions::local_media_path(&entry.filename) {
            existing.insert(local_identity(&path));
        }
    }
    let mut current_seen = false;
    let mut before = Vec::new();
    let mut after = Vec::new();
    for path in files {
        if request.cancelled() {
            return None;
        }
        let identity = local_identity(Path::new(path));
        if identity == current_path {
            current_seen = true;
        } else if existing.insert(identity) {
            if current_seen {
                after.push(path.clone());
            } else {
                before.push(path.clone());
            }
        }
    }
    if !current_seen || (before.is_empty() && after.is_empty()) {
        None
    } else {
        Some(Command::InsertPlaylistFilesAroundCurrent { before, after })
    }
}

fn local_identity(path: &Path) -> PathBuf {
    // Match existing directory spellings without conflating distinct linked titles.
    if path.is_symlink() {
        let parent = path.parent().and_then(|parent| parent.canonicalize().ok());
        if let Some((parent, name)) = parent.zip(path.file_name()) {
            return parent.join(name);
        }
        return path.to_path_buf();
    }
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn sort_media(paths: &mut [String]) {
    paths.sort_by(|left, right| {
        let left_name = Path::new(left).file_name().unwrap_or(OsStr::new(left));
        let right_name = Path::new(right).file_name().unwrap_or(OsStr::new(right));
        let left_name = left_name.to_string_lossy();
        let right_name = right_name.to_string_lossy();
        crate::platform::natural_compare(&left_name, &right_name).then_with(|| left.cmp(right))
    });
}

#[cfg(test)]
#[path = "auto_playlist_tests.rs"]
mod tests;
