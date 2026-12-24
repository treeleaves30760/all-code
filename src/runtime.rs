//! Immutable executable generations and the stable `alc` entrypoint.
//!
//! Dispatch is path-based, never controlled by inherited environment variables.
//! A generation executable is already pinned and must not follow `active.json`.

use std::env;
use std::fmt;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::OnceLock;

use anyhow::{Context, Result, bail, ensure};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::file_lock::{FileLock, canonical_path};

#[cfg(windows)]
pub(crate) mod front;
pub(crate) mod verified;

use verified::Check;

pub(crate) const FORMAT_VERSION: u32 = 1;
pub(crate) const METADATA_LIMIT: u64 = 64 * 1024;
pub(crate) const BINARY_LIMIT: u64 = 512 * 1024 * 1024;
const SHORT_ID_LEN: usize = 12;

/// A validated, short, filesystem-safe namespace. Keep socket paths short on
/// macOS; the full digest is checked in executable manifests before spawning.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GenerationId(String);

impl GenerationId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RuntimeScope {
    Legacy,
    Generation(GenerationId),
}

impl RuntimeScope {
    pub fn parse(value: &str) -> Result<Self> {
        if value == "legacy" {
            return Ok(Self::Legacy);
        }
        ensure!(
            value.len() == SHORT_ID_LEN && is_lower_hex(value),
            "invalid runtime '{value}'; expected legacy or a {SHORT_ID_LEN}-character lowercase generation id"
        );
        Ok(Self::Generation(GenerationId(value.to_owned())))
    }

    pub fn identity(&self) -> &str {
        match self {
            Self::Legacy => "legacy",
            Self::Generation(id) => id.as_str(),
        }
    }
}

impl fmt::Display for RuntimeScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.identity())
    }
}

struct ProcessScope {
    scope: RuntimeScope,
    explicit: bool,
}

static PROCESS_SCOPE: OnceLock<ProcessScope> = OnceLock::new();
static DEFAULT_SCOPE: RuntimeScope = RuntimeScope::Legacy;

/// Called once after CLI parsing. Runtime identity is immutable across threads;
/// management of another owner must use explicit `run_dir_for` paths instead.
pub fn initialize(scope: RuntimeScope, explicit: bool) -> Result<()> {
    if let Some(existing) = PROCESS_SCOPE.get() {
        ensure!(
            existing.scope == scope && existing.explicit == explicit,
            "the process runtime scope is already initialized"
        );
        return Ok(());
    }
    PROCESS_SCOPE
        .set(ProcessScope { scope, explicit })
        .map_err(|_| anyhow::anyhow!("the process runtime scope is already initialized"))
}

pub fn scope() -> &'static RuntimeScope {
    PROCESS_SCOPE
        .get()
        .map(|context| &context.scope)
        .unwrap_or(&DEFAULT_SCOPE)
}

pub fn scope_is_explicit() -> bool {
    PROCESS_SCOPE.get().is_some_and(|context| context.explicit)
}

pub fn run_dir(config_dir: &Path) -> PathBuf {
    run_dir_for(config_dir, scope())
}

pub fn run_dir_for(config_dir: &Path, scope: &RuntimeScope) -> PathBuf {
    match scope {
        RuntimeScope::Legacy => config_dir.join("run"),
        RuntimeScope::Generation(id) => config_dir.join("run/g").join(id.as_str()),
    }
}

/// Read-only discovery. Invalid names and symlink/reparse directories are not
/// owners. No runtime directory is created merely to list or stop sessions.
pub fn discover_scopes(config_dir: &Path) -> Result<Vec<RuntimeScope>> {
    let mut scopes = vec![RuntimeScope::Legacy];
    let directory = config_dir.join("run/g");
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(scopes),
        Err(error) => return Err(error).context("could not discover runtime generations"),
    };
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() || is_link(&fs::symlink_metadata(entry.path())?) {
            continue;
        }
        if let Some(name) = entry.file_name().to_str()
            && let Ok(RuntimeScope::Generation(id)) = RuntimeScope::parse(name)
        {
            scopes.push(RuntimeScope::Generation(id));
        }
    }
    scopes[1..].sort();
    Ok(scopes)
}

/// Which executable this process is, for everything that names or spawns
/// "this alc". Usually the running file. A Windows front that runs a command
/// in-process as the active generation (see `front.rs`) is that generation's
/// immutable `generations/<digest>/alc.exe` here, never the front path.
#[derive(Debug)]
struct ExecutableIdentity {
    path: PathBuf,
    /// Computed on first use: most commands never need it, and a generation's
    /// is its verified directory name rather than a fresh hash.
    digest: OnceLock<std::result::Result<String, String>>,
}

static EXECUTABLE_IDENTITY: OnceLock<std::result::Result<ExecutableIdentity, String>> =
    OnceLock::new();
/// The front file a recognised in-process front is running from.
static IN_PROCESS_FRONT: OnceLock<PathBuf> = OnceLock::new();

/// A front whose active generation is damaged, running `update` or `doctor`
/// itself (`early_dispatch`): what it found.
static DAMAGED: OnceLock<Damaged> = OnceLock::new();

#[derive(Debug)]
struct Damaged {
    generation: PathBuf,
    version: String,
    problem: String,
}

impl Damaged {
    /// What every command but the two that deal with it says.
    fn refusal(&self) -> String {
        format!(
            "the installed alc {} cannot start: {} ({}). {}",
            self.version,
            self.problem,
            shown(&self.generation),
            REPAIR_ADVICE
        )
    }
}

/// The check that holds after clap has parsed the command line: while this
/// front runs for a damaged installation (`early_dispatch`), only `update`
/// and `doctor` (`allowed`) go on. Dispatch lets them through on a scan of
/// the raw words, which an unusual command line can mislead; this is what
/// the rule rests on.
pub(crate) fn refuse_while_damaged(allowed: bool) -> Result<()> {
    match DAMAGED.get() {
        Some(damage) if !allowed => bail!("{}", damage.refusal()),
        _ => Ok(()),
    }
}

/// When this process is a front running for a damaged installation: the
/// version that installation is at, and what is wrong with it.
pub(crate) fn running_for_damaged() -> Option<(&'static str, &'static str)> {
    DAMAGED
        .get()
        .map(|damage| (damage.version.as_str(), damage.problem.as_str()))
}

/// What a person with a damaged install runs. `update` replaces a damaged
/// generation of the release it installs (`publish_generation`); the
/// installer runs the same code.
const REPAIR_ADVICE: &str = "Run `alc update` to replace it with a verified copy, or run the alc \
                             installer again";

/// A path as a person types it: without the `\\?\` prefix a canonical
/// path carries on a drive letter.
pub(crate) fn shown(path: &Path) -> String {
    let text = path.display().to_string();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest.to_owned(),
        _ => text,
    }
}

/// The command line after the executable, as text.
fn arguments(args: impl IntoIterator<Item = std::ffi::OsString>) -> Vec<String> {
    args.into_iter()
        .skip(1)
        .map(|word| word.to_string_lossy().into_owned())
        .collect()
}

/// The first two words of a command line that are neither options nor an
/// option's value: the command, and a subcommand if there is one. Read from
/// the raw arguments, before clap: dispatch runs first. The global options
/// that take a value are skipped with their value; a misreading only changes
/// which way dispatch goes, never what the command itself does.
fn command_words(words: &[String]) -> Vec<&str> {
    const WITH_VALUE: [&str; 6] = [
        "-p",
        "--provider",
        "--name",
        "--permission",
        "--config-dir",
        "--runtime",
    ];
    let mut positional = Vec::new();
    let mut words_iter = words.iter();
    while let Some(word) = words_iter.next() {
        if word == "--" {
            break;
        }
        if word.starts_with('-') && word.len() > 1 {
            if WITH_VALUE.contains(&word.as_str()) {
                words_iter.next();
            }
            continue;
        }
        positional.push(word.as_str());
        if positional.len() == 2 {
            break;
        }
    }
    positional
}

fn running_exe() -> Result<PathBuf> {
    let path = env::current_exe().context("could not locate the running alc executable")?;
    fs::canonicalize(path).context("could not resolve the running alc executable")
}

fn executable_identity() -> Result<&'static ExecutableIdentity> {
    EXECUTABLE_IDENTITY
        .get_or_init(|| {
            running_exe()
                .map(|path| ExecutableIdentity {
                    path,
                    digest: OnceLock::new(),
                })
                .map_err(|error| format!("{error:#}"))
        })
        .as_ref()
        .map_err(|error| anyhow::anyhow!(error.clone()))
}

/// Fixes the identity before anything reads it; `digest` only when it has
/// already been verified.
fn set_identity(path: PathBuf, digest: Option<&str>) {
    let identity = ExecutableIdentity {
        path,
        digest: OnceLock::new(),
    };
    if let Some(digest) = digest {
        let _ = identity.digest.set(Ok(digest.to_owned()));
    }
    let _ = EXECUTABLE_IDENTITY.set(Ok(identity));
}

/// The executable that is "this alc" for anything recorded or started to
/// outlive this command: a generation's immutable path when installed.
pub(crate) fn self_exe() -> Result<PathBuf> {
    Ok(executable_identity()?.path.clone())
}

pub(crate) fn running_digest() -> Result<&'static str> {
    let identity = executable_identity()?;
    identity
        .digest
        .get_or_init(|| {
            let result = (|| -> Result<String> {
                if let Some(root) = generation_root(&identity.path) {
                    let digest = generation_digest(&identity.path)?;
                    read_generation_with(&root, digest, Check::Cached)?;
                    return Ok(digest.to_owned());
                }
                // A development build or a payload outside any install: its
                // own hash, once per process and never remembered on disk.
                verified::digest(None, &identity.path, Check::Cached)
            })();
            result.map_err(|error| format!("{error:#}"))
        })
        .as_ref()
        .map(String::as_str)
        .map_err(|error| anyhow::anyhow!(error.clone()))
}

fn generation_digest(executable: &Path) -> Result<&str> {
    executable
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .context("generation executable has no digest")
}

/// What `alc doctor`'s full check of the running executable found.
#[derive(Debug)]
pub enum Integrity {
    /// Not an installed generation (a development build): nothing to check.
    NotInstalled,
    /// The generation, and the front this command ran in-process from, hash
    /// to the digest they are installed under.
    Verified(PathBuf),
    /// A file that does not; `fix` says what to do about it.
    Failed { problem: String, fix: String },
}

/// For `alc doctor`: hash the running generation (and the in-process front)
/// in full, as every command once did, refreshing their stamp records - so a
/// mismatch found here also makes every later start refuse the file, as a
/// per-start hash would have. Reported, not raised: this is the routine full
/// check, and doctor shows it as a failing row with what to do.
pub fn verify_running() -> Integrity {
    if let Some(damaged) = DAMAGED.get() {
        return Integrity::Failed {
            problem: format!("{}: {}", shown(&damaged.generation), damaged.problem),
            fix: damaged_fix(&damaged.version),
        };
    }
    let identity = match executable_identity() {
        Ok(identity) => identity,
        Err(error) => {
            return Integrity::Failed {
                problem: format!("{error:#}"),
                fix: "reinstall alc with its installer".to_owned(),
            };
        }
    };
    let Some(root) = generation_root(&identity.path) else {
        return Integrity::NotInstalled;
    };
    let generation = &identity.path;
    let digest = match generation_digest(generation) {
        Ok(digest) => digest,
        Err(error) => {
            return Integrity::Failed {
                problem: format!("{error:#}"),
                fix: "reinstall alc with its installer".to_owned(),
            };
        }
    };
    if let Err(error) = read_generation_with(&root, digest, Check::Full) {
        // Damage `update` replaces. Anything else - the file could not be
        // read at all just now - is said as it is, with no repair promised.
        // This process is that generation's code, so its version is ours.
        let fix = if is_damage(&error) {
            damaged_fix(env!("CARGO_PKG_VERSION"))
        } else {
            format!(
                "alc could not read {} to check it; close whatever holds it open and run \
                 `alc doctor` again",
                generation.display()
            )
        };
        return Integrity::Failed {
            problem: format!("{}: {error:#}", generation.display()),
            fix,
        };
    }
    if let Some(front) = IN_PROCESS_FRONT.get() {
        match verified::digest(Some(&root), front, Check::Full) {
            Ok(actual) if actual == digest => {}
            Ok(_) => {
                return Integrity::Failed {
                    problem: format!(
                        "{}: stable front checksum mismatch; it is not a copy of {}",
                        front.display(),
                        generation.display()
                    ),
                    fix: "run any alc command: it starts the installed generation, which puts a \
                          fresh copy in its place"
                        .to_owned(),
                };
            }
            Err(error) => {
                return Integrity::Failed {
                    problem: format!("{}: {error:#}", front.display()),
                    fix: "run any alc command: it starts the installed generation, which puts a \
                          fresh copy in its place"
                        .to_owned(),
                };
            }
        }
    }
    Integrity::Verified(generation.clone())
}

/// What `alc doctor` tells the owner of a damaged generation of `version`.
fn damaged_fix(version: &str) -> String {
    format!(
        "the installed alc {version} was damaged or changed after it was installed, and alc \
         refuses to start from it. {REPAIR_ADVICE}: a damaged copy of the release being \
         installed is replaced, and nothing that verifies is changed"
    )
}

/// One thing `alc doctor` says about the install's front (`front.rs`).
#[derive(Debug)]
pub struct FrontNote {
    /// The front is not there at all: a failing row. Otherwise a warning -
    /// commands still work, through a second process.
    pub bad: bool,
    pub problem: String,
    pub fix: String,
}

/// For `alc doctor`: whether the front of the install this generation
/// belongs to is missing, not yet the active generation's copy, or failing
/// to be replaced. Windows only, where the front is kept such a copy.
pub fn front_notes() -> Vec<FrontNote> {
    #[cfg(windows)]
    {
        let Ok(identity) = executable_identity() else {
            return Vec::new();
        };
        let Some(root) = generation_root(&identity.path) else {
            return Vec::new();
        };
        match read_active_at_with(&root, &root.join("active.json"), Check::Cached) {
            Ok(Some(active)) => front::notes(&root, &active),
            _ => Vec::new(),
        }
    }
    #[cfg(not(windows))]
    Vec::new()
}

/// Debug builds only: dispatch notes what it did, one line per decision, in
/// the file `ALC_DISPATCH_TRACE` names, so tests can tell an in-process run
/// from a spawn. Release builds ignore the variable.
pub(crate) fn trace(event: &str) {
    #[cfg(debug_assertions)]
    if let Some(path) = env::var_os("ALC_DISPATCH_TRACE") {
        use std::io::Write as _;
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(file, "{} {event}", std::process::id());
        }
    }
    #[cfg(not(debug_assertions))]
    let _ = event;
}

/// Debug builds only: a test stops a front here, before it has looked at
/// anything, to change the install under it. `ALC_DISPATCH_PAUSE` names a
/// file this process creates; it then waits for `<file>.go`. Only the first
/// process to create the file waits, so a generation it starts goes on.
/// Release builds ignore the variable.
fn pause_for_test() {
    #[cfg(debug_assertions)]
    if let Some(path) = env::var_os("ALC_DISPATCH_PAUSE") {
        use std::io::Write as _;
        let Ok(mut file) = OpenOptions::new().write(true).create_new(true).open(&path) else {
            return;
        };
        let _ = write!(file, "{}", std::process::id());
        drop(file);
        let mut go = path;
        go.push(".go");
        let started = std::time::Instant::now();
        // The cap only bounds a test that crashed without letting it go.
        while !Path::new(&go).exists() && started.elapsed() < std::time::Duration::from_secs(600) {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

pub fn generation_scope() -> Result<RuntimeScope> {
    RuntimeScope::parse(&running_digest()?[..SHORT_ID_LEN])
}

/// Selectors may target foreign owners for management, but must not launch this
/// executable's protocol under another generation's namespace.
pub fn require_own_generation() -> Result<()> {
    if matches!(scope(), RuntimeScope::Generation(_)) {
        ensure!(
            scope() == &generation_scope()?,
            "cannot launch this executable in another generation's runtime; invoke that owner's pinned executable instead"
        );
    }
    Ok(())
}

/// Claim a runtime's short name with its full executable identity. Different
/// install roots can share a config directory, so per-install publication alone
/// cannot protect a truncated-name collision. Call only at mutation boundaries.
pub fn claim_namespace(config_dir: &Path) -> Result<()> {
    if scope() == &RuntimeScope::Legacy {
        return Ok(());
    }
    require_own_generation()?;
    claim_namespace_for(config_dir, running_digest()?)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NamespaceManifest {
    schema: u32,
    generation: GenerationRecord,
}

fn claim_namespace_for(config_dir: &Path, digest: &str) -> Result<()> {
    ensure!(valid_digest(digest), "invalid runtime namespace digest");
    let scope = RuntimeScope::parse(&digest[..SHORT_ID_LEN])?;
    let config_dir = canonical_path(config_dir)?;
    let run = config_dir.join("run");
    fs::create_dir_all(&run)?;
    require_directory(&run)?;
    let generations = run.join("g");
    fs::create_dir_all(&generations)?;
    require_directory(&generations)?;
    let namespace = run_dir_for(&config_dir, &scope);
    fs::create_dir_all(&namespace)?;
    require_directory(&namespace)?;
    let _lock = FileLock::acquire(&namespace.join("generation.lock"))?;
    let path = namespace.join("generation.json");
    let expected = GenerationRecord {
        digest: digest.to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        platform: platform_key()?,
    };
    if let Some(bytes) = read_optional(&path, METADATA_LIMIT)? {
        let manifest: NamespaceManifest =
            serde_json::from_slice(&bytes).context("invalid runtime namespace manifest")?;
        ensure!(
            manifest.schema == FORMAT_VERSION,
            "unsupported runtime namespace schema"
        );
        manifest.generation.validate()?;
        ensure!(
            manifest.generation == expected,
            "runtime namespace collision: {} already belongs to a different full executable digest; no host credentials or settings were changed",
            scope.identity()
        );
        return Ok(());
    }
    let manifest = NamespaceManifest {
        schema: FORMAT_VERSION,
        generation: expected,
    };
    crate::config::atomic_write(&path, &serde_json::to_vec_pretty(&manifest)?, true)?;
    sync_directory(&namespace)
}

pub fn planned_exe(config_dir: &Path) -> Result<PathBuf> {
    let identity = executable_identity()?;
    let digest = running_digest()?;
    if let Some(root) = generation_root(&identity.path) {
        let record = read_generation_with(&root, digest, Check::Cached)?;
        ensure!(record.digest == digest, "running generation digest changed");
        return Ok(identity.path.clone());
    }
    let root = canonical_path(&config_dir.join("runtime/.alc"))?;
    Ok(generation_exe(&root, digest))
}

/// Pin a standalone/development binary only at the actual spawn boundary, never
/// in target/debug and never during dry-run/path planning. Installed generations
/// already have an immutable, verified path and require no writes.
pub fn materialize_exe(config_dir: &Path) -> Result<PathBuf> {
    let identity = executable_identity()?;
    let digest = running_digest()?;
    if let Some(root) = generation_root(&identity.path) {
        read_generation_with(&root, digest, Check::Cached)?;
        return Ok(identity.path.clone());
    }
    let root = canonical_path(&config_dir.join("runtime/.alc"))?;
    fs::create_dir_all(&root)?;
    require_directory(&root)?;
    let _lock = FileLock::acquire(&root.join("publish.lock"))?;
    let record = GenerationRecord {
        digest: digest.to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        platform: platform_key()?,
    };
    Ok(publish_generation(&root, &identity.path, &record)?.exe)
}

/// Invoke before parsing flags, including --version. The front's compiled-in
/// version must not hide the selected future binary's version/CLI semantics.
///
/// The executable is verified through its stamp record (`verified.rs`), not
/// re-hashed on every command. On Windows a front that is a verified copy of
/// the active generation runs the command itself as that generation instead
/// of spawning it (`front.rs`); every other front spawns, as before.
pub fn early_dispatch() -> Result<Option<ExitCode>> {
    pause_for_test();
    let current = running_exe()?;
    if let Some(root) = generation_root(&current) {
        let digest = generation_digest(&current)?.to_owned();
        read_generation_with(&root, &digest, Check::Cached)?;
        set_identity(current, Some(&digest));
        trace("generation");
        #[cfg(windows)]
        front::heal(&root, &digest, front::waited_on(env::args_os()));
        return Ok(None);
    }
    let root = match current.parent() {
        Some(parent) => parent.join(".alc"),
        None => {
            set_identity(current, None);
            trace("direct");
            return Ok(None);
        }
    };
    let Some(active) = parse_active_at(&root, &root.join("active.json"))? else {
        set_identity(current, None);
        trace("direct");
        return Ok(None);
    };
    // Verifies the active generation's executable on the way. A damaged one
    // cannot be started; the two commands that deal with that - `update`,
    // which replaces it, and `doctor`, which says so - run here, as the
    // front, and every other command is refused with what to run.
    if let Err(error) = check_active(&root, &active, Check::Cached) {
        if !is_damage(&error) {
            return Err(error);
        }
        let damage = Damaged {
            generation: generation_exe(&root, &active.current.digest),
            version: active.current.version.clone(),
            problem: format!("{error:#}"),
        };
        let words = arguments(env::args_os());
        if matches!(command_words(&words).first(), Some(&("update" | "doctor"))) {
            let _ = DAMAGED.set(damage);
            set_identity(current, None);
            trace("damaged");
            return Ok(None);
        }
        bail!("{}", damage.refusal());
    }
    let digest = active.current.digest.as_str();
    let target = generation_exe(&root, digest);
    #[cfg(windows)]
    if front::runs_as(&root, &current, digest) {
        // What the spawn would have removed from the generation's
        // environment, removed from this one's: it is now the generation.
        for key in RUNTIME_ENV {
            // SAFETY: still single-threaded; nothing has started a thread
            // or read the environment concurrently this early in `main`.
            unsafe { env::remove_var(key) };
        }
        let _ = IN_PROCESS_FRONT.set(current);
        set_identity(target, Some(digest));
        trace("in-process");
        front::sweep(&root);
        return Ok(None);
    }
    trace("spawn");
    let mut command = Command::new(&target);
    command.args(env::args_os().skip(1));
    scrub_runtime_env(&mut command);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(command.exec()).with_context(|| format!("could not dispatch to {}", target.display()))
    }
    #[cfg(windows)]
    {
        let status = command
            .status()
            .with_context(|| format!("could not dispatch to {}", target.display()))?;
        Ok(Some(ExitCode::from(
            status.code().unwrap_or(1).clamp(0, 255) as u8,
        )))
    }
}

const RUNTIME_ENV: [&str; 6] = [
    "ALC_RUNTIME_ORIGIN",
    "ALC_RUNTIME_SELECTOR",
    "ALC_RUNTIME_SCOPE",
    "ALC_RUNTIME_GENERATION",
    "ALC_RUNTIME_ID",
    "ALC_RUNTIME_INSTALL",
];

/// Ignore/remove historical or caller-provided selectors during verification
/// and dispatch. Only an explicit CLI --runtime selects daemon ownership.
pub(crate) fn scrub_runtime_env(command: &mut Command) {
    for key in RUNTIME_ENV {
        command.env_remove(key);
    }
}

pub(crate) fn binary_name() -> &'static str {
    if cfg!(windows) { "alc.exe" } else { "alc" }
}

pub(crate) fn platform_key() -> Result<String> {
    let os = match env::consts::OS {
        "linux" => "linux",
        "macos" => "darwin",
        "windows" => "windows",
        os => bail!("immutable alc runtimes are not supported on '{os}'"),
    };
    let arch = match env::consts::ARCH {
        "aarch64" => "aarch64",
        "x86_64" => "x86_64",
        arch => bail!("immutable alc runtimes are not supported on '{arch}'"),
    };
    Ok(format!("{os}-{arch}"))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GenerationRecord {
    pub digest: String,
    pub version: String,
    pub platform: String,
}

impl GenerationRecord {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(valid_digest(&self.digest), "invalid generation digest");
        Version::parse(&self.version).context("invalid generation version")?;
        ensure!(
            self.platform == platform_key()?,
            "generation targets {}, not {}",
            self.platform,
            platform_key()?
        );
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GenerationManifest {
    schema: u32,
    record: GenerationRecord,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ActiveManifest {
    pub schema: u32,
    pub current: GenerationRecord,
    pub previous: Option<GenerationRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FrontManifest {
    pub schema: u32,
    pub dispatcher: u32,
    pub digest: String,
    pub version: String,
    pub platform: String,
}

pub(crate) fn valid_digest(value: &str) -> bool {
    value.len() == 64 && is_lower_hex(value)
}

fn is_lower_hex(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

/// Returns the .alc metadata root only for a syntactically pinned executable.
/// Its full manifest and digest are then checked by every consumer.
pub(crate) fn generation_root(executable: &Path) -> Option<PathBuf> {
    if executable.file_name()? != binary_name() {
        return None;
    }
    let generation = executable.parent()?;
    if !valid_digest(generation.file_name()?.to_str()?) {
        return None;
    }
    let generations = generation.parent()?;
    if generations.file_name()? != "generations" {
        return None;
    }
    let root = generations.parent()?;
    if root.file_name()? != ".alc" {
        return None;
    }
    Some(root.to_path_buf())
}

pub(crate) fn install_front() -> Result<PathBuf> {
    let executable = &executable_identity()?.path;
    if let Some(root) = generation_root(executable) {
        let front = root
            .parent()
            .context("generation has no install root")?
            .join(binary_name());
        ensure!(
            front.is_file(),
            "this pinned runtime has no installed front; run update using the original alc executable"
        );
        return Ok(front);
    }
    ensure!(
        executable
            .file_name()
            .is_some_and(|name| name == binary_name()),
        "update requires the alc install entrypoint, not a renamed executable"
    );
    Ok(executable.clone())
}

pub(crate) fn generation_exe(root: &Path, digest: &str) -> PathBuf {
    root.join("generations").join(digest).join(binary_name())
}

/// The active generation's executable hashed in full, any damage an error.
/// Update and rollback read it with [`read_installed`], which says what the
/// damage is instead.
#[cfg(test)]
pub(crate) fn read_active(root: &Path) -> Result<Option<ActiveManifest>> {
    read_active_at_with(root, &root.join("active.json"), Check::Full)
}

/// The Windows front (`front.rs`) and tests read the manifest this way;
/// dispatch and update read it in two steps (`parse_active_at`, then
/// `check_active` or `read_installed`).
#[cfg(any(windows, test))]
pub(crate) fn read_active_at_with(
    root: &Path,
    path: &Path,
    check: Check,
) -> Result<Option<ActiveManifest>> {
    let Some(active) = parse_active_at(root, path)? else {
        return Ok(None);
    };
    check_active(root, &active, check)?;
    Ok(Some(active))
}

/// The manifest at `path`, validated, without checking the generation it
/// selects. Its own damage (unreadable, unknown schema, a record that is not
/// one) is an error: what it selects is then unknown, and an unknown schema
/// may be a newer alc's.
fn parse_active_at(root: &Path, path: &Path) -> Result<Option<ActiveManifest>> {
    if !root.try_exists()? {
        return Ok(None);
    }
    // A linked `.alc` or `generations` is said as such, never taken for a
    // damaged generation whose repair would then fail on the same link.
    require_layout(root)?;
    let Some(bytes) = read_optional(path, METADATA_LIMIT)? else {
        return Ok(None);
    };
    let active: ActiveManifest =
        serde_json::from_slice(&bytes).context("invalid active runtime manifest")?;
    ensure!(
        active.schema == FORMAT_VERSION,
        "unsupported active runtime manifest schema {}",
        active.schema
    );
    active.current.validate()?;
    if let Some(previous) = &active.previous {
        previous.validate()?;
    }
    Ok(Some(active))
}

/// Whether the generation `active` selects verifies and is what it records.
fn check_active(root: &Path, active: &ActiveManifest, check: Check) -> Result<()> {
    let actual = read_generation_with(root, &active.current.digest, check)?;
    ensure!(
        actual == active.current,
        "active manifest does not match its generation"
    );
    Ok(())
}

/// The installed selection for `update`, under `publish.lock`.
#[derive(Debug)]
pub(crate) struct Installed {
    pub active: ActiveManifest,
    /// What is wrong with the generation `active.current` names, when its
    /// full check found it damaged ([`is_damage`]); `update` then replaces
    /// it rather than refusing.
    pub damage: Option<String>,
    /// With `damage`: the generation's own record when the generation
    /// verifies by itself (its executable against its digest, its own
    /// manifest) - the damaged part is then only the record `active.json`
    /// holds for it, and the copy is sound.
    pub sound: Option<GenerationRecord>,
}

impl Installed {
    /// The installed version as far as anything can be trusted: the
    /// generation's own manifest when it verifies by itself, otherwise what
    /// `active.json` records.
    pub(crate) fn version(&self) -> &str {
        self.sound
            .as_ref()
            .map_or(self.active.current.version.as_str(), |record| {
                record.version.as_str()
            })
    }
}

/// For update: `active.json` as [`read_active`] reads it, except that a
/// selected generation that is damaged is reported rather than refused. A
/// manifest that cannot be read, or a generation that cannot be read for a
/// reason that says nothing about its content, is still an error.
pub(crate) fn read_installed(root: &Path) -> Result<Option<Installed>> {
    read_installed_at(root, &root.join("active.json"))
}

/// The pending activation (`activation.json`) as [`read_installed`] reads
/// `active.json`: a generation it names that is damaged is reported, not
/// raised, so a marker left by an interrupted update cannot stop the update
/// that would repair it.
pub(crate) fn read_pending(root: &Path) -> Result<Option<Installed>> {
    read_installed_at(root, &root.join("activation.json"))
}

fn read_installed_at(root: &Path, path: &Path) -> Result<Option<Installed>> {
    let Some(active) = parse_active_at(root, path)? else {
        return Ok(None);
    };
    let damage = match check_active(root, &active, Check::Full) {
        Ok(()) => None,
        Err(error) if is_damage(&error) => Some(format!("{error:#}")),
        Err(error) => return Err(error),
    };
    // Only the record wrong, or the copy too: asked of the generation alone.
    let sound = match &damage {
        Some(_) => read_generation(root, &active.current.digest).ok(),
        None => None,
    };
    Ok(Some(Installed {
        active,
        damage,
        sound,
    }))
}

/// For update and rollback, under `publish.lock`: the front is hashed in
/// full against its record.
///
/// A front whose content is the active generation's (`active`) while
/// `front.json` names another digest is a relink that put the copy in place
/// and could not record it (`front.rs`): the record is repaired here rather
/// than the update refused. Any other mismatch is refused.
pub(crate) fn read_front(
    root: &Path,
    front: &Path,
    active: Option<&ActiveManifest>,
) -> Result<Option<FrontManifest>> {
    let Some(record) = read_front_record(root)? else {
        return Ok(None);
    };
    let actual = verified::digest(Some(root), front, Check::Full)?;
    if actual == record.digest {
        return Ok(Some(record));
    }
    let Some(active) = active.filter(|active| active.current.digest == actual) else {
        bail!("stable front checksum mismatch");
    };
    let repaired = FrontManifest {
        schema: FORMAT_VERSION,
        dispatcher: 1,
        digest: actual,
        version: active.current.version.clone(),
        platform: platform_key()?,
    };
    write_front(root, &repaired)?;
    #[cfg(windows)]
    front::clear_failure(root);
    Ok(Some(repaired))
}

/// `front.json`, validated, without checking the front file against it.
pub(crate) fn read_front_record(root: &Path) -> Result<Option<FrontManifest>> {
    let Some(bytes) = read_optional(&root.join("front.json"), METADATA_LIMIT)? else {
        return Ok(None);
    };
    let record: FrontManifest =
        serde_json::from_slice(&bytes).context("invalid stable front manifest")?;
    ensure!(
        record.schema == FORMAT_VERSION && record.dispatcher == 1,
        "unsupported stable front manifest"
    );
    ensure!(valid_digest(&record.digest), "invalid stable front digest");
    Version::parse(&record.version).context("invalid stable front version")?;
    ensure!(
        record.platform == platform_key()?,
        "stable front has the wrong platform"
    );
    Ok(Some(record))
}

/// For publish, update and rollback: the executable is hashed in full.
pub(crate) fn read_generation(root: &Path, digest: &str) -> Result<GenerationRecord> {
    read_generation_with(root, digest, Check::Full)
}

pub(crate) fn read_generation_with(
    root: &Path,
    digest: &str,
    check: Check,
) -> Result<GenerationRecord> {
    ensure!(valid_digest(digest), "invalid generation digest");
    require_directory(root)?;
    require_directory(&root.join("generations"))?;
    let directory = root.join("generations").join(digest);
    require_directory(&directory)?;
    let bytes = read_bounded(&directory.join("manifest.json"), METADATA_LIMIT)?;
    let manifest: GenerationManifest =
        serde_json::from_slice(&bytes).context("invalid generation manifest")?;
    ensure!(
        manifest.schema == FORMAT_VERSION,
        "unsupported generation manifest schema {}",
        manifest.schema
    );
    manifest.record.validate()?;
    ensure!(
        manifest.record.digest == digest,
        "generation directory does not match its manifest digest"
    );
    ensure!(
        verified::digest(Some(root), &directory.join(binary_name()), check)? == digest,
        "generation executable checksum mismatch"
    );
    Ok(manifest.record)
}

/// Where a publication staged its copy (`.publish-*`) and where a repair put
/// the damaged generation it replaced (`.replaced-*`), inside `generations`.
/// Neither is a digest, so nothing that lists generations takes them for one.
const STAGE_PREFIX: &str = ".publish-";
const REPLACED_PREFIX: &str = ".replaced-";

/// What [`publish_generation`] did.
#[derive(Debug)]
pub(crate) struct Published {
    /// The generation's executable.
    pub exe: PathBuf,
    /// When a generation of this digest was already there and failed its
    /// check: what was wrong with it. It has been replaced.
    pub replaced: Option<String>,
}

/// Caller holds this root's publish.lock.
///
/// A generation that is already there and verifies - its executable hashes
/// to its digest, its manifest records exactly `record` - is never changed.
/// One that does not (a damaged, truncated or missing executable, a missing,
/// unreadable or disagreeing manifest) is replaced by a complete, verified
/// copy of `source`: staged beside it in full, then the damaged directory is
/// renamed aside and the copy renamed into its place. A crash leaves the old
/// directory (and a stray stage), no directory (between the two renames:
/// the generation is absent rather than damaged), or the complete new one;
/// every one of them is what the next publication starts from, and none of
/// them is a generation that verifies with anything wrong in it. A file that
/// cannot be read for another reason (access denied, held by a scanner) is
/// not taken for damage: that is an error, and nothing is changed.
pub(crate) fn publish_generation(
    root: &Path,
    source: &Path,
    record: &GenerationRecord,
) -> Result<Published> {
    record.validate()?;
    let generations = root.join("generations");
    fs::create_dir_all(&generations)?;
    require_directory(&generations)?;
    // Under the lock nobody else is publishing: whatever stages and replaced
    // generations are here were left by a crash, or by a process that still
    // ran from a replaced one when it was set aside.
    sweep_generations(root);
    let destination = generation_exe(root, &record.digest);
    let directory = generations.join(&record.digest);
    let damage = match fs::symlink_metadata(&directory) {
        Ok(_) => match inspect_generation(root, record)? {
            None => {
                return Ok(Published {
                    exe: destination,
                    replaced: None,
                });
            }
            Some(problem) => Some(problem),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(error)
                .with_context(|| format!("could not inspect {}", directory.display()));
        }
    };
    // A namespace collision is extremely unlikely but must not silently share
    // sockets/credentials with another full-digest executable.
    for entry in fs::read_dir(&generations)? {
        let entry = entry?;
        if let Some(name) = entry.file_name().to_str()
            && valid_digest(name)
            && name[..SHORT_ID_LEN] == record.digest[..SHORT_ID_LEN]
            && name != record.digest
        {
            bail!(
                "generation namespace collision; full digests differ for {}",
                &record.digest[..SHORT_ID_LEN]
            );
        }
    }
    let stage = tempfile::Builder::new()
        .prefix(STAGE_PREFIX)
        .tempdir_in(&generations)
        .context("could not stage an immutable executable generation")?;
    let staged_exe = stage.path().join(binary_name());
    copy_new(source, &staged_exe)?;
    crash_for_test("copied");
    ensure!(
        file_digest(&staged_exe)? == record.digest,
        "payload changed while publishing its generation"
    );
    make_executable(&staged_exe)?;
    let manifest = GenerationManifest {
        schema: FORMAT_VERSION,
        record: record.clone(),
    };
    crate::config::atomic_write(
        &stage.path().join("manifest.json"),
        &serde_json::to_vec_pretty(&manifest)?,
        true,
    )?;
    sync_directory(stage.path())?;
    crash_for_test("staged");
    // The damaged generation goes into a directory of its own, removed once
    // the copy is in place. A process still running its executable keeps
    // running (Windows allows renaming a directory that holds a running
    // image, not deleting the image); the removal then fails on that file and
    // a later publication sweeps what is left.
    let aside = match &damage {
        Some(_) => {
            let aside = tempfile::Builder::new()
                .prefix(REPLACED_PREFIX)
                .tempdir_in(&generations)
                .context("could not prepare to replace the damaged generation")?;
            rename_generation(&directory, &aside.path().join(&record.digest)).with_context(|| {
                format!(
                    "could not move the damaged generation {} aside; nothing was changed. Close \
                     whatever has a file in it open and try again",
                    shown(&directory)
                )
            })?;
            crash_for_test("aside");
            Some(aside)
        }
        None => None,
    };
    if let Err(error) = rename_generation(stage.path(), &directory) {
        if let Some(aside) = &aside {
            // Put the damaged one back rather than leave none.
            let _ = rename_generation(&aside.path().join(&record.digest), &directory);
        }
        return Err(error).context("could not publish immutable generation");
    }
    sync_directory(&generations)?;
    crash_for_test("placed");
    drop(aside);
    Ok(Published {
        exe: destination,
        replaced: damage,
    })
}

/// `None` when the generation `record.digest` on disk verifies in full and
/// its manifest records exactly `record`; otherwise what is wrong with it,
/// in words. An error only when it could not be read for a reason that says
/// nothing about its content (see [`is_damage`]).
pub(crate) fn inspect_generation(root: &Path, record: &GenerationRecord) -> Result<Option<String>> {
    match read_generation(root, &record.digest) {
        Ok(found) if found == *record => Ok(None),
        Ok(found) => Ok(Some(format!(
            "its manifest says alc {}, but its executable is alc {}",
            found.version, record.version
        ))),
        Err(error) if is_damage(&error) => Ok(Some(format!("{error:#}"))),
        Err(error) => Err(error),
    }
}

/// Whether a failed check of a generation says its content is wrong -
/// missing, not a regular file, a checksum or manifest that does not match,
/// bytes that are not a manifest - rather than that it could not be read
/// just now: any I/O error but "not found" (access denied, a sharing
/// violation, a read error) leaves the generation alone.
pub(crate) fn is_damage(error: &anyhow::Error) -> bool {
    !error.chain().any(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .is_some_and(|error| error.kind() != io::ErrorKind::NotFound)
    })
}

/// Removes stray stages and replaced generations from `root`'s
/// `generations`. Caller holds `publish.lock`. Best effort: one whose
/// executable some process still runs stays until a later call.
pub(crate) fn sweep_generations(root: &Path) {
    // Never through a link: that would list, and empty, a folder elsewhere.
    if require_layout(root).is_err() {
        return;
    }
    let Ok(entries) = fs::read_dir(root.join("generations")) else {
        return;
    };
    for entry in entries.flatten() {
        let stray = entry.file_name().to_str().is_some_and(|name| {
            name.starts_with(STAGE_PREFIX) || name.starts_with(REPLACED_PREFIX)
        });
        if !stray {
            continue;
        }
        let path = entry.path();
        match fs::symlink_metadata(&path) {
            // A link (a symlink, or a junction on Windows) goes, never what
            // it points to: removed as a file, or as an empty directory.
            Ok(metadata) if is_link(&metadata) => {
                if fs::remove_file(&path).is_err() {
                    let _ = fs::remove_dir(&path);
                }
            }
            Ok(metadata) if metadata.is_dir() => {
                let _ = fs::remove_dir_all(&path);
            }
            Ok(_) => {
                let _ = fs::remove_file(&path);
            }
            Err(_) => {}
        }
    }
}

/// `.alc` and, when it is there, its `generations` are real folders: alc
/// never follows a link out of its install, to list, remove or replace what
/// is there. An error that says so - it is not damage `update` repairs.
pub(crate) fn require_layout(root: &Path) -> Result<()> {
    for path in [root.to_path_buf(), root.join("generations")] {
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() && !is_link(&metadata) => {}
            Ok(_) => bail!(
                "{} is not an ordinary folder (a link, a junction or a cloud placeholder), and \
                 alc does not go through one inside its install; put an ordinary folder in its \
                 place (move what it holds there) and try again",
                shown(&path)
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound && path != root => {}
            Err(error) => {
                return Err(error).with_context(|| format!("could not inspect {}", shown(&path)));
            }
        }
    }
    Ok(())
}

/// What is wrong with the generation `digest` judged by itself (its
/// executable against its digest, its own manifest), or `None` when it
/// verifies. Missing counts as damage; an error that says nothing about its
/// content (it could not be read just now) is an error.
pub(crate) fn generation_damage(root: &Path, digest: &str) -> Result<Option<String>> {
    match read_generation(root, digest) {
        Ok(_) => Ok(None),
        Err(error) if is_damage(&error) => Ok(Some(format!("{error:#}"))),
        Err(error) => Err(error),
    }
}

/// Renames a generation's directory. Windows refuses while anything has a
/// file in it open, and a virus scan opens a new or changed executable for a
/// moment, so there this waits up to a second for it to let go.
fn rename_generation(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    for wait in [10, 30, 60, 100, 200, 300, 300] {
        match fs::rename(from, to) {
            Err(error) if crate::config::refused_while_open(&error) => {
                std::thread::sleep(std::time::Duration::from_millis(wait));
            }
            done => return done,
        }
    }
    fs::rename(from, to)
}

/// Moves the generation `digest` under the swept prefix, if it is there and
/// fails its full check now *by itself* - its executable against its digest
/// and its own manifest, not against any record `active.json` holds for it;
/// `true` when it was moved. One that verifies is left alone, whatever was
/// recorded about it. A rename, not a deletion: a process may still run its
/// executable, and the sweep removes it once nothing does. An error that is
/// not damage (it could not be read just now) leaves it too. Caller holds
/// `publish.lock` and has made sure it is neither active nor the rollback
/// generation.
pub(crate) fn set_aside_damaged(root: &Path, digest: &str) -> Result<bool> {
    require_layout(root)?;
    let generations = root.join("generations");
    let directory = generations.join(digest);
    match fs::symlink_metadata(&directory) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    }
    match read_generation(root, digest) {
        Ok(_) => return Ok(false),
        Err(error) if is_damage(&error) => {}
        Err(error) => return Err(error),
    }
    let aside = tempfile::Builder::new()
        .prefix(REPLACED_PREFIX)
        .tempdir_in(&generations)?;
    rename_generation(&directory, &aside.path().join(digest))
        .with_context(|| format!("could not move {} aside", shown(&directory)))?;
    sync_directory(&generations)?;
    // Removed now unless a process runs its executable; the sweep then
    // removes it later.
    drop(aside);
    Ok(true)
}

/// Debug builds only: `ALC_PUBLISH_CRASH` names a step of a publication
/// (`copied`, `staged`, `aside`, `placed`) or of an update (`marked`: the
/// pending activation written, `active.json` not yet) at which this process
/// ends at once, as a crash or a kill there would leave
/// it: nothing is cleaned up and no lock is released but by the system.
/// Release builds ignore the variable.
pub(crate) fn crash_for_test(step: &str) {
    #[cfg(debug_assertions)]
    if env::var("ALC_PUBLISH_CRASH").is_ok_and(|steps| steps.split(',').any(|s| s == step)) {
        std::process::exit(86);
    }
    #[cfg(not(debug_assertions))]
    let _ = step;
}

pub(crate) fn write_active(root: &Path, active: &ActiveManifest) -> Result<()> {
    active.current.validate()?;
    ensure!(
        read_generation(root, &active.current.digest)? == active.current,
        "cannot activate an unverified generation"
    );
    // The secret=true variant also uses an unguessable create_new temp path,
    // avoiding a predictable temporary-file symlink for this public metadata.
    crate::config::atomic_write(
        &root.join("active.json"),
        &serde_json::to_vec_pretty(active)?,
        true,
    )?;
    sync_directory(root)
}

pub(crate) fn write_activation_marker(root: &Path, active: &ActiveManifest) -> Result<()> {
    active.current.validate()?;
    crate::config::atomic_write(
        &root.join("activation.json"),
        &serde_json::to_vec_pretty(active)?,
        true,
    )?;
    sync_directory(root)
}

pub(crate) fn write_front(root: &Path, front: &FrontManifest) -> Result<()> {
    crate::config::atomic_write(
        &root.join("front.json"),
        &serde_json::to_vec_pretty(front)?,
        true,
    )?;
    sync_directory(root)
}

pub(crate) fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut input = open_regular(path)?;
    ensure!(
        input.metadata()?.len() <= limit,
        "{} exceeds its {limit}-byte limit",
        path.display()
    );
    let mut bytes = Vec::new();
    Read::by_ref(&mut input)
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "{} exceeds its {limit}-byte limit",
        path.display()
    );
    Ok(bytes)
}

pub(crate) fn read_optional(path: &Path, limit: u64) -> Result<Option<Vec<u8>>> {
    match read_bounded(path, limit) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

pub(crate) fn file_digest(path: &Path) -> Result<String> {
    let mut file = open_regular(path)?;
    ensure!(
        file.metadata()?.len() <= BINARY_LIMIT,
        "executable {} is too large",
        path.display()
    );
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    let mut total = 0_u64;
    loop {
        let size = file.read(&mut buffer)?;
        if size == 0 {
            break;
        }
        total += size as u64;
        ensure!(
            total <= BINARY_LIMIT,
            "executable {} is too large",
            path.display()
        );
        digest.update(&buffer[..size]);
    }
    Ok(hex_digest(&digest.finalize()))
}

pub(crate) fn bytes_digest(bytes: &[u8]) -> String {
    hex_digest(&Sha256::digest(bytes))
}

pub(crate) fn hex_digest(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut text, "{byte:02x}").expect("writing a String cannot fail");
    }
    text
}

pub(crate) fn open_regular(path: &Path) -> Result<File> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("could not inspect {}", path.display()))?;
    ensure!(
        metadata.is_file() && !is_link(&metadata),
        "{} is not a regular file",
        path.display()
    );
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options
        .open(path)
        .with_context(|| format!("could not open {}", path.display()))?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && !is_link(&metadata),
        "{} is not a regular file",
        path.display()
    );
    Ok(file)
}

pub(crate) fn require_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("could not inspect {}", path.display()))?;
    ensure!(
        metadata.is_dir() && !is_link(&metadata),
        "{} is not a regular directory",
        path.display()
    );
    Ok(())
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

pub(crate) fn copy_new(source: &Path, destination: &Path) -> Result<()> {
    let mut input = open_regular(source)?;
    ensure!(
        input.metadata()?.len() <= BINARY_LIMIT,
        "payload exceeds its size limit"
    );
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .with_context(|| format!("could not create {}", destination.display()))?;
    let size = io::copy(
        &mut Read::by_ref(&mut input).take(BINARY_LIMIT + 1),
        &mut output,
    )?;
    ensure!(size <= BINARY_LIMIT, "payload exceeds its size limit");
    output.sync_all()?;
    Ok(())
}

pub(crate) fn make_executable(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub(crate) fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)?
        .sync_all()
        .with_context(|| format!("could not flush directory {}", path.display()))?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_reject_path_and_selector_injection() {
        for value in [
            "",
            ".",
            "../legacy",
            "abc",
            "123456789ABC",
            "123456789abc/",
            "generation",
        ] {
            assert!(RuntimeScope::parse(value).is_err(), "{value}");
        }
        assert_eq!(RuntimeScope::parse("legacy").unwrap(), RuntimeScope::Legacy);
        assert_eq!(
            RuntimeScope::parse("123456789abc").unwrap().identity(),
            "123456789abc"
        );
    }

    #[test]
    fn owner_paths_do_not_change_shared_config_roots() {
        let config = Path::new("/tmp/config");
        let generation = RuntimeScope::parse("123456789abc").unwrap();
        assert_eq!(
            run_dir_for(config, &RuntimeScope::Legacy),
            config.join("run")
        );
        assert_eq!(
            run_dir_for(config, &generation),
            config.join("run/g/123456789abc")
        );
    }

    #[test]
    fn planning_and_discovery_do_not_write() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("missing");
        let planned = planned_exe(&config).unwrap();
        assert!(planned.ends_with(binary_name()));
        assert!(!config.exists());
        assert_eq!(
            discover_scopes(&config).unwrap(),
            vec![RuntimeScope::Legacy]
        );
        assert!(!config.exists());
    }

    #[test]
    fn manifests_are_bounded_and_unknown_fields_are_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(".alc");
        fs::create_dir(&root).unwrap();
        fs::write(
            root.join("active.json"),
            vec![b' '; METADATA_LIMIT as usize + 1],
        )
        .unwrap();
        assert!(
            read_active(&root)
                .unwrap_err()
                .to_string()
                .contains("limit")
        );
        fs::write(
            root.join("active.json"),
            br#"{"schema":99,"current":{},"previous":null,"unknown":true}"#,
        )
        .unwrap();
        assert!(read_active(&root).is_err());
    }

    #[test]
    fn same_version_different_builds_get_different_namespaces() {
        let first = bytes_digest(b"alc 2.0.1 build one");
        let second = bytes_digest(b"alc 2.0.1 build two");
        assert_ne!(&first[..SHORT_ID_LEN], &second[..SHORT_ID_LEN]);
    }

    #[test]
    fn config_namespace_claim_checks_full_digest_across_install_roots() {
        let temp = tempfile::tempdir().unwrap();
        let first = format!("123456789abc{}", "0".repeat(52));
        let collision = format!("123456789abc{}", "f".repeat(52));
        claim_namespace_for(temp.path(), &first).unwrap();
        let namespace = temp.path().join("run/g/123456789abc");
        let path = namespace.join("generation.json");
        let before = fs::read(&path).unwrap();
        claim_namespace_for(temp.path(), &first).unwrap();
        assert_eq!(fs::read(&path).unwrap(), before);
        let error = claim_namespace_for(temp.path(), &collision).unwrap_err();
        assert!(error.to_string().contains("namespace collision"));
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(!namespace.join("bridge.token").exists());
        assert!(!namespace.join("ctl.token").exists());
    }

    #[test]
    fn concurrent_namespace_claims_cannot_replace_the_first_identity() {
        let temp = tempfile::tempdir().unwrap();
        let first = format!("abcdef123456{}", "0".repeat(52));
        let second = format!("abcdef123456{}", "f".repeat(52));
        let handles = [first, second]
            .into_iter()
            .map(|digest| {
                let config = temp.path().to_owned();
                std::thread::spawn(move || claim_namespace_for(&config, &digest).is_ok())
            })
            .collect::<Vec<_>>();
        let results = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(results.iter().filter(|success| **success).count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn namespace_claim_does_not_follow_a_generation_symlink() {
        let temp = tempfile::tempdir().unwrap();
        let victim = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("run/g")).unwrap();
        std::os::unix::fs::symlink(victim.path(), temp.path().join("run/g/123456789abc")).unwrap();
        let digest = format!("123456789abc{}", "0".repeat(52));
        assert!(claim_namespace_for(temp.path(), &digest).is_err());
        assert_eq!(fs::read_dir(victim.path()).unwrap().count(), 0);
    }

    /// A source executable, an empty `.alc` root, and the record of the
    /// source's generation.
    fn generation_setup(content: &[u8]) -> (tempfile::TempDir, PathBuf, PathBuf, GenerationRecord) {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        fs::write(&source, content).unwrap();
        let root = temp.path().join(".alc");
        fs::create_dir(&root).unwrap();
        let record = GenerationRecord {
            digest: file_digest(&source).unwrap(),
            version: "2.0.1".into(),
            platform: platform_key().unwrap(),
        };
        (temp, source, root, record)
    }

    /// Every file under `directory` with its bytes and its times, to show
    /// that nothing in it was written, replaced or touched.
    fn snapshot(directory: &Path) -> Vec<(PathBuf, Vec<u8>, std::time::SystemTime, u64)> {
        let mut files = Vec::new();
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            let metadata = fs::metadata(&path).unwrap();
            let stamp = verified::stamp_of_open(&File::open(&path).unwrap()).unwrap();
            // The change time moves on any write, rename or attribute change.
            files.push((
                path.clone(),
                fs::read(&path).unwrap(),
                metadata.modified().unwrap(),
                stamp.changed,
            ));
        }
        files.sort();
        files
    }

    fn strays(root: &Path) -> Vec<String> {
        fs::read_dir(root.join("generations"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with('.'))
            .collect()
    }

    #[test]
    fn publish_reuses_only_fully_verified_content() {
        let (_temp, source, root, record) = generation_setup(b"a test executable");
        let _lock = FileLock::acquire(&root.join("publish.lock")).unwrap();
        let published = publish_generation(&root, &source, &record).unwrap();
        assert!(published.replaced.is_none());
        assert_eq!(read_generation(&root, &record.digest).unwrap(), record);
        let again = publish_generation(&root, &source, &record).unwrap();
        assert_eq!((again.exe, again.replaced), (published.exe.clone(), None));
        // Damaged content is never reused: it is replaced by a verified copy.
        fs::write(&published.exe, b"corrupt").unwrap();
        let repaired = publish_generation(&root, &source, &record).unwrap();
        assert!(
            repaired
                .replaced
                .as_deref()
                .is_some_and(|problem| problem.contains("checksum mismatch")),
            "{:?}",
            repaired.replaced
        );
        assert_eq!(fs::read(&repaired.exe).unwrap(), b"a test executable");
        assert_eq!(read_generation(&root, &record.digest).unwrap(), record);
        assert!(strays(&root).is_empty(), "{:?}", strays(&root));
    }

    /// Each kind of damage a generation directory can have is replaced by a
    /// complete, verified copy, and says what was wrong.
    #[test]
    fn every_kind_of_damage_is_replaced_by_a_verified_copy() {
        type Damage = fn(&Path, &GenerationRecord);
        let kinds: [(&str, Damage, &str); 9] = [
            (
                "a changed executable",
                |directory, _| {
                    let exe = directory.join(binary_name());
                    let mut bytes = fs::read(&exe).unwrap();
                    bytes[0] ^= 0xff;
                    fs::write(exe, bytes).unwrap();
                },
                "checksum mismatch",
            ),
            (
                "a truncated executable",
                |directory, _| {
                    let exe = directory.join(binary_name());
                    let bytes = fs::read(&exe).unwrap();
                    fs::write(exe, &bytes[..bytes.len() / 2]).unwrap();
                },
                "checksum mismatch",
            ),
            (
                "a missing executable",
                |directory, _| fs::remove_file(directory.join(binary_name())).unwrap(),
                "could not inspect",
            ),
            (
                "a missing manifest",
                |directory, _| fs::remove_file(directory.join("manifest.json")).unwrap(),
                "could not inspect",
            ),
            (
                "an unreadable manifest",
                |directory, _| fs::write(directory.join("manifest.json"), b"\0\0not json").unwrap(),
                "invalid generation manifest",
            ),
            (
                "a manifest of another version",
                |directory, _| {
                    let path = directory.join("manifest.json");
                    let text = fs::read_to_string(&path).unwrap().replace("2.0.1", "1.9.0");
                    fs::write(path, text).unwrap();
                },
                "its manifest says alc 1.9.0, but its executable is alc 2.0.1",
            ),
            (
                "a manifest of another digest",
                |directory, record| {
                    let path = directory.join("manifest.json");
                    let other = "0".repeat(64);
                    let text = fs::read_to_string(&path)
                        .unwrap()
                        .replace(&record.digest, &other);
                    fs::write(path, text).unwrap();
                },
                "does not match its manifest digest",
            ),
            (
                "a file where the directory should be",
                |directory, _| {
                    fs::remove_dir_all(directory).unwrap();
                    fs::write(directory, b"not a directory").unwrap();
                },
                "not a regular directory",
            ),
            (
                "an empty directory (a generation half there)",
                |directory, _| {
                    fs::remove_dir_all(directory).unwrap();
                    fs::create_dir(directory).unwrap();
                },
                "could not inspect",
            ),
        ];
        for (kind, damage, said) in kinds {
            let (_temp, source, root, record) = generation_setup(b"a test executable");
            let _lock = FileLock::acquire(&root.join("publish.lock")).unwrap();
            publish_generation(&root, &source, &record).unwrap();
            let directory = root.join("generations").join(&record.digest);
            damage(&directory, &record);
            assert!(
                read_generation(&root, &record.digest).is_err() || kind.contains("version"),
                "{kind}"
            );
            let repaired = publish_generation(&root, &source, &record).unwrap();
            let problem = repaired
                .replaced
                .unwrap_or_else(|| panic!("{kind}: not replaced"));
            assert!(problem.contains(said), "{kind}: {problem}");
            assert_eq!(
                read_generation(&root, &record.digest).unwrap(),
                record,
                "{kind}"
            );
            assert_eq!(
                fs::read(&repaired.exe).unwrap(),
                b"a test executable",
                "{kind}"
            );
            assert!(strays(&root).is_empty(), "{kind}: {:?}", strays(&root));
        }
    }

    /// The check that decides on a repair never writes to a generation that
    /// verifies: bytes, write times and change times stay as they were.
    #[test]
    fn a_healthy_generation_is_left_byte_for_byte_alone() {
        let (_temp, source, root, record) = generation_setup(b"a test executable");
        let _lock = FileLock::acquire(&root.join("publish.lock")).unwrap();
        publish_generation(&root, &source, &record).unwrap();
        let directory = root.join("generations").join(&record.digest);
        let before = snapshot(&directory);
        std::thread::sleep(std::time::Duration::from_millis(50));
        for _ in 0..3 {
            assert!(
                publish_generation(&root, &source, &record)
                    .unwrap()
                    .replaced
                    .is_none()
            );
        }
        assert_eq!(snapshot(&directory), before);
        assert!(strays(&root).is_empty());
    }

    /// A stage or a replaced generation left by a crash is removed by the
    /// next publication, which holds the lock every publication holds.
    #[test]
    fn strays_left_by_a_crash_are_swept() {
        let (_temp, source, root, record) = generation_setup(b"a test executable");
        let generations = root.join("generations");
        fs::create_dir_all(generations.join(".publish-left").join("sub")).unwrap();
        fs::write(
            generations.join(".publish-left").join(binary_name()),
            b"half",
        )
        .unwrap();
        fs::create_dir_all(generations.join(".replaced-left").join(&record.digest)).unwrap();
        fs::write(generations.join(".publish-file"), b"x").unwrap();
        let _lock = FileLock::acquire(&root.join("publish.lock")).unwrap();
        publish_generation(&root, &source, &record).unwrap();
        assert!(strays(&root).is_empty(), "{:?}", strays(&root));
    }

    /// Two repairs at once: the lock lets one replace the damaged generation,
    /// and the other finds it verified and changes nothing.
    #[test]
    fn concurrent_repairs_replace_once() {
        let (_temp, source, root, record) = generation_setup(b"a test executable");
        {
            let _lock = FileLock::acquire(&root.join("publish.lock")).unwrap();
            let published = publish_generation(&root, &source, &record).unwrap();
            fs::write(&published.exe, b"corrupt").unwrap();
        }
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let handles = (0..2)
            .map(|_| {
                let (root, source, record) = (root.clone(), source.clone(), record.clone());
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    let _lock = FileLock::acquire(&root.join("publish.lock")).unwrap();
                    publish_generation(&root, &source, &record)
                        .unwrap()
                        .replaced
                        .is_some()
                })
            })
            .collect::<Vec<_>>();
        let replaced = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .filter(|replaced| *replaced)
            .count();
        assert_eq!(replaced, 1);
        assert_eq!(read_generation(&root, &record.digest).unwrap(), record);
        assert!(strays(&root).is_empty());
    }

    /// A file that cannot be read just now (a scanner holding it with no
    /// sharing) is not damage: the publication fails and changes nothing.
    /// A damaged executable that something holds open without delete
    /// sharing cannot be moved aside: the publication fails, says nothing
    /// was changed, and leaves the damaged generation and no stage.
    #[cfg(windows)]
    #[test]
    fn a_generation_held_without_sharing_is_not_replaced() {
        use std::os::windows::fs::OpenOptionsExt;
        let (_temp, source, root, record) = generation_setup(b"a test executable");
        let _lock = FileLock::acquire(&root.join("publish.lock")).unwrap();
        let published = publish_generation(&root, &source, &record).unwrap();
        let directory = root.join("generations").join(&record.digest);

        // Healthy, but unreadable now: an error, and nothing moved.
        let before = snapshot(&directory);
        let held = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(directory.join("manifest.json"))
            .unwrap();
        let error = publish_generation(&root, &source, &record).unwrap_err();
        assert!(!is_damage(&error), "{error:#}");
        drop(held);
        assert_eq!(snapshot(&directory), before);
        assert!(strays(&root).is_empty(), "{:?}", strays(&root));

        // Damaged, and held open for reading only (FILE_SHARE_READ).
        fs::write(&published.exe, b"corrupt").unwrap();
        let before = snapshot(&directory);
        let held = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&published.exe)
            .unwrap();
        let error = publish_generation(&root, &source, &record).unwrap_err();
        assert!(
            format!("{error:#}").contains("nothing was changed"),
            "{error:#}"
        );
        drop(held);
        assert_eq!(snapshot(&directory), before);
        assert!(strays(&root).is_empty(), "{:?}", strays(&root));
        // Once it is let go, the same call repairs it.
        let repaired = publish_generation(&root, &source, &record).unwrap();
        assert!(repaired.replaced.is_some());
        assert_eq!(fs::read(&repaired.exe).unwrap(), b"a test executable");
    }

    /// A scan that has a file open for a moment does not stop a damaged
    /// generation from being set aside.
    #[cfg(windows)]
    #[test]
    fn a_briefly_held_generation_is_set_aside_once_it_is_let_go() {
        use std::os::windows::fs::OpenOptionsExt;
        let (_temp, source, root, record) = generation_setup(b"a test executable");
        let _lock = FileLock::acquire(&root.join("publish.lock")).unwrap();
        let published = publish_generation(&root, &source, &record).unwrap();
        fs::write(&published.exe, b"corrupt").unwrap();
        let held = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&published.exe)
            .unwrap();
        let scan = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(150));
            drop(held);
        });
        assert!(set_aside_damaged(&root, &record.digest).unwrap());
        scan.join().unwrap();
        assert!(!root.join("generations").join(&record.digest).exists());
    }

    /// A link at `link` to the directory `target`: a junction on Windows,
    /// which needs no privilege, and a symlink on Unix.
    fn link_directory(target: &Path, link: &Path) {
        #[cfg(windows)]
        {
            let status = std::process::Command::new("cmd")
                .arg("/C")
                .arg("mklink")
                .arg("/J")
                .arg(link)
                .arg(target)
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "mklink /J failed");
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    /// A `generations` that is a link is refused before anything lists or
    /// removes through it, and said as a link - not as damage that `update`
    /// would then fail to repair. What it points to keeps every entry.
    #[test]
    fn a_linked_generations_is_refused_and_never_swept() {
        let (temp, source, root, record) = generation_setup(b"a test executable");
        let elsewhere = temp.path().join("elsewhere");
        fs::create_dir_all(elsewhere.join(".publish-keep")).unwrap();
        fs::write(elsewhere.join(".replaced-keep"), b"keep").unwrap();
        link_directory(&elsewhere, &root.join("generations"));
        fs::write(
            root.join("active.json"),
            serde_json::to_vec(&ActiveManifest {
                schema: FORMAT_VERSION,
                current: record.clone(),
                previous: None,
            })
            .unwrap(),
        )
        .unwrap();

        let error = require_layout(&root).unwrap_err();
        assert!(
            format!("{error:#}").contains("is not an ordinary folder"),
            "{error:#}"
        );
        sweep_generations(&root);
        let error = read_installed(&root).unwrap_err();
        assert!(
            format!("{error:#}").contains("is not an ordinary folder"),
            "{error:#}"
        );
        let _lock = FileLock::acquire(&root.join("publish.lock")).unwrap();
        assert!(publish_generation(&root, &source, &record).is_err());
        assert!(set_aside_damaged(&root, &record.digest).is_err());
        assert!(elsewhere.join(".publish-keep").is_dir());
        assert!(elsewhere.join(".replaced-keep").is_file());
    }

    /// A sweep entry that is itself a link goes as a link: what it points to
    /// is never entered or emptied.
    #[test]
    fn a_swept_link_goes_and_its_target_stays() {
        let (temp, _source, root, _record) = generation_setup(b"a test executable");
        let generations = root.join("generations");
        fs::create_dir(&generations).unwrap();
        let elsewhere = temp.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::write(elsewhere.join("precious"), b"keep").unwrap();
        link_directory(&elsewhere, &generations.join(".replaced-link"));
        link_directory(&elsewhere, &generations.join(".publish-link"));
        sweep_generations(&root);
        assert!(strays(&root).is_empty(), "{:?}", strays(&root));
        assert_eq!(fs::read(elsewhere.join("precious")).unwrap(), b"keep");
    }

    /// A generation replaced by another release is set aside only when it
    /// fails its check now; one that verifies, or is not there, is left.
    #[test]
    fn only_a_generation_that_fails_its_check_is_set_aside() {
        let (_temp, source, root, record) = generation_setup(b"a test executable");
        let _lock = FileLock::acquire(&root.join("publish.lock")).unwrap();
        let published = publish_generation(&root, &source, &record).unwrap();
        let directory = root.join("generations").join(&record.digest);
        let before = snapshot(&directory);
        assert!(!set_aside_damaged(&root, &record.digest).unwrap());
        assert_eq!(snapshot(&directory), before);
        fs::write(&published.exe, b"corrupt").unwrap();
        assert!(set_aside_damaged(&root, &record.digest).unwrap());
        assert!(!directory.exists());
        assert!(strays(&root).is_empty(), "{:?}", strays(&root));
        assert!(!set_aside_damaged(&root, &record.digest).unwrap());
    }

    /// A development or standalone binary pinned under the config's
    /// `runtime/.alc` follows the same rule as an install: a damaged pinned
    /// copy is replaced by the next spawn boundary, a healthy one reused.
    #[test]
    fn materialize_replaces_a_damaged_pinned_copy() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let pinned = materialize_exe(&config).unwrap();
        let digest = running_digest().unwrap();
        assert_eq!(file_digest(&pinned).unwrap(), digest);
        let directory = pinned.parent().unwrap().to_path_buf();
        let before = snapshot(&directory);
        assert_eq!(materialize_exe(&config).unwrap(), pinned);
        assert_eq!(snapshot(&directory), before, "a healthy copy is reused");
        fs::write(&pinned, b"damaged").unwrap();
        assert_eq!(materialize_exe(&config).unwrap(), pinned);
        assert_eq!(file_digest(&pinned).unwrap(), digest);
        let root = directory.parent().unwrap().parent().unwrap();
        assert!(strays(root).is_empty(), "{:?}", strays(root));
    }

    #[test]
    fn only_content_problems_count_as_damage() {
        let missing = anyhow::Error::new(io::Error::from(io::ErrorKind::NotFound)).context("x");
        assert!(is_damage(&missing));
        assert!(is_damage(&anyhow::anyhow!(
            "generation executable checksum mismatch"
        )));
        let denied =
            anyhow::Error::new(io::Error::from(io::ErrorKind::PermissionDenied)).context("x");
        assert!(!is_damage(&denied));
    }

    /// The command words dispatch reads, before clap: options and their
    /// values are skipped.
    #[test]
    fn command_words_skip_options_and_their_values() {
        let words = |line: &[&str]| {
            let line: Vec<String> = line.iter().map(|word| (*word).to_owned()).collect();
            command_words(&line)
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(words(&["update", "--force"]), ["update"]);
        assert_eq!(words(&["--config-dir", "update", "doctor"]), ["doctor"]);
        assert_eq!(
            words(&["--runtime", "x", "hub", "start", "y"]),
            ["hub", "start"]
        );
        assert_eq!(words(&["--", "update"]), Vec::<String>::new());
        assert_eq!(words(&["-p", "doctor"]), Vec::<String>::new());
    }
}
