//! The page's static files, compiled into the binary.
//!
//! Compressed at build time (see `build.rs`) and served with
//! `Content-Encoding: gzip`, so alc ships no compressor and a phone on a
//! slow link is not sent half a megabyte of uncompressed JavaScript.

use std::sync::OnceLock;

macro_rules! asset {
    ($name:literal) => {
        include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".gz"))
    };
}

/// One servable file: its route, its media type and its gzipped bytes.
pub(crate) struct Asset {
    pub path: &'static str,
    pub content_type: &'static str,
    pub gzipped: &'static [u8],
}

const HTML: &str = "text/html; charset=utf-8";
const JS: &str = "text/javascript; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";

pub(crate) const ASSETS: [Asset; 11] = [
    Asset {
        path: "/",
        content_type: HTML,
        gzipped: asset!("index.html"),
    },
    Asset {
        path: "/assets/app.js",
        content_type: JS,
        gzipped: asset!("app.js"),
    },
    Asset {
        path: "/assets/dashboard.js",
        content_type: JS,
        gzipped: asset!("dashboard.js"),
    },
    Asset {
        path: "/assets/shell.js",
        content_type: JS,
        gzipped: asset!("shell.js"),
    },
    Asset {
        path: "/assets/layout.js",
        content_type: JS,
        gzipped: asset!("layout.js"),
    },
    Asset {
        path: "/assets/studio.js",
        content_type: JS,
        gzipped: asset!("studio.js"),
    },
    Asset {
        path: "/assets/core.js",
        content_type: JS,
        gzipped: asset!("core.js"),
    },
    Asset {
        path: "/assets/app.css",
        content_type: CSS,
        gzipped: asset!("app.css"),
    },
    Asset {
        path: "/assets/xterm.js",
        content_type: JS,
        gzipped: asset!("vendor-xterm.js"),
    },
    Asset {
        path: "/assets/xterm.css",
        content_type: CSS,
        gzipped: asset!("vendor-xterm.css"),
    },
    Asset {
        path: "/assets/addon-fit.js",
        content_type: JS,
        gzipped: asset!("vendor-addon-fit.js"),
    },
];

pub(crate) fn find(path: &str) -> Option<&'static Asset> {
    ASSETS.iter().find(|asset| asset.path == path)
}

/// The asset's validator: a hash of the bytes this binary carries, worked
/// out once per process.
///
/// It is what lets the page be served `no-cache` rather than `no-store`: a
/// browser keeps the file and asks each time whether it changed, and an alc
/// update - new bytes, so a new tag - is answered with the new file at once.
pub(crate) fn etag(asset: &Asset) -> &'static str {
    static TAGS: OnceLock<Vec<String>> = OnceLock::new();
    let tags = TAGS.get_or_init(|| {
        ASSETS
            .iter()
            .map(|asset| strong_etag(&[asset.gzipped]))
            .collect()
    });
    ASSETS
        .iter()
        .position(|known| known.path == asset.path)
        .map_or("", |index| tags[index].as_str())
}

/// A strong entity tag over `parts`, quoted as the header carries it. Each
/// part is length-prefixed, so two different splits of the same bytes never
/// share a tag.
pub(crate) fn strong_etag(parts: &[&[u8]]) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part);
    }
    let digest = hasher.finalize();
    let mut tag = String::with_capacity(34);
    tag.push('"');
    for byte in &digest[..16] {
        let _ = write!(tag, "{byte:02x}");
    }
    tag.push('"');
    tag
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_asset_is_present_and_non_empty() {
        for asset in &ASSETS {
            assert!(!asset.gzipped.is_empty(), "{} is empty", asset.path);
        }
    }

    #[test]
    fn the_index_is_served_at_the_root() {
        assert!(find("/").is_some());
        assert!(find("/assets/xterm.js").is_some());
    }

    #[test]
    fn an_unknown_path_is_not_an_asset() {
        // The static table is the whole allowlist; there is no filesystem
        // lookup behind it, so path traversal has nothing to reach.
        assert!(find("/assets/../../etc/passwd").is_none());
        assert!(find("/etc/passwd").is_none());
    }

    #[test]
    fn every_asset_has_its_own_stable_tag() {
        let tags: Vec<&str> = ASSETS.iter().map(etag).collect();
        for (asset, tag) in ASSETS.iter().zip(&tags) {
            assert!(
                tag.starts_with('"') && tag.ends_with('"') && tag.len() == 34,
                "{tag}"
            );
            // Worked out once: the same string every time.
            assert!(std::ptr::eq(*tag, etag(asset)), "{}", asset.path);
        }
        let mut unique = tags.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), tags.len(), "two assets share a tag");
    }

    #[test]
    fn a_tag_follows_the_bytes() {
        assert_eq!(strong_etag(&[b"abc"]), strong_etag(&[b"abc"]));
        assert_ne!(strong_etag(&[b"abc"]), strong_etag(&[b"abd"]));
        // Length-prefixed: a different split is a different tag.
        assert_ne!(strong_etag(&[b"ab", b"c"]), strong_etag(&[b"a", b"bc"]));
    }

    #[test]
    fn assets_are_gzip_streams() {
        for asset in &ASSETS {
            assert_eq!(
                &asset.gzipped[..2],
                &[0x1f, 0x8b],
                "{} is not gzip",
                asset.path
            );
        }
    }
}
