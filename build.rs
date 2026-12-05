//! Compresses the remote-control page's assets into the binary.
//!
//! The page must work with no network and under a `default-src 'self'`
//! content-security policy, so xterm.js is vendored rather than fetched from
//! a CDN. Serving it raw would put half a megabyte of JavaScript on every
//! page load over what may be a phone's cellular link, so each asset is
//! gzipped here and served with `Content-Encoding: gzip`. Doing it at build
//! time rather than per request keeps the server free of a compressor and
//! makes the cost show up once, in `cargo build`, instead of on every view.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::write::GzEncoder;

const ASSETS: [&str; 11] = [
    "index.html",
    "app.js",
    "dashboard.js",
    "shell.js",
    "layout.js",
    "studio.js",
    "core.js",
    "app.css",
    "vendor/xterm.js",
    "vendor/xterm.css",
    "vendor/addon-fit.js",
];

fn main() {
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let web = Path::new("web");

    println!("cargo:rerun-if-changed=web");
    for asset in ASSETS {
        let source = web.join(asset);
        println!("cargo:rerun-if-changed={}", source.display());

        let bytes = fs::read(&source)
            .unwrap_or_else(|error| panic!("failed to read {}: {error}", source.display()));
        let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
        encoder
            .write_all(&bytes)
            .expect("gzip encoder accepts the asset");
        let compressed = encoder.finish().expect("gzip encoder finishes");

        // Flattened so the include! sites need no directory structure.
        let name = asset.replace('/', "-");
        fs::write(out_dir.join(format!("{name}.gz")), compressed)
            .unwrap_or_else(|error| panic!("failed to write {name}.gz: {error}"));
    }

    write_custom_files(&out_dir);
    export_build_id();
}

/// Exports `ALC_BUILD_ID`: a hash of every file under `src`, of `Cargo.lock`
/// and of this script, which the usage caches name so that one build never
/// trusts what another worked out (`usage::native_cache::BUILD`). Two builds
/// of the same version can differ in a reader, in pricing or in a
/// dependency; the version number alone cannot tell them apart.
///
/// Deterministic, so builds stay reproducible: no time, no randomness, files
/// in a fixed order by their path with `/` separators, and line endings
/// normalised so that a checkout with CRLF endings gives the value an LF one
/// does. FNV-1a over 128 bits: this names a build for a cache, it does not
/// defend against anyone. Cargo runs this script again exactly when one of
/// these files changes (the `rerun-if-changed` lines; a directory is scanned
/// whole), which is also exactly when the crate is compiled again anyway.
fn export_build_id() {
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=Cargo.lock");
    println!("cargo:rerun-if-changed=build.rs");
    let mut files = Vec::new();
    collect_sources(Path::new("src"), &mut files);
    files.push("Cargo.lock".to_owned());
    files.push("build.rs".to_owned());
    files.sort();
    let mut hash = Fnv::default();
    for file in &files {
        let bytes = fs::read(file).unwrap_or_else(|error| panic!("failed to read {file}: {error}"));
        let mut text = Vec::with_capacity(bytes.len());
        let mut at = 0;
        while at < bytes.len() {
            if bytes[at] == b'\r' && bytes.get(at + 1) == Some(&b'\n') {
                at += 1;
                continue;
            }
            text.push(bytes[at]);
            at += 1;
        }
        hash.update(file.as_bytes());
        hash.update(&[0]);
        hash.update(&(text.len() as u64).to_le_bytes());
        hash.update(&text);
    }
    println!("cargo:rustc-env=ALC_BUILD_ID={:032x}", hash.0);
}

/// Every file under `dir`, as a path from the package root with `/`.
fn collect_sources(dir: &Path, files: &mut Vec<String>) {
    let entries = fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("failed to list {}: {error}", dir.display()));
    for entry in entries {
        let path = entry
            .unwrap_or_else(|error| panic!("failed to list {}: {error}", dir.display()))
            .path();
        if path.is_dir() {
            collect_sources(&path, files);
        } else {
            files.push(path.to_string_lossy().replace('\\', "/"));
        }
    }
}

struct Fnv(u128);

impl Default for Fnv {
    fn default() -> Self {
        Self(0x6c62_272e_07bb_0142_62b8_2175_6295_c58d)
    }
}

impl Fnv {
    fn update(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 ^= u128::from(*byte);
            self.0 = self
                .0
                .wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
        }
    }
}

/// Lists every file under `web/custom/examples` - the official mods,
/// packages, themes and new-mod templates - as `include_str!`s, so adding
/// one is dropping it in the folder rather than editing a table.
fn write_custom_files(out_dir: &Path) {
    let root = Path::new("web/custom");
    let mut files = Vec::new();
    collect(&root.join("examples"), root, &mut files);
    files.sort();
    let mut source = String::from("pub(crate) const CUSTOM_FILES: &[(&str, &str)] = &[\n");
    for relative in files {
        let absolute = fs::canonicalize(root.join(&relative))
            .unwrap_or_else(|error| panic!("failed to resolve {relative}: {error}"));
        source.push_str(&format!(
            "    ({relative:?}, include_str!({:?})),\n",
            absolute.display().to_string()
        ));
    }
    source.push_str("];\n");
    fs::write(out_dir.join("custom_files.rs"), source).expect("write custom_files.rs");
}

fn collect(dir: &Path, root: &Path, files: &mut Vec<String>) {
    println!("cargo:rerun-if-changed={}", dir.display());
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, root, files);
        } else if path.file_name().is_some_and(|name| name != ".DS_Store") {
            let relative = path
                .strip_prefix(root)
                .expect("under the root")
                .to_string_lossy()
                .replace('\\', "/");
            files.push(relative);
        }
    }
}
