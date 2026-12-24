//! Remembers the files of a project before and after each step, so that changes can be shown and taken back. The copies
//! live in a git store of our own; the user's repository is only read.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use anyhow::{Result, ensure};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::git::Repository;

/// New files larger than this are left out. They are mostly downloads and build results.
const MAX_FILE: u64 = 2 * 1024 * 1024;

pub struct Snapshots {
    folder: PathBuf,
    home: PathBuf,
    /// Two snapshots of the same folder at once would fight over the index.
    locks: Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>,
}

/// The store that belongs to one working copy.
pub struct Store<'a> {
    repository: &'a Repository,
    git_dir: PathBuf,
}

impl Snapshots {
    pub fn new(data: &Path, home: &Path) -> Self {
        Self { folder: data.join("snapshot"), home: home.to_owned(), locks: Mutex::default() }
    }

    pub fn store<'a>(&self, project: &str, repository: &'a Repository) -> Store<'a> {
        let hash = Sha256::digest(repository.worktree.as_os_str().as_encoded_bytes());
        let name: String = hash.iter().take(20).map(|byte| format!("{byte:02x}")).collect();
        Store { repository, git_dir: self.folder.join(project).join(name) }
    }

    /// Takes a picture of the files as they are now. Nothing depends on it, so a failure is only noted in the log.
    pub async fn take(&self, store: &Store<'_>) -> Option<String> {
        let worktree = &store.repository.worktree;
        // Such a folder would contain the store itself, and most of the disk.
        if self.home.starts_with(worktree) || self.folder.starts_with(worktree) {
            return None;
        }
        let lock = self.locks.lock().unwrap().entry(store.git_dir.clone()).or_default().clone();
        let _turn = lock.lock().await;
        let taken = store.take().await;
        taken.inspect_err(|error| tracing::warn!(%error, "no snapshot")).ok()
    }
}

impl Store<'_> {
    async fn take(&self) -> Result<String> {
        if !self.git_dir.join("HEAD").exists() {
            self.create().await?;
        }
        let ignored = format!("--exclude-from={}", self.repository.common_dir.join("info/exclude").display());
        let mut list = vec!["ls-files", "-z", "--others", "--exclude-standard"];
        if self.repository.common_dir.join("info/exclude").is_file() {
            list.push(&ignored);
        }
        let changed = self.git(["diff-files", "-z", "--name-only"], None);
        let (changed, new) = tokio::join!(changed, self.git(list, None));
        let (changed, new) = (changed?, new?);
        let small = |file: &&[u8]| {
            let path = self.repository.worktree.join(as_path(file));
            // A name that ends in a slash is a repository inside this one.
            !file.ends_with(b"/") && path.symlink_metadata().is_ok_and(|info| info.len() <= MAX_FILE)
        };
        let mut files = changed.clone();
        for file in split(&new).filter(small) {
            files.extend(file);
            files.push(0);
        }
        if !files.is_empty() {
            self.git(["update-index", "--add", "--remove", "-z", "--stdin"], Some(files)).await?;
        }
        let tree = self.git(["write-tree"], None).await?;
        Ok(String::from_utf8(tree)?.trim().to_owned())
    }

    /// The new store starts with what the repository knows already, so that the first snapshot is quick too.
    async fn create(&self) -> Result<()> {
        tokio::fs::create_dir_all(&self.git_dir).await?;
        self.git(["init", "--quiet"], None).await?;
        let objects = self.repository.common_dir.join("objects");
        let info = self.git_dir.join("objects/info");
        tokio::fs::create_dir_all(&info).await?;
        tokio::fs::write(info.join("alternates"), format!("{}\n", objects.display())).await?;
        let index = self.repository.git_dir.join("index");
        if index.exists() {
            tokio::fs::copy(index, self.git_dir.join("index")).await?;
        }
        Ok(())
    }

    /// The files that differ between two snapshots.
    pub async fn changed(&self, from: &str, to: &str) -> Vec<String> {
        if from == to {
            return vec![];
        }
        match self.git(["diff-tree", "-r", "-z", "--name-only", from, to], None).await {
            Ok(names) => split(&names).map(|name| String::from_utf8_lossy(name).into_owned()).collect(),
            Err(error) => {
                tracing::warn!(%error, "cannot compare snapshots");
                vec![]
            }
        }
    }

    async fn git(&self, args: impl IntoIterator<Item = impl AsRef<OsStr>>, input: Option<Vec<u8>>) -> Result<Vec<u8>> {
        let mut child = Command::new("git")
            .arg("--git-dir")
            .arg(&self.git_dir)
            .arg("--work-tree")
            .arg(&self.repository.worktree)
            .args(["-c", "core.autocrlf=false", "-c", "core.fsmonitor=false", "-c", "core.quotepath=false"])
            .args(args)
            .current_dir(&self.repository.worktree)
            .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
            stdin.write_all(&input).await?;
        }
        let output = child.wait_with_output().await?;
        ensure!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr).trim());
        Ok(output.stdout)
    }
}

fn split(names: &[u8]) -> impl Iterator<Item = &[u8]> {
    names.split(|byte| *byte == 0).filter(|name| !name.is_empty())
}

fn as_path(bytes: &[u8]) -> &Path {
    use std::os::unix::ffi::OsStrExt;
    Path::new(OsStr::from_bytes(bytes))
}
