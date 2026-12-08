//! Acquire/verify/publish/activate alc updates. No agent, hub, bridge, or user
//! session is stopped, and no loaded generation executable is overwritten.

use std::collections::HashSet;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use flate2::read::GzDecoder;
use semver::Version;
use serde::{Deserialize, Serialize};

use crate::file_lock::{FileLock, canonical_path};
use crate::runtime::{self, ActiveManifest, FrontManifest, GenerationRecord};

const LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/treeleaves30760/all-code/releases/latest";
const API_DOWNLOAD_LIMIT: u64 = 4 * 1024 * 1024;
const CHECKSUM_DOWNLOAD_LIMIT: u64 = 1024 * 1024;
const ARCHIVE_DOWNLOAD_LIMIT: u64 = 256 * 1024 * 1024;
const EXTRACTED_ARCHIVE_LIMIT: u64 = 640 * 1024 * 1024;
const ARCHIVE_ENTRY_LIMIT: usize = 4096;
const ZIP_METADATA_LIMIT: u64 = 4 * 1024 * 1024;
const VERSION_OUTPUT_LIMIT: u64 = 64 * 1024;
const VERSION_TIMEOUT: Duration = Duration::from_secs(15);

/// [`VERSION_TIMEOUT`]; debug builds let tests raise it, since a suite that
/// starts several fresh 64 MB debug binaries at once on a loaded runner can
/// spend longer than a release binary ever should.
fn version_timeout() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(seconds) = std::env::var("ALC_VERSION_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
    {
        return Duration::from_secs(seconds);
    }
    VERSION_TIMEOUT
}

#[derive(Debug, Deserialize, Serialize)]
struct Release {
    tag_name: String,
    html_url: String,
    assets: Vec<ReleaseAsset>,
}

#[derive(Debug, Deserialize, Serialize)]
struct ReleaseAsset {
    name: String,
    browser_download_url: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct BundleManifest {
    schema: u32,
    version: String,
    platform: String,
    asset: String,
    archive_sha256: String,
    binary_sha256: String,
}

struct VerifiedPayload {
    // Keep the fresh, isolated extraction directory alive until publication.
    _extraction: tempfile::TempDir,
    binary: PathBuf,
    version: Version,
    digest: String,
}

struct VerifiedBundle {
    manifest: BundleManifest,
    release: Release,
    checksums: Vec<u8>,
    archive: Vec<u8>,
    payload: VerifiedPayload,
}

/// Local sources are handled before any GitHub lookup, including --check. --from
/// is always zero-network, even when the redundant --offline flag is omitted.
pub fn run(
    check_only: bool,
    force: bool,
    from: Option<&Path>,
    download_only: Option<&Path>,
    offline: bool,
    rollback: Option<&str>,
) -> Result<u8> {
    ensure!(
        !offline || from.is_some() || rollback.is_some(),
        "--offline requires --from or --rollback; no network request was made"
    );
    ensure!(
        !(check_only && download_only.is_some()),
        "--check cannot be combined with --download-only"
    );
    ensure!(
        !(rollback.is_some() && (from.is_some() || download_only.is_some() || check_only)),
        "--rollback cannot be combined with --from, --download-only, or --check"
    );
    if let Some(selector) = rollback {
        let front = runtime::install_front()?;
        rollback_to(&front, selector)?;
        return Ok(0);
    }

    // Validation of an unknown/corrupt/wrong-platform local bundle happens
    // before even resolving or creating any installed runtime paths.
    let bundle = if let Some(directory) = from {
        read_bundle(directory)?
    } else {
        let release = fetch_release()?;
        let latest = parse_release_version(&release.tag_name)?;
        if check_only {
            let (current, damage) = installed_version()?;
            print_check_or_damage(&current, damage.as_deref(), &latest, &release.html_url);
            return Ok(0);
        }
        if download_only.is_none() {
            let pending = recover_pending_activation(&runtime::install_front()?)?;
            let (current, damage) = installed_version()?;
            // A damaged installation is not up to date whatever its version:
            // the release it is at replaces the damaged copy.
            if let Some(problem) = &damage {
                ensure!(
                    latest >= current,
                    "{}",
                    cannot_repair(&current, problem, &latest)
                );
            } else if !pending && (latest < current || (latest == current && !force)) {
                print_no_update(&current, &latest);
                return Ok(0);
            }
        }
        acquire_bundle(release)?
    };

    if check_only {
        let (current, damage) = installed_version()?;
        print_check_or_damage(
            &current,
            damage.as_deref(),
            &bundle.payload.version,
            &bundle.release.html_url,
        );
        return Ok(0);
    }
    if let Some(directory) = download_only {
        persist_bundle(&bundle, directory)?;
        println!(
            "Verified alc {} bundle saved to {}. No installation was changed.",
            bundle.payload.version,
            directory.display()
        );
        return Ok(0);
    }

    let front = runtime::install_front()?;
    publish_and_activate(&front, &bundle.payload, force)?;
    print_path_note(&front);
    Ok(0)
}

/// Config-independent hidden installer entrypoint. The shell/PowerShell
/// installer verifies its archive, then asks its payload to perform the same
/// locked Rust transaction used by `alc update`.
pub fn install_payload(install_to: &Path, expected_version: &str) -> Result<u8> {
    let expected = parse_release_version(expected_version)?;
    // The running generation's own path when run through an installed front,
    // which is exactly what the front's copy came from.
    let source = runtime::self_exe().context("could not locate the installer payload")?;
    let version = packaged_version(&source)?;
    ensure!(
        version == expected,
        "installer expected alc {expected}, but the payload is alc {version}"
    );
    let digest = runtime::file_digest(&source)?;
    let extraction = tempfile::tempdir().context("could not prepare installer verification")?;
    let payload = VerifiedPayload {
        _extraction: extraction,
        binary: source,
        version,
        digest,
    };
    publish_and_activate(install_to, &payload, true)?;
    Ok(0)
}

/// The installed version, and what is wrong with its generation when its
/// full check finds it damaged.
fn installed_version() -> Result<(Version, Option<String>)> {
    let front = runtime::install_front()?;
    let root = front
        .parent()
        .context("install entrypoint has no parent directory")?
        .join(".alc");
    if let Some(installed) = runtime::read_installed(&root)? {
        // With damage, the version that can be trusted (`Installed::version`).
        let version =
            Version::parse(installed.version()).context("invalid installed active version")?;
        return Ok((version, installed.damage));
    }
    Ok((packaged_version(&front)?, None))
}

/// For `--check` (which still exits 0: it checked): a damaged installation
/// is never "up to date"; what is wrong, and what `alc update` will do with
/// the release that was found - the same words it would refuse with.
fn print_check_or_damage(current: &Version, damage: Option<&str>, offered: &Version, url: &str) {
    let Some(problem) = damage else {
        print_check(current, offered, url);
        return;
    };
    println!("Latest release: alc {offered}\n{url}");
    if offered < current {
        println!(
            "{}.",
            capitalised(&cannot_repair(current, problem, offered))
        );
    } else {
        println!(
            "The installed alc {current} is damaged ({problem}).\nRun `alc update` to replace it with a verified copy."
        );
    }
}

fn capitalised(text: &str) -> String {
    let mut characters = text.chars();
    characters
        .next()
        .map(|first| first.to_uppercase().chain(characters).collect())
        .unwrap_or_default()
}

/// Why a release older than a damaged installation is not installed over it.
fn cannot_repair(installed: &Version, problem: &str, offered: &Version) -> String {
    format!(
        "the installed alc {installed} is damaged ({problem}), and alc {offered} is older, so it \
         cannot replace it (an update never downgrades). Install alc {installed} again: its \
         installer, or `alc update --from <a bundle of alc {installed}> --offline`"
    )
}

fn print_check(current: &Version, latest: &Version, url: &str) {
    if latest > current {
        println!(
            "Update available: alc {current} -> {latest}\nRun `alc update` to install it.\n{url}"
        );
    } else if latest == current {
        println!("alc {current} is up to date.");
    } else {
        println!("alc {current} is newer than the latest release ({latest}).");
    }
}

fn print_no_update(current: &Version, latest: &Version) {
    if latest < current {
        println!(
            "alc {current} is newer than the requested release ({latest}); nothing to do. Use --rollback for an explicitly retained generation."
        );
    } else {
        println!("alc {current} is already up to date.");
    }
}

fn fetch_release() -> Result<Release> {
    let url = release_api_url();
    let bytes = download(&url, API_DOWNLOAD_LIMIT)
        .with_context(|| format!("could not query the latest alc release at {url}"))?;
    let release: Release =
        serde_json::from_slice(&bytes).context("GitHub returned invalid release metadata")?;
    ensure!(
        release.assets.len() <= ARCHIVE_ENTRY_LIMIT,
        "release contains too many assets"
    );
    Ok(release)
}

fn release_api_url() -> String {
    #[cfg(debug_assertions)]
    if let Ok(url) = env::var("ALC_UPDATE_API_URL") {
        return url;
    }
    LATEST_RELEASE_API.to_owned()
}

fn download(url: &str, limit: u64) -> Result<Vec<u8>> {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(180)))
        .build();
    let agent = ureq::Agent::new_with_config(config);
    let mut response = agent
        .get(url)
        .header("User-Agent", concat!("alc/", env!("CARGO_PKG_VERSION")))
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .call()
        .with_context(|| format!("GET {url} failed"))?;
    response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .with_context(|| format!("could not read {url}"))
}

fn parse_release_version(tag: &str) -> Result<Version> {
    let value = tag.strip_prefix('v').unwrap_or(tag);
    Version::parse(value).with_context(|| format!("release tag '{tag}' is not a valid version"))
}

fn platform_asset_name() -> Result<String> {
    let platform = runtime::platform_key()?;
    let extension = if cfg!(windows) { "zip" } else { "tar.gz" };
    Ok(format!("alc-{platform}.{extension}"))
}

fn find_asset<'a>(release: &'a Release, name: &str) -> Result<&'a ReleaseAsset> {
    let mut candidates = release.assets.iter().filter(|asset| asset.name == name);
    let asset = candidates
        .next()
        .with_context(|| format!("release {} does not contain {name}", release.tag_name))?;
    ensure!(
        candidates.next().is_none(),
        "release contains duplicate asset {name}"
    );
    Ok(asset)
}

fn checksum_for(contents: &[u8], asset_name: &str) -> Result<String> {
    ensure!(
        contents.len() as u64 <= CHECKSUM_DOWNLOAD_LIMIT,
        "checksums.txt exceeds its size limit"
    );
    let text = std::str::from_utf8(contents).context("checksums.txt is not valid UTF-8")?;
    let mut found = None;
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let Some(hash) = fields.next() else { continue };
        let Some(name) = fields.next() else { continue };
        if name.strip_prefix('*').unwrap_or(name) == asset_name {
            ensure!(
                fields.next().is_none(),
                "the published checksum line for {asset_name} is invalid"
            );
            ensure!(
                hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()),
                "the published checksum for {asset_name} is invalid"
            );
            ensure!(
                found.is_none(),
                "checksums.txt contains duplicate checksums for {asset_name}"
            );
            found = Some(hash.to_ascii_lowercase());
        }
    }
    found.with_context(|| format!("checksums.txt does not contain {asset_name}"))
}

fn verify_checksum(bytes: &[u8], expected: &str, name: &str) -> Result<()> {
    let actual = runtime::bytes_digest(bytes);
    ensure!(
        actual == expected,
        "checksum mismatch for {name}: expected {expected}, got {actual}"
    );
    Ok(())
}

fn acquire_bundle(release: Release) -> Result<VerifiedBundle> {
    let version = parse_release_version(&release.tag_name)?;
    let asset = platform_asset_name()?;
    let archive_asset = find_asset(&release, &asset)?;
    let checksum_asset = find_asset(&release, "checksums.txt")?;
    println!(
        "Downloading alc {version} for {}...",
        runtime::platform_key()?
    );
    let checksums = download(
        &checksum_asset.browser_download_url,
        CHECKSUM_DOWNLOAD_LIMIT,
    )
    .context("could not download release checksums")?;
    let expected = checksum_for(&checksums, &asset)?;
    let archive = download(&archive_asset.browser_download_url, ARCHIVE_DOWNLOAD_LIMIT)
        .with_context(|| format!("could not download {asset}"))?;
    verify_checksum(&archive, &expected, &asset)?;
    let payload = verify_archive(&archive, &asset, &version)?;
    println!("Verified {asset} (SHA-256 and alc version).");
    let manifest = BundleManifest {
        schema: runtime::FORMAT_VERSION,
        version: version.to_string(),
        platform: runtime::platform_key()?,
        asset,
        archive_sha256: expected,
        binary_sha256: payload.digest.clone(),
    };
    Ok(VerifiedBundle {
        manifest,
        release,
        checksums,
        archive,
        payload,
    })
}

fn verify_archive(archive: &[u8], asset: &str, expected: &Version) -> Result<VerifiedPayload> {
    let extraction = tempfile::Builder::new()
        .prefix("alc-payload-")
        .tempdir()
        .context("could not create an isolated extraction directory")?;
    let binary = extract_binary(archive, asset, extraction.path())?;
    let digest = runtime::file_digest(&binary)?;
    let version = packaged_version(&binary)?;
    ensure!(
        &version == expected,
        "release metadata says {expected}, but the downloaded binary is {version}"
    );
    Ok(VerifiedPayload {
        _extraction: extraction,
        binary,
        version,
        digest,
    })
}

fn read_bundle(directory: &Path) -> Result<VerifiedBundle> {
    runtime::require_directory(directory)?;
    let manifest_bytes =
        runtime::read_bounded(&directory.join("bundle.json"), runtime::METADATA_LIMIT)?;
    let manifest: BundleManifest =
        serde_json::from_slice(&manifest_bytes).context("invalid offline bundle manifest")?;
    ensure!(
        manifest.schema == runtime::FORMAT_VERSION,
        "unsupported offline bundle schema {}",
        manifest.schema
    );
    ensure!(
        manifest.platform == runtime::platform_key()?,
        "offline bundle targets {}, not {}",
        manifest.platform,
        runtime::platform_key()?
    );
    let asset = platform_asset_name()?;
    ensure!(
        manifest.asset == asset,
        "offline bundle has the wrong target asset"
    );
    ensure!(
        runtime::valid_digest(&manifest.archive_sha256)
            && runtime::valid_digest(&manifest.binary_sha256),
        "offline bundle contains invalid digests"
    );
    let version = Version::parse(&manifest.version).context("invalid offline bundle version")?;
    let release_bytes = runtime::read_bounded(&directory.join("release.json"), API_DOWNLOAD_LIMIT)?;
    let release: Release =
        serde_json::from_slice(&release_bytes).context("invalid offline release metadata")?;
    ensure!(
        parse_release_version(&release.tag_name)? == version,
        "offline bundle release version does not match its manifest"
    );
    ensure!(
        release.assets.len() <= ARCHIVE_ENTRY_LIMIT,
        "offline release contains too many assets"
    );
    find_asset(&release, &asset)?;
    find_asset(&release, "checksums.txt")?;
    let checksums =
        runtime::read_bounded(&directory.join("checksums.txt"), CHECKSUM_DOWNLOAD_LIMIT)?;
    let expected = checksum_for(&checksums, &asset)?;
    ensure!(
        expected == manifest.archive_sha256,
        "offline bundle checksum does not match its manifest"
    );
    let archive = runtime::read_bounded(&directory.join(&asset), ARCHIVE_DOWNLOAD_LIMIT)?;
    verify_checksum(&archive, &expected, &asset)?;
    let payload = verify_archive(&archive, &asset, &version)?;
    ensure!(
        payload.digest == manifest.binary_sha256,
        "offline bundle executable digest does not match its manifest"
    );
    Ok(VerifiedBundle {
        manifest,
        release,
        checksums,
        archive,
        payload,
    })
}

fn persist_bundle(bundle: &VerifiedBundle, directory: &Path) -> Result<()> {
    let directory = canonical_path(directory)?;
    if directory.try_exists()? {
        runtime::require_directory(&directory)?;
        ensure!(
            fs::read_dir(&directory)?.next().is_none(),
            "bundle destination must be new or empty: {}",
            directory.display()
        );
    }
    let parent = directory
        .parent()
        .context("bundle directory has no parent")?;
    fs::create_dir_all(parent)?;
    let stage = tempfile::Builder::new()
        .prefix(".alc-bundle-")
        .tempdir_in(parent)?;
    write_new(&stage.path().join(&bundle.manifest.asset), &bundle.archive)?;
    write_new(&stage.path().join("checksums.txt"), &bundle.checksums)?;
    write_new(
        &stage.path().join("release.json"),
        &serde_json::to_vec_pretty(&bundle.release)?,
    )?;
    write_new(
        &stage.path().join("bundle.json"),
        &serde_json::to_vec_pretty(&bundle.manifest)?,
    )?;
    runtime::sync_directory(stage.path())?;
    if directory.try_exists()? {
        fs::remove_dir(&directory).context("bundle destination is no longer empty")?;
    }
    fs::rename(stage.path(), &directory).context("could not publish the offline bundle")?;
    runtime::sync_directory(parent)
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn extract_binary(archive: &[u8], asset: &str, destination: &Path) -> Result<PathBuf> {
    ensure!(
        archive.len() as u64 <= ARCHIVE_DOWNLOAD_LIMIT,
        "release archive exceeds its size limit"
    );
    runtime::require_directory(destination)?;
    ensure!(
        fs::read_dir(destination)?.next().is_none(),
        "extraction directory must be empty"
    );
    let output = destination.join(runtime::binary_name());
    if asset.ends_with(".zip") {
        extract_zip_file(archive, &output)?;
    } else {
        extract_tar_file(archive, &output)?;
    }
    ensure!(
        output.is_file(),
        "release archive does not contain {}",
        runtime::binary_name()
    );
    runtime::make_executable(&output)?;
    Ok(output)
}

fn validate_zip_headers(bytes: &[u8]) -> Result<()> {
    const EOCD: &[u8] = b"PK\x05\x06";
    const CENTRAL: &[u8] = b"PK\x01\x02";
    const LOCAL: &[u8] = b"PK\x03\x04";
    const ZIP64_LOCATOR: &[u8] = b"PK\x06\x07";

    ensure!(bytes.len() >= 22, "truncated release ZIP end record");
    let mut end = None;
    // The zip parser searches the entire input and can fall back to an earlier
    // end record. Reject every second structurally plausible candidate before
    // giving that parser any untrusted count.
    for (offset, magic) in bytes.windows(4).enumerate() {
        if magic != EOCD {
            continue;
        }
        let Some(header) = bytes.get(offset..offset + 22) else {
            continue;
        };
        let comment = zip_u16(header, 20) as usize;
        if offset + 22 + comment > bytes.len() {
            continue;
        }
        let central = zip_u32(header, 16) as usize;
        let has_locator = offset >= 20 && bytes[offset - 20..].starts_with(ZIP64_LOCATOR);
        let terminal = offset + 22 + comment == bytes.len();
        // Known(0) makes the advertised central signature mandatory. Zero-entry
        // records and ZIP64 locators are the parser's other candidate paths.
        let plausible = zip_u16(header, 10) == 0
            || has_locator
            || (central < offset && bytes[central..].starts_with(CENTRAL));
        if terminal || plausible {
            ensure!(end.is_none(), "release ZIP contains ambiguous end records");
            end = Some(offset);
        }
    }
    let end = end.context("release ZIP has no end record")?;
    ensure!(
        !(end >= 20 && bytes[end - 20..].starts_with(ZIP64_LOCATOR)),
        "release ZIP uses unsupported ZIP64 metadata"
    );
    let header = &bytes[end..end + 22];
    ensure!(
        end + 22 + zip_u16(header, 20) as usize == bytes.len(),
        "release ZIP has trailing data"
    );
    ensure!(
        zip_u16(header, 4) == 0 && zip_u16(header, 6) == 0,
        "release ZIP uses unsupported multiple disks"
    );
    let count = zip_u16(header, 10) as usize;
    ensure!(
        count != u16::MAX as usize
            && zip_u32(header, 12) != u32::MAX
            && zip_u32(header, 16) != u32::MAX,
        "release ZIP uses unsupported ZIP64 metadata"
    );
    ensure!(
        count <= ARCHIVE_ENTRY_LIMIT,
        "release ZIP contains too many entries"
    );
    ensure!(
        zip_u16(header, 8) as usize == count,
        "release ZIP has inconsistent disk entry counts"
    );
    let start = zip_u32(header, 16) as usize;
    let size = zip_u32(header, 12) as usize;
    ensure!(
        start.checked_add(size) == Some(end),
        "release ZIP central directory has invalid bounds"
    );
    let mut position = start;
    let mut names = HashSet::new();
    let mut metadata_size = 0_usize;
    for _ in 0..count {
        let fixed_end = position.checked_add(46).context("ZIP header overflow")?;
        ensure!(fixed_end <= end, "truncated release ZIP central header");
        let entry = &bytes[position..fixed_end];
        ensure!(
            entry.starts_with(CENTRAL),
            "invalid release ZIP central header"
        );
        ensure!(
            zip_u16(entry, 34) == 0,
            "release ZIP entry uses unsupported multiple disks"
        );
        let compressed = zip_u32(entry, 20);
        let uncompressed = zip_u32(entry, 24);
        let local = zip_u32(entry, 42);
        ensure!(
            compressed != u32::MAX && uncompressed != u32::MAX && local != u32::MAX,
            "release ZIP uses unsupported ZIP64 metadata"
        );
        ensure!(
            u64::from(compressed) <= ARCHIVE_DOWNLOAD_LIMIT
                && u64::from(uncompressed) <= runtime::BINARY_LIMIT,
            "release ZIP entry exceeds its size limit"
        );
        let name_end = fixed_end + zip_u16(entry, 28) as usize;
        let extra_end = name_end + zip_u16(entry, 30) as usize;
        let entry_end = extra_end + zip_u16(entry, 32) as usize;
        ensure!(entry_end <= end, "truncated release ZIP central fields");
        metadata_size = metadata_size
            .checked_add(entry_end - fixed_end)
            .context("ZIP metadata size overflow")?;
        ensure!(
            metadata_size as u64 <= ZIP_METADATA_LIMIT,
            "release ZIP metadata exceeds its size limit"
        );
        let name = &bytes[fixed_end..name_end];
        ensure!(
            names.insert(name),
            "release ZIP contains duplicate entry names"
        );
        validate_zip_extra(&bytes[name_end..extra_end])?;

        // Require unshifted classic local headers, and bound their data before
        // the central directory. ZIP64 extras must not rewrite checked sizes.
        let local = local as usize;
        let local_end = local.checked_add(30).context("ZIP local header overflow")?;
        ensure!(
            local_end <= start,
            "invalid release ZIP local header bounds"
        );
        let local_header = &bytes[local..local_end];
        ensure!(
            local_header.starts_with(LOCAL),
            "invalid release ZIP local header"
        );
        ensure!(
            zip_u32(local_header, 18) != u32::MAX && zip_u32(local_header, 22) != u32::MAX,
            "release ZIP uses unsupported ZIP64 metadata"
        );
        let local_name_end = local_end + zip_u16(local_header, 26) as usize;
        let data_start = local_name_end + zip_u16(local_header, 28) as usize;
        ensure!(data_start <= start, "invalid release ZIP local fields");
        ensure!(
            &bytes[local_end..local_name_end] == name,
            "release ZIP local and central names disagree"
        );
        validate_zip_extra(&bytes[local_name_end..data_start])?;
        ensure!(
            data_start
                .checked_add(compressed as usize)
                .is_some_and(|data_end| data_end <= start),
            "release ZIP entry data exceeds its bounds"
        );
        position = entry_end;
    }
    ensure!(
        position == end,
        "release ZIP central directory size disagrees with its count"
    );
    Ok(())
}

fn zip_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn zip_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn validate_zip_extra(mut bytes: &[u8]) -> Result<()> {
    while !bytes.is_empty() {
        ensure!(bytes.len() >= 4, "truncated release ZIP extra field");
        ensure!(
            zip_u16(bytes, 0) != 1,
            "release ZIP uses unsupported ZIP64 metadata"
        );
        let size = zip_u16(bytes, 2) as usize;
        bytes = bytes
            .get(4 + size..)
            .context("truncated release ZIP extra field")?;
    }
    Ok(())
}

fn extract_zip_file(bytes: &[u8], destination: &Path) -> Result<()> {
    validate_zip_headers(bytes)?;
    let mut archive = zip::ZipArchive::with_config(
        zip::read::Config {
            archive_offset: zip::read::ArchiveOffset::Known(0),
        },
        Cursor::new(bytes),
    )
    .context("release is not a valid ZIP archive")?;
    ensure!(
        archive.offset() == 0,
        "release ZIP has a shifted archive offset"
    );
    ensure!(
        archive.len() <= ARCHIVE_ENTRY_LIMIT,
        "release ZIP contains too many entries"
    );
    let mut found = false;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .context("could not read release ZIP entry")?;
        // zip 9 decodes the name on demand, and fails only for a name that
        // is neither UTF-8 nor CP437: a malformed archive, refused whole.
        let name = entry
            .name()
            .context("could not read a release ZIP entry's name")?;
        if name != runtime::binary_name() {
            continue;
        }
        ensure!(!found, "release ZIP contains duplicate executable entries");
        ensure!(
            entry.is_file()
                && entry
                    .unix_mode()
                    .is_none_or(|mode| mode & 0o170000 != 0o120000),
            "release ZIP executable is not a regular file"
        );
        ensure!(
            entry.size() <= runtime::BINARY_LIMIT,
            "release executable exceeds its size limit"
        );
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(destination)?;
        let size = io::copy(
            &mut entry.by_ref().take(runtime::BINARY_LIMIT + 1),
            &mut output,
        )?;
        ensure!(
            size <= runtime::BINARY_LIMIT,
            "release executable exceeds its size limit"
        );
        output.sync_all()?;
        found = true;
    }
    ensure!(
        found,
        "release ZIP does not contain {}",
        runtime::binary_name()
    );
    Ok(())
}

struct BoundedReader<R> {
    inner: R,
    remaining: u64,
}

impl<R: Read> Read for BoundedReader<R> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            return Err(io::Error::other(
                "decompressed release archive exceeds its size limit",
            ));
        }
        let limit = output
            .len()
            .min(self.remaining.min(usize::MAX as u64) as usize);
        let size = self.inner.read(&mut output[..limit])?;
        self.remaining -= size as u64;
        Ok(size)
    }
}

fn extract_tar_file(bytes: &[u8], destination: &Path) -> Result<()> {
    // Inspect headers first so tar's GNU long-name/PAX parsers never allocate an
    // attacker-advertised, unbounded metadata record. Package archives have
    // short root names and do not need extended headers.
    validate_tar_headers(bytes)?;
    let decoder = GzDecoder::new(Cursor::new(bytes));
    let mut archive = tar::Archive::new(BoundedReader {
        inner: decoder,
        remaining: EXTRACTED_ARCHIVE_LIMIT,
    });
    let mut found = false;
    for (index, entry) in archive
        .entries()
        .context("release is not a valid tar archive")?
        .enumerate()
    {
        ensure!(
            index < ARCHIVE_ENTRY_LIMIT,
            "release tar contains too many entries"
        );
        let mut entry = entry.context("could not read release archive entry")?;
        ensure!(
            entry.size() <= runtime::BINARY_LIMIT,
            "release archive entry exceeds its size limit"
        );
        let name = entry
            .path()
            .context("release archive contains an invalid path")?;
        // Only the root payload is extracted. Never unpack paths, links, scripts,
        // or filenames supplied by the archive into the install directory.
        if name != Path::new(runtime::binary_name())
            && name != Path::new(&format!("./{}", runtime::binary_name()))
        {
            continue;
        }
        ensure!(!found, "release tar contains duplicate executable entries");
        ensure!(
            entry.header().entry_type().is_file(),
            "release executable is not a regular file"
        );
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(destination)?;
        let size = io::copy(
            &mut entry.by_ref().take(runtime::BINARY_LIMIT + 1),
            &mut output,
        )?;
        ensure!(
            size <= runtime::BINARY_LIMIT,
            "release executable exceeds its size limit"
        );
        output.sync_all()?;
        found = true;
    }
    ensure!(
        found,
        "release tar does not contain {}",
        runtime::binary_name()
    );
    Ok(())
}

fn validate_tar_headers(bytes: &[u8]) -> Result<()> {
    let mut decoder = BoundedReader {
        inner: GzDecoder::new(Cursor::new(bytes)),
        remaining: EXTRACTED_ARCHIVE_LIMIT,
    };
    for _ in 0..ARCHIVE_ENTRY_LIMIT {
        let mut header = [0_u8; 512];
        decoder
            .read_exact(&mut header)
            .context("truncated release tar header")?;
        if header.iter().all(|byte| *byte == 0) {
            return Ok(());
        }
        ensure!(
            matches!(header[156], 0 | b'0'..=b'6'),
            "release tar uses unsupported extended metadata or entry type"
        );
        // Only the traditional bounded octal size field is accepted. GNU binary
        // numbers/PAX overrides are unnecessary for alc's release artifacts.
        let raw = std::str::from_utf8(&header[124..136]).context("invalid tar size field")?;
        let raw = raw.trim_matches(['\0', ' ']);
        let size = if raw.is_empty() {
            0
        } else {
            u64::from_str_radix(raw, 8).context("invalid tar entry size")?
        };
        ensure!(
            size <= runtime::BINARY_LIMIT,
            "release tar entry exceeds its size limit"
        );
        let padded = size.checked_add(511).context("tar entry size overflow")? / 512 * 512;
        let copied = io::copy(&mut decoder.by_ref().take(padded), &mut io::sink())?;
        ensure!(copied == padded, "truncated release tar entry");
    }
    bail!("release tar contains too many entries")
}

fn packaged_version(binary: &Path) -> Result<Version> {
    // Probe output is bounded on disk rather than collected into an unbounded
    // Vec or drained by threads that can hang on an inherited grandchild pipe.
    let probe = tempfile::Builder::new().prefix("alc-version-").tempdir()?;
    let stdout_path = probe.path().join("stdout");
    let stderr_path = probe.path().join("stderr");
    let stdout = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&stdout_path)?;
    let stderr = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&stderr_path)?;
    let mut command = Command::new(binary);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr);
    runtime::scrub_runtime_env(&mut command);
    let mut child = command
        .spawn()
        .with_context(|| format!("could not run downloaded binary {}", binary.display()))?;
    let start = Instant::now();
    let status = loop {
        if fs::metadata(&stdout_path)?.len() > VERSION_OUTPUT_LIMIT
            || fs::metadata(&stderr_path)?.len() > VERSION_OUTPUT_LIMIT
        {
            let _ = child.kill();
            let _ = child.wait();
            bail!("alc --version exceeded its output limit");
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() >= version_timeout() {
            let _ = child.kill();
            let _ = child.wait();
            bail!("alc --version timed out during payload verification");
        }
        thread::sleep(Duration::from_millis(10));
    };
    ensure!(
        status.success(),
        "downloaded alc binary failed its version check"
    );
    let stdout = runtime::read_bounded(&stdout_path, VERSION_OUTPUT_LIMIT)?;
    let stdout = std::str::from_utf8(&stdout).context("alc --version returned invalid UTF-8")?;
    parse_binary_version(stdout.trim())
}

fn parse_binary_version(output: &str) -> Result<Version> {
    let mut fields = output.split_whitespace();
    ensure!(
        fields.next() == Some("alc"),
        "unexpected version output: {output}"
    );
    let version = fields
        .next()
        .with_context(|| format!("unexpected version output: {output}"))?;
    ensure!(
        fields.next().is_none(),
        "unexpected version output: {output}"
    );
    Version::parse(version).with_context(|| format!("invalid packaged alc version: {version}"))
}

/// Finish a durable activation before an online up-to-date decision. A pending
/// front bootstrap still needs the requested payload; do not silently skip it.
fn recover_pending_activation(front: &Path) -> Result<bool> {
    let front = canonical_path(front)?;
    let root = front
        .parent()
        .context("install entrypoint has no parent")?
        .join(".alc");
    if !root.try_exists()? {
        return Ok(false);
    }
    runtime::require_directory(&root)?;
    let _lock = FileLock::acquire(&root.join("publish.lock"))?;
    runtime::require_layout(&root)?;
    let (active, damage) = split_installed(runtime::read_installed(&root)?)?;
    let marker = read_marker(&root, active.as_ref(), damage.as_ref())?;
    let stable = runtime::read_front(&root, &front, active.as_ref())?;
    if finish_pending_activation(
        &root,
        active.as_ref(),
        damage.as_ref(),
        marker.finishable(),
        stable.as_ref(),
    )? {
        set_aside_replaced(&root, damage.as_ref());
        if let Some(finished) = marker.finishable() {
            refresh_front(&root, &front, finished);
        }
    }
    Ok(stable.is_none() && marker.manifest.is_some())
}

/// Once another generation is active, sets aside `damaged` - the active one
/// that failed its full check under this same lock - unless it is now the
/// active or the rollback generation, or verifies after all (checked again
/// here). A process may still run its executable, so it is renamed, not
/// deleted; the sweep removes it once nothing does. Best effort, and said.
/// Caller holds `publish.lock`.
fn set_aside_replaced(root: &Path, damaged: Option<&Damaged>) {
    let Some(damaged) = damaged else {
        return;
    };
    // A copy that verifies by itself is never touched: only its record was
    // wrong. (`set_aside_damaged` asks the generation alone again.)
    if damaged.sound {
        return;
    }
    let digest = &damaged.record.digest;
    let in_use = match runtime::read_installed(root) {
        Ok(Some(installed)) => {
            installed.active.current.digest == *digest
                || installed
                    .active
                    .previous
                    .is_some_and(|previous| previous.digest == *digest)
        }
        // Nothing to compare with: leave it.
        _ => true,
    };
    if in_use {
        return;
    }
    match runtime::set_aside_damaged(root, digest) {
        Ok(true) => println!(
            "The damaged copy of alc {} was set aside; it is removed once nothing runs it.",
            damaged.version
        ),
        Ok(false) => {}
        Err(error) => println!(
            "The damaged copy of alc {} could not be set aside ({error:#}); it stays where it is, unused.",
            damaged.version
        ),
    }
}

/// The pending activation (`activation.json`).
struct Marker {
    manifest: Option<ActiveManifest>,
    /// Its generation failed its check, so it cannot be finished.
    damaged: bool,
}

impl Marker {
    fn finishable(&self) -> Option<&ActiveManifest> {
        self.manifest.as_ref().filter(|_| !self.damaged)
    }
}

/// Reads the pending activation without letting a damaged generation it
/// names stop the update that would replace it. Such a marker cannot be
/// finished. With an active installation to fall back on it is abandoned
/// (said, and removed); without one - an unfinished first install - it is
/// kept for its record of what was installed before, and the publication
/// that follows replaces it and the generation it names. Caller holds
/// `publish.lock`.
///
/// Over a damaged active installation (`damaged`), a marker whose generation
/// verifies is finished only when it is exactly what a publication there
/// writes (`replaces_damaged`). Any other - an older release, one that does
/// not follow on from what is installed - is abandoned too (said, removed)
/// rather than refused on every run: the update under way decides what
/// becomes active, through the downgrade rule.
fn read_marker(
    root: &Path,
    active: Option<&ActiveManifest>,
    damaged: Option<&Damaged>,
) -> Result<Marker> {
    let Some(pending) = runtime::read_pending(root)? else {
        return Ok(Marker {
            manifest: None,
            damaged: false,
        });
    };
    let Some(problem) = pending.damage else {
        if let (Some(active), Some(damaged)) = (active, damaged) {
            let marker = &pending.active;
            let follows = marker.current == active.current
                || marker.previous.as_ref() == Some(&active.current)
                || replaces_damaged(active, damaged, marker);
            if !follows {
                println!(
                    "An unfinished update to alc {} was abandoned: the installed alc {} is damaged, and that update is not what installing over it would write (an older release, or one that does not follow on from it).",
                    marker.current.version, damaged.version
                );
                cancel_pending_activation(root)?;
                return Ok(Marker {
                    manifest: None,
                    damaged: false,
                });
            }
        }
        return Ok(Marker {
            manifest: Some(pending.active),
            damaged: false,
        });
    };
    if active.is_some() {
        println!(
            "An unfinished update to alc {} was abandoned: its copy failed its check ({problem}).",
            pending.active.current.version
        );
        cancel_pending_activation(root)?;
        return Ok(Marker {
            manifest: None,
            damaged: false,
        });
    }
    Ok(Marker {
        manifest: Some(pending.active),
        damaged: true,
    })
}

fn finish_pending_activation(
    root: &Path,
    active: Option<&ActiveManifest>,
    damaged: Option<&Damaged>,
    marker: Option<&ActiveManifest>,
    stable: Option<&FrontManifest>,
) -> Result<bool> {
    let Some(marker) = marker else {
        return Ok(false);
    };
    if let Some(active) = active {
        // A release that replaces a damaged active one keeps the damaged
        // one out of --rollback: its marker extends what came before it.
        ensure!(
            marker.current == active.current
                || marker.previous.as_ref() == Some(&active.current)
                || damaged.is_some_and(|damaged| replaces_damaged(active, damaged, marker)),
            "pending activation does not extend the installed generation"
        );
    }
    if stable.is_none() {
        return Ok(false);
    }
    // The generation it would keep for --rollback was damaged since the
    // marker was written: it is not offered (and, no longer in use, it is
    // set aside like any other damaged copy).
    let mut marker = marker.clone();
    if let Some(previous) = &marker.previous
        && let Some(problem) = runtime::generation_damage(root, &previous.digest)?
    {
        println!(
            "alc {} is no longer kept for --rollback: its copy failed its check ({problem}).",
            previous.version
        );
        marker.previous = None;
    }
    runtime::write_active(root, &marker)?;
    cancel_pending_activation(root)?;
    Ok(true)
}

fn cancel_pending_activation(root: &Path) -> Result<()> {
    for name in ["activation.json", "pending.json"] {
        match fs::remove_file(root.join(name)) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("could not cancel pending activation"),
        }
    }
    runtime::sync_directory(root)
}

/// A damaged active installation, as read under the lock.
#[derive(Clone)]
struct Damaged {
    /// The record `active.json` holds for it.
    record: GenerationRecord,
    /// What its full check found.
    problem: String,
    /// The version as far as anything can be trusted
    /// (`runtime::Installed::version`): the generation's own manifest when
    /// the generation verifies by itself, otherwise `active.json`'s record.
    version: Version,
    /// The generation verifies by itself: only `active.json`'s record of it
    /// is wrong, and the copy is never set aside.
    sound: bool,
}

fn split_installed(
    installed: Option<runtime::Installed>,
) -> Result<(Option<ActiveManifest>, Option<Damaged>)> {
    let Some(installed) = installed else {
        return Ok((None, None));
    };
    let damaged = match &installed.damage {
        Some(problem) => Some(Damaged {
            record: installed.active.current.clone(),
            problem: problem.clone(),
            version: Version::parse(installed.version())
                .context("invalid installed active version")?,
            sound: installed.sound.is_some(),
        }),
        None => None,
    };
    Ok((Some(installed.active), damaged))
}

/// Whether `marker` is exactly what a publication over the damaged active
/// installation `active` writes: its generation verified in full when it
/// was read (`read_marker`, and `write_active` checks it again), its
/// `previous` is the active one's with the new generation left out, and its
/// version is not older than the damaged one's - so finishing it neither
/// skips the downgrade rule nor activates anything a publication would not.
fn replaces_damaged(active: &ActiveManifest, damaged: &Damaged, marker: &ActiveManifest) -> bool {
    let previous = active
        .previous
        .clone()
        .filter(|previous| previous.digest != marker.current.digest);
    marker.previous == previous
        && Version::parse(&marker.current.version).is_ok_and(|version| version >= damaged.version)
}

fn publish_and_activate(front: &Path, payload: &VerifiedPayload, force: bool) -> Result<()> {
    let front = canonical_path(front)?;
    ensure!(
        front
            .file_name()
            .is_some_and(|name| name == runtime::binary_name()),
        "--install-to must name the full alc executable path, ending in {}",
        runtime::binary_name()
    );
    ensure!(
        runtime::file_digest(&payload.binary)? == payload.digest,
        "verified payload changed before installation"
    );
    let parent = front.parent().context("install entrypoint has no parent")?;
    fs::create_dir_all(parent)
        .with_context(|| format!("could not create install directory {}", parent.display()))?;
    let root = parent.join(".alc");
    fs::create_dir_all(&root)?;
    runtime::require_directory(&root)?;
    let _lock = FileLock::acquire(&root.join("publish.lock"))?;
    // Nothing is listed or removed through a linked `generations`.
    runtime::require_layout(&root)?;
    // What an interrupted publication or repair left, even when this one
    // turns out to have nothing to install.
    runtime::sweep_generations(&root);

    // Another updater may have activated a newer version while acquisition was
    // in progress. The compiled/running version is not the installed version.
    // A damaged active generation is read, not refused: installing its own
    // release replaces it (`runtime::publish_generation`).
    let (mut active, mut damage) = split_installed(runtime::read_installed(&root)?)?;
    // The damaged generation, if any: once another is active, it is set
    // aside (unless only its record was wrong).
    let damaged_active = damage.clone();
    // A durable marker records the intended activation before an initial front
    // rename. Recover before version comparisons, including same-version retries.
    let marker = read_marker(&root, active.as_ref(), damage.as_ref())?;
    let front_manifest = runtime::read_front(&root, &front, active.as_ref())?;
    let finished = finish_pending_activation(
        &root,
        active.as_ref(),
        damage.as_ref(),
        marker.finishable(),
        front_manifest.as_ref(),
    )?;
    let mut activation_marker = marker.manifest;
    if finished {
        (active, damage) = split_installed(runtime::read_installed(&root)?)?;
        activation_marker = None;
    }
    let existing = if let Some(active) = &active {
        Some(active.current.clone())
    } else if let Some(marker) = &activation_marker {
        marker.previous.clone()
    } else if front.try_exists()? {
        Some(GenerationRecord {
            digest: runtime::file_digest(&front)?,
            version: packaged_version(&front)?.to_string(),
            platform: runtime::platform_key()?,
        })
    } else {
        None
    };
    if let Some(existing) = &existing {
        // A damaged installation's version is the one that can be trusted:
        // its own manifest's when only `active.json`'s record is wrong.
        let installed = match &damage {
            Some(damaged) => damaged.version.clone(),
            None => Version::parse(&existing.version)?,
        };
        if let Some(damaged) = &damage {
            // Not up to date, whatever the version: its own release, or a
            // newer one, replaces it.
            ensure!(
                payload.version >= installed,
                "{}",
                cannot_repair(&installed, &damaged.problem, &payload.version)
            );
        } else if payload.version < installed || (payload.version == installed && !force) {
            print_no_update(&installed, &payload.version);
            if active.is_some() && activation_marker.is_some() {
                fs::remove_file(root.join("activation.json"))?;
                runtime::sync_directory(&root)?;
            }
            set_aside_replaced(&root, damaged_active.as_ref());
            // A pending activation finished by this run is an activation.
            if finished && let Some(active) = &active {
                refresh_front(&root, &front, active);
            }
            return Ok(());
        }
    }

    if active.is_none()
        && activation_marker.is_none()
        && let Some(existing) = &existing
    {
        runtime::publish_generation(&root, &front, existing)
            .context("could not retain the previous executable for rollback")?;
    }
    let next = GenerationRecord {
        digest: payload.digest.clone(),
        version: payload.version.to_string(),
        platform: runtime::platform_key()?,
    };
    let published = runtime::publish_generation(&root, &payload.binary, &next)?;
    if let Some(problem) = &published.replaced {
        println!(
            "Repaired alc {}: the installed copy in {} failed its check ({problem}). It was replaced with a verified copy of this release.",
            next.version,
            runtime::shown(published.exe.parent().unwrap_or(&published.exe))
        );
    }
    let previous = match &active {
        Some(active) if active.current.digest == next.digest => active.previous.clone(),
        // A damaged generation is not offered for --rollback; the one
        // before it still is.
        Some(active) if damage.is_some() => active
            .previous
            .clone()
            .filter(|previous| previous.digest != next.digest),
        Some(active) => Some(active.current.clone()),
        None => existing.filter(|existing| existing.digest != next.digest),
    };
    if let (Some(active), Some(damaged)) = (&active, &damage)
        && active.current.digest != next.digest
    {
        if damaged.sound {
            println!(
                "The record of the active alc {} in active.json was wrong ({}); its copy verifies and is kept, unchanged. alc {} takes its place.",
                damaged.version, damaged.problem, next.version
            );
        } else {
            println!(
                "The active alc {} was damaged ({}); alc {} takes its place, and the damaged copy is set aside, not offered for --rollback.",
                active.current.version, damaged.problem, next.version
            );
        }
    }
    let activation = ActiveManifest {
        schema: runtime::FORMAT_VERSION,
        current: next.clone(),
        previous,
    };
    runtime::write_activation_marker(&root, &activation)?;
    runtime::crash_for_test("marked");

    if front_manifest.is_none() {
        // A directly running new front is proof that this exact content has a
        // dispatcher. An installer payload must otherwise bootstrap the old
        // front using one atomic rename, not truncate/cp over a loaded image.
        let running = runtime::self_exe()?;
        let front_is_running_dispatcher =
            running == front && runtime::file_digest(&front)? == runtime::running_digest()?;
        let stable = if front_is_running_dispatcher {
            FrontManifest {
                schema: runtime::FORMAT_VERSION,
                dispatcher: 1,
                digest: runtime::file_digest(&front)?,
                version: env!("CARGO_PKG_VERSION").into(),
                platform: runtime::platform_key()?,
            }
        } else {
            bootstrap_front(&front, &root, &published.exe, &next)?;
            FrontManifest {
                schema: runtime::FORMAT_VERSION,
                dispatcher: 1,
                digest: next.digest.clone(),
                version: next.version.clone(),
                platform: next.platform.clone(),
            }
        };
        runtime::write_front(&root, &stable)?;
    }

    runtime::write_active(&root, &activation)?;
    cancel_pending_activation(&root)?;
    set_aside_replaced(&root, damaged_active.as_ref());
    refresh_front(&root, &front, &activation);
    relink_if_running(&root, &activation);
    println!("Activated alc {} at {}.", next.version, front.display());
    println!(
        "Existing sessions keep their pinned executables; retained generations are available for --rollback."
    );
    Ok(())
}

/// On Windows the front is kept a copy of the active generation, so commands
/// run in one process (`runtime::front`). Only code that is itself the
/// activated generation replaces the front: an activation of any other
/// generation leaves it to that generation's first command, so the front is
/// never made of code that predates running as one. Best effort and silent:
/// the front keeps dispatching by spawn if this fails. Caller holds
/// `publish.lock`.
fn relink_if_running(root: &Path, activation: &ActiveManifest) {
    #[cfg(windows)]
    if runtime::running_digest().is_ok_and(|running| running == activation.current.digest) {
        runtime::front::relink_locked(root, activation);
    }
    #[cfg(not(windows))]
    let _ = (root, activation);
}

/// On macOS and Linux, after an activation: the front becomes a copy of the
/// generation just activated, so code the front runs itself (refusing
/// commands for a damaged install, running `update` and `doctor` for it)
/// follows updates as it does on Windows. See "The Unix front" in
/// `runtime/front.rs` for the states this leaves. Never fatal: the activation
/// stands, and a front that could not be refreshed is said in one line and
/// tried again at the next activation. Windows keeps its own relink
/// (`relink_if_running`). Caller holds `publish.lock`.
fn refresh_front(root: &Path, front: &Path, activation: &ActiveManifest) {
    #[cfg(unix)]
    {
        if refresh_disabled_for_test() {
            return;
        }
        remove_stale_front_stages(front);
        if let Err(error) = refresh_unix_front(root, front, activation) {
            println!(
                "The front {} could not be refreshed to alc {} ({error:#}); it still starts the active alc, and the next update tries again.",
                front.display(),
                activation.current.version
            );
        }
    }
    #[cfg(not(unix))]
    let _ = (root, front, activation);
}

/// Debug builds only: `ALC_FRONT_REFRESH=off` leaves the front as the first
/// install made it. The test suite's stand-in releases are not alc and
/// cannot be a front; tests of the refresh itself turn it back on. Release
/// builds ignore the variable.
#[cfg(unix)]
fn refresh_disabled_for_test() -> bool {
    #[cfg(debug_assertions)]
    {
        env::var("ALC_FRONT_REFRESH").is_ok_and(|value| value == "off")
    }
    #[cfg(not(debug_assertions))]
    {
        false
    }
}

/// Replaces a verified front whose `front.json` names another generation
/// with a copy of `activation`'s, in the order that leaves every interruption
/// recoverable:
///
/// 1. stage a complete copy in the front's directory, mode 0755, flushed,
///    hashed in full against the generation's digest;
/// 2. one rename over the front (a process running the old front keeps its
///    inode), then flush the directory, so the rename is durable before
///    anything records it;
/// 3. `front.json`, written atomically and flushed.
///
/// Killed after 1, a stray stage is left and the front is untouched (the
/// next refresh removes the stage). Killed after 2, the front is the active
/// generation's copy under the old record: `runtime::read_front`, which every
/// update and rollback runs first under the lock, recognises exactly that
/// state and writes the record. Killed after 3, it is done.
#[cfg(unix)]
fn refresh_unix_front(root: &Path, front: &Path, activation: &ActiveManifest) -> Result<()> {
    let next = &activation.current;
    // No record: a first install, which `bootstrap_front` finishes.
    let Some(record) = runtime::read_front_record(root)? else {
        return Ok(());
    };
    if record.digest == next.digest {
        return Ok(());
    }
    // The front stays the newest code it has been: after a rollback, an
    // activation of something older than the front leaves it.
    if let (Ok(front_version), Ok(next_version)) = (
        Version::parse(&record.version),
        Version::parse(&next.version),
    ) && front_version > next_version
    {
        return Ok(());
    }
    let metadata = fs::symlink_metadata(front)
        .with_context(|| format!("could not inspect {}", front.display()))?;
    ensure!(
        !metadata.file_type().is_symlink(),
        "it is a symbolic link, which whatever made it owns"
    );
    // Only alc's own front: the file must still be the copy `front.json`
    // records (the update read it so under this lock; checked again here).
    ensure!(
        runtime::file_digest(front)? == record.digest,
        "it is no longer the copy .alc/front.json records"
    );
    let parent = front.parent().context("install entrypoint has no parent")?;
    let published = runtime::generation_exe(root, &next.digest);
    let (_stage, staged) =
        stage_front(parent, &published).context("could not stage a copy in its directory")?;
    ensure!(
        runtime::file_digest(&staged)? == next.digest,
        "the staged copy does not match alc {}",
        next.version
    );
    runtime::crash_for_test("front-staged");
    fs::rename(&staged, front).context("could not replace it")?;
    runtime::sync_directory(parent)?;
    runtime::crash_for_test("front-placed");
    runtime::write_front(
        root,
        &FrontManifest {
            schema: runtime::FORMAT_VERSION,
            dispatcher: 1,
            digest: next.digest.clone(),
            version: next.version.clone(),
            platform: next.platform.clone(),
        },
    )
    .context(
        "it was replaced, but .alc/front.json could not be written; the next update records it",
    )?;
    runtime::crash_for_test("front-recorded");
    Ok(())
}

/// Removes the stages a refresh or a first install killed part-way left in
/// the front's directory: `.alc-front-*` directories (never a link), with
/// the one file a stage holds. Anything else in such a directory keeps it.
/// Caller holds `publish.lock`, which every staging takes.
#[cfg(unix)]
fn remove_stale_front_stages(front: &Path) {
    let Some(parent) = front.parent() else {
        return;
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let is_stage = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(FRONT_STAGE_PREFIX));
        let is_directory = entry
            .file_type()
            .is_ok_and(|kind| kind.is_dir() && !kind.is_symlink());
        if is_stage && is_directory {
            let _ = fs::remove_file(entry.path().join(runtime::binary_name()));
            let _ = fs::remove_dir(entry.path());
        }
    }
}

/// Where a new front is staged before one rename puts it in place: a fresh
/// `.alc-front-*` directory in the front's own directory (so the rename never
/// crosses a file system), holding a complete, flushed copy of `published`
/// with the permissions a first install gives the front.
const FRONT_STAGE_PREFIX: &str = ".alc-front-";

fn stage_front(parent: &Path, published: &Path) -> Result<(tempfile::TempDir, PathBuf)> {
    let stage = tempfile::Builder::new()
        .prefix(FRONT_STAGE_PREFIX)
        .tempdir_in(parent)?;
    let staged = stage.path().join(runtime::binary_name());
    runtime::copy_new(published, &staged)?;
    runtime::make_executable(&staged)?;
    // The mode as well as the bytes, before a rename can publish them.
    #[cfg(unix)]
    fs::File::open(&staged)?.sync_all()?;
    Ok((stage, staged))
}

fn bootstrap_front(
    front: &Path,
    root: &Path,
    published: &Path,
    next: &GenerationRecord,
) -> Result<()> {
    let parent = front.parent().context("install entrypoint has no parent")?;
    let (_stage, staged) = stage_front(parent, published)?;
    if let Err(error) = fs::rename(&staged, front) {
        #[cfg(windows)]
        {
            // A loaded pre-dispatch front cannot be retroactively fixed. Keep
            // the verified immutable payload, do not kill anything or schedule
            // a PowerShell finalizer, and do not claim activation succeeded.
            let pending = serde_json::json!({ "schema": runtime::FORMAT_VERSION, "front": front, "payload": next });
            crate::config::atomic_write(
                &root.join("pending.json"),
                &serde_json::to_vec_pretty(&pending)?,
                true,
            )?;
            runtime::sync_directory(root)?;
            bail!(
                "Windows bootstrap is pending: {} could not be replaced ({error}). The verified payload is preserved at {}. Retry `\"{}\" __install --install-to \"{}\" --version {}` after processes using the old front exit, or choose a different install directory. No process was stopped and active.json was not changed.",
                front.display(),
                published.display(),
                published.display(),
                front.display(),
                next.version
            );
        }
        #[cfg(not(windows))]
        {
            let _ = (root, next);
            return Err(error).with_context(|| format!("could not atomically bootstrap {}; check directory permissions or choose a different install directory", front.display()));
        }
    }
    runtime::sync_directory(parent)
}

fn rollback_to(front: &Path, selector: &str) -> Result<()> {
    ensure!(
        selector == "previous"
            || runtime::valid_digest(selector)
            || RuntimeSelector::is_short(selector),
        "--rollback expects previous, a full retained digest, or a 12-character generation id"
    );
    let front = canonical_path(front)?;
    let root = front
        .parent()
        .context("install entrypoint has no parent")?
        .join(".alc");
    runtime::require_directory(&root)?;
    let _lock = FileLock::acquire(&root.join("publish.lock"))?;
    let installed =
        runtime::read_installed(&root)?.context("no active immutable installation to roll back")?;
    if let Some(problem) = &installed.damage {
        bail!(
            "the active alc {} is damaged ({problem}), and --rollback does not move away from a \
             damaged installation. Run `alc update` to replace it with a verified copy (or run \
             the alc installer again), then roll back if you still want to",
            installed.version()
        );
    }
    let active = installed.active;
    runtime::read_front(&root, &front, Some(&active))?
        .context("the stable front is not bootstrapped; finish installation before rollback")?;
    let next = if selector == "previous" {
        active
            .previous
            .clone()
            .context("no previous generation is retained in active.json")?
    } else if runtime::valid_digest(selector) {
        runtime::read_generation(&root, selector)?
    } else {
        let mut matching = Vec::new();
        for entry in fs::read_dir(root.join("generations"))? {
            let entry = entry?;
            if let Some(name) = entry.file_name().to_str()
                && runtime::valid_digest(name)
                && name.starts_with(selector)
            {
                matching.push(name.to_owned());
            }
        }
        ensure!(
            matching.len() == 1,
            "rollback generation id is missing or ambiguous"
        );
        runtime::read_generation(&root, &matching[0])?
    };
    ensure!(
        runtime::read_generation(&root, &next.digest)? == next,
        "retained rollback metadata does not match its executable"
    );
    if next.digest == active.current.digest {
        cancel_pending_activation(&root)?;
        println!("alc {} is already active.", next.version);
        return Ok(());
    }
    // Persist cancellation before changing active: a crash must not leave a
    // marker whose previous/current no longer extends the rollback generation.
    cancel_pending_activation(&root)?;
    let activation = ActiveManifest {
        schema: runtime::FORMAT_VERSION,
        current: next.clone(),
        previous: Some(active.current),
    };
    runtime::write_active(&root, &activation)?;
    relink_if_running(&root, &activation);
    println!(
        "Rolled back to retained alc {}. Existing sessions were not changed.",
        next.version
    );
    Ok(())
}

struct RuntimeSelector;
impl RuntimeSelector {
    fn is_short(value: &str) -> bool {
        matches!(
            runtime::RuntimeScope::parse(value),
            Ok(runtime::RuntimeScope::Generation(_))
        )
    }
}

fn print_path_note(front: &Path) {
    let Some(directory) = front.parent() else {
        return;
    };
    let found = env::var_os("PATH").is_some_and(|path| {
        env::split_paths(&path)
            .any(|entry| canonical_path(&entry).is_ok_and(|entry| entry == directory))
    });
    if !found {
        println!(
            "note: {} is not currently on PATH; add this directory to PATH to run `alc` without its full path.",
            directory.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_release_tags_with_or_without_v() {
        assert_eq!(
            parse_release_version("v1.2.3").unwrap(),
            Version::new(1, 2, 3)
        );
        assert_eq!(
            parse_release_version("1.2.3").unwrap(),
            Version::new(1, 2, 3)
        );
    }

    #[test]
    fn parses_checksums_from_common_formats() {
        let checksums = b"abcd  unrelated\n0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef *alc-windows-x86_64.zip\n";
        assert_eq!(
            checksum_for(checksums, "alc-windows-x86_64.zip").unwrap(),
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
        );
    }

    #[test]
    fn rejects_invalid_or_duplicate_checksums() {
        assert!(
            checksum_for(
                b"not-a-hash alc-linux-x86_64.tar.gz",
                "alc-linux-x86_64.tar.gz"
            )
            .is_err()
        );
        let hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        assert!(
            checksum_for(
                format!("{hash} alc.zip\n{hash} alc.zip\n").as_bytes(),
                "alc.zip"
            )
            .is_err()
        );
    }

    #[test]
    fn parses_packaged_binary_version() {
        assert_eq!(
            parse_binary_version("alc 0.3.0").unwrap(),
            Version::new(0, 3, 0)
        );
        assert!(parse_binary_version("something 0.3.0").is_err());
        assert!(parse_binary_version("alc 0.3.0\nextra").is_err());
    }

    #[test]
    fn current_platform_has_a_release_asset() {
        let name = platform_asset_name().unwrap();
        assert!(name.starts_with("alc-"));
        assert!(name.ends_with(".zip") || name.ends_with(".tar.gz"));
    }

    #[test]
    fn unknown_offline_schema_has_no_install_effects() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("bundle.json"), br#"{"schema":99,"version":"2.0.1","platform":"unknown","asset":"../../alc","archive_sha256":"","binary_sha256":""}"#).unwrap();
        assert!(read_bundle(temp.path()).is_err());
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn tar_rejects_duplicate_payloads_and_unbounded_extended_headers() {
        use flate2::Compression;
        use flate2::write::GzEncoder;
        use std::io::Write;
        let temp = tempfile::tempdir().unwrap();
        let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        for _ in 0..2 {
            let bytes = b"fake executable";
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            tar.append_data(&mut header, "alc", &bytes[..]).unwrap();
        }
        let bytes = tar.into_inner().unwrap().finish().unwrap();
        assert!(
            extract_binary(&bytes, "alc-darwin-aarch64.tar.gz", temp.path())
                .unwrap_err()
                .to_string()
                .contains("duplicate")
        );

        let mut header = tar::Header::new_gnu();
        header.set_path("metadata").unwrap();
        header.set_entry_type(tar::EntryType::GNULongName);
        header.set_size(runtime::BINARY_LIMIT);
        header.set_cksum();
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(header.as_bytes()).unwrap();
        let bytes = encoder.finish().unwrap();
        assert!(
            validate_tar_headers(&bytes)
                .unwrap_err()
                .to_string()
                .contains("unsupported extended")
        );
    }

    #[test]
    fn zip_preflight_bounds_raw_count_and_rejects_duplicate_names() {
        let bytes = small_zip();
        validate_zip_headers(&bytes).unwrap();
        let end = bytes.len() - 22;
        let central = zip_u32(&bytes[end..], 16) as usize;

        let mut excessive = bytes.clone();
        excessive[end + 8..end + 12].copy_from_slice(&[1, 16, 1, 16]); // 4097
        assert!(
            validate_zip_headers(&excessive)
                .unwrap_err()
                .to_string()
                .contains("too many")
        );

        let record = &bytes[central..end];
        let mut duplicate = bytes[..end].to_vec();
        duplicate.extend_from_slice(record);
        let duplicate_end = duplicate.len();
        duplicate.extend_from_slice(&bytes[end..]);
        duplicate[duplicate_end + 8..duplicate_end + 12].copy_from_slice(&[2, 0, 2, 0]);
        duplicate[duplicate_end + 12..duplicate_end + 16]
            .copy_from_slice(&((record.len() * 2) as u32).to_le_bytes());
        // The dependency silently deduplicates this valid raw pair; preflight
        // must reject it before allocating or trusting its file map.
        assert_eq!(
            zip::ZipArchive::new(Cursor::new(&duplicate)).unwrap().len(),
            1
        );
        assert!(
            validate_zip_headers(&duplicate)
                .unwrap_err()
                .to_string()
                .contains("duplicate")
        );
    }

    fn small_zip() -> Vec<u8> {
        use std::io::Write;
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer
            .start_file("alc.exe", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"small payload").unwrap();
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn zip_preflight_rejects_zip64_multiple_disks_and_parser_fallback() {
        let bytes = small_zip();
        let end = bytes.len() - 22;
        for offset in [4, 6] {
            let mut multiple_disks = bytes.clone();
            multiple_disks[end + offset] = 1;
            assert!(
                validate_zip_headers(&multiple_disks)
                    .unwrap_err()
                    .to_string()
                    .contains("multiple disks")
            );
        }
        let mut zip64 = bytes.clone();
        zip64[end + 10..end + 12].copy_from_slice(&u16::MAX.to_le_bytes());
        assert!(
            validate_zip_headers(&zip64)
                .unwrap_err()
                .to_string()
                .contains("ZIP64")
        );
        let central = zip_u32(&bytes[end..], 16) as usize;
        let mut central_disk = bytes.clone();
        central_disk[central + 34] = 1;
        assert!(
            validate_zip_headers(&central_disk)
                .unwrap_err()
                .to_string()
                .contains("multiple disks")
        );
        let mut shifted = bytes.clone();
        shifted.insert(0, 0);
        assert!(validate_zip_headers(&shifted).is_err());
        assert!(
            validate_zip_extra(&[1, 0, 0, 0])
                .unwrap_err()
                .to_string()
                .contains("ZIP64")
        );
        let mut locator = bytes[..end].to_vec();
        locator.extend_from_slice(b"PK\x06\x07");
        locator.extend_from_slice(&[0; 16]);
        locator.extend_from_slice(&bytes[end..]);
        assert!(
            validate_zip_headers(&locator)
                .unwrap_err()
                .to_string()
                .contains("ZIP64")
        );

        let mut fallback = bytes.clone();
        let terminal = fallback.len();
        fallback.extend_from_slice(&bytes[end..]);
        // Make the terminal directory invalid. The dependency can fall back to
        // the earlier valid EOCD instead; validation must reject both records.
        fallback[terminal + 8..terminal + 12].copy_from_slice(&[2, 0, 2, 0]);
        assert!(zip::ZipArchive::new(Cursor::new(&fallback)).is_ok());
        assert!(
            validate_zip_headers(&fallback)
                .unwrap_err()
                .to_string()
                .contains("ambiguous")
        );
    }

    #[cfg(unix)]
    #[test]
    fn tar_preflight_rejects_sparse_before_parsing_extension_blocks() {
        use flate2::Compression;
        use flate2::write::GzEncoder;
        use std::io::Write;
        let mut header = tar::Header::new_gnu();
        header.set_path("metadata").unwrap();
        header.set_entry_type(tar::EntryType::GNUSparse);
        header.set_size(runtime::BINARY_LIMIT);
        header.as_gnu_mut().unwrap().set_is_extended(true);
        header.set_cksum();
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(header.as_bytes()).unwrap();
        // No large body or allocation stress is necessary: rejection must occur
        // on this first header, before any sparse extension parsing.
        let bytes = encoder.finish().unwrap();
        assert!(
            validate_tar_headers(&bytes)
                .unwrap_err()
                .to_string()
                .contains("unsupported")
        );
    }

    #[cfg(unix)]
    #[test]
    fn version_probe_removes_inherited_runtime_origin() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let binary = temp.path().join("alc");
        fs::write(
            &binary,
            b"#!/bin/sh\n[ -z \"${ALC_RUNTIME_ORIGIN:-}\" ] || exit 1\nprintf 'alc 2.0.1\\n'\n",
        )
        .unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        // Linux will not exec a file still open for writing (ETXTBSY), and a
        // child forked by another test while the script was being written
        // holds it open until that child execs. Wait that out; it is brief.
        let deadline = Instant::now() + Duration::from_secs(5);
        let version = loop {
            match packaged_version(&binary) {
                Err(error)
                    if Instant::now() < deadline
                        && error.chain().any(|cause| {
                            cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
                                io.kind() == std::io::ErrorKind::ExecutableFileBusy
                            })
                        }) =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                result => break result.unwrap(),
            }
        };
        assert_eq!(version, Version::new(2, 0, 1));
    }
}
