use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use tokio::io::AsyncReadExt;
use walkdir::WalkDir;

const MAX_DIRECTORY_ENTRIES_SCANNED: usize = 10_000;
const MAX_SEARCH_ENTRIES_SCANNED: usize = 100_000;
const MAX_SEARCH_DEPTH: usize = 20;
const MAX_SEARCH_DURATION: Duration = Duration::from_secs(10);
const MAX_SEARCH_QUERY_BYTES: usize = 1024;
const MAX_PATH_BYTES: usize = 4_096;
const MAX_WRITE_CONTENT_BYTES: usize = 4 * 1024 * 1024;

#[cfg(test)]
#[derive(Clone)]
struct TraversalCancellationProbe {
    root: PathBuf,
    started: Arc<tokio::sync::Notify>,
    finished: Arc<tokio::sync::Notify>,
}

#[cfg(test)]
static TRAVERSAL_CANCELLATION_PROBE: std::sync::Mutex<Option<TraversalCancellationProbe>> =
    std::sync::Mutex::new(None);

const SENSITIVE_COMPONENTS: &[&str] = &[
    "finnfileruntime-v1",
    ".ssh",
    ".gnupg",
    ".aws",
    ".pki",
    ".kube",
    ".azure",
];
const SENSITIVE_FILES: &[&str] = &[
    ".zshrc",
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".zprofile",
    ".profile",
    ".env",
    ".netrc",
    ".npmrc",
    ".git-credentials",
];

pub fn ensure_not_sensitive(path: &Path, home: &Path) -> Result<()> {
    let path_bytes = path.as_os_str().to_string_lossy().len();
    if path_bytes > MAX_PATH_BYTES {
        bail!(
            "path is too long ({path_bytes} bytes; maximum {MAX_PATH_BYTES}); choose a shorter path"
        );
    }
    check_sensitive_path(path, home)?;
    if let Some(resolved) = resolve_existing_ancestor(path) {
        let resolved_home = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
        check_sensitive_path(&resolved, &resolved_home)?;
    }
    Ok(())
}

fn check_sensitive_path(path: &Path, home: &Path) -> Result<()> {
    let storage = crate::platform::data_dir(home);
    for ancestor in path.ancestors() {
        if ancestor
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("LocalTasks"))
            && ancestor.parent().is_some_and(|parent| {
                parent == storage
                    || crate::platform::file_identity(parent)
                        .is_some_and(|id| Some(id) == crate::platform::file_identity(&storage))
            })
        {
            bail!("access to Finn's private task checkpoints is blocked");
        }
    }
    let relative = path.strip_prefix(home).unwrap_or(path);
    let components = relative
        .components()
        .filter_map(|component| component.as_os_str().to_str())
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>();
    let sensitive_component = components
        .iter()
        .any(|name| SENSITIVE_COMPONENTS.contains(&name.as_str()));
    let sensitive_file = components
        .last()
        .is_some_and(|name| SENSITIVE_FILES.contains(&name.as_str()));
    let sensitive_library = components.starts_with(&["library".to_owned(), "keychains".to_owned()])
        || components.starts_with(&["library".to_owned(), "mail".to_owned()]);
    let linux_secret = [
        ".local/share/keyrings",
        ".config/gcloud",
        ".config/fish/config.fish",
    ]
    .iter()
    .any(|protected| relative.starts_with(protected));
    if sensitive_component || sensitive_file || sensitive_library || linux_secret {
        bail!(
            "access to protected credential/configuration path is blocked: {}",
            path.display()
        );
    }
    Ok(())
}

pub(super) fn resolve_existing_ancestor(path: &Path) -> Option<PathBuf> {
    let mut ancestor = path;
    let mut suffix = Vec::<OsString>::new();
    while !ancestor.exists() {
        suffix.push(ancestor.file_name()?.to_os_string());
        ancestor = ancestor.parent()?;
    }
    let mut resolved = std::fs::canonicalize(ancestor).ok()?;
    for component in suffix.iter().rev() {
        resolved.push(component);
    }
    Some(resolved)
}

pub fn resolve_path(raw: &str, home: &Path) -> PathBuf {
    let path = if raw == "~" {
        home.to_path_buf()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home.join(rest)
    } else {
        let path = PathBuf::from(raw);
        if path.is_absolute() {
            path
        } else {
            home.join(path)
        }
    };
    normalize_lexically(&path)
}

fn normalize_lexically(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            _ => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

pub async fn path_status(path: &Path) -> Result<String> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) => {
            let kind = if metadata.file_type().is_symlink() {
                "symlink"
            } else if metadata.is_dir() {
                "directory"
            } else if metadata.is_file() {
                "file"
            } else {
                "other"
            };
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |duration| duration.as_secs());
            Ok(format!(
                "exists: true\ntype: {kind}\npath: {}\nsize_bytes: {}\nmodified_unix: {modified}",
                path.display(),
                metadata.len()
            ))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(format!("exists: false\npath: {}", path.display()))
        }
        Err(error) => Err(error).with_context(|| format!("cannot inspect {}", path.display())),
    }
}

pub async fn list_directory(path: &Path, limit: usize) -> Result<String> {
    list_directory_with_budget(path, limit, MAX_DIRECTORY_ENTRIES_SCANNED).await
}

async fn list_directory_with_budget(
    path: &Path,
    limit: usize,
    scan_budget: usize,
) -> Result<String> {
    let limit = limit.clamp(1, 500);
    let scan_budget = scan_budget.max(1);
    let mut reader = tokio::fs::read_dir(path)
        .await
        .with_context(|| format!("cannot list {}", path.display()))?;
    let mut entries = BinaryHeap::with_capacity(limit);
    let mut scanned = 0;
    let mut exhausted_budget = false;
    while let Some(entry) = reader.next_entry().await? {
        if scanned == scan_budget {
            exhausted_budget = true;
            break;
        }
        scanned += 1;
        let metadata = entry.metadata().await?;
        let kind = if metadata.is_dir() { "dir" } else { "file" };
        retain_smallest(&mut entries, (kind, entry.path(), metadata.len()), limit);
    }
    // Directories first, then files, each alphabetical by path. Sorting on the
    // tuple keeps sizes numeric instead of comparing them as strings.
    let entries = entries.into_sorted_vec();
    let output = if entries.is_empty() {
        "directory is empty".to_owned()
    } else {
        entries
            .iter()
            .map(|(kind, path, size)| format!("{kind}\t{size}\t{}", path.display()))
            .collect::<Vec<_>>()
            .join("\n")
    };
    Ok(append_scan_notice(output, exhausted_budget, scan_budget))
}

pub async fn find_files(
    root: &Path,
    query: &str,
    max_depth: usize,
    limit: usize,
) -> Result<String> {
    validate_search_query(query)?;
    let root = root.to_path_buf();
    let query = query.to_ascii_lowercase();
    let max_depth = max_depth.clamp(1, MAX_SEARCH_DEPTH);
    let limit = limit.clamp(1, 500);
    let cancellation = Arc::new(AtomicBool::new(false));
    let cancel_on_drop = CancelTraversalOnDrop(Arc::clone(&cancellation));
    let budget = TraversalBudget::new(
        MAX_SEARCH_ENTRIES_SCANNED,
        MAX_SEARCH_DURATION,
        cancellation,
    );
    #[cfg(test)]
    let cancellation_probe = TRAVERSAL_CANCELLATION_PROBE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .filter(|probe| probe.root == root)
        .cloned();

    let result = tokio::task::spawn_blocking(move || {
        #[cfg(test)]
        if let Some(probe) = cancellation_probe.as_ref() {
            probe.started.notify_one();
            while !budget.cancellation.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let result = find_files_with_control(&root, &query, max_depth, limit, &budget);
        #[cfg(test)]
        if let Some(probe) = cancellation_probe.as_ref() {
            probe.finished.notify_one();
        }
        result
    })
    .await?;
    drop(cancel_on_drop);
    result
}

fn validate_search_query(query: &str) -> Result<()> {
    if query.trim().is_empty() {
        bail!("find_files query must not be empty; provide part of a file or folder name");
    }
    if query.len() > MAX_SEARCH_QUERY_BYTES {
        bail!(
            "find_files query is {} bytes; shorten it to {MAX_SEARCH_QUERY_BYTES} bytes or fewer",
            query.len()
        );
    }
    if query.chars().any(char::is_control) {
        bail!("find_files query contains unsupported control characters; remove them and retry");
    }
    Ok(())
}

pub async fn find_large_files(root: &Path, min_size_mb: u64, limit: usize) -> Result<String> {
    let root = root.to_path_buf();
    let min_size_bytes = min_size_mb.clamp(1, 1_048_576).saturating_mul(1_048_576);
    let limit = limit.clamp(1, 500);
    let cancellation = Arc::new(AtomicBool::new(false));
    let cancel_on_drop = CancelTraversalOnDrop(Arc::clone(&cancellation));
    let budget = TraversalBudget::new(
        MAX_SEARCH_ENTRIES_SCANNED,
        MAX_SEARCH_DURATION,
        cancellation,
    );

    let result = tokio::task::spawn_blocking(move || {
        find_large_files_with_control(&root, min_size_bytes, limit, MAX_SEARCH_DEPTH, &budget)
    })
    .await?;
    drop(cancel_on_drop);
    result
}

pub async fn read_file(path: &Path, max_bytes: usize) -> Result<String> {
    let max_bytes = max_bytes.clamp(1, 1_000_000);
    let metadata = tokio::fs::symlink_metadata(path)
        .await
        .with_context(|| format!("cannot inspect {} before reading", path.display()))?;
    if !metadata.file_type().is_file() {
        bail!("refusing to read a non-regular file: {}", path.display());
    }

    let file = tokio::fs::File::open(path)
        .await
        .with_context(|| format!("cannot read {}", path.display()))?;
    let opened_metadata = file
        .metadata()
        .await
        .with_context(|| format!("cannot inspect opened file {}", path.display()))?;
    if !opened_metadata.file_type().is_file() {
        bail!("refusing to read a non-regular file: {}", path.display());
    }

    let read_limit = max_bytes.saturating_add(1);
    let mut bytes = Vec::with_capacity(read_limit);
    file.take(read_limit as u64)
        .read_to_end(&mut bytes)
        .await
        .with_context(|| format!("cannot read {}", path.display()))?;
    let truncated = bytes.len() > max_bytes;
    // Back the cut off to a UTF-8 character boundary so lossy decoding does not
    // split a multi-byte sequence and emit replacement characters at the edge.
    let mut end = bytes.len().min(max_bytes);
    while end > 0 && end < bytes.len() && !is_utf8_char_boundary(bytes[end]) {
        end -= 1;
    }
    let mut text = String::from_utf8_lossy(&bytes[..end]).into_owned();
    if truncated {
        text.push_str("\n[truncated]");
    }
    Ok(text)
}

#[cfg(test)]
fn find_files_with_budget(
    root: &Path,
    query: &str,
    max_depth: usize,
    limit: usize,
    scan_budget: usize,
) -> Result<String> {
    let budget = TraversalBudget::new(
        scan_budget.max(1),
        MAX_SEARCH_DURATION,
        Arc::new(AtomicBool::new(false)),
    );
    find_files_with_control(root, query, max_depth, limit, &budget)
}

fn find_files_with_control(
    root: &Path,
    query: &str,
    max_depth: usize,
    limit: usize,
    budget: &TraversalBudget,
) -> Result<String> {
    if !root.is_dir() {
        bail!("search root is not a directory: {}", root.display());
    }
    let mut matches = BinaryHeap::with_capacity(limit);
    let mut match_count = 0_usize;
    let mut scanned = 0;
    let mut stopped = None;
    let mut walker = WalkDir::new(root)
        .max_depth(max_depth)
        .follow_links(false)
        .into_iter();
    loop {
        if let Some(reason) = budget.interruption() {
            stopped = Some(reason);
            break;
        }
        if scanned == budget.max_entries {
            stopped = Some(TraversalStop::EntryLimit);
            break;
        }
        let Some(result) = walker.next() else {
            break;
        };
        let entry = match result {
            Ok(entry) if entry.depth() == 0 => continue,
            Ok(entry) => Some(entry),
            Err(_) => None,
        };
        scanned += 1;
        if let Some(reason) = budget.interruption() {
            stopped = Some(reason);
            break;
        }
        let Some(entry) = entry else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name.contains(query) {
            match_count = match_count.saturating_add(1);
            let kind = if entry.file_type().is_dir() {
                "dir"
            } else {
                "file"
            };
            retain_smallest(&mut matches, (kind, entry.path().to_path_buf()), limit);
        }
    }
    let omitted_matches = match_count.saturating_sub(matches.len());
    let matches = matches.into_sorted_vec();
    let output = if matches.is_empty() {
        "no matches".to_owned()
    } else {
        matches
            .into_iter()
            .map(|(kind, path)| format!("{kind}\t{}", path.display()))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let output = append_result_limit_notice(output, limit, omitted_matches);
    Ok(append_traversal_notice(output, stopped, budget, scanned))
}

#[cfg(test)]
fn find_large_files_with_budget(
    root: &Path,
    min_size_bytes: u64,
    limit: usize,
    max_depth: usize,
    scan_budget: usize,
) -> Result<String> {
    let budget = TraversalBudget::new(
        scan_budget.max(1),
        MAX_SEARCH_DURATION,
        Arc::new(AtomicBool::new(false)),
    );
    find_large_files_with_control(root, min_size_bytes, limit, max_depth, &budget)
}

fn find_large_files_with_control(
    root: &Path,
    min_size_bytes: u64,
    limit: usize,
    max_depth: usize,
    budget: &TraversalBudget,
) -> Result<String> {
    if !root.is_dir() {
        bail!("search root is not a directory: {}", root.display());
    }
    // Reverse(size) makes larger files sort first; paths break equal-size ties
    // alphabetically. The heap retains only the best `limit` candidates.
    let mut matches = BinaryHeap::with_capacity(limit);
    let mut match_count = 0_usize;
    let mut scanned = 0;
    let mut stopped = None;
    let mut walker = WalkDir::new(root)
        .max_depth(max_depth)
        .follow_links(false)
        .into_iter();
    loop {
        if let Some(reason) = budget.interruption() {
            stopped = Some(reason);
            break;
        }
        if scanned == budget.max_entries {
            stopped = Some(TraversalStop::EntryLimit);
            break;
        }
        let Some(result) = walker.next() else {
            break;
        };
        let entry = match result {
            Ok(entry) if entry.depth() == 0 => continue,
            Ok(entry) => Some(entry),
            Err(_) => None,
        };
        scanned += 1;
        if let Some(reason) = budget.interruption() {
            stopped = Some(reason);
            break;
        }
        let Some(entry) = entry else {
            continue;
        };
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if let Some(reason) = budget.interruption() {
            stopped = Some(reason);
            break;
        }
        let size = metadata.len();
        if size > min_size_bytes {
            match_count = match_count.saturating_add(1);
            retain_smallest(
                &mut matches,
                (Reverse(size), entry.path().to_path_buf()),
                limit,
            );
        }
    }
    let omitted_matches = match_count.saturating_sub(matches.len());
    let matches = matches.into_sorted_vec();
    let output = if matches.is_empty() {
        "no matches".to_owned()
    } else {
        matches
            .into_iter()
            .map(|(Reverse(size), path)| {
                format!("{:.1} MiB\t{}", size as f64 / 1_048_576.0, path.display())
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let output = append_result_limit_notice(output, limit, omitted_matches);
    Ok(append_traversal_notice(output, stopped, budget, scanned))
}

struct CancelTraversalOnDrop(Arc<AtomicBool>);

impl Drop for CancelTraversalOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

struct TraversalBudget {
    max_entries: usize,
    deadline: Instant,
    cancellation: Arc<AtomicBool>,
}

impl TraversalBudget {
    fn new(max_entries: usize, duration: Duration, cancellation: Arc<AtomicBool>) -> Self {
        Self {
            max_entries: max_entries.max(1),
            deadline: Instant::now() + duration,
            cancellation,
        }
    }

    fn interruption(&self) -> Option<TraversalStop> {
        if self.cancellation.load(Ordering::Acquire) {
            Some(TraversalStop::Cancelled)
        } else if Instant::now() >= self.deadline {
            Some(TraversalStop::Deadline)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy)]
enum TraversalStop {
    EntryLimit,
    Deadline,
    Cancelled,
}

fn retain_smallest<T: Ord>(heap: &mut BinaryHeap<T>, candidate: T, limit: usize) {
    if heap.len() < limit {
        heap.push(candidate);
    } else if heap.peek().is_some_and(|worst| candidate < *worst) {
        heap.pop();
        heap.push(candidate);
    }
}

fn append_scan_notice(output: String, exhausted_budget: bool, scan_budget: usize) -> String {
    if exhausted_budget {
        format!("{output}\n[scan stopped after {scan_budget} entries; results may be incomplete]")
    } else {
        output
    }
}

fn append_traversal_notice(
    output: String,
    stopped: Option<TraversalStop>,
    budget: &TraversalBudget,
    scanned: usize,
) -> String {
    match stopped {
        Some(TraversalStop::EntryLimit) => append_scan_notice(output, true, budget.max_entries),
        Some(TraversalStop::Deadline) => format!(
            "{output}\n[scan stopped after reaching the time budget; {scanned} entries scanned; results may be incomplete]"
        ),
        Some(TraversalStop::Cancelled) => format!(
            "{output}\n[scan stopped after cancellation; {scanned} entries scanned; results may be incomplete]"
        ),
        None => output,
    }
}

fn append_result_limit_notice(output: String, limit: usize, omitted_matches: usize) -> String {
    if omitted_matches == 0 {
        output
    } else {
        let noun = if omitted_matches == 1 {
            "match"
        } else {
            "matches"
        };
        format!(
            "{output}\n[results truncated to {limit} matches; {omitted_matches} additional {noun} omitted]"
        )
    }
}

/// True if `byte` is the start of a UTF-8 code point (or ASCII). Continuation
/// bytes have the top two bits set to `10`.
fn is_utf8_char_boundary(byte: u8) -> bool {
    (byte as i8) >= -0x40
}

pub async fn write_file(path: &Path, content: &str, overwrite: bool) -> Result<String> {
    if content.len() > MAX_WRITE_CONTENT_BYTES {
        bail!(
            "write_file content is too large ({} bytes; maximum {MAX_WRITE_CONTENT_BYTES}); split the content into smaller files",
            content.len()
        );
    }
    if path.exists() && !overwrite {
        bail!(
            "a file already exists at {} and was not replaced because the task did not request overwriting it; if the user asked to replace it, retry with overwrite set to true, otherwise choose a different path",
            path.display()
        );
    }
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let destination = path.to_path_buf();
    let bytes = content.as_bytes().to_vec();
    tokio::task::spawn_blocking(move || -> Result<()> {
        use std::io::Write;
        let parent = destination.parent().context("file path has no parent")?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        if overwrite {
            match std::fs::symlink_metadata(&destination) {
                Ok(metadata) => {
                    if !metadata.file_type().is_file() {
                        bail!(
                            "refusing to replace a directory or symlink: {}",
                            destination.display()
                        );
                    }
                    temporary
                        .as_file()
                        .set_permissions(metadata.permissions())?;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        temporary.write_all(&bytes)?;
        temporary.as_file().sync_all()?;
        if overwrite {
            temporary
                .persist(&destination)
                .map_err(|error| error.error)?;
        } else {
            temporary
                .persist_noclobber(&destination)
                .map_err(|error| error.error)?;
        }
        Ok(())
    })
    .await?
    .with_context(|| format!("cannot write {}", path.display()))?;
    Ok(format!(
        "status: complete\npath: {}\nbytes: {}",
        path.display(),
        content.len()
    ))
}

pub async fn create_directory(path: &Path) -> Result<String> {
    tokio::fs::create_dir_all(path)
        .await
        .with_context(|| format!("cannot create {}", path.display()))?;
    Ok(format!("status: complete\npath: {}", path.display()))
}

pub async fn move_to_trash(path: &Path, home: &Path) -> Result<String> {
    let metadata = tokio::fs::symlink_metadata(path)
        .await
        .with_context(|| format!("cannot trash missing path {}", path.display()))?;
    validate_trash_target(path, home)?;
    let kind = if metadata.is_dir() {
        "directory"
    } else {
        "file"
    };

    #[cfg(windows)]
    {
        ensure_windows_recyclable_path(path)?;
        let target = path.to_path_buf();
        tokio::task::spawn_blocking(move || recycle_on_windows(&target))
            .await
            .context("Windows Recycle Bin operation did not complete")??;
        Ok(format!(
            "status: complete\naction: moved {kind} to Recycle Bin\nfrom: {}",
            path.display()
        ))
    }

    #[cfg(target_os = "linux")]
    return move_to_linux_trash(path, home, kind).await;

    #[cfg(target_os = "macos")]
    move_to_directory_trash(path, &home.join(".Trash"), kind).await
}

fn validate_trash_target(path: &Path, home: &Path) -> Result<()> {
    if !path.is_absolute() {
        bail!("refusing to trash a non-absolute path: {}", path.display());
    }
    if path.file_name().is_none() || path.parent().is_none() {
        bail!("refusing to trash a protected root: {}", path.display());
    }
    let protected = [
        home.to_path_buf(),
        crate::platform::user_dir(home, "Desktop"),
        crate::platform::user_dir(home, "Documents"),
        crate::platform::user_dir(home, "Downloads"),
        crate::platform::user_dir(home, "Pictures"),
    ];
    if protected.iter().any(|root| path == root) {
        bail!("refusing to trash a protected root: {}", path.display());
    }
    #[cfg(windows)]
    {
        let target_identity = crate::platform::file_identity(path);
        if target_identity.is_some() {
            for protected in &protected {
                if target_identity == crate::platform::file_identity(protected) {
                    bail!("refusing to trash a protected root: {}", path.display());
                }
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
async fn move_to_linux_trash(path: &Path, home: &Path, kind: &str) -> Result<String> {
    use std::process::Stdio;
    use std::time::Duration;
    use tokio::process::Command;
    use tokio::time::timeout;

    let data_home = crate::platform::linux_data_home(home);
    let output = timeout(
        Duration::from_secs(30),
        Command::new("/usr/bin/gio")
            .arg("trash")
            .arg("--")
            .arg(path)
            .env("HOME", home)
            .env("XDG_DATA_HOME", &data_home)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .context("desktop Trash operation timed out; check Trash before retrying")?
    .context(
        "cannot start gio; install glib2 (Arch) or libglib2.0-bin (Debian/Ubuntu) for desktop Trash",
    )?;
    if !output.status.success() {
        bail!(
            "desktop Trash operation failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    match tokio::fs::symlink_metadata(path).await {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).context("cannot verify source removal after Trash operation");
        }
        Ok(_) => bail!(
            "Trash reported success but the source path still exists: {}",
            path.display()
        ),
    }
    Ok(format!(
        "status: complete\naction: moved {kind} to desktop Trash\nfrom: {}",
        path.display()
    ))
}

#[cfg(target_os = "macos")]
async fn move_to_directory_trash(path: &Path, trash: &Path, kind: &str) -> Result<String> {
    tokio::fs::create_dir_all(trash).await?;
    let name = path
        .file_name()
        .context("cannot trash a path without a file name")?
        .to_string_lossy();
    let mut destination = trash.join(name.as_ref());
    let mut suffix = 1_u32;
    while destination.exists() {
        destination = trash.join(format!("{name} {suffix}"));
        suffix += 1;
    }

    if let Err(error) = tokio::fs::rename(path, &destination).await {
        if error.kind() == std::io::ErrorKind::CrossesDevices {
            bail!(
                "cannot move {} to Trash: it is on a different volume than the user's Trash folder. Finn does not copy across volumes for deletion; the user can remove it manually in Finder.",
                path.display()
            );
        }
        return Err(error).with_context(|| {
            format!(
                "cannot move {} to {}",
                path.display(),
                destination.display()
            )
        });
    }
    Ok(format!(
        "status: complete\naction: moved {kind} to Trash\nfrom: {}\nto: {}",
        path.display(),
        destination.display()
    ))
}

#[cfg(windows)]
fn ensure_windows_recyclable_path(path: &Path) -> Result<()> {
    use std::os::windows::fs::MetadataExt;
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, GetDriveTypeW};
    use windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED;

    if !path.is_absolute() {
        bail!(
            "Windows Recycle Bin requires an absolute local fixed-drive path: {}",
            path.display()
        );
    }
    let drive_letter = match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(letter) => letter,
            _ => bail!(
                "Windows Recycle Bin refuses UNC, device, and verbatim paths: {}",
                path.display()
            ),
        },
        _ => bail!(
            "Windows Recycle Bin requires an absolute local fixed-drive path: {}",
            path.display()
        ),
    };
    let root = [
        u16::from(drive_letter),
        u16::from(b':'),
        u16::from(b'\\'),
        0,
    ];
    let drive_type = unsafe { GetDriveTypeW(root.as_ptr()) };
    if drive_type != DRIVE_FIXED {
        bail!(
            "Windows Recycle Bin is limited to local fixed drives; {} is on drive type {drive_type}",
            path.display()
        );
    }
    for ancestor in path.ancestors() {
        let metadata = std::fs::symlink_metadata(ancestor)
            .with_context(|| format!("cannot validate {} for recycling", ancestor.display()))?;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            bail!(
                "refusing to recycle a path through a reparse point: {}",
                ancestor.display()
            );
        }
    }
    Ok(())
}

#[cfg(windows)]
fn recycle_on_windows(path: &Path) -> Result<()> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        FOF_NO_UI, FOF_NORECURSEREPARSE, FOFX_EARLYFAILURE, FOFX_NOCOPYHOOKS, FOFX_RECYCLEONDELETE,
        FileOperation, IFileOperation, IShellItem, SHCreateItemFromParsingName,
    };
    use windows::core::PCWSTR;

    struct ComApartment;
    impl Drop for ComApartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    let status = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    status
        .ok()
        .context("cannot initialize COM for Windows Recycle Bin")?;
    let _apartment = ComApartment;

    let operation: IFileOperation = unsafe {
        CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)
            .context("cannot create Windows file operation")?
    };
    unsafe {
        operation
            .SetOperationFlags(
                FOF_NO_UI
                    | FOF_NORECURSEREPARSE
                    | FOFX_EARLYFAILURE
                    | FOFX_NOCOPYHOOKS
                    | FOFX_RECYCLEONDELETE,
            )
            .context("cannot require Windows Recycle Bin semantics")?;
    }

    let wide_path = windows_shell_path(path)?;
    let item: IShellItem = unsafe {
        SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None)
            .with_context(|| format!("cannot open {} as a Windows shell item", path.display()))?
    };
    unsafe {
        operation
            .DeleteItem(&item, None)
            .with_context(|| format!("cannot queue {} for recycling", path.display()))?;
        operation
            .PerformOperations()
            .with_context(|| format!("cannot recycle {}", path.display()))?;
        if operation
            .GetAnyOperationsAborted()
            .context("cannot verify Windows Recycle Bin result")?
            .as_bool()
        {
            bail!("Windows Recycle Bin operation was aborted");
        }
    }
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Ok(_) => bail!(
            "Windows reported success but the source still exists: {}",
            path.display()
        ),
        Err(error) => Err(error)
            .with_context(|| format!("cannot verify that {} was recycled", path.display())),
    }
}

#[cfg(windows)]
fn windows_shell_path(path: &Path) -> Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;

    let mut wide_path = path.as_os_str().encode_wide().collect::<Vec<_>>();
    if wide_path.contains(&0) {
        bail!("Windows path contains an embedded null character");
    }
    wide_path.push(0);
    Ok(wide_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(windows))]
    #[tokio::test]
    async fn creates_checks_reads_and_trashes_files() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let target = home.join("Desktop").join("SampleProject");
        let file = target.join("note.txt");

        create_directory(&target).await.unwrap();
        write_file(&file, "hello", false).await.unwrap();

        assert!(path_status(&target).await.unwrap().contains("exists: true"));
        assert_eq!(read_file(&file, 100).await.unwrap(), "hello");

        let result = move_to_trash(&target, home).await.unwrap();
        assert!(result.contains("status: complete"));
        assert!(!target.exists());
        #[cfg(target_os = "macos")]
        assert!(home.join(".Trash").join("SampleProject").exists());
        #[cfg(target_os = "linux")]
        assert!(home.join(".local/share/Trash/files/SampleProject").exists());
    }

    #[tokio::test]
    async fn concurrent_fresh_writes_never_replace_each_other() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("note.txt");
        let (first, second) = tokio::join!(
            write_file(&path, "first", false),
            write_file(&path, "second", false),
        );
        assert_ne!(first.is_ok(), second.is_ok());
        let expected = if first.is_ok() { "first" } else { "second" };
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn atomic_overwrite_preserves_permissions_and_rejects_symlinks() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("note.txt");
        write_file(&file, "original", false).await.unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
        write_file(&file, "updated", true).await.unwrap();
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o640
        );
        let alias = temp.path().join("alias.txt");
        std::os::unix::fs::symlink(&file, &alias).unwrap();
        assert!(write_file(&alias, "wrong", true).await.is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "updated");
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 2);
    }

    #[tokio::test]
    async fn write_file_reports_actionable_error_for_existing_file() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("note.txt");
        write_file(&file, "first", false).await.unwrap();

        let error = write_file(&file, "second", false)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("already exists"));
        assert!(error.contains("overwrite set to true"));
        // The original content must be untouched by a refused write.
        assert_eq!(read_file(&file, 100).await.unwrap(), "first");

        // With overwrite the write proceeds.
        write_file(&file, "second", true).await.unwrap();
        assert_eq!(read_file(&file, 100).await.unwrap(), "second");
    }

    #[tokio::test]
    async fn write_file_rejects_content_over_handler_limit() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("oversized.txt");
        let content = "x".repeat(MAX_WRITE_CONTENT_BYTES + 1);

        let error = write_file(&file, &content, false)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("content is too large"));
        assert!(error.contains("split the content into smaller files"));
        assert!(!file.exists());
    }

    #[tokio::test]
    async fn lists_directories_before_files_with_numeric_sizes() {
        let temp = tempfile::tempdir().unwrap();
        tokio::fs::create_dir(temp.path().join("zeta-dir"))
            .await
            .unwrap();
        tokio::fs::write(temp.path().join("alpha.txt"), vec![0_u8; 1000])
            .await
            .unwrap();
        tokio::fs::write(temp.path().join("beta.txt"), vec![0_u8; 9])
            .await
            .unwrap();

        let listing = list_directory(temp.path(), 10).await.unwrap();
        let lines: Vec<&str> = listing.lines().collect();
        // Directories sort before files regardless of name, and files sort by
        // path, not by their sizes compared as strings ("1000" vs "9").
        assert!(lines[0].starts_with("dir\t") && lines[0].ends_with("zeta-dir"));
        assert!(lines[1].starts_with("file\t1000\t") && lines[1].ends_with("alpha.txt"));
        assert!(lines[2].starts_with("file\t9\t") && lines[2].ends_with("beta.txt"));

        let truncated = list_directory(temp.path(), 1).await.unwrap();
        assert_eq!(truncated.lines().count(), 1);
    }

    #[tokio::test]
    async fn directory_listing_stops_at_its_scan_budget() {
        let temp = tempfile::tempdir().unwrap();
        for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
            tokio::fs::write(temp.path().join(name), b"x")
                .await
                .unwrap();
        }

        let listing = list_directory_with_budget(temp.path(), 2, 3).await.unwrap();
        assert_eq!(listing.lines().count(), 3);
        assert!(listing.contains("[scan stopped after 3 entries; results may be incomplete]"));
    }

    #[tokio::test]
    async fn finds_named_items() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("Reports");
        tokio::fs::create_dir_all(&target).await.unwrap();
        tokio::fs::write(target.join("invoice-june.pdf"), b"pdf")
            .await
            .unwrap();

        let result = find_files(temp.path(), "invoice", 5, 10).await.unwrap();
        assert!(result.contains("invoice-june.pdf"));
    }

    #[tokio::test]
    async fn find_files_rejects_unbounded_or_control_character_queries_before_traversal() {
        let temp = tempfile::tempdir().unwrap();
        for query in ["", "   ", "invoice\nsecret"] {
            let error = find_files(temp.path(), query, 5, 10)
                .await
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("must not be empty")
                    || error.contains("unsupported control characters"),
                "{error}"
            );
        }

        let error = find_files(temp.path(), &"q".repeat(MAX_SEARCH_QUERY_BYTES + 1), 5, 10)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("1024 bytes or fewer"));
    }

    #[tokio::test]
    async fn file_search_has_bounded_traversal_depth_and_result_storage() {
        let temp = tempfile::tempdir().unwrap();
        for name in ["match-c.txt", "match-a.txt", "match-b.txt", "match-d.txt"] {
            tokio::fs::write(temp.path().join(name), b"x")
                .await
                .unwrap();
        }
        let shallow = temp.path().join("one/two");
        tokio::fs::create_dir_all(&shallow).await.unwrap();
        tokio::fs::write(shallow.join("deep-match.txt"), b"x")
            .await
            .unwrap();

        let bounded = find_files_with_budget(temp.path(), "match", 1, 2, 3).unwrap();
        assert!(bounded.lines().count() <= 4);
        assert!(bounded.contains("[scan stopped after 3 entries; results may be incomplete]"));
        assert!(!bounded.contains("deep-match.txt"));

        let result_limited = find_files_with_budget(temp.path(), "match", 1, 2, 100).unwrap();
        assert!(
            result_limited
                .contains("[results truncated to 2 matches; 2 additional matches omitted]")
        );

        let depth_limited = find_files_with_budget(temp.path(), "deep-match", 2, 10, 100).unwrap();
        assert_eq!(depth_limited, "no matches");
    }

    #[test]
    fn file_search_reports_deadline_and_cancellation_as_incomplete() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("match.txt"), b"x").unwrap();

        let deadline_budget =
            TraversalBudget::new(100, Duration::ZERO, Arc::new(AtomicBool::new(false)));
        let deadline_result =
            find_files_with_control(temp.path(), "match", 2, 10, &deadline_budget).unwrap();
        assert!(deadline_result.starts_with("no matches\n"));
        assert!(deadline_result.contains("time budget"));
        assert!(deadline_result.contains("results may be incomplete"));

        let cancellation = Arc::new(AtomicBool::new(true));
        let cancelled_budget = TraversalBudget::new(100, Duration::from_secs(1), cancellation);
        let cancelled_result =
            find_files_with_control(temp.path(), "match", 2, 10, &cancelled_budget).unwrap();
        assert!(cancelled_result.starts_with("no matches\n"));
        assert!(cancelled_result.contains("scan stopped after cancellation"));
        assert!(cancelled_result.contains("results may be incomplete"));
    }

    #[test]
    fn dropping_traversal_guard_signals_blocking_worker() {
        let cancellation = Arc::new(AtomicBool::new(false));
        {
            let _guard = CancelTraversalOnDrop(Arc::clone(&cancellation));
            assert!(!cancellation.load(Ordering::Acquire));
        }
        assert!(cancellation.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn aborting_async_find_stops_its_blocking_worker() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("match.txt"), b"x").unwrap();
        let started = Arc::new(tokio::sync::Notify::new());
        let finished = Arc::new(tokio::sync::Notify::new());
        *TRAVERSAL_CANCELLATION_PROBE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(TraversalCancellationProbe {
                root: temp.path().to_path_buf(),
                started: Arc::clone(&started),
                finished: Arc::clone(&finished),
            });

        let root = temp.path().to_path_buf();
        let task = tokio::spawn(async move { find_files(&root, "match", 2, 10).await });
        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .expect("blocking traversal worker should start");

        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        tokio::time::timeout(Duration::from_secs(2), finished.notified())
            .await
            .expect("blocking traversal worker should observe cancellation and finish");
        *TRAVERSAL_CANCELLATION_PROBE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    #[tokio::test]
    async fn finds_large_files_sorted_largest_first() {
        let temp = tempfile::tempdir().unwrap();
        let small = temp.path().join("small.bin");
        let medium = temp.path().join("medium.bin");
        let large = temp.path().join("large.bin");
        tokio::fs::write(&small, vec![0_u8; 512 * 1024])
            .await
            .unwrap();
        tokio::fs::write(&medium, vec![0_u8; 2 * 1024 * 1024])
            .await
            .unwrap();
        tokio::fs::write(&large, vec![0_u8; 3 * 1024 * 1024])
            .await
            .unwrap();

        let result = find_large_files(temp.path(), 1, 10).await.unwrap();
        let large_index = result.find("large.bin").unwrap();
        let medium_index = result.find("medium.bin").unwrap();
        assert!(large_index < medium_index);
        assert!(!result.contains("small.bin"));
    }

    #[tokio::test]
    async fn large_file_search_retains_only_the_requested_top_results() {
        let temp = tempfile::tempdir().unwrap();
        for (name, size) in [("first.bin", 2), ("largest.bin", 4), ("middle.bin", 3)] {
            let file = std::fs::File::create(temp.path().join(name)).unwrap();
            file.set_len(size * 1_048_576).unwrap();
        }

        let result = find_large_files_with_budget(temp.path(), 1_048_576, 2, 4, 100).unwrap();
        assert!(result.contains("largest.bin"));
        assert!(result.contains("middle.bin"));
        assert!(!result.contains("first.bin"));
        assert_eq!(result.lines().count(), 3);
        assert!(result.contains("[results truncated to 2 matches; 1 additional match omitted]"));

        let bounded = find_large_files_with_budget(temp.path(), 1_048_576, 2, 4, 2).unwrap();
        assert!(bounded.contains("[scan stopped after 2 entries; results may be incomplete]"));
        assert!(bounded.lines().count() <= 3);
    }

    #[tokio::test]
    async fn protects_desktop_root_from_trash() {
        let temp = tempfile::tempdir().unwrap();
        let desktop = temp.path().join("Desktop");
        tokio::fs::create_dir_all(&desktop).await.unwrap();
        assert!(move_to_trash(&desktop, temp.path()).await.is_err());
    }

    #[test]
    fn trash_validation_rejects_roots_and_relative_paths() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        assert!(validate_trash_target(home, home).is_err());
        assert!(validate_trash_target(&home.join("Desktop"), home).is_err());
        assert!(validate_trash_target(Path::new("relative.txt"), home).is_err());
        assert!(validate_trash_target(&home.join("note.txt"), home).is_ok());
        let filesystem_root = home.ancestors().last().unwrap();
        assert!(validate_trash_target(filesystem_root, home).is_err());
    }

    #[tokio::test]
    async fn trashing_a_missing_target_fails_without_side_effects() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("missing.txt");
        let error = move_to_trash(&missing, temp.path())
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("cannot trash missing path"));
        #[cfg(target_os = "macos")]
        assert!(!temp.path().join(".Trash").exists());
        #[cfg(target_os = "linux")]
        assert!(!temp.path().join(".local/share/Trash").exists());
    }

    #[cfg(windows)]
    #[test]
    fn windows_recycle_validation_refuses_unc_and_device_paths() {
        for path in [
            Path::new(r"\\server\share\report.txt"),
            Path::new(r"\\?\C:\report.txt"),
            Path::new(r"C:report.txt"),
        ] {
            let error = ensure_windows_recyclable_path(path)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("absolute local fixed-drive path")
                    || error.contains("refuses UNC, device, and verbatim paths")
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_shell_path_preserves_unicode_and_rejects_embedded_nulls() {
        let path = Path::new(r"C:\Users\Finn\Desktop\Δοκιμή 日本語.txt");
        let encoded = windows_shell_path(path).unwrap();
        assert_eq!(encoded.last(), Some(&0));
        assert_eq!(
            String::from_utf16(&encoded[..encoded.len() - 1]).unwrap(),
            path.to_string_lossy().as_ref()
        );
        assert!(windows_shell_path(Path::new("C:\\bad\0name.txt")).is_err());
    }

    #[test]
    fn normalizes_parent_components_before_execution() {
        let home = Path::new("/Users/tester");
        assert_eq!(resolve_path("~/Desktop/..", home), home);
        assert_eq!(
            resolve_path("~/Desktop/SampleProject/../Other", home),
            home.join("Desktop/Other")
        );
    }

    #[test]
    fn identifies_sensitive_user_paths() {
        let home = Path::new("/Users/tester");
        assert!(ensure_not_sensitive(&home.join(".ssh/id_ed25519"), home).is_err());
        assert!(
            ensure_not_sensitive(&home.join("Library/Keychains/login.keychain-db"), home).is_err()
        );
        assert!(ensure_not_sensitive(&home.join("Documents/report.txt"), home).is_ok());
    }

    #[test]
    fn rejects_paths_over_handler_limit() {
        let home = Path::new("/Users/tester");
        let path = home.join("a".repeat(MAX_PATH_BYTES));
        let error = ensure_not_sensitive(&path, home).unwrap_err().to_string();
        assert!(error.contains("path is too long"));
        assert!(error.contains("choose a shorter path"));
    }

    #[tokio::test]
    async fn truncates_on_a_utf8_char_boundary() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("multibyte.txt");
        // "é" is two bytes (0xC3 0xA9); cutting at 1 byte would split it.
        tokio::fs::write(&file, "aé".as_bytes()).await.unwrap();

        let result = read_file(&file, 2).await.unwrap();
        // The cut backs off to before "é", so no replacement char appears.
        assert!(result.starts_with('a'));
        assert!(!result.contains('\u{fffd}'));
        assert!(result.contains("[truncated]"));

        // Reading with enough budget returns the whole string intact.
        assert!(read_file(&file, 100).await.unwrap().starts_with("aé"));
    }

    #[tokio::test]
    async fn reads_only_the_requested_prefix_of_a_sparse_file() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("huge-sparse.txt");
        std::fs::write(&file, b"prefix-data").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&file)
            .unwrap()
            .set_len(8 * 1024 * 1024 * 1024)
            .unwrap();

        let result = tokio::time::timeout(std::time::Duration::from_secs(2), read_file(&file, 6))
            .await
            .expect("bounded read should not scan an 8 GiB sparse file")
            .unwrap();
        assert_eq!(result, "prefix\n[truncated]");
    }

    #[tokio::test]
    async fn refuses_directories_and_symlinks_as_read_targets() {
        let temp = tempfile::tempdir().unwrap();
        let directory_error = read_file(temp.path(), 100).await.unwrap_err().to_string();
        assert!(directory_error.contains("non-regular file"));

        #[cfg(unix)]
        {
            let target = temp.path().join("target.txt");
            let alias = temp.path().join("alias.txt");
            tokio::fs::write(&target, b"secret").await.unwrap();
            std::os::unix::fs::symlink(&target, &alias).unwrap();
            let error = read_file(&alias, 100).await.unwrap_err().to_string();
            assert!(error.contains("non-regular file"));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn refuses_unix_socket_files_without_opening_them() {
        let temp = tempfile::tempdir().unwrap();
        let socket = temp.path().join("service.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let error = read_file(&socket, 100).await.unwrap_err().to_string();
        assert!(error.contains("non-regular file"));
    }

    #[test]
    fn identifies_utf8_char_boundaries() {
        assert!(is_utf8_char_boundary(b'a'));
        assert!(is_utf8_char_boundary(0xC3)); // leading byte
        assert!(!is_utf8_char_boundary(0xA9)); // continuation byte
    }
}
