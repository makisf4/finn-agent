//! A per-conversation journal for create-new local files. The expected bytes
//! are hashed before the write, so restarting between publication and the
//! acknowledgment never requires replaying an uncertain write.
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const MAX_JOURNAL_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Output {
    path: PathBuf,
    resolved: PathBuf,
    bytes: u64,
    sha256: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct State {
    version: u8,
    chat: String,
    task: String,
    route: String,
    completed: Vec<Output>,
    pending: Option<Output>,
}

#[derive(Debug)]
struct Storage {
    file: PathBuf,
    // Keep an OS lock for the active task. Crashing the engine releases it.
    _lock: File,
}

impl Storage {
    fn open(data_dir: &Path, chat: &str) -> Result<Self> {
        ensure!(
            crate::desktop::valid_chat_id(chat),
            "Invalid chat identifier"
        );
        let dir = data_dir.join("LocalTasks");
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir)?;
        ensure!(
            fs::symlink_metadata(&dir)?.is_dir(),
            "Invalid task journal directory"
        );
        let dir = dir.canonicalize()?;
        let stem = chat.to_ascii_lowercase();
        let lock_path = dir.join(format!("{stem}.lock"));
        if let Some(metadata) = metadata(&lock_path)? {
            ensure!(metadata.is_file(), "Invalid task lock");
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lock = options.open(lock_path)?;
        lock.try_lock()
            .context("Another Finn process is using this conversation's interrupted task")?;
        Ok(Self {
            file: dir.join(format!("{stem}.json")),
            _lock: lock,
        })
    }

    fn save(&self, state: &State) -> Result<()> {
        let dir = self.file.parent().expect("journal has directory");
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut tmp, state)?;
        tmp.flush()?;
        ensure!(
            tmp.as_file().metadata()?.len() <= MAX_JOURNAL_BYTES,
            "Local task exceeds journal size limit"
        );
        tmp.as_file().sync_all()?;
        tmp.persist(&self.file)?;
        sync_directory(dir)
    }
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(info) => Ok(Some(info)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("Cannot inspect {}", path.display())),
    }
}

fn sync_directory(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

// Keep the caller's spelling alongside the resolved target. Compare them on
// recovery so retargeting a parent symlink cannot redirect a verification.
fn output_location(path: &Path) -> Result<PathBuf> {
    ensure!(
        path.is_absolute() && !path.components().any(|c| c == Component::ParentDir),
        "Expected an absolute local output path"
    );
    let parent = path.parent().context("Expected an output filename")?;
    let name = path.file_name().context("Expected an output filename")?;
    // write_file may create missing intermediate directories.
    let mut existing = parent;
    while metadata(existing)?.is_none() {
        existing = existing
            .parent()
            .context("Output directory has no existing ancestor")?;
    }
    let base = existing
        .canonicalize()
        .with_context(|| format!("Cannot resolve output directory {}", existing.display()))?;
    ensure!(
        base.is_dir(),
        "Invalid output directory {}",
        existing.display()
    );
    Ok(base.join(parent.strip_prefix(existing)?).join(name))
}

impl Output {
    fn matches_disk(&self) -> Result<bool> {
        ensure!(
            output_location(&self.path)? == self.resolved,
            "Output directory changed for {}",
            self.path.display()
        );
        let Some(info) = metadata(&self.resolved)? else {
            return Ok(false);
        };
        ensure!(
            info.is_file(),
            "Output is no longer a regular file: {}",
            self.path.display()
        );
        let changed = || {
            format!(
                "Output has changed since the task started: {}",
                self.path.display()
            )
        };
        ensure!(info.len() == self.bytes, "{}", changed());
        let mut hasher = Sha256::new();
        let mut file = File::open(&self.resolved)?;
        let bytes = std::io::copy(
            &mut (&mut file).take(self.bytes.saturating_add(1)),
            &mut hasher,
        )?;
        ensure!(
            bytes == self.bytes && format!("{:x}", hasher.finalize()) == self.sha256,
            "{}",
            changed()
        );
        Ok(true)
    }
}

pub(crate) struct LocalResume {
    storage: Storage,
    state: State,
}

impl LocalResume {
    pub(crate) fn start(data_dir: &Path, chat: &str, task: &str, route: &str) -> Result<Self> {
        let storage = Storage::open(data_dir, chat)?;
        ensure!(
            metadata(&storage.file)?.is_none(),
            "This chat already has an unfinished local task"
        );
        let state = State {
            version: 1,
            chat: chat.to_ascii_lowercase(),
            task: task.to_owned(),
            route: route.to_owned(),
            completed: vec![],
            pending: None,
        };
        storage.save(&state)?;
        Ok(Self { storage, state })
    }

    pub(crate) fn load(data_dir: &Path, chat: &str) -> Result<Option<Self>> {
        ensure!(
            crate::desktop::valid_chat_id(chat),
            "Invalid chat identifier"
        );
        let file = data_dir
            .join("LocalTasks")
            .join(format!("{}.json", chat.to_ascii_lowercase()));
        if metadata(&file)?.is_none() {
            return Ok(None);
        }
        let storage = Storage::open(data_dir, chat)?;
        let Some(info) = metadata(&storage.file)? else {
            return Ok(None);
        };
        ensure!(
            info.is_file() && info.len() <= MAX_JOURNAL_BYTES,
            "Invalid local task journal"
        );
        let state: State = serde_json::from_reader(File::open(&storage.file)?)?;
        ensure!(
            state.version == 1 && state.chat.eq_ignore_ascii_case(chat),
            "Invalid local task journal identity"
        );
        Ok(Some(Self { storage, state }))
    }

    pub(crate) fn task(&self) -> &str {
        &self.state.task
    }

    pub(crate) fn route(&self) -> &str {
        &self.state.route
    }

    pub(crate) fn completed_paths(&self) -> Vec<PathBuf> {
        self.state
            .completed
            .iter()
            .map(|o| o.path.clone())
            .collect()
    }

    fn commit(&mut self, next: State) -> Result<()> {
        self.storage.save(&next)?;
        self.state = next;
        Ok(())
    }

    pub(crate) fn check_targets(&self, targets: &[PathBuf]) -> Result<()> {
        ensure!(
            self.state
                .completed
                .iter()
                .chain(&self.state.pending)
                .all(|output| targets.contains(&output.path)
                    && output_location(&output.path).ok().as_ref() == Some(&output.resolved)),
            "Saved file locations do not match this task"
        );
        Ok(())
    }

    pub(crate) fn inspect(&mut self) -> Result<()> {
        for output in &self.state.completed {
            ensure!(
                output.matches_disk()?,
                "Previously verified output is missing: {}",
                output.path.display()
            );
        }
        if let Some(pending) = &self.state.pending {
            let present = pending.matches_disk()?;
            let mut next = self.state.clone();
            if present {
                next.completed.push(pending.clone());
            }
            next.pending = None;
            self.commit(next)?;
        }
        Ok(())
    }

    pub(crate) fn prepare(&mut self, path: &Path, expected_bytes: &[u8]) -> Result<()> {
        ensure!(
            self.state.pending.is_none(),
            "An earlier local write needs verification"
        );
        let resolved = output_location(path)?;
        ensure!(
            !resolved.starts_with(self.storage.file.parent().expect("journal has directory")),
            "Cannot write into the local task journal"
        );
        ensure!(
            !self.state.completed.iter().any(|o| o.resolved == resolved),
            "Output was already verified: {}",
            path.display()
        );
        ensure!(
            metadata(&resolved)?.is_none(),
            "Output already exists: {}",
            path.display()
        );
        let mut next = self.state.clone();
        next.pending = Some(Output {
            path: path.to_owned(),
            resolved,
            bytes: expected_bytes.len() as u64,
            sha256: format!("{:x}", Sha256::digest(expected_bytes)),
        });
        self.commit(next)
    }

    pub(crate) fn complete(&mut self) -> Result<()> {
        let output = self
            .state
            .pending
            .as_ref()
            .context("No local write to verify")?;
        ensure!(
            output.matches_disk()?,
            "Expected output is missing: {}",
            output.path.display()
        );
        let mut next = self.state.clone();
        next.completed
            .push(next.pending.take().expect("pending write checked"));
        self.commit(next)
    }

    pub(crate) fn finish(&self) -> Result<()> {
        fs::remove_file(&self.storage.file)?;
        sync_directory(self.storage.file.parent().expect("journal has directory"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const CHAT: &str = "01234567-abcd-0000-0000-000000000001";
    const ROUTE: &str = "openrouter:test/test";

    #[test]
    fn restart_rechecks_contents_and_reconciles_interrupted_publication() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let a = root.path().join("first.txt");
        let b = root.path().join("second.txt");
        let mut journal = LocalResume::start(&data, CHAT, "Create two files", ROUTE).unwrap();
        journal.prepare(&a, b"one").unwrap();
        fs::write(&a, b"one").unwrap();
        // Simulate process death just after the destination became visible.
        drop(journal);
        let mut journal = LocalResume::load(&data, CHAT).unwrap().unwrap();
        journal.inspect().unwrap();
        assert_eq!(journal.task(), "Create two files");
        assert_eq!(journal.route(), ROUTE);
        assert_eq!(
            journal.completed_paths().as_slice(),
            std::slice::from_ref(&a)
        );
        assert!(journal.prepare(&a, b"two").is_err());
        journal.prepare(&b, b"two").unwrap();
        drop(journal); // This time, interruption was before the write.
        let mut journal = LocalResume::load(&data, CHAT).unwrap().unwrap();
        journal.inspect().unwrap();
        journal.prepare(&b, b"two").unwrap();
        fs::write(&b, b"two").unwrap();
        journal.complete().unwrap();
        assert_eq!(journal.completed_paths(), [a.clone(), b]);
        // A same-size edit must be caught by the digest.
        fs::write(&a, b"ONE").unwrap();
        assert!(
            journal
                .inspect()
                .unwrap_err()
                .to_string()
                .contains("changed")
        );
        fs::remove_file(&a).unwrap();
        assert!(
            journal
                .inspect()
                .unwrap_err()
                .to_string()
                .contains("missing")
        );
        journal.finish().unwrap();
        drop(journal);
        assert!(LocalResume::load(&data, CHAT).unwrap().is_none());
    }

    #[test]
    fn interruption_with_different_bytes_is_never_replayed() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("output.txt");
        let mut journal = LocalResume::start(root.path(), CHAT, "Make output", ROUTE).unwrap();
        journal.prepare(&path, b"ok").unwrap();
        fs::write(&path, b"partial").unwrap();
        assert!(journal.complete().is_err());
        drop(journal);
        let mut journal = LocalResume::load(root.path(), CHAT).unwrap().unwrap();
        assert!(journal.inspect().is_err());
        assert!(journal.prepare(&path, b"ok").is_err());
        assert_eq!(fs::read(path).unwrap(), b"partial");
    }

    #[test]
    fn journal_lock_is_exclusive_and_chat_ids_are_validated() {
        let root = tempfile::tempdir().unwrap();
        assert!(LocalResume::start(root.path(), "../other", "x", ROUTE).is_err());
        let journal = LocalResume::start(root.path(), CHAT, "first", ROUTE).unwrap();
        assert!(LocalResume::load(root.path(), CHAT).is_err());
        drop(journal);
        assert!(LocalResume::start(root.path(), CHAT, "overwrite", ROUTE).is_err());
        assert!(
            LocalResume::load(root.path(), &CHAT.to_ascii_uppercase())
                .unwrap()
                .is_some()
        );
    }

    #[cfg(unix)]
    #[test]
    fn retargeted_or_symbolic_outputs_are_not_treated_as_completed() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("output.txt");
        let target = root.path().join("other.txt");
        fs::write(&target, b"same").unwrap();
        let mut journal = LocalResume::start(root.path(), CHAT, "Make output", ROUTE).unwrap();
        journal.prepare(&path, b"same").unwrap();
        symlink(&target, &path).unwrap();
        assert!(journal.inspect().is_err());
        assert!(journal.complete().is_err());
    }
}
