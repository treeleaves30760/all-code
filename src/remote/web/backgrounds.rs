//! Background images in `backgrounds/`.

use std::fs;

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::config::atomic_write;

use super::disk::is_plain_file;
use super::names::is_slug;
use super::{MAX_ENTRIES, WebDir};

/// The largest background image read from `backgrounds/`.
const MAX_IMAGE: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct BackgroundImage {
    pub name: String,
    pub size: u64,
}

impl WebDir {
    /// The images in `backgrounds/`.
    pub(crate) fn backgrounds(&self) -> Vec<BackgroundImage> {
        let Ok(entries) = fs::read_dir(self.root.join("backgrounds")) else {
            return Vec::new();
        };
        let mut images: Vec<BackgroundImage> = entries
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let size = entry.metadata().ok()?.len();
                is_image_name(&name).then_some(BackgroundImage { name, size })
            })
            .collect();
        images.sort_by(|a, b| a.name.cmp(&b.name));
        images.truncate(MAX_ENTRIES);
        images
    }

    /// One background image's bytes and content type.
    pub(crate) fn read_background(&self, name: &str) -> Result<(Vec<u8>, &'static str)> {
        let Some(kind) = image_type(name).filter(|_| is_image_name(name)) else {
            bail!("not an image name");
        };
        let path = self.root.join("backgrounds").join(name);
        let meta = fs::symlink_metadata(&path).context("no such image")?;
        if !meta.file_type().is_file() {
            bail!("not a plain file");
        }
        if meta.len() > MAX_IMAGE {
            bail!("larger than {} MiB", MAX_IMAGE / 1024 / 1024);
        }
        Ok((fs::read(&path)?, kind))
    }

    pub(crate) fn save_background(&self, name: &str, bytes: &[u8]) -> Result<()> {
        if !is_image_name(name) {
            bail!("an image is named like `sky.png` ([a-z0-9_-] and png, jpg, jpeg, webp or gif)");
        }
        if bytes.len() as u64 > MAX_IMAGE {
            bail!("larger than {} MiB", MAX_IMAGE / 1024 / 1024);
        }
        if !looks_like_image(bytes) {
            bail!("that is not a PNG, JPEG, WebP or GIF");
        }
        fs::create_dir_all(self.root.join("backgrounds"))?;
        atomic_write(&self.root.join("backgrounds").join(name), bytes, false)
    }

    pub(crate) fn remove_background(&self, name: &str) -> Result<()> {
        if !is_image_name(name) {
            bail!("not an image name");
        }
        let path = self.root.join("backgrounds").join(name);
        if !is_plain_file(&path) {
            bail!("there is no backgrounds/{name}");
        }
        fs::remove_file(path)?;
        Ok(())
    }
}

/// `name.ext` with a slug name and an image extension.
pub(super) fn is_image_name(value: &str) -> bool {
    value
        .rsplit_once('.')
        .is_some_and(|(stem, _)| is_slug(stem) && image_type(value).is_some())
}

fn image_type(name: &str) -> Option<&'static str> {
    match name.rsplit_once('.')?.1 {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        _ => None,
    }
}

/// Checks the magic bytes, so the folder holds images and not whatever a
/// page was talked into uploading under an image's name.
fn looks_like_image(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(&[0xff, 0xd8, 0xff])
        || bytes.starts_with(b"GIF87a")
        || bytes.starts_with(b"GIF89a")
        || (bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
}

#[cfg(test)]
mod tests {
    use crate::remote::web::test_support::dir;

    #[test]
    fn backgrounds_take_only_named_images() {
        let (_temp, web) = dir();
        let png = b"\x89PNG\r\n\x1a\nrest";
        web.save_background("sky.png", png).unwrap();
        assert_eq!(web.backgrounds().len(), 1);
        let (bytes, kind) = web.read_background("sky.png").unwrap();
        assert_eq!((bytes.as_slice(), kind), (&png[..], "image/png"));
        assert!(web.save_background("sky.svg", png).is_err());
        assert!(web.save_background("../sky.png", png).is_err());
        assert!(web.save_background("fake.png", b"<html>").is_err());
        assert!(web.read_background("../settings.json").is_err());
        web.remove_background("sky.png").unwrap();
        assert!(web.backgrounds().is_empty());
    }
}
