//! Isolated update/runtime integration tests. Every executable/install/config
//! root belongs to the test; fixtures are native, compile-stamped binaries, not
//! user-installed alc or running user daemons. Local bundles never use network.

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const VERSION: &str = env!("CARGO_PKG_VERSION");

// Shared with tests/cli.rs, which also uses `Reaper::stop_with`.
#[path = "support/reap.rs"]
#[allow(dead_code, reason = "shared test support; this binary uses part of it")]
mod reap;

fn binary_name() -> &'static str {
    if cfg!(windows) { "alc.exe" } else { "alc" }
}

fn platform() -> String {
    let os = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        std::env::consts::OS
    };
    format!("{os}-{}", std::env::consts::ARCH)
}

fn asset_name() -> String {
    format!(
        "alc-{}.{}",
        platform(),
        if cfg!(windows) { "zip" } else { "tar.gz" }
    )
}

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn file_digest(path: &Path) -> String {
    digest(&fs::read(path).unwrap())
}

/// Linux refuses to exec a file that any process still holds open for writing
/// (`ETXTBSY`). Tests share one process, so a `fork` on another test's thread
/// while `fs::copy` is writing an executable hands the child that write
/// descriptor until the child reaches its own `exec` - and running the copy
/// inside that window fails with "Text file busy". Copies of executables take
/// this lock exclusively and every spawn takes it shared until `spawn`
/// returns. The fork happens inside `spawn`, so no child's descriptor table
/// can ever hold a copy's write descriptor. Windows and macOS have no such
/// rule; there the lock only costs a little contention.
static EXEC: RwLock<()> = RwLock::new(());

/// Copies a file this suite will execute, or hand to alc to execute.
///
/// On unix the copy is made beside the target and renamed over it, the way
/// alc replaces its own front. macOS keeps what it checked of a signed
/// program with the file, so writing another program into a file that has
/// already run can get the next run killed ("Code Signature Invalid"): with
/// eight threads doing that to a cloned build, 29 of 200 runs ended that
/// way and none after a rename. `an_update_refreshes_an_older_unix_front`
/// failed like this now and then, once in four runs of this file while
/// another build was running.
fn copy_executable(from: &Path, to: &Path) {
    let _guard = EXEC
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    #[cfg(unix)]
    {
        static STAGED: AtomicUsize = AtomicUsize::new(0);
        let mut name = to.file_name().unwrap().to_os_string();
        name.push(format!(".copy-{}", STAGED.fetch_add(1, Ordering::Relaxed)));
        let stage = to.with_file_name(name);
        fs::copy(from, &stage).unwrap();
        fs::rename(&stage, to).unwrap();
    }
    // Windows does not let a running program's file be renamed over, and
    // has no such check of what is written into it.
    #[cfg(not(unix))]
    fs::copy(from, to).unwrap();
}

/// `Command::output`/`spawn` under [`EXEC`]. Every child this suite starts
/// goes through here; one that does not can reopen the race for others.
/// `exec_output` sets all three streams the way `output` defaults them,
/// overriding any set before it.
trait Exec {
    fn exec_output(&mut self) -> std::io::Result<Output>;
    fn exec_spawn(&mut self) -> std::io::Result<Child>;
}

impl Exec for Command {
    fn exec_output(&mut self) -> std::io::Result<Output> {
        // `output`'s own defaults; nothing here configures these streams
        // before calling it.
        self.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .exec_spawn()?
            .wait_with_output()
    }

    fn exec_spawn(&mut self) -> std::io::Result<Child> {
        let _guard = EXEC.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.spawn()
    }
}

struct StampedFixtures {
    _directory: TempDir,
    old: PathBuf,
    next: PathBuf,
    newer: PathBuf,
}

fn fixtures() -> &'static StampedFixtures {
    static FIXTURES: OnceLock<StampedFixtures> = OnceLock::new();
    FIXTURES.get_or_init(|| {
        let directory = tempfile::tempdir().unwrap();
        let old = compile_fixture(directory.path(), "old", "1.0.0");
        let next = compile_fixture(directory.path(), "next", "90.0.0");
        let newer = compile_fixture(directory.path(), "newer", "91.0.0");
        StampedFixtures {
            _directory: directory,
            old,
            next,
            newer,
        }
    })
}

fn compile_fixture(root: &Path, stamp: &str, version: &str) -> PathBuf {
    // Source/build tools are never run from an extracted/downloaded directory.
    let scripts = root.join(format!("source-{stamp}"));
    let binaries = root.join(format!("binary-{stamp}"));
    fs::create_dir(&scripts).unwrap();
    fs::create_dir(&binaries).unwrap();
    let source = scripts.join("fixture.rs");
    fs::write(&source, format!(r#"
        const VERSION: &str = "{version}";
        const BUILD: &str = "{stamp}";
        fn main() {{
            let args: Vec<_> = std::env::args().skip(1).collect();
            if args.first().map(String::as_str) == Some("--version") {{
                for key in ["ALC_RUNTIME_ORIGIN", "ALC_RUNTIME_SELECTOR"] {{
                    if std::env::var_os(key).is_some() {{ std::process::exit(23); }}
                }}
                println!("alc {{VERSION}}");
            }} else if args.first().map(String::as_str) == Some("hold") {{
                // Holds until the test releases it (a `<ready>.release` file
                // appears), however long the step under test takes on a
                // loaded machine. The cap only bounds a holder whose test
                // crashed without releasing or killing it.
                std::fs::write(&args[1], format!("{{VERSION}} {{BUILD}} {{}}", std::process::id())).unwrap();
                let release = format!("{{}}.release", args[1]);
                let start = std::time::Instant::now();
                while !std::path::Path::new(&release).exists()
                    && start.elapsed() < std::time::Duration::from_secs(30 * 60)
                {{
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }}
            }} else {{
                println!("fixture {{VERSION}} {{BUILD}} {{args:?}}");
            }}
        }}
    "#)).unwrap();
    let binary = binaries.join(binary_name());
    let rustc = std::env::var_os("RUSTC")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let cargo_home = std::env::var_os("CARGO_HOME")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                        .map(|home| PathBuf::from(home).join(".cargo"))
                });
            cargo_home
                .map(|home| {
                    home.join("bin")
                        .join(if cfg!(windows) { "rustc.exe" } else { "rustc" })
                })
                .filter(|path| path.is_file())
                .unwrap_or_else(|| PathBuf::from("rustc"))
        });
    let output = Command::new(rustc)
        .arg("--edition=2024")
        .arg(&source)
        .arg("-o")
        .arg(&binary)
        .current_dir(&scripts)
        .exec_output()
        .unwrap();
    assert!(
        output.status.success(),
        "fixture compile failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    binary
}

struct Install {
    directory: TempDir,
    front: PathBuf,
    pinned: PathBuf,
    config: PathBuf,
}

impl Install {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let payload_dir = directory.path().join("verified-payload");
        fs::create_dir(&payload_dir).unwrap();
        let payload = payload_dir.join(binary_name());
        copy_executable(Path::new(env!("CARGO_BIN_EXE_alc")), &payload);
        let front = directory.path().join("bin").join(binary_name());
        let config = directory.path().join("config");
        fs::create_dir(&config).unwrap();
        // Installer/update must bypass user config/provider parsing entirely.
        fs::write(
            config.join("config.toml"),
            "deliberately invalid config = [",
        )
        .unwrap();
        let output = command(&payload, &config)
            .arg("__install")
            .arg("--install-to")
            .arg(&front)
            .arg("--version")
            .arg(VERSION)
            .exec_output()
            .unwrap();
        success(&output);
        let hash = file_digest(&payload);
        let pinned = front
            .parent()
            .unwrap()
            .join(".alc/generations")
            .join(hash)
            .join(binary_name());
        assert!(pinned.is_file());
        assert_eq!(version(&front, &config), format!("alc {VERSION}"));
        Self {
            directory,
            front,
            pinned,
            config,
        }
    }

    fn bundle(&self, name: &str, payload: &Path, version: &str) -> PathBuf {
        let directory = self.directory.path().join(name);
        write_bundle(&directory, payload, version);
        directory
    }

    fn active(&self) -> Value {
        serde_json::from_slice(
            &fs::read(self.front.parent().unwrap().join(".alc/active.json")).unwrap(),
        )
        .unwrap()
    }

    fn apply(&self, bundle: &Path, force: bool) -> Output {
        let mut command = command(&self.pinned, &self.config);
        command
            .args(["update", "--from"])
            .arg(bundle)
            .arg("--offline");
        if force {
            command.arg("--force");
        }
        command.exec_output().unwrap()
    }
}

fn command(executable: &Path, config: &Path) -> Command {
    let mut command = Command::new(executable);
    command
        .env("ALC_CONFIG_DIR", config)
        // Never agy's real login (debug builds only honour these).
        .env("ALC_AGY_NO_KEYRING", "1")
        .env("ALC_AGY_CREDENTIAL_FILE", config.join("agy-login"))
        .env("ALC_UPDATE_API_URL", "http://127.0.0.1:9/no-network")
        // Fresh debug payloads verified in parallel can outlast the 15 s
        // release limit on a busy runner; that is load, not a hung binary.
        .env("ALC_VERSION_TIMEOUT_SECS", "120")
        // On macOS and Linux an activation makes the front a copy of the
        // generation it activates. This suite's stand-in releases (the
        // fixtures) are not alc and cannot be a front, so the refresh is
        // off unless a test turns it on (`refreshing`). Windows ignores it.
        .env("ALC_FRONT_REFRESH", "off")
        .env_remove("OPENAI_API_KEY")
        .env_remove("OPENAI_BASE_URL")
        .env_remove("ALC_RUNTIME_ORIGIN")
        .env_remove("ALC_RUNTIME_SELECTOR")
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .env_remove("ALL_PROXY")
        .env_remove("http_proxy")
        .env_remove("https_proxy")
        .env_remove("all_proxy")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .stdin(Stdio::null());
    command
}

fn success(output: &Output) {
    assert!(
        output.status.success(),
        "command failed {:?}\nstdout: {}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn version(executable: &Path, config: &Path) -> String {
    let output = command(executable, config)
        .arg("--version")
        .exec_output()
        .unwrap();
    success(&output);
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn archive(payload: &Path) -> Vec<u8> {
    let bytes = fs::read(payload).unwrap();
    if cfg!(windows) {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file(
            binary_name(),
            zip::write::SimpleFileOptions::default().unix_permissions(0o755),
        )
        .unwrap();
        zip.write_all(&bytes).unwrap();
        zip.finish().unwrap().into_inner()
    } else {
        let encoder = GzEncoder::new(Vec::new(), Compression::fast());
        let mut tar = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        tar.append_data(&mut header, "./alc", &bytes[..]).unwrap();
        tar.into_inner().unwrap().finish().unwrap()
    }
}

fn write_bundle(directory: &Path, payload: &Path, version: &str) {
    fs::create_dir(directory).unwrap();
    let archive = archive(payload);
    let asset = asset_name();
    let archive_sha256 = digest(&archive);
    let release = json!({ "tag_name": format!("v{version}"), "html_url": "https://example.invalid/release", "assets": [
        { "name": asset, "browser_download_url": "https://example.invalid/archive" },
        { "name": "checksums.txt", "browser_download_url": "https://example.invalid/checksums" }
    ] });
    let manifest = json!({ "schema": 1, "version": version, "platform": platform(), "asset": asset, "archive_sha256": archive_sha256, "binary_sha256": file_digest(payload) });
    fs::write(directory.join(&asset), archive).unwrap();
    fs::write(
        directory.join("checksums.txt"),
        format!("{archive_sha256}  {asset}\n"),
    )
    .unwrap();
    fs::write(
        directory.join("release.json"),
        serde_json::to_vec(&release).unwrap(),
    )
    .unwrap();
    fs::write(
        directory.join("bundle.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
}

fn edit_json(path: &Path, edit: impl FnOnce(&mut Value)) {
    let mut json: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    edit(&mut json);
    fs::write(path, serde_json::to_vec(&json).unwrap()).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn a_freshly_copied_executable_runs_while_other_threads_spawn() {
    // Other tests' spawns, compressed: without `EXEC`, Linux turns some of
    // these runs into "Text file busy".
    let fixture = &fixtures().old;
    let directory = tempfile::tempdir().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let spawners: Vec<_> = (0..4)
        .map(|_| {
            let stop = Arc::clone(&stop);
            let fixture = fixture.clone();
            thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    let _ = Command::new(&fixture).arg("--version").exec_output();
                }
            })
        })
        .collect();
    let result = std::panic::catch_unwind(|| {
        for round in 0..50 {
            let copy = directory.path().join(format!("{round}-{}", binary_name()));
            copy_executable(fixture, &copy);
            let output = Command::new(&copy)
                .arg("--version")
                .exec_output()
                .unwrap_or_else(|error| panic!("round {round}: {error}"));
            assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "alc 1.0.0");
        }
    });
    stop.store(true, Ordering::SeqCst);
    for spawner in spawners {
        spawner.join().unwrap();
    }
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

#[test]
fn full_front_dispatches_future_cli_and_pinned_generation_bypasses_active() {
    let install = Install::new();
    let original_front = fs::read(&install.front).unwrap();
    let bundle = install.bundle("next-bundle", &fixtures().next, "90.0.0");
    success(&install.apply(&bundle, false));
    assert_eq!(
        fs::read(&install.front).unwrap(),
        original_front,
        "stable front was rewritten"
    );
    assert_eq!(version(&install.front, &install.config), "alc 90.0.0");
    assert_eq!(
        version(&install.pinned, &install.config),
        format!("alc {VERSION}")
    );
    let output = command(&install.front, &install.config)
        .args(["future-command", "space argument", "--new-option"])
        .env("ALC_RUNTIME_ORIGIN", "/does/not/exist")
        .env("ALC_RUNTIME_SELECTOR", "bogus")
        .exec_output()
        .unwrap();
    success(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("future-command")
            && stdout.contains("space argument")
            && stdout.contains("--new-option")
    );
    let active = install.active();
    assert_eq!(active["current"]["digest"], file_digest(&fixtures().next));
    assert_eq!(active["previous"]["digest"], file_digest(&install.pinned));
    assert!(
        !install.config.join("run").exists(),
        "update initialized daemons"
    );
    assert_eq!(
        fs::read_to_string(install.config.join("config.toml")).unwrap(),
        "deliberately invalid config = ["
    );
}

#[test]
fn rollback_retains_generations_and_rechecks_installed_not_running_version() {
    let install = Install::new();
    let next = install.bundle("next", &fixtures().next, "90.0.0");
    let newer = install.bundle("newer", &fixtures().newer, "91.0.0");
    success(&install.apply(&newer, false));
    success(&install.apply(&next, true)); // --force is not an implicit downgrade.
    assert_eq!(install.active()["current"]["version"], "91.0.0");
    let rollback = command(&install.pinned, &install.config)
        .args(["update", "--rollback", "previous", "--offline"])
        .exec_output()
        .unwrap();
    success(&rollback);
    assert_eq!(
        version(&install.front, &install.config),
        format!("alc {VERSION}")
    );
    let newer_hash = file_digest(&fixtures().newer);
    let rollback = command(&install.pinned, &install.config)
        .args(["update", "--rollback"])
        .arg(&newer_hash[..12])
        .exec_output()
        .unwrap();
    success(&rollback);
    assert_eq!(version(&install.front, &install.config), "alc 91.0.0");
    assert!(install.pinned.is_file());
    assert!(
        install
            .front
            .parent()
            .unwrap()
            .join(".alc/generations")
            .join(newer_hash)
            .join(binary_name())
            .is_file()
    );
}

#[test]
fn concurrent_offline_apply_serializes_and_cannot_downgrade_newer_activation() {
    let install = Install::new();
    // Children waited on in turn: a failure part-way leaves the rest running.
    let _reap = reap::Reaper::new(install.directory.path());
    let next = install.bundle("next", &fixtures().next, "90.0.0");
    let newer = install.bundle("newer", &fixtures().newer, "91.0.0");
    let mut first = command(&install.pinned, &install.config);
    let mut second = command(&install.pinned, &install.config);
    first
        .args(["update", "--from"])
        .arg(next)
        .args(["--offline", "--force"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    second
        .args(["update", "--from"])
        .arg(newer)
        .args(["--offline", "--force"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let first = first.exec_spawn().unwrap();
    let second = second.exec_spawn().unwrap();
    success(&first.wait_with_output().unwrap());
    success(&second.wait_with_output().unwrap());
    assert_eq!(install.active()["current"]["version"], "91.0.0");
    assert_eq!(version(&install.front, &install.config), "alc 91.0.0");
}

struct TestServer {
    address: String,
    count: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl TestServer {
    fn new(routes: impl Fn(&str, &str) -> Vec<u8> + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let worker_count = count.clone();
        let worker_stop = stop.clone();
        let base = address.clone();
        let worker = thread::spawn(move || {
            while !worker_stop.load(Ordering::SeqCst) {
                let (mut stream, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("test server accept: {error}"),
                };
                stream
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .unwrap();
                let request = read_request(&mut stream);
                if request.is_empty() {
                    continue; // A connector may discard its first address probe.
                }
                worker_count.fetch_add(1, Ordering::SeqCst);
                let path = request.split_whitespace().nth(1).unwrap_or("");
                let body = routes(path, &base);
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                let _ = stream.write_all(&body);
            }
        });
        Self {
            address,
            count,
            stop,
            worker: Some(worker),
        }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Err(error) = self.worker.take().unwrap().join()
            && !thread::panicking()
        {
            std::panic::resume_unwind(error);
        }
    }
}

fn read_request(stream: &mut TcpStream) -> String {
    // Accepted macOS sockets inherit O_NONBLOCK from the listener; the read
    // timeout must wait for request bytes instead of closing a real connection.
    stream.set_nonblocking(false).unwrap();
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 1024];
    while bytes.len() < 8192 && !bytes.windows(4).any(|part| part == b"\r\n\r\n") {
        let size = stream.read(&mut buffer).unwrap_or(0);
        if size == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..size]);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[test]
fn offline_rejects_unknown_corrupt_wrong_target_and_oversized_metadata_without_effects() {
    let install = Install::new();
    let network = TestServer::new(|_, _| panic!("offline update attempted a network request"));
    let before_active = install.active();
    let before_front = fs::read(&install.front).unwrap();
    let scenarios = [
        "unknown-schema",
        "unknown-field",
        "wrong-platform",
        "archive-corrupt",
        "wrong-version",
        "bad-digest",
        "oversized",
    ];
    for scenario in scenarios {
        let bundle = install.bundle(scenario, &fixtures().next, "90.0.0");
        match scenario {
            "unknown-schema" => edit_json(&bundle.join("bundle.json"), |json| {
                json["schema"] = json!(999)
            }),
            "unknown-field" => edit_json(&bundle.join("bundle.json"), |json| {
                json["redirect"] = json!("../")
            }),
            "wrong-platform" => edit_json(&bundle.join("bundle.json"), |json| {
                json["platform"] = json!("not-this-platform")
            }),
            "archive-corrupt" => fs::write(bundle.join(asset_name()), b"corrupt").unwrap(),
            "wrong-version" => {
                edit_json(&bundle.join("bundle.json"), |json| {
                    json["version"] = json!("92.0.0")
                });
                edit_json(&bundle.join("release.json"), |json| {
                    json["tag_name"] = json!("v92.0.0")
                });
            }
            "bad-digest" => edit_json(&bundle.join("bundle.json"), |json| {
                json["binary_sha256"] = json!("0".repeat(64))
            }),
            "oversized" => {
                fs::write(bundle.join("bundle.json"), vec![b' '; 64 * 1024 + 1]).unwrap()
            }
            _ => unreachable!(),
        }
        let output = command(&install.pinned, &install.config)
            .args(["update", "--from"])
            .arg(bundle)
            .arg("--offline")
            .env("ALC_UPDATE_API_URL", format!("{}/latest", network.address))
            .exec_output()
            .unwrap();
        assert!(!output.status.success(), "accepted {scenario}");
        assert_eq!(
            install.active(),
            before_active,
            "{scenario} changed activation"
        );
        assert_eq!(
            fs::read(&install.front).unwrap(),
            before_front,
            "{scenario} rewrote stable front"
        );
        assert!(
            !install
                .front
                .parent()
                .unwrap()
                .join(".alc/generations")
                .join(file_digest(&fixtures().next))
                .exists(),
            "{scenario} published an unverified payload"
        );
    }
    assert_eq!(network.count.load(Ordering::SeqCst), 0);
}

#[test]
fn download_only_persists_verified_bundle_and_offline_reuses_it_without_network() {
    let install = Install::new();
    let bytes = archive(&fixtures().next);
    let asset = asset_name();
    let checksum = digest(&bytes);
    let server = TestServer::new(move |path, base| {
        match path {
        "/latest" => serde_json::to_vec(&json!({ "tag_name": "v90.0.0", "html_url": "https://example.invalid/release", "assets": [
            { "name": asset, "browser_download_url": format!("{base}/archive") },
            { "name": "checksums.txt", "browser_download_url": format!("{base}/checksums") }
        ] })).unwrap(),
        "/checksums" => format!("{checksum}  {asset}\n").into_bytes(),
        "/archive" => bytes.clone(),
        _ => panic!("unexpected updater path {path}"),
    }
    });
    let before = install.active();
    let bundle = install.directory.path().join("download-only");
    let output = command(&install.pinned, &install.config)
        .args(["update", "--download-only"])
        .arg(&bundle)
        .env("ALC_UPDATE_API_URL", format!("{}/latest", server.address))
        .exec_output()
        .unwrap();
    success(&output);
    assert_eq!(install.active(), before);
    assert!(bundle.join("bundle.json").is_file());
    assert!(bundle.join("release.json").is_file());
    assert!(bundle.join("checksums.txt").is_file());
    assert!(bundle.join(asset_name()).is_file());
    assert_eq!(server.count.load(Ordering::SeqCst), 3);
    success(&install.apply(&bundle, false));
    assert_eq!(version(&install.front, &install.config), "alc 90.0.0");
    assert_eq!(server.count.load(Ordering::SeqCst), 3);
    // Persistent bundles are retained after activation for transfer/retry.
    assert!(bundle.join(asset_name()).is_file());
}

#[test]
fn interrupted_initial_activation_recovers_marker_and_preserves_rollback_metadata() {
    let install = Install::new();
    // Publish the old fixture directly through an isolated bootstrap first.
    let old_root = install.directory.path().join("old-front");
    fs::create_dir(&old_root).unwrap();
    let old_front = old_root.join(binary_name());
    copy_executable(&fixtures().old, &old_front);
    let output = command(Path::new(env!("CARGO_BIN_EXE_alc")), &install.config)
        .arg("__install")
        .arg("--install-to")
        .arg(&old_front)
        .arg("--version")
        .arg(VERSION)
        .exec_output()
        .unwrap();
    success(&output);
    let root = old_root.join(".alc");
    let activation = fs::read(root.join("active.json")).unwrap();
    fs::write(root.join("activation.json"), &activation).unwrap();
    fs::remove_file(root.join("active.json")).unwrap();
    // This is the crash window after front/front.json publication but before
    // the very first active.json rename. A retry must finish, not early-return.
    let output = command(Path::new(env!("CARGO_BIN_EXE_alc")), &install.config)
        .arg("__install")
        .arg("--install-to")
        .arg(&old_front)
        .arg("--version")
        .arg(VERSION)
        .exec_output()
        .unwrap();
    success(&output);
    assert!(!root.join("activation.json").exists());
    let recovered: Value =
        serde_json::from_slice(&fs::read(root.join("active.json")).unwrap()).unwrap();
    assert_eq!(recovered["current"]["version"], VERSION);
    assert_eq!(recovered["previous"]["version"], "1.0.0");
}

#[test]
fn online_same_version_retry_finishes_initial_activation_without_downloading() {
    let install = Install::new();
    let root = install.front.parent().unwrap().join(".alc");
    let activation = fs::read(root.join("active.json")).unwrap();
    fs::write(root.join("activation.json"), &activation).unwrap();
    fs::remove_file(root.join("active.json")).unwrap();
    let server = TestServer::new(|path, _| {
        assert_eq!(path, "/latest", "recovery must not download a payload");
        serde_json::to_vec(&json!({
            "tag_name": format!("v{VERSION}"),
            "html_url": "https://example.invalid/release",
            "assets": []
        }))
        .unwrap()
    });
    let output = command(&install.front, &install.config)
        .arg("update")
        .env("ALC_UPDATE_API_URL", format!("{}/latest", server.address))
        .exec_output()
        .unwrap();
    success(&output);
    assert_eq!(fs::read(root.join("active.json")).unwrap(), activation);
    assert!(!root.join("activation.json").exists());
    assert_eq!(server.count.load(Ordering::SeqCst), 1);
}

#[test]
fn rollback_cancels_interrupted_activation_before_changing_active() {
    let install = Install::new();
    let next = install.bundle("next", &fixtures().next, "90.0.0");
    let newer = install.bundle("newer", &fixtures().newer, "91.0.0");
    success(&install.apply(&next, false));
    let previous = install.active();
    success(&install.apply(&newer, false));
    let root = install.front.parent().unwrap().join(".alc");
    // Crash immediately before the newer active.json rename: both generations
    // are verified, but active still selects next and marker proposes newer.
    fs::copy(root.join("active.json"), root.join("activation.json")).unwrap();
    fs::write(
        root.join("active.json"),
        serde_json::to_vec(&previous).unwrap(),
    )
    .unwrap();
    fs::write(root.join("pending.json"), b"{}").unwrap();
    let output = command(&install.pinned, &install.config)
        .args(["update", "--rollback", "previous", "--offline"])
        .exec_output()
        .unwrap();
    success(&output);
    assert_eq!(install.active()["current"]["version"], VERSION);
    assert!(!root.join("activation.json").exists());
    assert!(!root.join("pending.json").exists());
    success(&install.apply(&newer, false));
    assert_eq!(install.active()["current"]["version"], "91.0.0");
}

#[test]
fn offline_same_version_retry_completes_pending_activation_before_noop() {
    let install = Install::new();
    let bundle = install.bundle("same", &install.pinned, VERSION);
    let root = install.front.parent().unwrap().join(".alc");
    let activation = fs::read(root.join("active.json")).unwrap();
    fs::write(root.join("activation.json"), &activation).unwrap();
    fs::remove_file(root.join("active.json")).unwrap();
    success(&install.apply(&bundle, false));
    assert_eq!(fs::read(root.join("active.json")).unwrap(), activation);
    assert!(!root.join("activation.json").exists());
}

#[test]
fn damaged_generation_and_unknown_active_manifest_fail_closed() {
    let install = Install::new();
    let active_path = install.front.parent().unwrap().join(".alc/active.json");
    let saved = fs::read(&active_path).unwrap();
    edit_json(&active_path, |json| {
        json["current"]["version"] = json!("99.0.0")
    });
    let output = command(&install.front, &install.config)
        .arg("--version")
        .exec_output()
        .unwrap();
    assert!(!output.status.success());
    fs::write(&active_path, &saved).unwrap();
    edit_json(&active_path, |json| json["schema"] = json!(999));
    assert!(
        !command(&install.front, &install.config)
            .arg("--version")
            .exec_output()
            .unwrap()
            .status
            .success()
    );
    fs::write(&active_path, saved).unwrap();
    fs::write(&install.pinned, b"damaged immutable binary").unwrap();
    assert!(
        !command(&install.front, &install.config)
            .arg("--version")
            .exec_output()
            .unwrap()
            .status
            .success()
    );
}

/// A long-lived child, ended however the test ends. Killing it is not
/// always enough: a front that spawns its generation leaves that generation
/// running, so whatever is still running for the test's directory is reaped
/// after it (`reap`).
struct OwnedChild(Child, Option<reap::Reaper>);

impl OwnedChild {
    fn new(child: Child, directory: &Path) -> Self {
        Self(child, Some(reap::Reaper::new(directory)))
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        // Then whatever the child left running: dropping the reaper reaps.
        drop(self.1.take());
    }
}

fn await_ready(path: &Path, child: &mut OwnedChild) {
    let start = Instant::now();
    while !path.is_file() {
        // How it ended is the only evidence there is: nothing else of the
        // fixture reaches the test's output.
        let ended = child.0.try_wait().unwrap();
        assert!(ended.is_none(), "fixture exited before ready: {ended:?}");
        assert!(
            // A deadline, not a wait: generous for a loaded CI runner.
            start.elapsed() < Duration::from_secs(30),
            "fixture did not become ready"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

/// Lets a `hold` fixture go: it exits on its own once `<ready>.release`
/// exists. Waits for that exit (generously: a loaded machine is slow to tear a
/// process down); dropping the `OwnedChild` then kills and reaps whatever is
/// still there, as before.
fn release(holding: OwnedChild, ready: &Path) {
    let mut holding = holding;
    let mut release = ready.as_os_str().to_owned();
    release.push(".release");
    fs::write(PathBuf::from(release), b"").unwrap();
    let start = Instant::now();
    while holding.0.try_wait().unwrap().is_none() && start.elapsed() < Duration::from_secs(120) {
        thread::sleep(Duration::from_millis(10));
    }
    drop(holding);
}

#[test]
fn activation_does_not_stop_loaded_front_or_previous_payload() {
    let install = Install::new();
    let next = install.bundle("next", &fixtures().next, "90.0.0");
    let newer = install.bundle("newer", &fixtures().newer, "91.0.0");
    success(&install.apply(&next, false));
    let ready = install.directory.path().join("holding-ready");
    let mut holding = OwnedChild::new(
        command(&install.front, &install.config)
            .arg("hold")
            .arg(&ready)
            .exec_spawn()
            .unwrap(),
        install.directory.path(),
    );
    await_ready(&ready, &mut holding);
    let original_front = file_digest(&install.front);
    success(&install.apply(&newer, false));
    assert!(
        holding.0.try_wait().unwrap().is_none(),
        "update stopped a loaded executable"
    );
    assert_eq!(file_digest(&install.front), original_front);
    assert_eq!(version(&install.front, &install.config), "alc 91.0.0");
    assert!(
        install
            .front
            .parent()
            .unwrap()
            .join(".alc/generations")
            .join(file_digest(&fixtures().next))
            .join(binary_name())
            .is_file()
    );
    release(holding, &ready);
}

#[test]
fn old_front_bootstrap_retains_old_content_and_uses_atomic_publication() {
    let directory = tempfile::tempdir().unwrap();
    let bin = directory.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let front = bin.join(binary_name());
    copy_executable(&fixtures().old, &front);
    let old_digest = file_digest(&front);
    let config = directory.path().join("config");
    let output = command(Path::new(env!("CARGO_BIN_EXE_alc")), &config)
        .arg("__install")
        .arg("--install-to")
        .arg(&front)
        .arg("--version")
        .arg(VERSION)
        .exec_output()
        .unwrap();
    success(&output);
    assert_eq!(version(&front, &config), format!("alc {VERSION}"));
    assert_eq!(
        file_digest(&front),
        file_digest(Path::new(env!("CARGO_BIN_EXE_alc")))
    );
    assert!(
        bin.join(".alc/generations")
            .join(old_digest)
            .join(binary_name())
            .is_file()
    );
    assert!(
        !config.exists(),
        "hidden installer loaded/wrote user config"
    );
}

/// What dispatch did, in order, across every process of one command: each
/// line of the debug-only `ALC_DISPATCH_TRACE` file is `<pid> <event>`.
fn traced(command: &mut Command, trace: &Path) -> (Output, Vec<String>) {
    let _ = fs::remove_file(trace);
    let output = command
        .env("ALC_DISPATCH_TRACE", trace)
        .exec_output()
        .unwrap();
    let events = fs::read_to_string(trace)
        .unwrap_or_default()
        .lines()
        .map(|line| line.split_once(' ').unwrap().1.to_owned())
        .collect();
    (output, events)
}

#[cfg(windows)]
fn front_version(install: &Install) -> Vec<String> {
    let trace = install.directory.path().join("trace");
    let (output, events) = traced(
        command(&install.front, &install.config).arg("--version"),
        &trace,
    );
    success(&output);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        format!("alc {VERSION}")
    );
    events
}

/// Another build of this same alc: the same code and version, a different
/// digest, as two builds of one release are. Bytes after a PE or ELF image
/// are ignored by the loader.
fn second_build(install: &Install, name: &str) -> PathBuf {
    let directory = install.directory.path().join(name);
    fs::create_dir(&directory).unwrap();
    let path = directory.join(binary_name());
    let _guard = EXEC
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    fs::copy(Path::new(env!("CARGO_BIN_EXE_alc")), &path).unwrap();
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(name.as_bytes()).unwrap();
    path
}

/// `alc doctor` is the routine full check now that starts trust the stamp
/// record: a generation whose content no longer matches its digest is a
/// failing row in the report, with what to do, and a failing exit code -
/// not an error before anything is printed. And the full hash refreshes the
/// record, so every later start refuses the file, as a per-start hash would
/// have.
#[test]
fn doctor_reports_a_damaged_generation_as_a_failing_row() {
    let install = Install::new();
    let root = install.front.parent().unwrap().join(".alc");
    let second = second_build(&install, "second-build");
    let bundle = install.bundle("second-bundle", &second, VERSION);
    success(&install.apply(&bundle, true));
    let installed = file_digest(&second);
    let generation = root
        .join("generations")
        .join(&installed)
        .join(binary_name());
    // Starts that record the generation's stamp (and, on Windows, relink
    // the front and then run in-process from it).
    for _ in 0..2 {
        assert_eq!(
            version(&install.front, &install.config),
            format!("alc {VERSION}")
        );
    }

    // Damaged in place, same size, in the appended bytes no loader reads.
    let mut bytes = fs::read(&generation).unwrap();
    *bytes.last_mut().unwrap() ^= 0xff;
    let damaged = digest(&bytes);
    {
        let _guard = EXEC
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        fs::write(&generation, &bytes).unwrap();
    }
    let refused = |what: &str| {
        let output = command(&install.front, &install.config)
            .arg("--version")
            .exec_output()
            .unwrap();
        assert!(!output.status.success(), "{what}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("checksum mismatch"), "{what}: {stderr}");
    };
    // The write moved the stamp, so the next start hashes and refuses.
    refused("a stamp that changed");
    // Damage no stamp shows: the record vouches for this state of the file
    // with the installed digest, and starts trust it.
    edit_json(&root.join("verified.json"), |json| {
        for record in json["records"].as_array_mut().unwrap() {
            if record["digest"] == damaged {
                record["digest"] = json!(installed);
            }
        }
    });
    assert_eq!(
        version(&install.front, &install.config),
        format!("alc {VERSION}")
    );

    let config = install.directory.path().join("doctor-config");
    let nothing = install.directory.path().join("empty-path");
    fs::create_dir(&config).unwrap();
    fs::create_dir(&nothing).unwrap();
    let output = command(&install.front, &config)
        .arg("doctor")
        // No agent or developer state of the machine running the suite.
        .env("PATH", &nothing)
        .env("CLAUDE_CONFIG_DIR", config.join("claude-history"))
        .env("CODEX_HOME", config.join("codex-history"))
        .env("ALC_LITELLM_URL", "off")
        .exec_output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("Agent binaries"),
        "the report was printed: {stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("generation executable checksum mismatch"),
        "{stdout}\n{stderr}"
    );
    // The advice is the command that now repairs it, not deleting a folder.
    assert!(
        stdout.contains("Run `alc update` to replace it with a verified copy"),
        "{stdout}\n{stderr}"
    );
    assert!(!stdout.contains("delete"), "{stdout}\n{stderr}");
    // The record now says what the file is: every start refuses it.
    refused("after doctor's full hash");

    // And that command does: the same bundle, no --force, through the front.
    let output = command(&install.front, &install.config)
        .args(["update", "--from"])
        .arg(&bundle)
        .arg("--offline")
        .exec_output()
        .unwrap();
    success(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Repaired alc"), "{stdout}");
    assert_eq!(file_digest(&generation), installed);
    let output = command(&install.front, &config)
        .arg("doctor")
        .env("PATH", &nothing)
        .env("CLAUDE_CONFIG_DIR", config.join("claude-history"))
        .env("CODEX_HOME", config.join("codex-history"))
        .env("ALC_LITELLM_URL", "off")
        .exec_output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("(checksum verified)"), "{stdout}");
    assert!(!stdout.contains("checksum mismatch"), "{stdout}");
}

/// Writes a file this suite may execute, under [`EXEC`] as a copy is.
fn write_executable(path: &Path, bytes: &[u8]) {
    let _guard = EXEC
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    fs::write(path, bytes).unwrap();
}

/// What can be wrong with an installed generation, each the way a person
/// meets it. The generation is `install.pinned`'s directory.
const DAMAGE: [&str; 8] = [
    "a changed executable",
    "a truncated executable",
    "a missing executable",
    "a missing manifest",
    "an unreadable manifest",
    "a manifest of another version",
    // The case that used to stop a reinstall with "existing generation
    // metadata does not match the payload": both records agree with each
    // other, not with the executable.
    "a manifest and active.json of another version",
    // A repair interrupted between its two renames.
    "a missing generation",
];

fn damage(install: &Install, kind: &str) {
    let directory = install.pinned.parent().unwrap();
    let manifest = directory.join("manifest.json");
    let active = install.front.parent().unwrap().join(".alc/active.json");
    match kind {
        "a changed executable" => {
            let mut bytes = fs::read(&install.pinned).unwrap();
            let middle = bytes.len() / 2;
            bytes[middle] ^= 0xff;
            write_executable(&install.pinned, &bytes);
        }
        "a truncated executable" => {
            let bytes = fs::read(&install.pinned).unwrap();
            write_executable(&install.pinned, &bytes[..bytes.len() / 3]);
        }
        "a missing executable" => fs::remove_file(&install.pinned).unwrap(),
        "a missing manifest" => fs::remove_file(&manifest).unwrap(),
        "an unreadable manifest" => fs::write(&manifest, b"\0\0 not a manifest").unwrap(),
        "a manifest of another version" => {
            edit_json(&manifest, |json| json["record"]["version"] = json!("1.2.3"))
        }
        "a manifest and active.json of another version" => {
            edit_json(&manifest, |json| json["record"]["version"] = json!("1.2.3"));
            edit_json(&active, |json| json["current"]["version"] = json!("1.2.3"));
        }
        "a missing generation" => fs::remove_dir_all(directory).unwrap(),
        _ => unreachable!("{kind}"),
    }
}

/// The stages and replaced generations left in `generations`.
fn strays(install: &Install) -> Vec<String> {
    fs::read_dir(install.front.parent().unwrap().join(".alc/generations"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with('.'))
        .collect()
}

/// `install` runs its own release again, verified: the generation's
/// executable hashes to its name, and both records say what it is.
fn assert_repaired(install: &Install, what: &str) {
    assert_eq!(
        version(&install.front, &install.config),
        format!("alc {VERSION}"),
        "{what}"
    );
    let directory = install.pinned.parent().unwrap();
    let digest = directory.file_name().unwrap().to_str().unwrap();
    assert_eq!(file_digest(&install.pinned), digest, "{what}");
    let manifest: Value =
        serde_json::from_slice(&fs::read(directory.join("manifest.json")).unwrap()).unwrap();
    let record = json!({ "digest": digest, "version": VERSION, "platform": platform() });
    assert_eq!(manifest["record"], record, "{what}");
    assert_eq!(install.active()["current"], record, "{what}");
    assert!(strays(install).is_empty(), "{what}: {:?}", strays(install));
}

fn update_from(install: &Install, executable: &Path, bundle: &Path) -> Output {
    command(executable, &install.config)
        .args(["update", "--from"])
        .arg(bundle)
        .arg("--offline")
        .exec_output()
        .unwrap()
}

/// Every kind of damage to the active generation is repaired by one
/// ordinary command run through the front - `alc update` with its own
/// release, no `--force`, no folder deleted by hand - and every other
/// command is refused with that command as the advice.
#[test]
fn a_damaged_active_generation_is_repaired_by_alc_update() {
    let install = Install::new();
    let bundle = install.bundle("same", &install.pinned, VERSION);
    for kind in DAMAGE {
        damage(&install, kind);
        if kind != "a manifest and active.json of another version" {
            let output = command(&install.front, &install.config)
                .arg("--version")
                .exec_output()
                .unwrap();
            assert!(!output.status.success(), "{kind}: started");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains("Run `alc update` to replace it with a verified copy"),
                "{kind}: {stderr}"
            );
        }
        let output = update_from(&install, &install.front, &bundle);
        success(&output);
        let stdout = String::from_utf8_lossy(&output.stdout);
        if kind == "a missing generation" {
            // Nothing there to replace: it is published again.
            assert!(!stdout.contains("Repaired"), "{kind}: {stdout}");
        } else {
            assert!(stdout.contains("Repaired alc"), "{kind}: {stdout}");
        }
        assert_repaired(&install, kind);
    }
}

/// The installer runs the payload's `__install`: reinstalling over a
/// damaged generation replaces it, in both shapes that used to stop it.
#[test]
fn reinstalling_over_a_damaged_generation_repairs_it() {
    let install = Install::new();
    let payload = Path::new(env!("CARGO_BIN_EXE_alc"));
    for kind in [
        "a changed executable",
        "a manifest and active.json of another version",
    ] {
        damage(&install, kind);
        let output = command(payload, &install.config)
            .arg("__install")
            .arg("--install-to")
            .arg(&install.front)
            .arg("--version")
            .arg(VERSION)
            .exec_output()
            .unwrap();
        success(&output);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("Repaired alc"), "{kind}: {stdout}");
        assert_repaired(&install, kind);
    }
}

/// Every file of a directory with its bytes and times.
/// The change time: NTFS's `ChangeTime` on Windows, `st_ctime` on Unix. Any
/// write, rename or attribute change moves it, and no ordinary tool sets it.
#[cfg(windows)]
fn change_time(path: &Path) -> i64 {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_BASIC_INFO, FileBasicInfo, GetFileInformationByHandleEx,
    };
    let file = fs::File::open(path).unwrap();
    // SAFETY: an all-zero FILE_BASIC_INFO is valid, the size passed is its
    // own, and the handle belongs to `file`, which outlives the call.
    let mut basic: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    let answered = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            (&raw mut basic).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    assert_ne!(answered, 0);
    basic.ChangeTime
}

#[cfg(unix)]
fn change_time(path: &Path) -> i64 {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::metadata(path).unwrap();
    metadata.ctime() * 1_000_000_000 + metadata.ctime_nsec()
}

/// Write, creation (where the platform keeps it) and change time.
type Times = (std::time::SystemTime, std::time::SystemTime, i64);

fn snapshot(directory: &Path) -> Vec<(PathBuf, String, Times)> {
    let mut files: Vec<_> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let metadata = fs::metadata(&path).unwrap();
            (
                path.clone(),
                file_digest(&path),
                (
                    metadata.modified().unwrap(),
                    metadata.created().unwrap_or(std::time::UNIX_EPOCH),
                    change_time(&path),
                ),
            )
        })
        .collect();
    files.sort();
    files
}

/// Reinstalling, updating with --force and repairing commands never write
/// to a generation that verifies: its files keep their bytes and times.
#[test]
fn a_healthy_generation_is_never_rewritten() {
    let install = Install::new();
    let bundle = install.bundle("same", &install.pinned, VERSION);
    let directory = install.pinned.parent().unwrap();
    let before = snapshot(directory);
    thread::sleep(Duration::from_millis(50));
    for force in [false, true] {
        let output = install.apply(&bundle, force);
        success(&output);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(!stdout.contains("Repaired"), "{stdout}");
    }
    let output = update_from(&install, &install.front, &bundle);
    success(&output);
    let output = command(Path::new(env!("CARGO_BIN_EXE_alc")), &install.config)
        .arg("__install")
        .arg("--install-to")
        .arg(&install.front)
        .arg("--version")
        .arg(VERSION)
        .exec_output()
        .unwrap();
    success(&output);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("Repaired"));
    assert_eq!(snapshot(directory), before);
}

/// A repair that ends at any step - a crash, a kill: `ALC_PUBLISH_CRASH`
/// ends the process there with nothing cleaned up - leaves either the
/// damaged generation, no generation, or the repaired one; the same command
/// run again finishes it, and leaves no stage or replaced copy behind.
#[test]
fn a_repair_interrupted_at_any_step_is_finished_by_the_next_run() {
    let install = Install::new();
    let bundle = install.bundle("same", &install.pinned, VERSION);
    for step in ["copied", "staged", "aside", "placed"] {
        damage(&install, "a changed executable");
        let output = command(&install.front, &install.config)
            .args(["update", "--from"])
            .arg(&bundle)
            .arg("--offline")
            .env("ALC_PUBLISH_CRASH", step)
            .exec_output()
            .unwrap();
        assert_eq!(output.status.code(), Some(86), "{step}: {output:?}");
        let started = command(&install.front, &install.config)
            .arg("--version")
            .exec_output()
            .unwrap();
        // Old (damaged) or absent until the copy is in place; whole after.
        // A command that starts in the moment between the two renames finds
        // no generation: it is refused with the repair as advice and runs
        // nothing (the state a crash at `aside` leaves is that moment).
        assert_eq!(started.status.success(), step == "placed", "{step}");
        if step != "placed" {
            let stderr = String::from_utf8_lossy(&started.stderr);
            assert!(stderr.contains("cannot start"), "{step}: {stderr}");
            assert!(stderr.contains("Run `alc update`"), "{step}: {stderr}");
            assert!(started.stdout.is_empty(), "{step}: ran something");
        }
        assert!(
            !strays(&install).is_empty(),
            "{step}: the crash left its work"
        );
        let output = update_from(&install, &install.front, &bundle);
        success(&output);
        assert_repaired(&install, step);
    }
}

/// Two repairs at once: the lock serialises them; one replaces the
/// generation, the other finds it verified and says it is up to date.
#[test]
fn concurrent_repairs_replace_once_and_both_report() {
    let install = Install::new();
    let _reap = reap::Reaper::new(install.directory.path());
    let bundle = install.bundle("same", &install.pinned, VERSION);
    damage(&install, "a changed executable");
    let children: Vec<_> = (0..2)
        .map(|_| {
            command(&install.front, &install.config)
                .args(["update", "--from"])
                .arg(&bundle)
                .arg("--offline")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .exec_spawn()
                .unwrap()
        })
        .collect();
    let outputs: Vec<_> = children
        .into_iter()
        .map(|child| child.wait_with_output().unwrap())
        .collect();
    for output in &outputs {
        success(output);
    }
    let said = |text: &str| {
        outputs
            .iter()
            .filter(|output| String::from_utf8_lossy(&output.stdout).contains(text))
            .count()
    };
    assert_eq!(said("Repaired alc"), 1, "{outputs:?}");
    assert_eq!(said("already up to date"), 1, "{outputs:?}");
    assert_repaired(&install, "after two repairs");
}

/// A repair and an update to a newer release at once: whichever takes the
/// lock first, the newer release ends up active and nothing is corrupted.
#[test]
fn a_repair_and_an_update_at_once_leave_the_newer_release_active() {
    let install = Install::new();
    let _reap = reap::Reaper::new(install.directory.path());
    let same = install.bundle("same", &install.pinned, VERSION);
    let next = install.bundle("next", &fixtures().next, "90.0.0");
    damage(&install, "a changed executable");
    let children: Vec<_> = [&same, &next]
        .into_iter()
        .map(|bundle| {
            command(&install.front, &install.config)
                .args(["update", "--from"])
                .arg(bundle)
                .arg("--offline")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .exec_spawn()
                .unwrap()
        })
        .collect();
    for child in children {
        success(&child.wait_with_output().unwrap());
    }
    assert_eq!(install.active()["current"]["version"], "90.0.0");
    assert_eq!(version(&install.front, &install.config), "alc 90.0.0");
    let root = install.front.parent().unwrap().join(".alc/generations");
    let next_digest = file_digest(&fixtures().next);
    assert_eq!(
        file_digest(&root.join(&next_digest).join(binary_name())),
        next_digest
    );
    assert!(strays(&install).is_empty(), "{:?}", strays(&install));
}

/// Online, `alc update` with no option repairs a damaged installation from
/// the release it is at - downloaded and checked as any update is - and
/// refuses, changing nothing, when the latest release is older.
#[test]
fn online_update_repairs_from_the_same_release_and_never_downgrades() {
    let install = Install::new();
    let bytes = archive(&install.pinned);
    let asset = asset_name();
    let checksum = digest(&bytes);
    let tag = Arc::new(std::sync::Mutex::new(format!("v{VERSION}")));
    let served = tag.clone();
    let server = TestServer::new(move |path, base| match path {
        "/latest" => serde_json::to_vec(&json!({
            "tag_name": served.lock().unwrap().clone(),
            "html_url": "https://example.invalid/release",
            "assets": [
                { "name": asset, "browser_download_url": format!("{base}/archive") },
                { "name": "checksums.txt", "browser_download_url": format!("{base}/checksums") }
            ]
        }))
        .unwrap(),
        "/checksums" => format!("{checksum}  {asset}\n").into_bytes(),
        "/archive" => bytes.clone(),
        _ => panic!("unexpected updater path {path}"),
    });
    let update = || {
        command(&install.front, &install.config)
            .arg("update")
            .env("ALC_UPDATE_API_URL", format!("{}/latest", server.address))
            .exec_output()
            .unwrap()
    };

    let check = || {
        let output = command(&install.front, &install.config)
            .args(["update", "--check"])
            .env("ALC_UPDATE_API_URL", format!("{}/latest", server.address))
            .exec_output()
            .unwrap();
        // It checked: exit 0, damaged or not.
        success(&output);
        String::from_utf8_lossy(&output.stdout).into_owned()
    };

    damage(&install, "a changed executable");
    *tag.lock().unwrap() = "v1.0.0".to_owned();
    // `--check` says what `update` will do: here, refuse, in its words.
    let said = check();
    assert!(said.contains("cannot replace it"), "{said}");
    assert!(!said.contains("up to date"), "{said}");
    let output = update();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("cannot replace it"), "{stderr}");
    assert_eq!(server.count.load(Ordering::SeqCst), 2, "nothing downloaded");
    let damaged = fs::read(&install.pinned).unwrap();
    assert_ne!(digest(&damaged), file_digest(&install.front));

    *tag.lock().unwrap() = format!("v{VERSION}");
    let said = check();
    assert!(said.contains("Run `alc update`"), "{said}");
    assert!(!said.contains("up to date"), "{said}");
    let output = update();
    success(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Repaired alc"), "{stdout}");
    assert_eq!(server.count.load(Ordering::SeqCst), 6);
    assert_repaired(&install, "online");
    // Healthy now: the same release is up to date again.
    let output = update();
    success(&output);
    assert!(String::from_utf8_lossy(&output.stdout).contains("already up to date"));
}

/// `alc doctor` runs on an install whose active generation it cannot start,
/// and says what to run, where it used to stop at dispatch with an error.
#[test]
fn doctor_runs_on_a_damaged_install_and_names_the_repair() {
    let install = Install::new();
    damage(&install, "a truncated executable");
    let config = install.directory.path().join("doctor-config");
    let nothing = install.directory.path().join("empty-path");
    fs::create_dir(&config).unwrap();
    fs::create_dir(&nothing).unwrap();
    let output = command(&install.front, &config)
        .arg("doctor")
        .env("PATH", &nothing)
        .env("CLAUDE_CONFIG_DIR", config.join("claude-history"))
        .env("CODEX_HOME", config.join("codex-history"))
        .env("ALC_LITELLM_URL", "off")
        .exec_output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("Agent binaries"), "{stdout}\n{stderr}");
    assert!(stdout.contains("checksum mismatch"), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("Run `alc update` to replace it with a verified copy"),
        "{stdout}\n{stderr}"
    );
    // It says what it is running from, and leaves out what would describe
    // its own runtime rather than the installed one's.
    assert!(
        stdout.contains("Running from the install's front"),
        "{stdout}\n{stderr}"
    );
    assert!(!stdout.contains("Background sessions"), "{stdout}");
    assert!(!stdout.contains("Remote control"), "{stdout}");
}

/// A process still running the damaged generation's executable - a hub, a
/// session - keeps running while the repair moves its directory aside and
/// puts the verified copy in place; the copy it holds goes once it exits.
#[cfg(windows)]
#[test]
fn a_repair_does_not_disturb_a_process_running_the_damaged_executable() {
    let install = Install::new();
    let next = install.bundle("next", &fixtures().next, "90.0.0");
    success(&install.apply(&next, false));
    let digest_next = file_digest(&fixtures().next);
    let generation = install
        .front
        .parent()
        .unwrap()
        .join(".alc/generations")
        .join(&digest_next)
        .join(binary_name());
    // Damaged where the loader does not look: bytes after the image.
    let mut bytes = fs::read(&generation).unwrap();
    bytes.extend_from_slice(b"damage");
    write_executable(&generation, &bytes);
    let ready = install.directory.path().join("holding-ready");
    let mut holding = OwnedChild::new(
        command(&generation, &install.config)
            .arg("hold")
            .arg(&ready)
            .exec_spawn()
            .unwrap(),
        install.directory.path(),
    );
    await_ready(&ready, &mut holding);
    assert!(
        !command(&install.front, &install.config)
            .arg("--version")
            .exec_output()
            .unwrap()
            .status
            .success()
    );

    let output = update_from(&install, &install.front, &next);
    success(&output);
    assert!(String::from_utf8_lossy(&output.stdout).contains("Repaired alc 90.0.0"));
    assert!(
        holding.0.try_wait().unwrap().is_none(),
        "the repair stopped a running executable"
    );
    assert_eq!(file_digest(&generation), digest_next);
    assert_eq!(version(&install.front, &install.config), "alc 90.0.0");
    // The held copy cannot be deleted while it runs.
    assert!(
        strays(&install)
            .iter()
            .any(|name| name.starts_with(".replaced-")),
        "{:?}",
        strays(&install)
    );

    release(holding, &ready);
    // The next locked update removes it once nothing runs it. Run by alc
    // itself: the front now hands commands to the active fixture.
    until(
        || {
            success(&install.apply(&next, false));
            strays(&install).is_empty()
        },
        "the replaced copy was not removed after its process ended",
    );
}

fn install_over(install: &Install) -> Output {
    command(Path::new(env!("CARGO_BIN_EXE_alc")), &install.config)
        .arg("__install")
        .arg("--install-to")
        .arg(&install.front)
        .arg("--version")
        .arg(VERSION)
        .exec_output()
        .unwrap()
}

/// Damage that leaves a fixture runnable: bytes after its image.
fn append_damage(executable: &Path) {
    let mut bytes = fs::read(executable).unwrap();
    bytes.extend_from_slice(b"damage");
    write_executable(executable, &bytes);
}

/// A pending activation (`activation.json`) left by an update killed after
/// writing it and before `active.json`, naming a generation damaged since,
/// does not stop the repair: through the front and through the installer,
/// and when it names a newer release while the old one still runs.
#[test]
fn a_pending_activation_naming_a_damaged_generation_does_not_block_the_repair() {
    let install = Install::new();
    let bundle = install.bundle("same", &install.pinned, VERSION);
    let root = install.front.parent().unwrap().join(".alc");
    for via_installer in [false, true] {
        // A forced reinstall killed after its marker: it names the active one.
        let output = command(&install.pinned, &install.config)
            .args(["update", "--from"])
            .arg(&bundle)
            .args(["--offline", "--force"])
            .env("ALC_PUBLISH_CRASH", "marked")
            .exec_output()
            .unwrap();
        assert_eq!(output.status.code(), Some(86), "{output:?}");
        assert!(root.join("activation.json").is_file());
        damage(&install, "a changed executable");
        let output = if via_installer {
            install_over(&install)
        } else {
            update_from(&install, &install.front, &bundle)
        };
        success(&output);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("Repaired alc"), "{stdout}");
        assert!(!root.join("activation.json").exists());
        assert_repaired(&install, if via_installer { "installer" } else { "update" });
    }

    // An update to a newer release killed after its marker; the newer
    // generation is damaged afterwards. The installed one still runs, and
    // the same update, run again, replaces the newer one and finishes.
    let next = install.bundle("next", &fixtures().next, "90.0.0");
    let output = command(&install.pinned, &install.config)
        .args(["update", "--from"])
        .arg(&next)
        .arg("--offline")
        .env("ALC_PUBLISH_CRASH", "marked")
        .exec_output()
        .unwrap();
    assert_eq!(output.status.code(), Some(86), "{output:?}");
    let next_digest = file_digest(&fixtures().next);
    let next_generation = root
        .join("generations")
        .join(&next_digest)
        .join(binary_name());
    append_damage(&next_generation);
    assert_eq!(
        version(&install.front, &install.config),
        format!("alc {VERSION}")
    );
    let output = update_from(&install, &install.front, &next);
    success(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("abandoned"), "{stdout}");
    assert!(stdout.contains("Repaired alc 90.0.0"), "{stdout}");
    assert_eq!(install.active()["current"]["digest"], next_digest.as_str());
    assert_eq!(file_digest(&next_generation), next_digest);
    assert!(!root.join("activation.json").exists());
    assert_eq!(version(&install.front, &install.config), "alc 90.0.0");
}

/// While the installed copy is damaged the front runs `update` and `doctor`
/// only - decided on what clap parsed, so no command line that misleads a
/// scan of its words (combined short options, an option whose value is
/// `doctor` or `update`, `--`) runs anything else.
#[test]
fn a_damaged_install_runs_only_update_and_doctor_however_the_line_is_written() {
    let install = Install::new();
    damage(&install, "a changed executable");
    let lines: [&[&str]; 6] = [
        &["-tp", "doctor", "hub", "start"],
        &["-tp", "update", "hub", "status"],
        &["-p", "update", "hub", "status"],
        &["--mux", "-p", "doctor", "hub", "start"],
        &["--", "doctor"],
        &["hub", "start", "doctor"],
    ];
    for line in lines {
        let output = command(&install.front, &install.config)
            .args(line)
            .exec_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{line:?} ran");
        assert!(stderr.contains("cannot start"), "{line:?}: {stderr}");
        assert!(stderr.contains("Run `alc update`"), "{line:?}: {stderr}");
    }
    assert!(
        !install.config.join("run").exists(),
        "something started a runtime"
    );
}

/// A newer release installed over a damaged one sets the damaged generation
/// aside (gone once nothing runs it); the healthy generation before it is
/// kept and is what --rollback offers. A repair by its own release keeps
/// `previous` as it was. Interrupted at any one step first - each from a
/// freshly damaged install of its own - it still ends so.
#[test]
fn a_newer_release_over_a_damaged_one_sets_it_aside_and_keeps_rollback() {
    for step in [None, Some("staged"), Some("placed"), Some("marked")] {
        newer_over_damaged(step);
    }
}

fn newer_over_damaged(step: Option<&str>) {
    let install = Install::new();
    let installed = file_digest(&install.pinned);
    let next = install.bundle("next", &fixtures().next, "90.0.0");
    let newer = install.bundle("newer", &fixtures().newer, "91.0.0");
    success(&install.apply(&next, false));
    let generations = install.front.parent().unwrap().join(".alc/generations");
    let next_digest = file_digest(&fixtures().next);
    let next_directory = generations.join(&next_digest);
    let next_generation = next_directory.join(binary_name());

    // Repaired by its own release: the generation before it stays previous.
    append_damage(&next_generation);
    success(&update_from(&install, &install.front, &next));
    let active = install.active();
    assert_eq!(active["current"]["digest"], next_digest.as_str());
    assert_eq!(active["previous"]["digest"], installed.as_str());

    // A newer release over it, killed at this one step before it runs whole.
    append_damage(&next_generation);
    if let Some(step) = step {
        let output = command(&install.pinned, &install.config)
            .args(["update", "--from"])
            .arg(&newer)
            .arg("--offline")
            .env("ALC_PUBLISH_CRASH", step)
            .exec_output()
            .unwrap();
        assert_eq!(output.status.code(), Some(86), "{step}: {output:?}");
    }
    let output = install.apply(&newer, false);
    success(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("set aside"), "{step:?}: {stdout}");
    let active = install.active();
    assert_eq!(active["current"]["version"], "91.0.0", "{step:?}");
    // The damaged one is not offered for --rollback; the one before it is.
    assert_eq!(active["previous"]["digest"], installed.as_str(), "{step:?}");
    assert!(
        !next_directory.exists(),
        "{step:?}: the damaged generation is still there"
    );
    assert!(
        strays(&install).is_empty(),
        "{step:?}: {:?}",
        strays(&install)
    );
    assert!(install.pinned.is_file());

    let rollback = command(&install.pinned, &install.config)
        .args(["update", "--rollback", "previous", "--offline"])
        .exec_output()
        .unwrap();
    success(&rollback);
    assert_eq!(
        version(&install.front, &install.config),
        format!("alc {VERSION}")
    );
}

/// The state of the first review finding: rolled back from a newer release N
/// to the installed one D (active: D, previous: N), D damaged since, and an
/// update to N killed after writing its marker (current N, previous none).
/// Returns N's bundle.
fn rolled_back_damaged_and_killed(install: &Install) -> PathBuf {
    let next = install.bundle("next", &fixtures().next, "90.0.0");
    success(&install.apply(&next, false));
    success(
        &command(&install.pinned, &install.config)
            .args(["update", "--rollback", "previous", "--offline"])
            .exec_output()
            .unwrap(),
    );
    damage(install, "a changed executable");
    let output = command(&install.front, &install.config)
        .args(["update", "--from"])
        .arg(&next)
        .arg("--offline")
        .env("ALC_PUBLISH_CRASH", "marked")
        .exec_output()
        .unwrap();
    assert_eq!(output.status.code(), Some(86), "{output:?}");
    let marker: Value = serde_json::from_slice(
        &fs::read(install.front.parent().unwrap().join(".alc/activation.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(marker["current"]["version"], "90.0.0");
    assert_eq!(marker["previous"], Value::Null);
    next
}

/// From that state each way back finishes the update: `--from`, the
/// installer, and an online `alc update`. None is refused with "pending
/// activation does not extend the installed generation".
#[test]
fn a_marker_over_a_damaged_rolled_back_install_is_finished_every_way() {
    let finished = |install: &Install, output: Output, how: &str| {
        success(&output);
        let root = install.front.parent().unwrap().join(".alc");
        assert!(!root.join("activation.json").exists(), "{how}");
        assert_eq!(install.active()["current"]["version"], "90.0.0", "{how}");
        assert_eq!(
            version(&install.front, &install.config),
            "alc 90.0.0",
            "{how}"
        );
    };

    let install = Install::new();
    let next = rolled_back_damaged_and_killed(&install);
    let output = update_from(&install, &install.front, &next);
    finished(&install, output, "--from");

    let install = Install::new();
    rolled_back_damaged_and_killed(&install);
    let output = install_over(&install);
    finished(&install, output, "the installer");

    let install = Install::new();
    rolled_back_damaged_and_killed(&install);
    let bytes = archive(&fixtures().next);
    let asset = asset_name();
    let checksum = digest(&bytes);
    let server = TestServer::new(move |path, base| match path {
        "/latest" => serde_json::to_vec(&json!({
            "tag_name": "v90.0.0",
            "html_url": "https://example.invalid/release",
            "assets": [
                { "name": asset, "browser_download_url": format!("{base}/archive") },
                { "name": "checksums.txt", "browser_download_url": format!("{base}/checksums") }
            ]
        }))
        .unwrap(),
        "/checksums" => format!("{checksum}  {asset}\n").into_bytes(),
        "/archive" => bytes.clone(),
        _ => panic!("unexpected updater path {path}"),
    });
    let output = command(&install.front, &install.config)
        .arg("update")
        .env("ALC_UPDATE_API_URL", format!("{}/latest", server.address))
        .exec_output()
        .unwrap();
    finished(&install, output, "online");
}

/// Over a damaged active installation, a marker that would make an older
/// generation active - one that verifies, and whose `previous` the looser
/// rule accepted - is not finished: it is abandoned, said, and the update
/// under way decides what becomes active, through the downgrade rule.
#[test]
fn a_marker_naming_an_older_generation_is_not_finished_over_a_damaged_one() {
    let install = Install::new();
    let next = install.bundle("next", &fixtures().next, "90.0.0");
    success(&install.apply(&next, false));
    let root = install.front.parent().unwrap().join(".alc");
    let active = install.active();
    // current: the older, verifying generation; previous: as active's.
    let marker = json!({
        "schema": 1,
        "current": active["previous"].clone(),
        "previous": active["previous"].clone(),
    });
    fs::write(
        root.join("activation.json"),
        serde_json::to_vec(&marker).unwrap(),
    )
    .unwrap();
    let next_digest = file_digest(&fixtures().next);
    append_damage(
        &root
            .join("generations")
            .join(&next_digest)
            .join(binary_name()),
    );

    let output = update_from(&install, &install.front, &next);
    success(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("was abandoned"), "{stdout}");
    assert!(stdout.contains("Repaired alc 90.0.0"), "{stdout}");
    assert_eq!(install.active()["current"]["digest"], next_digest.as_str());
    assert!(!root.join("activation.json").exists());
}

/// The case only the version clause decides: a marker whose `previous` is
/// exactly the active one's (as a publication over the damaged install would
/// write it) but whose current is a third, older generation that verifies.
/// It is abandoned, said, and the update installs its own release.
#[test]
fn a_marker_only_the_version_rule_rejects_is_abandoned() {
    let install = Install::new();
    let installed = install.active()["current"].clone();
    let next = install.bundle("next", &fixtures().next, "90.0.0");
    let newer = install.bundle("newer", &fixtures().newer, "91.0.0");
    success(&install.apply(&next, false));
    success(&install.apply(&newer, false));
    let root = install.front.parent().unwrap().join(".alc");
    let active = install.active();
    // Active: 91.0.0, previous 90.0.0. The marker: the older install
    // (this alc, which verifies), previous 90.0.0 - the `previous` clause
    // accepts it; only "not older than the damaged one" rejects it.
    assert_ne!(installed["digest"], active["previous"]["digest"]);
    let marker = json!({
        "schema": 1,
        "current": installed,
        "previous": active["previous"].clone(),
    });
    fs::write(
        root.join("activation.json"),
        serde_json::to_vec(&marker).unwrap(),
    )
    .unwrap();
    let newer_digest = file_digest(&fixtures().newer);
    append_damage(
        &root
            .join("generations")
            .join(&newer_digest)
            .join(binary_name()),
    );

    let output = update_from(&install, &install.front, &newer);
    success(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("was abandoned"), "{stdout}");
    assert!(stdout.contains("Repaired alc 91.0.0"), "{stdout}");
    assert_eq!(install.active()["current"]["digest"], newer_digest.as_str());
    assert!(!root.join("activation.json").exists());
}

/// An update killed after its marker (current N, previous A), and A damaged
/// since: finishing the marker does not keep the damaged A for --rollback;
/// it says so, and A is set aside like any other damaged copy.
#[test]
fn a_damaged_rollback_generation_is_dropped_when_a_marker_is_finished() {
    let install = Install::new();
    let next = install.bundle("next", &fixtures().next, "90.0.0");
    let output = command(&install.pinned, &install.config)
        .args(["update", "--from"])
        .arg(&next)
        .arg("--offline")
        .env("ALC_PUBLISH_CRASH", "marked")
        .exec_output()
        .unwrap();
    assert_eq!(output.status.code(), Some(86), "{output:?}");
    damage(&install, "a changed executable");

    let output = update_from(&install, &install.front, &next);
    success(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("is no longer kept for --rollback"),
        "{stdout}"
    );
    let active = install.active();
    assert_eq!(active["current"]["version"], "90.0.0");
    assert_eq!(active["previous"], Value::Null);
    assert!(!install.pinned.parent().unwrap().exists(), "{stdout}");
    assert!(strays(&install).is_empty(), "{:?}", strays(&install));
}

/// When only `active.json`'s record is wrong, the generation verifies by
/// itself: a newer release takes its place and the copy - bytes, times,
/// folder - is never touched; the output names the record, not the copy.
#[test]
fn a_generation_whose_record_alone_is_wrong_is_never_set_aside() {
    let install = Install::new();
    let next = install.bundle("next", &fixtures().next, "90.0.0");
    let directory = install.pinned.parent().unwrap().to_path_buf();
    edit_json(
        &install.front.parent().unwrap().join(".alc/active.json"),
        |json| json["current"]["version"] = json!("1.2.3"),
    );
    let before = snapshot(&directory);
    thread::sleep(Duration::from_millis(50));
    let output = install.apply(&next, false);
    success(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("active.json was wrong"), "{stdout}");
    assert!(stdout.contains("verifies and is kept"), "{stdout}");
    assert!(!stdout.contains("damaged copy"), "{stdout}");
    assert_eq!(install.active()["current"]["version"], "90.0.0");
    assert_eq!(snapshot(&directory), before);
    assert!(strays(&install).is_empty(), "{:?}", strays(&install));
}

/// A damaged installation is never downgraded - not by `--from` an older
/// bundle, not by the installer with an older payload - and `--rollback`
/// does not move away from it; each says what to run, and nothing changes.
#[test]
fn a_damaged_install_is_never_downgraded_or_rolled_back_from() {
    let install = Install::new();
    let old = install.bundle("old", &fixtures().old, "1.0.0");
    let next = install.bundle("next", &fixtures().next, "90.0.0");
    success(&install.apply(&next, false));
    let next_digest = file_digest(&fixtures().next);
    let next_generation = install
        .front
        .parent()
        .unwrap()
        .join(".alc/generations")
        .join(&next_digest)
        .join(binary_name());
    append_damage(&next_generation);
    let before = install.active();

    let output = update_from(&install, &install.front, &old);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("cannot replace it"), "{stderr}");
    assert!(stderr.contains("alc 90.0.0"), "{stderr}");

    // The installer's payload is this alc, older than 90.0.0.
    let output = install_over(&install);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("cannot replace it"), "{stderr}");

    let output = command(&install.front, &install.config)
        .args(["update", "--rollback", "previous", "--offline"])
        .exec_output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--rollback does not move away from a damaged installation"),
        "{stderr}"
    );
    assert!(stderr.contains("Run `alc update`"), "{stderr}");

    assert_eq!(install.active(), before);
    assert_ne!(file_digest(&next_generation), next_digest, "it was changed");
}

fn front_record(install: &Install) -> Value {
    serde_json::from_slice(
        &fs::read(install.front.parent().unwrap().join(".alc/front.json")).unwrap(),
    )
    .unwrap()
}

#[cfg(windows)]
fn trash(install: &Install) -> Vec<PathBuf> {
    fs::read_dir(install.front.parent().unwrap().join(".alc/trash"))
        .map(|entries| entries.map(|entry| entry.unwrap().path()).collect())
        .unwrap_or_default()
}

/// The deletion of a front a process was running can trail that process's
/// exit by a moment on Windows; a deadline, not a wait.
#[cfg(windows)]
fn until(mut done: impl FnMut() -> bool, what: &str) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(60), "{what}");
        thread::sleep(Duration::from_millis(200));
    }
}

#[cfg(windows)]
#[test]
fn an_update_relinks_the_front_on_the_first_command() {
    let install = Install::new();
    // A fresh install's front is the active generation's copy: one process.
    assert_eq!(front_version(&install), ["in-process"]);

    // A command still running in-process from that front while an update
    // lands, as an agent's `alc mcp agy` does for a whole session.
    let session_config = install.directory.path().join("session-config");
    fs::create_dir(&session_config).unwrap();
    let session_trace = install.directory.path().join("session-trace");
    let mut session = OwnedChild::new(
        command(&install.front, &session_config)
            .args(["mcp", "agy"])
            .env("ALC_DISPATCH_TRACE", &session_trace)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .exec_spawn()
            .unwrap(),
        install.directory.path(),
    );
    until(
        || fs::read_to_string(&session_trace).is_ok_and(|text| text.contains("in-process")),
        "the session did not start in-process",
    );

    let second = second_build(&install, "second-build");
    let bundle = install.bundle("second-bundle", &second, VERSION);
    success(&install.apply(&bundle, true));
    // `update` did not touch the front: it was activated by other code.
    assert_eq!(file_digest(&install.front), file_digest(&install.pinned));

    // The first command: the front spawns the new generation, which relinks.
    assert_eq!(front_version(&install), ["spawn", "generation", "relinked"]);
    assert_eq!(file_digest(&install.front), file_digest(&second));
    assert_eq!(front_record(&install)["digest"], file_digest(&second));
    assert!(
        session.0.try_wait().unwrap().is_none(),
        "relinking stopped a running command"
    );
    // The running front was moved aside, not deleted.
    assert_eq!(trash(&install).len(), 1);

    // From then on, one process again; the old front goes once it is free.
    assert_eq!(front_version(&install), ["in-process"]);
    drop(session.0.stdin.take());
    assert!(session.0.wait().unwrap().success());
    until(
        || {
            front_version(&install);
            trash(&install).is_empty()
        },
        "the old front was never deleted",
    );
}

#[cfg(windows)]
#[test]
fn an_old_dispatcher_front_converges_on_the_first_command() {
    let install = Install::new();
    let root = install.front.parent().unwrap().join(".alc");
    // A front from code older than in-process dispatch (on the machine this
    // was written for, a 2.2.0 front no update ever rewrote): its front.json
    // names its own digest. The stand-in is a fixture, which runs and holds.
    copy_executable(&fixtures().old, &install.front);
    edit_json(&root.join("front.json"), |json| {
        json["digest"] = json!(file_digest(&fixtures().old));
        json["version"] = json!("1.0.0");
    });
    let ready = install.directory.path().join("old-front-ready");
    let mut holding = OwnedChild::new(
        command(&install.front, &install.config)
            .arg("hold")
            .arg(&ready)
            .exec_spawn()
            .unwrap(),
        install.directory.path(),
    );
    await_ready(&ready, &mut holding);

    // That front would spawn the active generation; the generation, reached
    // that way, replaces the front even though it is running.
    let trace = install.directory.path().join("trace");
    let (output, events) = traced(
        command(&install.pinned, &install.config).arg("--version"),
        &trace,
    );
    success(&output);
    assert_eq!(events, ["generation", "relinked"]);
    assert!(holding.0.try_wait().unwrap().is_none());
    assert_eq!(file_digest(&install.front), file_digest(&install.pinned));
    assert_eq!(
        front_record(&install)["digest"],
        file_digest(&install.pinned)
    );
    assert_eq!(front_record(&install)["version"], VERSION);
    assert_eq!(trash(&install).len(), 1);
    assert_eq!(front_version(&install), ["in-process"]);

    release(holding, &ready);
    until(
        || {
            front_version(&install);
            trash(&install).is_empty()
        },
        "the old front was never deleted",
    );
}

#[cfg(windows)]
#[test]
fn rollback_to_a_generation_without_relinking_keeps_spawning() {
    let install = Install::new();
    let next = install.bundle("next", &fixtures().next, "90.0.0");
    let newer = install.bundle("newer", &fixtures().newer, "91.0.0");
    success(&install.apply(&next, false));
    success(&install.apply(&newer, false));
    let rollback = command(&install.pinned, &install.config)
        .args(["update", "--rollback", "previous", "--offline"])
        .exec_output()
        .unwrap();
    success(&rollback);
    assert_eq!(install.active()["current"]["version"], "90.0.0");
    // The fixture generation predates in-process dispatch and never relinks:
    // the front stays this alc and spawns it, which is the old behaviour.
    let trace = install.directory.path().join("trace");
    let (output, events) = traced(
        command(&install.front, &install.config).arg("--version"),
        &trace,
    );
    success(&output);
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "alc 90.0.0");
    assert_eq!(events, ["spawn"]);
    assert_eq!(file_digest(&install.front), file_digest(&install.pinned));
}

#[cfg(windows)]
#[test]
fn concurrent_first_commands_after_an_update_relink_once() {
    let install = Install::new();
    // Children waited on in turn: a failure part-way leaves the rest running.
    let _reap = reap::Reaper::new(install.directory.path());
    let second = second_build(&install, "second-build");
    let bundle = install.bundle("second-bundle", &second, VERSION);
    success(&install.apply(&bundle, true));
    let traces: Vec<_> = (0..4)
        .map(|index| install.directory.path().join(format!("trace-{index}")))
        .collect();
    let children: Vec<_> = traces
        .iter()
        .map(|trace| {
            command(&install.front, &install.config)
                .arg("--version")
                .env("ALC_DISPATCH_TRACE", trace)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .exec_spawn()
                .unwrap()
        })
        .collect();
    for child in children {
        let output = child.wait_with_output().unwrap();
        success(&output);
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            format!("alc {VERSION}")
        );
    }
    let relinked = traces
        .iter()
        .map(|trace| {
            fs::read_to_string(trace)
                .unwrap()
                .lines()
                .filter(|line| line.ends_with(" relinked"))
                .count()
        })
        .sum::<usize>();
    // Every one of them either relinked, found it done, or found the lock
    // taken - and one of them relinked.
    assert_eq!(relinked, 1);
    assert_eq!(file_digest(&install.front), file_digest(&second));
    assert_eq!(front_version(&install), ["in-process"]);
}

/// A front process that started from the old front and is still on its way to
/// deciding - image mapped, `main` not reached, which on a slow machine is
/// seconds - when the new generation relinks: its file is renamed into trash
/// and the new build's copy put at its path, with `front.json` naming the new
/// build. The path, the record and the file now at the path all say "the new
/// generation"; the code running is the old one. It must hand over to the new
/// generation as a child rather than run in-process as it.
///
/// The two builds share a version, so what tells them apart is who does
/// what: each process's trace lines carry its pid, and the paused process is
/// the old build's image.
#[cfg(windows)]
#[test]
fn a_front_replaced_while_it_starts_does_not_run_as_the_new_generation() {
    let install = Install::new();
    let root = install.front.parent().unwrap().join(".alc");
    let second = second_build(&install, "second-build");
    let bundle = install.bundle("second-bundle", &second, VERSION);
    success(&install.apply(&bundle, true));
    let pinned_second = root
        .join("generations")
        .join(file_digest(&second))
        .join(binary_name());

    // An old-front command, stopped (debug builds only) before it decides.
    let ready = install.directory.path().join("paused-ready");
    let paused_trace = install.directory.path().join("paused-trace");
    let mut paused = OwnedChild::new(
        command(&install.front, &install.config)
            .arg("--version")
            .env("ALC_DISPATCH_PAUSE", &ready)
            .env("ALC_DISPATCH_TRACE", &paused_trace)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .exec_spawn()
            .unwrap(),
        install.directory.path(),
    );
    await_ready(&ready, &mut paused);
    let paused_pid = paused.0.id();

    // The new generation, reached another way, relinks under it.
    let trace = install.directory.path().join("relink-trace");
    let (output, events) = traced(
        command(&pinned_second, &install.config).arg("--version"),
        &trace,
    );
    success(&output);
    assert_eq!(events, ["generation", "relinked"]);
    assert_eq!(front_record(&install)["digest"], file_digest(&second));
    assert_eq!(file_digest(&install.front), file_digest(&second));
    let moved = trash(&install);
    assert_eq!(moved.len(), 1, "the paused front was moved aside");
    assert_eq!(
        file_digest(&moved[0]),
        file_digest(&install.pinned),
        "and it is the old build"
    );

    // Now let it decide.
    let mut go = ready.as_os_str().to_owned();
    go.push(".go");
    fs::write(PathBuf::from(go), b"").unwrap();
    let mut stdout = String::new();
    paused
        .0
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    let status = paused.0.wait().unwrap();
    assert!(status.success(), "{status:?}");
    assert_eq!(stdout.trim(), format!("alc {VERSION}"));

    let lines = fs::read_to_string(&paused_trace).unwrap();
    let by = |pid: u32| -> Vec<String> {
        lines
            .lines()
            .filter_map(|line| line.split_once(' '))
            .filter(|(who, _)| *who == pid.to_string())
            .map(|(_, event)| event.to_owned())
            .collect()
    };
    // The old image never claims the new generation; it hands over, and the
    // new generation's own executable runs the command.
    assert_eq!(by(paused_pid), ["spawn"], "{lines}");
    let others: Vec<_> = lines
        .lines()
        .filter(|line| !line.starts_with(&format!("{paused_pid} ")))
        .map(|line| line.split_once(' ').unwrap().1)
        .collect();
    assert_eq!(others, ["generation"], "{lines}");
}

/// The image proof is trusted only on a volume where the image name was
/// shown to follow a rename (local NTFS). A front on any other file system
/// spawns the generation, as before in-process dispatch; the debug-only
/// `ALC_DISPATCH_FILE_SYSTEM` stands in for that volume.
#[cfg(windows)]
#[test]
fn a_front_on_an_unproven_file_system_spawns() {
    let install = Install::new();
    let trace = install.directory.path().join("trace");
    for file_system in ["exFAT", "FAT32", "ReFS"] {
        let (output, events) = traced(
            command(&install.front, &install.config)
                .arg("--version")
                .env("ALC_DISPATCH_FILE_SYSTEM", file_system),
            &trace,
        );
        success(&output);
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            format!("alc {VERSION}")
        );
        assert_eq!(events, ["spawn", "generation"], "{file_system}");
    }
    // The same front on this machine's NTFS: one process.
    assert_eq!(front_version(&install), ["in-process"]);
}

#[cfg(windows)]
#[test]
fn a_front_that_cannot_be_moved_keeps_spawning_and_backs_off() {
    use std::os::windows::fs::OpenOptionsExt;
    let install = Install::new();
    let root = install.front.parent().unwrap().join(".alc");
    let second = second_build(&install, "second-build");
    let bundle = install.bundle("second-bundle", &second, VERSION);
    success(&install.apply(&bundle, true));
    // As a scanner that opens the file without delete sharing does: it can
    // still be run, but neither replaced nor renamed.
    let scanner = fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // FILE_SHARE_READ
        .open(&install.front)
        .unwrap();
    assert_eq!(
        front_version(&install),
        ["spawn", "generation", "relink-failed"]
    );
    assert_eq!(file_digest(&install.front), file_digest(&install.pinned));
    assert!(root.join("relink-failed").is_file());
    let leftovers: Vec<_> = fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("front-stage-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    // Not tried again for a day, and the command still works.
    assert_eq!(
        front_version(&install),
        ["spawn", "generation", "relink-deferred"]
    );
    drop(scanner);
    assert_eq!(
        front_version(&install),
        ["spawn", "generation", "relink-deferred"]
    );
    // A day later it is.
    let marker = fs::OpenOptions::new()
        .write(true)
        .open(root.join("relink-failed"))
        .unwrap();
    marker
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(25 * 60 * 60))
        .unwrap();
    drop(marker);
    assert_eq!(front_version(&install), ["spawn", "generation", "relinked"]);
    assert!(!root.join("relink-failed").exists());
    assert_eq!(front_version(&install), ["in-process"]);
}

#[cfg(windows)]
#[test]
fn interrupted_relinks_finish_on_the_next_run() {
    let install = Install::new();
    let root = install.front.parent().unwrap().join(".alc");
    let second = second_build(&install, "second-build");
    let bundle = install.bundle("second-bundle", &second, VERSION);
    success(&install.apply(&bundle, true));
    let pinned_second = root
        .join("generations")
        .join(file_digest(&second))
        .join(binary_name());

    // Interrupted while staging: a partial copy is left in .alc.
    fs::write(root.join("front-stage-0123456789abcdef"), b"partial").unwrap();
    assert_eq!(front_version(&install), ["spawn", "generation", "relinked"]);
    assert!(!root.join("front-stage-0123456789abcdef").exists());
    assert_eq!(file_digest(&install.front), file_digest(&second));

    // Interrupted between moving the front aside and renaming the copy in:
    // there is no front until the active generation next runs by another path.
    fs::create_dir_all(root.join("trash")).unwrap();
    fs::rename(&install.front, root.join("trash/alc-interrupted.exe")).unwrap();
    edit_json(&root.join("front.json"), |json| {
        json["digest"] = json!(file_digest(&install.pinned))
    });
    let trace = install.directory.path().join("trace");
    let (output, events) = traced(
        command(&pinned_second, &install.config).arg("--version"),
        &trace,
    );
    success(&output);
    assert_eq!(events, ["generation", "relinked"]);
    assert_eq!(file_digest(&install.front), file_digest(&second));
    assert!(trash(&install).is_empty());

    // Interrupted after the copy is in place, before front.json: the front is
    // not recognised, so it spawns, and that run only rewrites front.json.
    edit_json(&root.join("front.json"), |json| {
        json["digest"] = json!(file_digest(&install.pinned))
    });
    let before = fs::metadata(&install.front).unwrap().modified().unwrap();
    assert_eq!(front_version(&install), ["spawn", "generation", "relinked"]);
    assert_eq!(
        fs::metadata(&install.front).unwrap().modified().unwrap(),
        before,
        "the front was copied again"
    );
    assert_eq!(front_record(&install)["digest"], file_digest(&second));
    assert_eq!(front_version(&install), ["in-process"]);
}

/// The `front-stage-*` files in `.alc`.
#[cfg(windows)]
fn stages(root: &Path) -> usize {
    fs::read_dir(root)
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("front-stage-")
        })
        .count()
}

/// `alc doctor` from `executable`, with no agent or developer state of the
/// machine running the suite. Its stdout.
#[cfg(windows)]
fn doctor(install: &Install, executable: &Path, name: &str, fail: Option<&str>) -> String {
    let config = install.directory.path().join(name);
    let nothing = install.directory.path().join(format!("{name}-path"));
    fs::create_dir_all(&config).unwrap();
    fs::create_dir_all(&nothing).unwrap();
    let mut command = command(executable, &config);
    command
        .arg("doctor")
        .env("PATH", &nothing)
        .env("CLAUDE_CONFIG_DIR", config.join("claude-history"))
        .env("CODEX_HOME", config.join("codex-history"))
        .env("ALC_LITELLM_URL", "off");
    if let Some(fail) = fail {
        command.env("ALC_RELINK_FAIL", fail);
    }
    let output = command.exec_output().unwrap();
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// A relink that put the active generation's copy in place and then could
/// not write `front.json` (injected, debug builds only) leaves the front's
/// content right and its record stale. That is a record to repair, not a
/// failure to back off from: the next command writes the record without
/// copying, and `update --rollback`, which hashes the front in full, repairs
/// it rather than refusing with "stable front checksum mismatch".
#[cfg(windows)]
#[test]
fn a_relink_that_could_not_record_the_front_is_repaired_at_once() {
    let install = Install::new();
    let root = install.front.parent().unwrap().join(".alc");
    let second = second_build(&install, "second-build");
    let bundle = install.bundle("second-bundle", &second, VERSION);
    success(&install.apply(&bundle, true));
    let pinned_second = root
        .join("generations")
        .join(file_digest(&second))
        .join(binary_name());
    let trace = install.directory.path().join("trace");

    let (output, events) = traced(
        command(&pinned_second, &install.config)
            .arg("--version")
            .env("ALC_RELINK_FAIL", "record"),
        &trace,
    );
    success(&output);
    assert_eq!(events, ["generation", "relink-failed"]);
    assert_eq!(file_digest(&install.front), file_digest(&second));
    assert_eq!(
        front_record(&install)["digest"],
        file_digest(&install.pinned)
    );
    assert!(root.join("relink-failed").is_file());

    // The next ordinary command: no back-off, no copy, only the record.
    let before = fs::metadata(&install.front).unwrap().modified().unwrap();
    assert_eq!(front_version(&install), ["spawn", "generation", "relinked"]);
    assert_eq!(
        fs::metadata(&install.front).unwrap().modified().unwrap(),
        before,
        "the front was copied again"
    );
    assert_eq!(front_record(&install)["digest"], file_digest(&second));
    assert!(!root.join("relink-failed").exists());
    assert_eq!(front_version(&install), ["in-process"]);

    // The same state met by `update --rollback` (run by the generation it
    // rolls back to, which never relinks the front first): the record is
    // repaired and the rollback goes ahead.
    edit_json(&root.join("front.json"), |json| {
        json["digest"] = json!(file_digest(&install.pinned))
    });
    fs::write(root.join("relink-failed"), br#"{"failures":1}"#).unwrap();
    let rollback = command(&install.pinned, &install.config)
        .args(["update", "--rollback", "previous", "--offline"])
        .exec_output()
        .unwrap();
    success(&rollback);
    assert_eq!(
        install.active()["current"]["digest"],
        file_digest(&install.pinned)
    );
    assert!(!root.join("relink-failed").exists());
    // The rolled-back generation is the one running: it relinked the front.
    assert_eq!(file_digest(&install.front), file_digest(&install.pinned));
    assert_eq!(
        front_record(&install)["digest"],
        file_digest(&install.pinned)
    );

    // Any other mismatch is still refused: a front that is neither what its
    // record names nor the active generation. Asked of a generation that is
    // not the active one, so nothing relinks the front first.
    copy_executable(&fixtures().old, &install.front);
    edit_json(&root.join("front.json"), |json| {
        json["digest"] = json!(file_digest(&second))
    });
    let refused = command(&pinned_second, &install.config)
        .args(["update", "--rollback", "previous", "--offline"])
        .exec_output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("stable front checksum mismatch"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
}

/// A relink that moved the front aside and could neither put the copy in
/// its place nor move the old front back (injected) leaves no `alc.exe`.
/// The back-off never applies without a front: the next run of the active
/// generation by any other path relinks at once - here a credential helper,
/// which something waits on - and `alc doctor` says the front is missing.
#[cfg(windows)]
#[test]
fn a_relink_that_left_no_front_is_repaired_by_the_next_run() {
    let install = Install::new();
    let root = install.front.parent().unwrap().join(".alc");
    let second = second_build(&install, "second-build");
    let bundle = install.bundle("second-bundle", &second, VERSION);
    success(&install.apply(&bundle, true));
    let pinned_second = root
        .join("generations")
        .join(file_digest(&second))
        .join(binary_name());
    let trace = install.directory.path().join("trace");

    let (output, events) = traced(
        command(&pinned_second, &install.config)
            .arg("--version")
            .env("ALC_RELINK_FAIL", "place"),
        &trace,
    );
    success(&output);
    assert_eq!(events, ["generation", "relink-failed"]);
    assert!(!install.front.exists(), "no front is left");
    assert_eq!(trash(&install).len(), 1, "the old front is in trash");
    assert_eq!(stages(&root), 0);
    assert!(root.join("relink-failed").is_file());

    // Doctor, while the relink keeps failing, says so and what to run.
    let report = doctor(&install, &pinned_second, "doctor-missing", Some("place"));
    assert!(report.contains("is missing"), "{report}");
    let generation = format!(r#"generations\{}\alc.exe" --version"#, file_digest(&second));
    assert!(report.contains(&generation), "{report}");
    for line in report.lines().filter(|line| line.contains("alc front")) {
        assert!(
            !line.contains(r"\\?\"),
            "paths as a person types them: {line}"
        );
    }
    assert!(report.contains("failed 2 times in a row"), "{report}");

    // The failure is fresh, and the next run is a helper something waits on:
    // it puts the front back all the same.
    let config = install.directory.path().join("helper-config");
    fs::create_dir(&config).unwrap();
    let (_, events, _) = helper_call(&pinned_second, &config, &trace);
    assert_eq!(events, ["generation", "relinked"]);
    assert_eq!(file_digest(&install.front), file_digest(&second));
    assert_eq!(front_record(&install)["digest"], file_digest(&second));
    assert!(!root.join("relink-failed").exists());
    assert_eq!(front_version(&install), ["in-process"]);
}

/// Bytes a finished child read through file I/O, as Windows counts them.
#[cfg(windows)]
fn bytes_read(child: &Child) -> u64 {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Threading::{GetProcessIoCounters, IO_COUNTERS};
    // SAFETY: an all-zero IO_COUNTERS is a valid value; the handle is the
    // child's own, open until `child` is dropped.
    let mut counters: IO_COUNTERS = unsafe { std::mem::zeroed() };
    let answered = unsafe { GetProcessIoCounters(child.as_raw_handle(), &mut counters) };
    assert_ne!(answered, 0, "{}", std::io::Error::last_os_error());
    counters.ReadTransferCount
}

/// `alc claude-credential`, as Claude Code's `apiKeyHelper` runs it: the
/// pinned generation's executable with the config directory spelled out.
/// What it read and what dispatch did.
#[cfg(windows)]
fn helper_call(executable: &Path, config: &Path, trace: &Path) -> (Output, Vec<String>, u64) {
    let _ = fs::remove_file(trace);
    let mut child = command(executable, config)
        .arg("--config-dir")
        .arg(config)
        .args(["claude-credential", "profile:nowhere"])
        .env("ALC_DISPATCH_TRACE", trace)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .exec_spawn()
        .unwrap();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_end(&mut stdout)
        .unwrap();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_end(&mut stderr)
        .unwrap();
    let status = child.wait().unwrap();
    let read = bytes_read(&child);
    let events = fs::read_to_string(trace)
        .unwrap_or_default()
        .lines()
        .map(|line| line.split_once(' ').unwrap().1.to_owned())
        .collect();
    (
        Output {
            status,
            stdout,
            stderr,
        },
        events,
        read,
    )
}

/// The relink after an update is an 80 MB copy and a full hash. A credential
/// helper - which Claude Code waits on before a request - must not be the
/// command that pays for it: it runs the new generation and leaves the
/// relink to the next ordinary command, which does it.
#[cfg(windows)]
#[test]
fn a_helper_call_after_an_update_leaves_the_relink_to_the_next_command() {
    let install = Install::new();
    let root = install.front.parent().unwrap().join(".alc");
    let second = second_build(&install, "second-build");
    let bundle = install.bundle("second-bundle", &second, VERSION);
    success(&install.apply(&bundle, true));
    let pinned_second = root
        .join("generations")
        .join(file_digest(&second))
        .join(binary_name());
    let size = fs::metadata(&second).unwrap().len();
    let front_before = fs::metadata(&install.front).unwrap().modified().unwrap();
    let record_before = front_record(&install);
    // An empty configuration of the helper's own: the command answers that
    // the profile does not exist, which only the generation's code can say.
    let config = install.directory.path().join("helper-config");
    fs::create_dir(&config).unwrap();
    let trace = install.directory.path().join("helper-trace");

    for _ in 0..2 {
        let (output, events, read) = helper_call(&pinned_second, &config, &trace);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success());
        assert!(
            stderr.contains("no provider profile named 'nowhere'"),
            "the new generation ran the command: {stderr}"
        );
        assert_eq!(events, ["generation", "relink-left"]);
        eprintln!("the helper call read {read} bytes; the executable is {size}");
        // Nothing copied, nothing hashed: far less than one executable read.
        assert!(
            read < size / 4,
            "the helper read {read} bytes of a {size}-byte executable"
        );
        assert_eq!(
            fs::metadata(&install.front).unwrap().modified().unwrap(),
            front_before,
            "the helper rewrote the front"
        );
        assert_eq!(front_record(&install), record_before);
        assert_eq!(file_digest(&install.front), file_digest(&install.pinned));
        let stages = fs::read_dir(&root)
            .unwrap()
            .filter(|entry| {
                entry
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("front-stage-")
            })
            .count();
        assert_eq!(stages, 0);
        assert!(trash(&install).is_empty());
    }

    // The next ordinary command relinks, and the one after runs in-process.
    assert_eq!(front_version(&install), ["spawn", "generation", "relinked"]);
    assert_eq!(file_digest(&install.front), file_digest(&second));
    assert_eq!(front_record(&install)["digest"], file_digest(&second));
    assert_eq!(front_version(&install), ["in-process"]);

    // With no front at all - a relink interrupted between its two renames -
    // no ordinary command can run, so the helper puts it back.
    fs::create_dir_all(root.join("trash")).unwrap();
    fs::rename(&install.front, root.join("trash/alc-interrupted.exe")).unwrap();
    edit_json(&root.join("front.json"), |json| {
        json["digest"] = json!(file_digest(&install.pinned))
    });
    let (_, events, read) = helper_call(&pinned_second, &config, &trace);
    eprintln!("the helper call that relinked read {read} bytes");
    assert_eq!(events, ["generation", "relinked"]);
    assert!(read >= size, "a relink copies and hashes the executable");
    assert_eq!(file_digest(&install.front), file_digest(&second));
}

#[cfg(windows)]
#[test]
fn a_pinned_runtime_behaves_the_same_in_process() {
    let install = Install::new();
    let config = install.directory.path().join("runtime-config");
    fs::create_dir(&config).unwrap();
    let generation = &file_digest(&install.pinned)[..12];
    let trace = install.directory.path().join("trace");
    let mut outputs = Vec::new();
    for executable in [&install.front, &install.pinned] {
        for runtime in [generation, "legacy"] {
            let (output, events) = traced(
                command(executable, &config)
                    .args(["--config-dir"])
                    .arg(&config)
                    .args(["--runtime", runtime, "config", "path"]),
                &trace,
            );
            assert_eq!(
                events[0],
                if executable == &install.front {
                    "in-process"
                } else {
                    "generation"
                }
            );
            outputs.push((runtime, output));
        }
    }
    let (front, pinned) = outputs.split_at(2);
    for ((runtime, front), (_, pinned)) in front.iter().zip(pinned) {
        success(front);
        assert_eq!(front.stdout, pinned.stdout, "--runtime {runtime}");
        assert_eq!(front.stderr, pinned.stderr, "--runtime {runtime}");
    }
}

#[cfg(windows)]
#[test]
fn a_development_build_runs_directly() {
    let directory = tempfile::tempdir().unwrap();
    let trace = directory.path().join("trace");
    let (output, events) = traced(
        command(Path::new(env!("CARGO_BIN_EXE_alc")), directory.path()).arg("--version"),
        &trace,
    );
    success(&output);
    assert_eq!(events, ["direct"]);
    let beside = Path::new(env!("CARGO_BIN_EXE_alc"))
        .parent()
        .unwrap()
        .join(".alc");
    assert!(!beside.exists(), "a development build created {beside:?}");
}

#[cfg(windows)]
#[test]
fn locked_legacy_windows_front_reports_pending_preserves_payload_and_retries_synchronously() {
    let directory = tempfile::tempdir().unwrap();
    let bin = directory.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let front = bin.join(binary_name());
    copy_executable(&fixtures().old, &front);
    let original = file_digest(&front);
    let config = directory.path().join("config");
    let ready = directory.path().join("ready");
    let mut holding = OwnedChild::new(
        command(&front, &config)
            .arg("hold")
            .arg(&ready)
            .exec_spawn()
            .unwrap(),
        directory.path(),
    );
    await_ready(&ready, &mut holding);
    let output = command(Path::new(env!("CARGO_BIN_EXE_alc")), &config)
        .arg("__install")
        .arg("--install-to")
        .arg(&front)
        .arg("--version")
        .arg(VERSION)
        .exec_output()
        .unwrap();
    assert!(
        !output.status.success(),
        "loaded old Windows front must not claim completed installation"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("pending"));
    assert_eq!(file_digest(&front), original);
    assert!(holding.0.try_wait().unwrap().is_none());
    assert!(!bin.join(".alc/active.json").exists());
    assert!(bin.join(".alc/pending.json").is_file());
    let preserved = bin
        .join(".alc/generations")
        .join(file_digest(Path::new(env!("CARGO_BIN_EXE_alc"))))
        .join(binary_name());
    assert!(preserved.is_file());
    release(holding, &ready); // only our own fixture process, never user processes.
    let output = command(&preserved, &config)
        .arg("__install")
        .arg("--install-to")
        .arg(&front)
        .arg("--version")
        .arg(VERSION)
        .exec_output()
        .unwrap();
    success(&output);
    assert_eq!(version(&front, &config), format!("alc {VERSION}"));
    assert!(!bin.join(".alc/pending.json").exists());
}

// The Unix front: after each activation it becomes a copy of the generation
// activated (`update::refresh_front`; "The Unix front" in runtime/front.rs).

/// An update or install command with the front refresh on.
#[cfg(unix)]
fn refreshing(command: &mut Command) -> &mut Command {
    command.env_remove("ALC_FRONT_REFRESH")
}

/// `update --from <bundle> --offline --force`, run by `executable`, with
/// the refresh on. Every build here is this alc's version, so `--force`.
#[cfg(unix)]
fn refreshing_update(install: &Install, executable: &Path, bundle: &Path) -> Output {
    refreshing(&mut command(executable, &install.config))
        .args(["update", "--from"])
        .arg(bundle)
        .args(["--offline", "--force"])
        .exec_output()
        .unwrap()
}

/// What an install first made by an older alc looks like: a front and a
/// `front.json` that name that older build. The stand-in is a fixture, which
/// runs (and holds) in the front's own image rather than dispatching.
#[cfg(unix)]
fn older_front(install: &Install) {
    copy_executable(&fixtures().old, &install.front);
    edit_json(
        &install.front.parent().unwrap().join(".alc/front.json"),
        |json| {
            json["digest"] = json!(file_digest(&fixtures().old));
            json["version"] = json!("1.0.0");
        },
    );
}

/// The `.alc-front-*` stages left beside the front.
#[cfg(unix)]
fn front_stages(install: &Install) -> Vec<String> {
    fs::read_dir(install.front.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".alc-front-"))
        .collect()
}

/// The front is a complete copy of `build`, recorded as such, with the
/// permissions a first install gives it, and nothing staged is left.
#[cfg(unix)]
fn assert_front_is(install: &Install, build: &Path, what: &str) {
    use std::os::unix::fs::PermissionsExt;
    let digest = file_digest(build);
    assert_eq!(file_digest(&install.front), digest, "{what}: front bytes");
    let record = front_record(install);
    assert_eq!(record["digest"], digest.as_str(), "{what}: front.json");
    assert_eq!(record["version"], VERSION, "{what}: front.json");
    let mode = fs::metadata(&install.front).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o755, "{what}: mode {mode:o}");
    assert!(
        front_stages(install).is_empty(),
        "{what}: {:?}",
        front_stages(install)
    );
}

/// The refresh's one line when it could not replace the front.
#[cfg(unix)]
fn not_refreshed(output: &Output) -> usize {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.contains("could not be refreshed"))
        .count()
}

/// An install whose front is older code (front and `front.json` naming it)
/// gets a copy of the generation an update activates, even while a process
/// runs the old front: Unix keeps that process's inode.
#[cfg(unix)]
#[test]
fn an_update_refreshes_an_older_unix_front() {
    let install = Install::new();
    older_front(&install);
    let ready = install.directory.path().join("old-front-ready");
    let mut holding = OwnedChild::new(
        command(&install.front, &install.config)
            .arg("hold")
            .arg(&ready)
            .exec_spawn()
            .unwrap(),
        install.directory.path(),
    );
    await_ready(&ready, &mut holding);

    let second = second_build(&install, "second-build");
    let bundle = install.bundle("second-bundle", &second, VERSION);
    let output = refreshing_update(&install, &install.pinned, &bundle);
    success(&output);
    assert_eq!(not_refreshed(&output), 0, "{output:?}");
    assert_eq!(install.active()["current"]["digest"], file_digest(&second));
    assert_front_is(&install, &second, "update");
    assert!(
        holding.0.try_wait().unwrap().is_none(),
        "the refresh stopped a process running the old front"
    );
    // The front is alc now, and hands commands to the active generation.
    assert_eq!(
        version(&install.front, &install.config),
        format!("alc {VERSION}")
    );
    release(holding, &ready);
}

/// The installer runs its payload's `__install`, which refreshes the front
/// the same way.
#[cfg(unix)]
#[test]
fn the_installer_refreshes_an_older_unix_front() {
    let install = Install::new();
    older_front(&install);
    let second = second_build(&install, "second-build");
    let output = refreshing(&mut command(&second, &install.config))
        .arg("__install")
        .arg("--install-to")
        .arg(&install.front)
        .arg("--version")
        .arg(VERSION)
        .exec_output()
        .unwrap();
    success(&output);
    assert_eq!(not_refreshed(&output), 0, "{output:?}");
    assert_front_is(&install, &second, "installer");
    assert_eq!(
        version(&install.front, &install.config),
        format!("alc {VERSION}")
    );
}

/// A refresh killed after staging its copy, after renaming it over the
/// front, or after writing `front.json` (`ALC_PUBLISH_CRASH`) leaves an
/// install that runs; the next update, through that front, finishes it -
/// the stray stage removed, the record written - and never reports
/// `stable front checksum mismatch`.
#[cfg(unix)]
#[test]
fn an_interrupted_unix_front_refresh_finishes_on_the_next_run() {
    for step in ["front-staged", "front-placed", "front-recorded"] {
        let install = Install::new();
        let installed = file_digest(&install.pinned);
        let second = second_build(&install, "second-build");
        let bundle = install.bundle("second-bundle", &second, VERSION);
        let output = refreshing(&mut command(&install.pinned, &install.config))
            .args(["update", "--from"])
            .arg(&bundle)
            .args(["--offline", "--force"])
            .env("ALC_PUBLISH_CRASH", step)
            .exec_output()
            .unwrap();
        assert_eq!(output.status.code(), Some(86), "{step}: {output:?}");
        // The activation was done before the refresh began.
        assert_eq!(
            install.active()["current"]["digest"],
            file_digest(&second),
            "{step}"
        );
        let refreshed = file_digest(&second);
        let (front, record) = match step {
            "front-staged" => (&installed, &installed),
            "front-placed" => (&refreshed, &installed),
            _ => (&refreshed, &refreshed),
        };
        assert_eq!(&file_digest(&install.front), front, "{step}: front");
        assert_eq!(front_record(&install)["digest"], record.as_str(), "{step}");
        if step == "front-staged" {
            assert!(!front_stages(&install).is_empty(), "{step}: no stage left");
        }
        // Every state runs.
        assert_eq!(
            version(&install.front, &install.config),
            format!("alc {VERSION}"),
            "{step}"
        );
        let output = refreshing_update(&install, &install.front, &bundle);
        success(&output);
        let said = String::from_utf8_lossy(&output.stdout);
        assert!(!said.contains("checksum mismatch"), "{step}: {said}");
        assert_eq!(not_refreshed(&output), 0, "{step}: {said}");
        assert_front_is(&install, &second, step);
    }
}

/// A front that does not hash to what `front.json` records is not alc's to
/// replace: the update is refused before anything changes, as before.
#[cfg(unix)]
#[test]
fn a_unix_front_that_does_not_verify_is_left_alone() {
    let install = Install::new();
    append_damage(&install.front);
    let front = fs::read(&install.front).unwrap();
    let before = install.active();
    let second = second_build(&install, "second-build");
    let bundle = install.bundle("second-bundle", &second, VERSION);
    let output = refreshing_update(&install, &install.pinned, &bundle);
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("stable front checksum mismatch"),
        "{stderr}"
    );
    assert_eq!(fs::read(&install.front).unwrap(), front);
    assert_eq!(install.active(), before);
}

/// A front whose directory cannot be written: the update still activates,
/// says in one line that the front was left and why, and commands keep
/// working through it; once the directory can be written, the next update
/// refreshes it.
#[cfg(unix)]
#[test]
fn an_unwritable_front_directory_leaves_the_update_standing() {
    use std::os::unix::fs::PermissionsExt;
    let install = Install::new();
    let installed = file_digest(&install.pinned);
    let bin = install.front.parent().unwrap().to_path_buf();
    let second = second_build(&install, "second-build");
    let bundle = install.bundle("second-bundle", &second, VERSION);
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o555)).unwrap();
    // Root writes anyway; there is nothing to show then.
    let probe = bin.join("write-probe");
    if fs::write(&probe, b"").is_ok() {
        let _ = fs::remove_file(&probe);
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        eprintln!("skipped: this user can write a read-only directory");
        return;
    }
    let output = refreshing_update(&install, &install.pinned, &bundle);
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    success(&output);
    assert_eq!(not_refreshed(&output), 1, "{output:?}");
    assert_eq!(install.active()["current"]["digest"], file_digest(&second));
    assert_eq!(file_digest(&install.front), installed);
    assert_eq!(front_record(&install)["digest"], installed.as_str());
    assert_eq!(
        version(&install.front, &install.config),
        format!("alc {VERSION}")
    );

    let output = refreshing_update(&install, &install.front, &bundle);
    success(&output);
    assert_eq!(not_refreshed(&output), 0, "{output:?}");
    assert_front_is(&install, &second, "after the directory was writable");
}

/// A rollback changes `active.json` only: the front stays the newest copy
/// it has been, `front.json` naming a generation that is not active is
/// healthy (the front hands every command to the active one), and the next
/// update refreshes it again - unless the front is newer than what that
/// update activates.
#[cfg(unix)]
#[test]
fn a_rollback_leaves_the_unix_front_and_the_next_update_refreshes_it() {
    let install = Install::new();
    let installed = file_digest(&install.pinned);
    let b = second_build(&install, "build-b");
    let c = second_build(&install, "build-c");
    let bundle_b = install.bundle("bundle-b", &b, VERSION);
    let bundle_c = install.bundle("bundle-c", &c, VERSION);
    success(&refreshing_update(&install, &install.pinned, &bundle_b));
    assert_front_is(&install, &b, "B");

    let rollback = |what: &str| {
        let output = refreshing(&mut command(&install.front, &install.config))
            .args(["update", "--rollback", "previous", "--offline"])
            .exec_output()
            .unwrap();
        success(&output);
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("Rolled back"),
            "{what}: {output:?}"
        );
    };
    rollback("to the first install");
    assert_eq!(install.active()["current"]["digest"], installed.as_str());
    assert_front_is(&install, &b, "after the rollback");
    // Healthy: the front hands the command to the active generation.
    let trace = install.directory.path().join("trace");
    let (output, events) = traced(
        command(&install.front, &install.config).arg("--version"),
        &trace,
    );
    success(&output);
    assert_eq!(events, ["spawn", "generation"]);

    // The next update, run through that front, refreshes it again.
    let output = refreshing_update(&install, &install.front, &bundle_c);
    success(&output);
    assert_eq!(not_refreshed(&output), 0, "{output:?}");
    assert_front_is(&install, &c, "C");

    // Never back to older code: a front newer than what is activated stays.
    rollback("from C");
    edit_json(
        &install.front.parent().unwrap().join(".alc/front.json"),
        |json| json["version"] = json!("999.0.0"),
    );
    success(&refreshing_update(&install, &install.front, &bundle_b));
    assert_eq!(install.active()["current"]["digest"], file_digest(&b));
    assert_eq!(file_digest(&install.front), file_digest(&c));
    assert_eq!(front_record(&install)["digest"], file_digest(&c));
}

/// Why the refresh exists: after it the front is byte for byte the new
/// generation's executable, so a damaged active generation is met by that
/// code - every other command refused with the advice, `alc update` run
/// from the front - and repaired through it.
#[cfg(unix)]
#[test]
fn a_refreshed_unix_front_repairs_a_damaged_install() {
    let install = Install::new();
    let second = second_build(&install, "second-build");
    let bundle = install.bundle("second-bundle", &second, VERSION);
    success(&refreshing_update(&install, &install.pinned, &bundle));
    let generation = install
        .front
        .parent()
        .unwrap()
        .join(".alc/generations")
        .join(file_digest(&second))
        .join(binary_name());
    assert_eq!(
        fs::read(&install.front).unwrap(),
        fs::read(&generation).unwrap()
    );
    assert_front_is(&install, &second, "refreshed");

    let mut bytes = fs::read(&generation).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0xff;
    write_executable(&generation, &bytes);
    let output = command(&install.front, &install.config)
        .arg("--version")
        .exec_output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Run `alc update`"), "{stderr}");

    let output = refreshing_update(&install, &install.front, &bundle);
    success(&output);
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("Repaired alc"),
        "{output:?}"
    );
    assert_eq!(file_digest(&generation), file_digest(&second));
    assert_eq!(
        version(&install.front, &install.config),
        format!("alc {VERSION}")
    );
}

/// An ordinary command on Unix reads neither `front.json` nor the front:
/// one that cannot be parsed changes nothing for it.
#[cfg(unix)]
#[test]
fn an_ordinary_unix_command_never_reads_the_front_record() {
    let install = Install::new();
    fs::write(
        install.front.parent().unwrap().join(".alc/front.json"),
        b"\0 not a front record",
    )
    .unwrap();
    assert_eq!(
        version(&install.front, &install.config),
        format!("alc {VERSION}")
    );
}
