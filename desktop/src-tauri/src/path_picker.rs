use std::path::{Path, PathBuf};

use rfd::AsyncFileDialog;
use serde::Deserialize;
use tauri::WebviewWindow;

const MAX_SELECTED_FILES: usize = 8;
const MAX_SELECTED_PATH_BYTES: usize = 4 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PathPickerKind {
    Files,
    Folder,
}

impl PathPickerKind {
    fn limit(self) -> usize {
        match self {
            Self::Files => MAX_SELECTED_FILES,
            Self::Folder => 1,
        }
    }

    fn accepts(self, path: &Path) -> bool {
        let Ok(metadata) = path.symlink_metadata() else {
            return false;
        };
        if metadata.file_type().is_symlink() {
            return false;
        }
        match self {
            Self::Files => metadata.is_file(),
            Self::Folder => metadata.is_dir(),
        }
    }

    fn expected_name(self) -> &'static str {
        match self {
            Self::Files => "regular files",
            Self::Folder => "a folder",
        }
    }

    fn count_error(self) -> String {
        match self {
            Self::Files => format!("Select no more than {MAX_SELECTED_FILES} files."),
            Self::Folder => "Select only one folder.".to_owned(),
        }
    }
}

#[tauri::command]
pub async fn pick_task_paths(
    kind: PathPickerKind,
    window: WebviewWindow,
) -> Result<Vec<String>, String> {
    let dialog = AsyncFileDialog::new().set_parent(&window);
    let selected = match kind {
        PathPickerKind::Files => dialog
            .set_title("Choose files for Finn")
            .pick_files()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|handle| handle.path().to_path_buf())
            .collect(),
        PathPickerKind::Folder => dialog
            .set_title("Choose a folder for Finn")
            .pick_folder()
            .await
            .into_iter()
            .map(|handle| handle.path().to_path_buf())
            .collect(),
    };

    validate_selected_paths(kind, selected)
}

fn validate_selected_paths(
    kind: PathPickerKind,
    paths: Vec<PathBuf>,
) -> Result<Vec<String>, String> {
    if paths.len() > kind.limit() {
        return Err(kind.count_error());
    }

    paths
        .into_iter()
        .map(|path| validate_selected_path(kind, path))
        .collect()
}

fn validate_selected_path(kind: PathPickerKind, path: PathBuf) -> Result<String, String> {
    if !path.is_absolute() {
        return Err("The file picker returned a non-absolute path.".to_owned());
    }

    let value = path
        .to_str()
        .ok_or_else(|| "The selected path is not valid UTF-8.".to_owned())?;
    validate_path_text(value)?;

    if !kind.accepts(&path) {
        return Err(format!("Select only {}.", kind.expected_name()));
    }

    Ok(value.to_owned())
}

fn validate_path_text(value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > MAX_SELECTED_PATH_BYTES {
        return Err("The selected path is too long.".to_owned());
    }
    if value.chars().any(char::is_control) {
        return Err("The selected path contains unsupported control characters.".to_owned());
    }
    if value.contains("://") {
        return Err("The file picker returned a URL instead of a filesystem path.".to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        sync::atomic::{AtomicU64, Ordering},
    };

    static NEXT_TEST_PATH: AtomicU64 = AtomicU64::new(1);

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let sequence = NEXT_TEST_PATH.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "finn-path-picker-{}-{sequence}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn accepts_bounded_absolute_files_and_one_folder() {
        let directory = TestDirectory::new();
        let first = directory.0.join("first.txt");
        let second = directory.0.join("second.pdf");
        fs::write(&first, b"one").unwrap();
        fs::write(&second, b"two").unwrap();

        let files =
            validate_selected_paths(PathPickerKind::Files, vec![first.clone(), second.clone()])
                .unwrap();
        assert_eq!(files, vec![path_text(&first), path_text(&second)]);

        let folder =
            validate_selected_paths(PathPickerKind::Folder, vec![directory.0.clone()]).unwrap();
        assert_eq!(folder, vec![path_text(&directory.0)]);
    }

    #[test]
    fn cancellation_returns_an_empty_selection() {
        assert_eq!(
            validate_selected_paths(PathPickerKind::Files, Vec::new()).unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            validate_selected_paths(PathPickerKind::Folder, Vec::new()).unwrap(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn selection_counts_are_bounded_before_paths_are_touched() {
        let too_many_files = (0..=MAX_SELECTED_FILES)
            .map(|index| PathBuf::from(format!("missing-{index}")))
            .collect();
        assert!(
            validate_selected_paths(PathPickerKind::Files, too_many_files)
                .unwrap_err()
                .contains("no more than 8")
        );
        assert!(
            validate_selected_paths(
                PathPickerKind::Folder,
                vec![PathBuf::from("missing-one"), PathBuf::from("missing-two")]
            )
            .unwrap_err()
            .contains("only one folder")
        );
    }

    #[test]
    fn rejects_relative_urls_controls_and_long_values_without_filesystem_access() {
        assert!(
            validate_selected_path(PathPickerKind::Files, PathBuf::from("relative.txt"))
                .unwrap_err()
                .contains("non-absolute")
        );
        assert!(validate_path_text("file:///tmp/report.pdf").is_err());
        assert!(validate_path_text("/tmp/report\n.pdf").is_err());
        assert!(validate_path_text(&format!("/{}", "a".repeat(MAX_SELECTED_PATH_BYTES))).is_err());
    }

    #[test]
    fn rejects_a_folder_as_a_file_and_a_file_as_a_folder() {
        let directory = TestDirectory::new();
        let file = directory.0.join("report.txt");
        fs::write(&file, b"report").unwrap();

        assert!(validate_selected_paths(PathPickerKind::Files, vec![directory.0.clone()]).is_err());
        assert!(validate_selected_paths(PathPickerKind::Folder, vec![file]).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_non_utf8_native_paths() {
        use std::os::unix::ffi::OsStringExt;

        let path = PathBuf::from(std::ffi::OsString::from_vec(vec![b'/', 0xff]));
        assert!(
            validate_selected_path(PathPickerKind::Files, path)
                .unwrap_err()
                .contains("UTF-8")
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symbolic_links_from_native_selection() {
        use std::os::unix::fs::symlink;

        let directory = TestDirectory::new();
        let file = directory.0.join("report.txt");
        let link = directory.0.join("report-link.txt");
        fs::write(&file, b"report").unwrap();
        symlink(&file, &link).unwrap();

        assert!(validate_selected_paths(PathPickerKind::Files, vec![link]).is_err());
    }

    fn path_text(path: &Path) -> String {
        path.to_str().unwrap().to_owned()
    }
}
