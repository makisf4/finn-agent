mod documents;
mod images;
mod pdf;
mod spreadsheet;

use std::ffi::OsString;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use zip::ZipArchive;

pub use documents::{
    create_document, preview_document_replace_text, read_artifact, replace_document_text,
};
pub use images::transform_image;
pub use pdf::{replace_pdf_text, transform_pdf_pages};
pub use spreadsheet::{preview_spreadsheet_updates, update_spreadsheet};

const MAX_ARTIFACT_BYTES: u64 = 100 * 1024 * 1024;
const MAX_ARCHIVE_ENTRIES: usize = 10_000;
const MAX_ARCHIVE_ENTRY_BYTES: u64 = 100 * 1024 * 1024;
const MAX_ARCHIVE_EXPANDED_BYTES: u64 = 250 * 1024 * 1024;
const MAX_XML_TAG_BYTES: usize = 64 * 1024;
const MAX_XML_ATTRIBUTES: usize = 256;

/// Exact state of an artifact at preview time. Source revisions include a
/// content digest; destinations may use metadata-only binding so previewing an
/// overwrite never reads unrelated output content. Filesystem identity stays
/// process-local.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ArtifactRevision {
    path: PathBuf,
    exists: bool,
    canonical_path: Option<PathBuf>,
    identity: Option<crate::platform::FileIdentity>,
    size: u64,
    modified_nanos: Option<u128>,
    sha256: Option<[u8; 32]>,
    path_binding: PathBinding,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PathBinding {
    canonical_parent: PathBuf,
    parent_identity: crate::platform::FileIdentity,
    basename: OsString,
}

impl ArtifactRevision {
    pub(crate) fn capture_metadata(path: &Path) -> Result<Self> {
        if std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
            bail!(
                "artifact path must not be a symbolic link: {}",
                path.display()
            );
        }
        let path_binding = Self::capture_path_binding(path)?;
        let metadata = match std::fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self {
                    path: path.to_path_buf(),
                    exists: false,
                    canonical_path: None,
                    identity: None,
                    size: 0,
                    modified_nanos: None,
                    sha256: None,
                    path_binding,
                });
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("cannot inspect artifact {}", path.display()));
            }
        };
        if !metadata.is_file() {
            bail!("artifact is not a file: {}", path.display());
        }
        let canonical_path = std::fs::canonicalize(path)
            .with_context(|| format!("cannot resolve artifact {}", path.display()))?;
        let identity = crate::platform::file_identity(path)
            .with_context(|| format!("cannot identify artifact {}", path.display()))?;
        let modified_nanos = metadata
            .modified()
            .ok()
            .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
            .map(|value| value.as_nanos());
        Ok(Self {
            path: path.to_path_buf(),
            exists: true,
            canonical_path: Some(canonical_path),
            identity: Some(identity),
            size: metadata.len(),
            modified_nanos,
            sha256: None,
            path_binding,
        })
    }

    fn capture_path_binding(path: &Path) -> Result<PathBinding> {
        let parent = path
            .parent()
            .context("artifact path must have an existing parent directory")?;
        let metadata = std::fs::metadata(parent)
            .with_context(|| format!("artifact parent does not exist: {}", parent.display()))?;
        if !metadata.is_dir() {
            bail!("artifact parent is not a directory: {}", parent.display());
        }
        let canonical_parent = std::fs::canonicalize(parent)
            .with_context(|| format!("cannot resolve artifact parent {}", parent.display()))?;
        let parent_identity = crate::platform::file_identity(parent)
            .with_context(|| format!("cannot identify artifact parent {}", parent.display()))?;
        let basename = path
            .file_name()
            .context("artifact path must have a file name")?
            .to_os_string();
        Ok(PathBinding {
            canonical_parent,
            parent_identity,
            basename,
        })
    }

    pub(crate) fn capture(path: &Path) -> Result<Self> {
        let mut revision = Self::capture_metadata(path)?;
        if !revision.exists {
            return Ok(revision);
        }
        ensure_input_file(path)?;
        let mut file = File::open(path).with_context(|| {
            format!("cannot open artifact {} for fingerprinting", path.display())
        })?;
        let mut digest = Sha256::new();
        let mut buffer = [0_u8; 64 * 1024];
        loop {
            let read = file
                .read(&mut buffer)
                .with_context(|| format!("cannot fingerprint artifact {}", path.display()))?;
            if read == 0 {
                break;
            }
            digest.update(&buffer[..read]);
        }
        revision.sha256 = Some(digest.finalize().into());
        // A path replacement or write racing the digest must never yield a
        // receipt for a mixture of two revisions.
        let after = std::fs::metadata(path).with_context(|| {
            format!("artifact changed while fingerprinting: {}", path.display())
        })?;
        let after_modified = after
            .modified()
            .ok()
            .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
            .map(|value| value.as_nanos());
        if !after.is_file()
            || after.len() != revision.size
            || after_modified != revision.modified_nanos
            || crate::platform::file_identity(path) != revision.identity
        {
            bail!("artifact changed while fingerprinting: {}", path.display());
        }
        Ok(revision)
    }

    pub(crate) fn verify(&self) -> Result<()> {
        // Check the path resolution first so an absent destination cannot be
        // redirected through a retargeted parent symlink between preview and
        // apply. This also produces the actionable parent-change error before
        // the generic revision comparison below.
        self.verify_parent_binding()?;
        let current = if self.sha256.is_some() {
            Self::capture(&self.path)?
        } else {
            Self::capture_metadata(&self.path)?
        };
        if current != *self {
            bail!(
                "preview is stale: artifact identity, metadata, or content changed since preview: {}",
                self.path.display()
            );
        }
        Ok(())
    }

    pub(crate) fn verify_object_at(&self, path: &Path) -> Result<()> {
        if !self.exists {
            bail!("cannot compare an absent preview revision to an existing object");
        }
        let current = if self.sha256.is_some() {
            Self::capture(path)?
        } else {
            Self::capture_metadata(path)?
        };
        if !current.exists
            || current.identity != self.identity
            || current.size != self.size
            || current.modified_nanos != self.modified_nanos
            || current.sha256 != self.sha256
        {
            bail!(
                "preview is stale: artifact identity, metadata, or content changed since preview: {}",
                self.path.display()
            );
        }
        Ok(())
    }

    pub(crate) fn exists(&self) -> bool {
        self.exists
    }

    pub(crate) fn bound_path(&self) -> PathBuf {
        self.path_binding
            .canonical_parent
            .join(&self.path_binding.basename)
    }

    pub(crate) fn verify_parent_binding(&self) -> Result<()> {
        if Self::capture_path_binding(&self.path)? != self.path_binding {
            bail!(
                "preview is stale: destination parent changed since preview: {}",
                self.path.display()
            );
        }
        Ok(())
    }

    pub(crate) fn receipt(&self) -> Value {
        json!({
            "exists": self.exists,
            "canonical_path": self.canonical_path.as_ref().map(|path| path.to_string_lossy()),
            "size": self.size,
            "modified_unix_nanos": self.modified_nanos.map(|value| value.to_string()),
            "sha256": self.sha256.map(hex_digest),
            "resolved_parent": self.path_binding.canonical_parent.to_string_lossy(),
            "basename": self.path_binding.basename.to_string_lossy(),
        })
    }

    pub(crate) fn existence_receipt(&self) -> Value {
        json!({"exists": self.exists})
    }
}

fn hex_digest(digest: [u8; 32]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn ensure_input_file(path: &Path) -> Result<()> {
    let metadata = std::fs::metadata(path)
        .with_context(|| format!("artifact does not exist: {}", path.display()))?;
    if !metadata.is_file() {
        bail!("artifact is not a file: {}", path.display());
    }
    if metadata.len() > MAX_ARTIFACT_BYTES {
        bail!(
            "artifact exceeds the {} MB processing limit: {}",
            MAX_ARTIFACT_BYTES / (1024 * 1024),
            path.display()
        );
    }
    if matches!(
        path.extension()
            .and_then(|value| value.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("docx" | "xlsx")
    ) {
        ensure_safe_archive(path)?;
    }
    Ok(())
}

fn ensure_safe_archive(path: &Path) -> Result<()> {
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file)
        .with_context(|| format!("invalid ZIP package: {}", path.display()))?;
    if archive.len() > MAX_ARCHIVE_ENTRIES {
        bail!(
            "artifact contains too many archive entries ({} > {MAX_ARCHIVE_ENTRIES})",
            archive.len()
        );
    }
    let mut expanded = 0_u64;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        if entry.size() > MAX_ARCHIVE_ENTRY_BYTES {
            bail!(
                "artifact archive entry is too large ({} bytes): {}",
                entry.size(),
                entry.name()?
            );
        }
        expanded = expanded
            .checked_add(entry.size())
            .context("artifact expanded size overflow")?;
        if expanded > MAX_ARCHIVE_EXPANDED_BYTES {
            bail!(
                "artifact expands beyond the {} MB safety limit",
                MAX_ARCHIVE_EXPANDED_BYTES / (1024 * 1024)
            );
        }
        let name = entry.name()?.to_ascii_lowercase();
        if name.ends_with(".xml") || name.ends_with(".rels") {
            scan_xml_structure(&mut entry, &name)?;
        }
    }
    Ok(())
}

/// Rejects XML constructs that can trigger pathological behavior in parser
/// versions still used by the latest docx-rs and umya-spreadsheet releases.
/// This scan is linear and runs before either dependency sees untrusted OOXML.
fn scan_xml_structure(reader: &mut impl Read, name: &str) -> Result<()> {
    let mut buffer = [0_u8; 8192];
    let mut in_tag = false;
    let mut quote = None;
    let mut tag_bytes = 0_usize;
    let mut attributes = 0_usize;

    loop {
        let count = reader
            .read(&mut buffer)
            .with_context(|| format!("cannot inspect XML archive entry {name}"))?;
        if count == 0 {
            break;
        }
        for &byte in &buffer[..count] {
            if !in_tag {
                if byte == b'<' {
                    in_tag = true;
                    quote = None;
                    tag_bytes = 1;
                    attributes = 0;
                }
                continue;
            }

            tag_bytes += 1;
            if tag_bytes > MAX_XML_TAG_BYTES {
                bail!(
                    "XML archive entry {name} contains a tag larger than {MAX_XML_TAG_BYTES} bytes"
                );
            }
            if let Some(delimiter) = quote {
                if byte == delimiter {
                    quote = None;
                }
                continue;
            }
            match byte {
                b'\'' | b'"' => quote = Some(byte),
                b'=' => {
                    attributes += 1;
                    if attributes > MAX_XML_ATTRIBUTES {
                        bail!(
                            "XML archive entry {name} contains more than {MAX_XML_ATTRIBUTES} attributes in one tag"
                        );
                    }
                }
                b'>' => in_tag = false,
                _ => {}
            }
        }
    }
    if in_tag {
        bail!("XML archive entry {name} ends inside an unterminated tag");
    }
    Ok(())
}

fn prepare_output(path: &Path, overwrite: bool) -> Result<PathBuf> {
    let parent = path
        .parent()
        .context("output path must have a parent directory")?;
    let metadata = std::fs::metadata(parent)
        .with_context(|| format!("output directory does not exist: {}", parent.display()))?;
    if !metadata.is_dir() {
        bail!("output parent is not a directory: {}", parent.display());
    }
    if path.exists() && !overwrite {
        bail!(
            "a file already exists at {} and was not replaced because the task did not request overwriting it; if the user asked to replace it, retry with overwrite set to true, otherwise choose a different path",
            path.display()
        );
    }
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .context("output path must have a valid file name")?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    Ok(parent.join(format!(".{name}.finn-{}-{nonce}.tmp", std::process::id())))
}

fn prepare_revision_bound_output(
    path: &Path,
    overwrite: bool,
    expected: Option<&ArtifactRevision>,
) -> Result<PathBuf> {
    let Some(expected) = expected else {
        return prepare_output(path, overwrite);
    };
    expected.verify_parent_binding()?;
    prepare_output(&expected.bound_path(), overwrite)
}

fn commit_output(temporary: &Path, destination: &Path) -> Result<()> {
    if let Err(error) = std::fs::rename(temporary, destination) {
        let _ = std::fs::remove_file(temporary);
        return Err(error).with_context(|| {
            format!(
                "cannot move completed artifact from {} to {}",
                temporary.display(),
                destination.display()
            )
        });
    }
    Ok(())
}

/// Publishes a staged artifact without silently clobbering a revision that
/// appeared or changed after preview. For an absent destination, hard-linking
/// is an atomic no-clobber create. For an existing destination, the current
/// name is first atomically claimed to an opaque same-directory backup, the
/// claimed bytes are verified, and the stage is then published no-clobber.
/// A concurrent reappearance is never overwritten; the claimed file remains
/// at the reported recovery path when it cannot be restored safely.
fn commit_revision_bound_output(
    temporary: &Path,
    destination: &Path,
    expected: Option<&ArtifactRevision>,
) -> Result<()> {
    let Some(expected) = expected else {
        return commit_output(temporary, destination);
    };
    expected.verify()?;
    expected.verify_parent_binding()?;
    let bound_destination = expected.bound_path();
    let staged_identity = crate::platform::file_identity(temporary)
        .context("cannot identify staged artifact before commit")?;

    if !expected.exists() {
        if let Err(error) = std::fs::hard_link(temporary, &bound_destination) {
            let _ = std::fs::remove_file(temporary);
            return Err(error).with_context(|| {
                format!(
                    "preview is stale or destination cannot be created without clobbering: {}",
                    destination.display()
                )
            });
        }
        if let Err(error) = expected.verify_parent_binding() {
            if crate::platform::file_identity(&bound_destination) == Some(staged_identity) {
                let _ = std::fs::remove_file(&bound_destination);
            }
            let _ = std::fs::remove_file(temporary);
            return Err(error);
        }
        let _ = std::fs::remove_file(temporary);
        return Ok(());
    }

    let backup = opaque_sibling(&bound_destination, "backup")?;
    if let Err(error) = std::fs::rename(&bound_destination, &backup) {
        let _ = std::fs::remove_file(temporary);
        return Err(error).with_context(|| {
            format!(
                "cannot atomically claim previewed destination {}",
                destination.display()
            )
        });
    }
    if let Err(error) = expected
        .verify_object_at(&backup)
        .and_then(|_| expected.verify_parent_binding())
    {
        let recovery = restore_claim_without_clobber(&backup, &bound_destination);
        let _ = std::fs::remove_file(temporary);
        return Err(error).context(recovery.unwrap_or_else(|recovery_error| {
            format!(
                "the changed destination was preserved at {}; automatic restoration failed: {recovery_error:#}",
                backup.display()
            )
        }));
    }
    if let Err(error) = std::fs::hard_link(temporary, &bound_destination) {
        let recovery = restore_claim_without_clobber(&backup, &bound_destination);
        let _ = std::fs::remove_file(temporary);
        return Err(error).context(recovery.unwrap_or_else(|recovery_error| {
            format!(
                "destination reappeared during commit; original preserved at {}; automatic restoration failed: {recovery_error:#}",
                backup.display()
            )
        }));
    }
    if let Err(error) = expected.verify_parent_binding() {
        if crate::platform::file_identity(&bound_destination) == Some(staged_identity) {
            let _ = std::fs::remove_file(&bound_destination);
        }
        let recovery = restore_claim_without_clobber(&backup, &bound_destination);
        let _ = std::fs::remove_file(temporary);
        return Err(error).context(recovery.unwrap_or_else(|recovery_error| {
            format!(
                "original preserved at {}; automatic restoration failed: {recovery_error:#}",
                backup.display()
            )
        }));
    }
    let _ = std::fs::remove_file(temporary);
    std::fs::remove_file(&backup).with_context(|| {
        format!(
            "artifact committed but the recovery backup could not be removed: {}",
            backup.display()
        )
    })?;
    Ok(())
}

fn restore_claim_without_clobber(backup: &Path, destination: &Path) -> Result<String> {
    std::fs::hard_link(backup, destination).with_context(|| {
        format!(
            "refusing to overwrite a destination that appeared during recovery: {}",
            destination.display()
        )
    })?;
    std::fs::remove_file(backup).with_context(|| {
        format!(
            "restored destination but could not remove {}",
            backup.display()
        )
    })?;
    Ok("the previewed destination was restored without overwriting concurrent data".to_owned())
}

fn opaque_sibling(path: &Path, label: &str) -> Result<PathBuf> {
    let parent = path.parent().context("artifact path has no parent")?;
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .context("artifact path must have a valid UTF-8 file name")?;
    let mut nonce = [0_u8; 16];
    getrandom::fill(&mut nonce)
        .map_err(|error| anyhow::anyhow!("cannot create artifact recovery name: {error}"))?;
    let nonce = nonce
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    Ok(parent.join(format!(".{name}.finn-{label}-{nonce}")))
}

fn extension(path: &Path) -> Result<String> {
    path.extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .with_context(|| format!("file has no usable extension: {}", path.display()))
}

fn clipped(mut value: String, max_chars: usize) -> String {
    let max_chars = max_chars.clamp(1, 1_000_000);
    if value.chars().count() <= max_chars {
        return value;
    }
    value = value.chars().take(max_chars).collect();
    value.push_str("\n[truncated]");
    value
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::io::Cursor;
    use std::io::Write;

    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    use super::*;

    #[test]
    fn rejects_xml_tags_with_excessive_attributes() {
        let attributes = (0..=MAX_XML_ATTRIBUTES)
            .map(|index| format!(" a{index}=\"x\""))
            .collect::<String>();
        let xml = format!("<root{attributes}/>");
        let error = scan_xml_structure(&mut Cursor::new(xml), "word/document.xml")
            .expect_err("attribute limit must be enforced");
        assert!(error.to_string().contains("more than 256 attributes"));
    }

    #[test]
    fn accepts_normal_xml_and_quoted_delimiters() {
        let xml = br#"<root value="a > b = c"><child id='1'>ok</child></root>"#;
        scan_xml_structure(&mut Cursor::new(xml), "word/document.xml").unwrap();
    }

    #[test]
    fn archive_preflight_rejects_hostile_ooxml_before_parsing() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("hostile.xlsx");
        let file = File::create(&path).unwrap();
        let mut archive = ZipWriter::new(file);
        archive
            .start_file("xl/workbook.xml", SimpleFileOptions::default())
            .unwrap();
        let attributes = (0..=MAX_XML_ATTRIBUTES)
            .map(|index| format!(" a{index}=\"x\""))
            .collect::<String>();
        archive
            .write_all(format!("<workbook{attributes}/>").as_bytes())
            .unwrap();
        archive.finish().unwrap();

        let error = ensure_safe_archive(&path).expect_err("hostile OOXML must be rejected");
        assert!(error.to_string().contains("more than 256 attributes"));
    }
}
