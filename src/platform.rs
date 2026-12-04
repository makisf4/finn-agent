use std::env;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(not(test), allow(dead_code))]
enum PlatformKind {
    Macos,
    Windows,
    Linux,
}

#[cfg(target_os = "macos")]
const CURRENT_PLATFORM: PlatformKind = PlatformKind::Macos;
#[cfg(target_os = "windows")]
const CURRENT_PLATFORM: PlatformKind = PlatformKind::Windows;
#[cfg(target_os = "linux")]
const CURRENT_PLATFORM: PlatformKind = PlatformKind::Linux;

pub fn name() -> &'static str {
    match CURRENT_PLATFORM {
        PlatformKind::Macos => "macOS",
        PlatformKind::Windows => "Windows",
        PlatformKind::Linux => "Linux",
    }
}

pub fn home_dir() -> Result<PathBuf> {
    home_dir_with(CURRENT_PLATFORM, |name| std::env::var_os(name))
        .context("Cannot locate your home folder")
}

pub fn data_dir(home: &Path) -> PathBuf {
    data_dir_with(CURRENT_PLATFORM, home, |name| std::env::var_os(name))
}

#[cfg(target_os = "linux")]
pub fn linux_data_home(home: &Path) -> PathBuf {
    let value = if env::var_os("HOME").as_deref() == Some(home.as_os_str()) {
        env::var_os("XDG_DATA_HOME")
    } else {
        None
    };
    value
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"))
}

/// Resolve a conventional user directory without evaluating shell syntax from
/// `user-dirs.dirs`. A missing or disabled entry falls back to the familiar
/// English directory below home.
pub fn user_dir(home: &Path, name: &str) -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        let config_home = if env::var_os("HOME").as_deref() == Some(home.as_os_str()) {
            env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        } else {
            None
        }
        .unwrap_or_else(|| home.join(".config"));
        if let Ok(text) = std::fs::read_to_string(config_home.join("user-dirs.dirs"))
            && let Some(path) = parse_user_dir(&text, home, name)
            && path != home
        {
            return path;
        }
    }
    home.join(name)
}

#[cfg(target_os = "linux")]
fn parse_user_dir(text: &str, home: &Path, name: &str) -> Option<PathBuf> {
    let key = match name {
        "Desktop" => "XDG_DESKTOP_DIR",
        "Documents" => "XDG_DOCUMENTS_DIR",
        "Downloads" => "XDG_DOWNLOAD_DIR",
        "Pictures" => "XDG_PICTURES_DIR",
        _ => return None,
    };
    text.lines().find_map(|line| {
        let (field, value) = line.trim().split_once('=')?;
        if field.trim() != key {
            return None;
        }
        let value = value.trim().strip_prefix('"')?.strip_suffix('"')?;
        let path = if value == "$HOME" {
            home.to_path_buf()
        } else if let Some(rest) = value.strip_prefix("$HOME/") {
            if rest.contains(['$', '`', '\\']) {
                return None;
            }
            home.join(rest)
        } else {
            if value.contains(['$', '`', '\\']) {
                return None;
            }
            PathBuf::from(value)
        };
        (path.is_absolute()
            && !path
                .components()
                .any(|component| component == std::path::Component::ParentDir))
        .then_some(path)
    })
}

pub fn executable_on_path(name: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    env::split_paths(path?)
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join(name))
        .find(|candidate| executable_file(candidate))
}

fn executable_file(path: &Path) -> bool {
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(windows)]
    {
        true
    }
}

fn home_dir_with(
    platform: PlatformKind,
    get_env: impl Fn(&str) -> Option<OsString>,
) -> Option<PathBuf> {
    match platform {
        PlatformKind::Windows => get_env("USERPROFILE").map(PathBuf::from).or_else(|| {
            let mut combined = get_env("HOMEDRIVE")?;
            combined.push(get_env("HOMEPATH")?);
            Some(PathBuf::from(combined))
        }),
        PlatformKind::Macos | PlatformKind::Linux => get_env("HOME").map(PathBuf::from),
    }
}

fn data_dir_with(
    platform: PlatformKind,
    home: &Path,
    get_env: impl Fn(&str) -> Option<OsString>,
) -> PathBuf {
    match platform {
        PlatformKind::Macos => home.join("Library/Application Support/FinnAgent"),
        PlatformKind::Windows => get_env("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData/Local"))
            .join("FinnAgent"),
        PlatformKind::Linux => get_env("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|path| path.to_string_lossy().starts_with('/'))
            .unwrap_or_else(|| home.join(".local/share"))
            .join("FinnAgent"),
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct FileIdentity {
    first: u64,
    second: u64,
}

/// Stable identity of an existing filesystem object. This follows links so a
/// task-created file retains its provenance through an alternate path to the
/// same object. Failure returns `None`, which keeps authorization fail-closed.
#[cfg(unix)]
pub fn file_identity(path: &Path) -> Option<FileIdentity> {
    let metadata = std::fs::metadata(path).ok()?;
    file_identity_from_metadata(&metadata)
}

#[cfg(unix)]
fn file_identity_from_metadata(metadata: &std::fs::Metadata) -> Option<FileIdentity> {
    use std::os::unix::fs::MetadataExt;

    Some(FileIdentity {
        first: metadata.dev(),
        second: metadata.ino(),
    })
}

#[cfg(windows)]
pub fn file_identity(path: &Path) -> Option<FileIdentity> {
    use std::iter;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle,
        OPEN_EXISTING,
    };

    let wide_path = path
        .as_os_str()
        .encode_wide()
        .chain(iter::once(0))
        .collect::<Vec<_>>();
    // Default CreateFileW behavior follows a reparse point to its target. This
    // matches Unix metadata behavior and binds provenance to the object that a
    // later operation would actually access.
    let handle = unsafe {
        CreateFileW(
            wide_path.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }

    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    let succeeded = unsafe { GetFileInformationByHandle(handle, &mut information) } != 0;
    // The handle is local to this function and valid until this close.
    unsafe {
        CloseHandle(handle);
    }
    if !succeeded {
        return None;
    }
    Some(FileIdentity {
        first: u64::from(information.dwVolumeSerialNumber),
        second: (u64::from(information.nFileIndexHigh) << 32)
            | u64::from(information.nFileIndexLow),
    })
}

#[cfg(unix)]
pub fn configure_private_append(options: &mut tokio::fs::OpenOptions) {
    options.mode(0o600);
}

#[cfg(windows)]
pub fn configure_private_append(_: &mut tokio::fs::OpenOptions) {}

pub async fn ensure_private_file_permissions(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).await?;
    }
    #[cfg(windows)]
    let _ = path;
    Ok(())
}

const APPLE_MAIL_TOOLS: &[&str] = &[
    "mail_search",
    "mail_recent_attachments",
    "mail_read",
    "mail_list_attachments",
    "mail_save_attachment",
    "mail_send",
];

const WINDOWS_UNAVAILABLE_TOOLS: &[&str] = &["codex_start", "codex_resume"];

pub fn tool_available(name: &str) -> bool {
    tool_available_for(cfg!(target_os = "macos"), cfg!(target_os = "windows"), name)
}

fn tool_available_for(apple_mail_available: bool, windows: bool, name: &str) -> bool {
    (apple_mail_available || !APPLE_MAIL_TOOLS.contains(&name))
        && (!windows || !WINDOWS_UNAVAILABLE_TOOLS.contains(&name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn environment(entries: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let entries = entries
            .iter()
            .map(|(key, value)| ((*key).to_owned(), OsString::from(value)))
            .collect::<HashMap<_, _>>();
        move |name| entries.get(name).cloned()
    }

    #[test]
    fn resolves_home_for_each_supported_platform() {
        assert_eq!(
            home_dir_with(PlatformKind::Macos, environment(&[("HOME", "/Users/finn")])),
            Some(PathBuf::from("/Users/finn"))
        );
        assert_eq!(
            home_dir_with(
                PlatformKind::Windows,
                environment(&[("USERPROFILE", r"C:\Users\Finn")])
            ),
            Some(PathBuf::from(r"C:\Users\Finn"))
        );
        assert_eq!(
            home_dir_with(
                PlatformKind::Windows,
                environment(&[("HOMEDRIVE", "D:"), ("HOMEPATH", r"\People\Finn")])
            ),
            Some(PathBuf::from(r"D:\People\Finn"))
        );
        assert_eq!(home_dir_with(PlatformKind::Linux, environment(&[])), None);
    }

    #[test]
    fn resolves_platform_application_data_without_changing_macos_layout() {
        let mac_home = Path::new("/Users/finn");
        assert_eq!(
            data_dir_with(PlatformKind::Macos, mac_home, environment(&[])),
            mac_home.join("Library/Application Support/FinnAgent")
        );
        assert_eq!(
            data_dir_with(
                PlatformKind::Windows,
                Path::new(r"C:\Users\Finn"),
                environment(&[("LOCALAPPDATA", r"D:\Profile\Local")])
            ),
            PathBuf::from(r"D:\Profile\Local").join("FinnAgent")
        );
        assert_eq!(
            data_dir_with(
                PlatformKind::Linux,
                Path::new("/home/finn"),
                environment(&[("XDG_DATA_HOME", "/var/finn-data")])
            ),
            PathBuf::from("/var/finn-data/FinnAgent")
        );
    }

    #[test]
    fn filesystem_identity_matches_hard_links_and_fails_closed() {
        let directory = tempfile::tempdir().unwrap();
        let original = directory.path().join("created.txt");
        let alias = directory.path().join("alias.txt");
        std::fs::write(&original, "created by this task").unwrap();
        std::fs::hard_link(&original, &alias).unwrap();

        assert_eq!(file_identity(&original), file_identity(&alias));
        assert!(file_identity(&original).is_some());
        assert!(file_identity(&directory.path().join("missing.txt")).is_none());
    }

    #[test]
    fn filters_platform_specific_tools() {
        for name in APPLE_MAIL_TOOLS {
            assert_eq!(tool_available(name), cfg!(target_os = "macos"));
            assert!(tool_available_for(true, false, name));
            assert!(!tool_available_for(false, false, name));
        }
        for name in WINDOWS_UNAVAILABLE_TOOLS {
            assert!(tool_available_for(false, false, name));
            assert!(!tool_available_for(false, true, name));
        }
        for name in ["read_file", "system_info", "download_url", "move_to_trash"] {
            assert!(tool_available(name));
            assert!(tool_available_for(false, true, name));
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn parses_localized_user_directories_without_shell_evaluation() {
        let home = Path::new("/home/test");
        assert_eq!(
            parse_user_dir("XDG_DOCUMENTS_DIR=\"$HOME/Έγγραφα\"", home, "Documents"),
            Some(home.join("Έγγραφα"))
        );
        for value in [
            "$(touch /tmp/no)",
            "$HOME/../other",
            "relative",
            "$HOME/`whoami`",
        ] {
            assert_eq!(
                parse_user_dir(&format!("XDG_DOCUMENTS_DIR=\"{value}\""), home, "Documents"),
                None
            );
        }
    }

    #[test]
    #[cfg(unix)]
    fn executable_discovery_requires_absolute_executable_entries() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let binary = directory.path().join("codex");
        std::fs::write(&binary, "test").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(executable_on_path("codex", Some(directory.path().as_os_str())).is_none());
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            executable_on_path("codex", Some(directory.path().as_os_str())),
            Some(binary)
        );
        assert!(executable_on_path("codex", Some(OsStr::new(".:relative"))).is_none());
    }
}
