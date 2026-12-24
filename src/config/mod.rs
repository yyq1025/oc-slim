//! The settings that apply in a folder, collected from the user's and the project's files.

mod edit;
mod files;
pub mod settings;

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use notify_debouncer_mini::notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_mini::{DebounceEventResult, Debouncer, new_debouncer};
use serde::Serialize;
use serde_json::json;
use tokio::sync::mpsc;

use crate::error::{Error, Result};
use crate::event::{Bus, Event};
use crate::paths::Paths;
use crate::project::{Location, Projects};
pub use edit::Patch;
use files::{Files, Stamp};
use settings::Settings;

const QUIET: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Entry {
    Document {
        path: PathBuf,
        info: Box<Settings>,
    },
    /// A folder that may also hold agents, commands and skills.
    Directory {
        path: PathBuf,
    },
}

pub struct Config {
    paths: Paths,
    projects: Arc<Projects>,
    bus: Bus,
    folders: Mutex<HashMap<String, Folder>>,
    watcher: Mutex<Watcher>,
    /// Asks for another look at all files.
    look: mpsc::UnboundedSender<()>,
}

/// The settings of one folder as last read.
struct Folder {
    files: Files,
    /// Everything that was read, to notice when it changes.
    read: Vec<(PathBuf, Stamp)>,
    entries: Arc<Vec<Entry>>,
}

struct Watcher {
    inner: Debouncer<RecommendedWatcher>,
    watched: BTreeSet<PathBuf>,
}

impl Config {
    pub fn new(paths: Paths, projects: Arc<Projects>, bus: Bus) -> anyhow::Result<Arc<Self>> {
        std::fs::create_dir_all(&paths.config)?;
        let (look, mut looks) = mpsc::unbounded_channel();
        let changed = look.clone();
        let inner = new_debouncer(QUIET, move |_: DebounceEventResult| {
            let _ = changed.send(());
        })?;
        let watcher = Mutex::new(Watcher { inner, watched: BTreeSet::new() });
        let config = Arc::new(Self { paths, projects, bus, folders: Mutex::default(), watcher, look });
        let settings = Arc::downgrade(&config);
        tokio::spawn(async move {
            while looks.recv().await.is_some() {
                let Some(config) = settings.upgrade() else { return };
                config.refresh();
            }
        });
        Ok(config)
    }

    /// The settings for `directory`, least important first.
    pub async fn entries(&self, directory: &str) -> Result<Arc<Vec<Entry>>> {
        if !Path::new(directory).is_dir() {
            return Err(Error::LocationNotFound(directory.to_owned()));
        }
        let project = self.projects.resolve(directory).await?;
        self.refresh();
        let mut folders = self.folders.lock().unwrap();
        let folder = folders.entry(directory.to_owned()).or_insert_with(|| {
            let folder = Folder::load(Files::new(&self.paths, Path::new(directory), &project.id));
            self.watch(&folder);
            folder
        });
        Ok(folder.entries.clone())
    }

    /// Changes the user's own settings file and keeps its comments and layout.
    pub fn update(&self, patch: &Patch) -> Result<()> {
        edit::apply(&self.paths.config, patch)?;
        self.refresh();
        Ok(())
    }

    /// Reads again what changed since the last time, and tells about it.
    fn refresh(&self) {
        let mut folders = self.folders.lock().unwrap();
        for (directory, folder) in folders.iter_mut() {
            if folder.read.iter().all(|(file, stamp)| files::stamp(file) == *stamp) {
                continue;
            }
            let new = Folder::load(folder.files.clone());
            self.watch(&new);
            let changed = new.entries != folder.entries;
            *folder = new;
            if changed {
                let location = Location { directory: directory.clone() };
                self.bus.publish(Event::new("config.updated", json!({})).at(location));
            }
        }
    }

    fn watch(&self, folder: &Folder) {
        let mut watcher = self.watcher.lock().unwrap();
        let before = watcher.watched.len();
        for place in folder.files.watched(folder.read.iter().map(|(file, _)| file.as_path())) {
            if watcher.watched.contains(&place) {
                continue;
            }
            match watcher.inner.watcher().watch(&place, RecursiveMode::NonRecursive) {
                Ok(()) => drop(watcher.watched.insert(place)),
                Err(error) => tracing::warn!(place = %place.display(), %error, "cannot watch a settings folder"),
            }
        }
        if watcher.watched.len() > before {
            // Something may have changed between reading the files and watching them.
            let look = self.look.clone();
            tokio::spawn(async move {
                tokio::time::sleep(QUIET).await;
                let _ = look.send(());
            });
        }
    }
}

impl Folder {
    fn load(files: Files) -> Self {
        let mut read = vec![];
        let entries = Arc::new(files.load(&mut read));
        Self { files, read, entries }
    }
}
