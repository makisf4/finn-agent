use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use base64::Engine;
use tokio::io::AsyncReadExt;

const MAX_IMAGE_BYTES: u64 = 20 * 1024 * 1024;

pub async fn pasted_image_path(input: &str) -> Option<PathBuf> {
    let path = normalize_pasted_path(input);
    image_mime_type(&path)?;
    tokio::fs::metadata(&path)
        .await
        .ok()
        .filter(|metadata| metadata.is_file())
        .map(|_| path)
}

pub async fn image_data_url(path: &Path, home: &Path) -> Result<String> {
    crate::tools::ensure_not_sensitive(path, home)?;
    let mime_type = image_mime_type(path).with_context(|| {
        format!(
            "unsupported image type for {}; use PNG, JPEG, WEBP, or GIF",
            path.display()
        )
    })?;
    let metadata = tokio::fs::metadata(path)
        .await
        .with_context(|| format!("cannot inspect image {}", path.display()))?;
    if metadata.len() > MAX_IMAGE_BYTES {
        bail!(
            "image is too large ({} bytes); maximum is {MAX_IMAGE_BYTES} bytes",
            metadata.len()
        );
    }
    let file = tokio::fs::File::open(path).await?;
    let mut bytes = Vec::new();
    file.take(MAX_IMAGE_BYTES + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        bail!("image exceeds the maximum of {MAX_IMAGE_BYTES} bytes");
    }
    let expected = match mime_type {
        "image/png" => image::ImageFormat::Png,
        "image/jpeg" => image::ImageFormat::Jpeg,
        "image/webp" => image::ImageFormat::WebP,
        "image/gif" => image::ImageFormat::Gif,
        _ => unreachable!(),
    };
    if image::guess_format(&bytes).ok() != Some(expected) {
        bail!("image content does not match its file extension");
    }
    let validation_bytes = bytes.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let mut reader =
            image::ImageReader::with_format(std::io::Cursor::new(validation_bytes), expected);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(50_000);
        limits.max_image_height = Some(50_000);
        limits.max_alloc = Some(256 * 1024 * 1024);
        reader.limits(limits);
        reader.decode().context("invalid or oversized image")?;
        Ok(())
    })
    .await??;
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(format!("data:{mime_type};base64,{encoded}"))
}

fn normalize_pasted_path(input: &str) -> PathBuf {
    let trimmed = input.trim();
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .or_else(|| {
            trimmed
                .strip_prefix('\'')
                .and_then(|value| value.strip_suffix('\''))
        })
        .unwrap_or(trimmed);
    PathBuf::from(unquoted.replace("\\ ", " "))
}

fn image_mime_type(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_quoted_and_escaped_paths() {
        assert_eq!(
            normalize_pasted_path(r#""/tmp/an image.png""#),
            PathBuf::from("/tmp/an image.png")
        );
        assert_eq!(
            normalize_pasted_path(r"/tmp/an\ image.png"),
            PathBuf::from("/tmp/an image.png")
        );
    }

    #[test]
    fn recognizes_supported_image_types() {
        assert_eq!(image_mime_type(Path::new("photo.PNG")), Some("image/png"));
        assert_eq!(image_mime_type(Path::new("photo.heic")), None);
    }

    #[tokio::test]
    async fn encodes_local_image_as_data_url() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("image.png");
        image::RgbImage::new(2, 2).save(&path).unwrap();
        let result = image_data_url(&path, directory.path()).await.unwrap();
        let encoded = result.strip_prefix("data:image/png;base64,").unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        assert_eq!(bytes, std::fs::read(&path).unwrap());
    }

    #[tokio::test]
    async fn rejects_disguised_and_corrupt_images() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("image.png");
        for bytes in [b"private text".as_slice(), b"\x89PNG\r\n\x1a\n".as_slice()] {
            tokio::fs::write(&path, bytes).await.unwrap();
            assert!(image_data_url(&path, directory.path()).await.is_err());
        }
    }

    #[tokio::test]
    async fn rejects_protected_images_and_symlink_aliases() {
        let directory = tempfile::tempdir().unwrap();
        let protected = directory.path().join(".ssh");
        std::fs::create_dir(&protected).unwrap();
        let path = protected.join("secret.png");
        image::RgbImage::new(2, 2).save(&path).unwrap();
        assert!(image_data_url(&path, directory.path()).await.is_err());
        #[cfg(unix)]
        {
            let alias = directory.path().join("alias.png");
            std::os::unix::fs::symlink(&path, &alias).unwrap();
            assert!(image_data_url(&alias, directory.path()).await.is_err());
        }
    }
}
