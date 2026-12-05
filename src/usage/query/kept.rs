//! Kept statistics: the report's fold, remembered per group of history files
//! that can affect each other's records, so that a run reads and folds only
//! the groups whose files changed.
//!
//! # Why groups of files, not files and not the whole report
//!
//! A report is not a sum over files. Claude's merge keeps one copy of a
//! message that several transcripts carry; Codex reconciles the files of one
//! session and deduplicates responses across all of them; `reconcile` joins
//! records of every source that share a correlation ID; and the report counts
//! a session once however many files name it. A file's records can only be
//! affected by another file's through such an identifier, so files are put
//! together into one *component* when they share any (`native::identifier`:
//! the message, request, response and session IDs the readers and
//! `reconcile` key on, as 64-bit names; two different IDs that happen to
//! share a name only put two files together that need not be). The merge,
//! `reconcile`, the date and profile selection and the pricing of one
//! component's records are then exactly what a run over every file does to
//! those records, and what one component gives does not depend on any other.
//!
//! What a component gives is kept as its fold: per day, month and report row,
//! the tallies of its records split by agent and by the sources each record
//! was seen in, so that whether records may overlap - which depends on every
//! record selected - is decided only when all components are put together.
//! Sums are added exactly as a run adds them record by record (checked, or
//! absorbing an unknown), so the order components are added in does not
//! matter. Two things in a report are lists in the order records come rather
//! than sums: the price sources of a row and the warnings of a source. Each
//! entry is kept with the position of its first record in the order a full
//! run meets them (the file, the session, or the key the readers sort records
//! by); a position two components share would leave the order open, and then
//! the report is built in full instead.
//!
//! # When a kept result is used
//!
//! A kept result belongs to one set of options (sources, roots, range, zone,
//! grouping, filters), one configuration directory, one build of alc and
//! one curated price book (the key; see [`key`]). Every run lists the history
//! files as a full run does and compares each file's stamp - identity, size
//! and modification time, the parse cache's rule - with the one its component
//! was folded at; the ledger likewise. A component with a changed, new or
//! missing file is read again (through the parse cache, so an appended file
//! is read from where it was left) together with every component its
//! identifiers now reach, and folded again. Nothing changed: the kept total
//! is the report. LiteLLM's map, when some selected record needs it, is
//! checked by its file's stamp; a different book refolds everything.
//!
//! Anything this cannot vouch for builds the report in full: `--timezone
//! local` (the machine's zone can change between runs), a path that is not
//! valid Unicode, an order two components leave open, an overflow, or a kept
//! file that is missing, foreign or corrupt. A file whose read failed, or
//! that has no stamp, makes its component be read again on every run.
//!
//! # Where it is kept
//!
//! One file per key, `usage-stats-<key>.v1.bin` beside the parse cache,
//! written whole under the parse cache's kind of lock and renamed into place,
//! closed by a SHA-256 of its contents; at most [`MAX_SLOTS`] per build of
//! alc, the least recently used removed. The key names the build, so builds
//! never share a file, and a build removes another's only once it has gone
//! unused for [`OTHER_BUILD_UNUSED`] (`bound_slots`). Components sit in
//! blocks of [`BLOCK`] with their sum, so a run that changed a few components adds the untouched blocks'
//! sums, not every component's fold, and writes the untouched folds back as
//! the bytes it read. `--no-cache` deletes every kept file, when it starts
//! and again, under the parse caches' locks, once it has rewritten them; a
//! run saves only under those locks and only if neither the kept file it
//! read nor a parse cache it read was replaced since (`Basis`). So no kept
//! result from before a repair outlives it, and a run that finds nothing
//! changed reads nothing but the kept file.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};

use super::{
    Activity, Calendar, Folded, GroupKey, KnownTokens, Query, QueryTimezone, Reconciled,
    Statistics, Tally, TokenTotals, UsageGroup, UsageOptions, assemble, provider_label,
    reconcile_indexed, roots, timestamp,
};
use crate::config::{Agent, Config};
use crate::usage::ledger::{self, LedgerSummary};
use crate::usage::native::{self, ClaudeLines, CodexLines, Merged};
use crate::usage::native_cache::{self, Change, FileRead, SourceCache, Stamp, parallel_map};
use crate::usage::pricing::{CostComponent, CostComponents, Money, PriceBook, PriceSource};
use crate::usage::records::{
    Billing, Granularity, ReadResult, Source, SourceDiagnostics, UsageRecord,
};

const MAGIC: &[u8; 8] = b"ALCSTATS";
/// Bump whenever what is kept, or how it is encoded, changes.
const FORMAT_VERSION: u64 = 1;
/// Kept results for this many sets of options; the least recently used go.
const MAX_SLOTS: usize = 8;
/// A kept result larger than this is not written.
const MAX_BYTES: usize = 256 * 1024 * 1024;
const LOCK_TIMEOUT: Duration = Duration::from_secs(10);
const FILE_PREFIX: &str = "usage-stats-";
/// One identifier index entry: the identifier and the node, little-endian.
const INDEX_ENTRY: usize = 12;

/// The report from kept results where they provably give what a full build
/// gives, updating them; `None` where they cannot, and the report is built in
/// full.
pub(super) fn statistics(
    config_dir: &Path,
    config: &Config,
    options: &UsageOptions,
    query: &Query,
    now: DateTime<Utc>,
    network: bool,
) -> Option<Statistics> {
    // The machine's zone can change between runs without any file changing.
    if matches!(query.timezone, QueryTimezone::Local) || !config_dir.is_dir() {
        return None;
    }
    let base = PriceBook::load(config_dir, options.pricing_file.as_deref()).ok()?;
    let universe = Universe::new(config_dir, config, options, query);
    let key = key(&universe, options, query, base.snapshot_id())?;
    let discovery = universe.discover()?;
    let dir = native_cache::cache_dir(config_dir);
    let path = dir.join(file_name(&key));
    let bytes = fs::read(&path).ok();
    let slot = bytes.as_deref().and_then(|bytes| Slot::parse(bytes, &key));
    let kept_live = slot.as_ref().map(|slot| (slot.live, slot.live_at.clone()));
    let mut run = Run {
        config_dir,
        options,
        query,
        network,
        universe: &universe,
        discovery: &discovery,
        prices: Prices::default(),
    };
    let built = run.build(slot, base)?;
    let statistics = run.finish(&built, now)?;
    #[cfg(test)]
    tests::note(if built.unchanged {
        "unchanged"
    } else if built.rebuilt {
        "rebuilt"
    } else {
        "updated"
    });
    if built.unchanged {
        match (kept_live, bytes.as_deref()) {
            // LiteLLM's map was fetched by the run that kept this, which
            // could not name it: named now, so that later runs need not load
            // and check it again.
            (Some((live, at)), Some(bytes)) if built.live.is_some() && live != built.live => {
                relive(bytes, at, built.live, &path, config_dir, &universe);
            }
            _ => touch(&path),
        }
    } else {
        #[cfg(test)]
        tests::before_save();
        // What this run started from: the kept file it read (when it used
        // one) and the parse caches' repair counts it read them at.
        let basis = Basis {
            kept: kept_live.is_some().then_some(bytes.as_deref()).flatten(),
            seen: built.seen,
        };
        run.save(&built, &dir, &path, &key, &basis);
    }
    Some(statistics)
}

/// The kept file `bytes`, read from `path`, written back with LiteLLM's
/// stamp `live` in place of the one it held at `at`, if the file is still
/// the one read. Best effort, as every write of a kept result is.
fn relive(
    bytes: &[u8],
    at: std::ops::Range<usize>,
    live: Option<Option<Stamp>>,
    path: &Path,
    config_dir: &Path,
    universe: &Universe,
) {
    let Some(body) = bytes.get(..bytes.len().saturating_sub(32)) else {
        return;
    };
    let mut writer = Writer::default();
    writer.live(live);
    let mut out = Vec::with_capacity(bytes.len() + 16);
    out.extend_from_slice(&body[..at.start]);
    out.extend_from_slice(&writer.body);
    out.extend_from_slice(&body[at.end..]);
    let checksum = Sha256::digest(&out);
    out.extend_from_slice(&checksum);
    let Some(_repair) = RepairLocks::acquire(config_dir, universe.sources()) else {
        return;
    };
    let Ok(_lock) =
        crate::file_lock::FileLock::acquire_timeout(&native_cache::lock_path(path), LOCK_TIMEOUT)
    else {
        return;
    };
    // Another run may have written, or `--no-cache` removed, it meanwhile.
    if fs::read(path).ok().as_deref() != Some(bytes) {
        return;
    }
    let _ = crate::config::atomic_write_cache(path, &out);
}

/// Drops every kept result for `config_dir` (`--no-cache`).
pub(super) fn forget(config_dir: &Path) {
    if !config_dir.is_dir() {
        return;
    }
    for path in slot_files(&native_cache::cache_dir(config_dir)) {
        let _ = fs::remove_file(&path);
    }
}

/// Drops every kept result again once a `--no-cache` run has rewritten the
/// parse caches, under their locks: a kept run that read before the repair
/// and saved while it ran left a result worked out from what the repair
/// replaced, and one saving after this sees the repair and saves nothing
/// (`Run::save`). So no kept result from before a repair outlives it, and a
/// run that finds a kept result unchanged need not look at the repair
/// count at all.
pub(super) fn forget_repaired(config_dir: &Path) {
    forget_repaired_within(config_dir, LOCK_TIMEOUT);
}

/// [`forget_repaired`], waiting at most `patience` for the locks.
fn forget_repaired_within(config_dir: &Path, patience: Duration) {
    let dir = native_cache::cache_dir(config_dir);
    if !dir.is_dir() {
        return;
    }
    // Not got in time (a run holding them for longer than that): the kept
    // results go anyway. Removing one under a writer is harmless - it
    // writes by an atomic rename, and the next run folds more - so this is
    // never worse than keeping them. What is then still possible: a run
    // that held the locks past `patience`, found no repair yet, and renames
    // its result into place after this has removed the others.
    let _repair =
        RepairLocks::acquire_within(config_dir, &[Source::Claude, Source::Codex], patience);
    for path in slot_files(&dir) {
        let _ = fs::remove_file(&path);
    }
}

/// The parse caches' locks, taken in one order by everyone (Claude's, then
/// Codex's): while they are held no `--no-cache` run can finish its repair.
struct RepairLocks {
    _held: Vec<crate::file_lock::FileLock>,
}

impl RepairLocks {
    fn acquire(config_dir: &Path, sources: &[Source]) -> Option<Self> {
        Self::acquire_within(config_dir, sources, LOCK_TIMEOUT)
    }

    fn acquire_within(config_dir: &Path, sources: &[Source], patience: Duration) -> Option<Self> {
        let mut locks = Vec::with_capacity(2);
        for source in [Source::Claude, Source::Codex] {
            if sources.contains(&source) {
                let path = native_cache::lock_path(&native_cache::path_of(config_dir, source));
                if let Some(dir) = path.parent() {
                    let _ = fs::create_dir_all(dir);
                }
                locks.push(crate::file_lock::FileLock::acquire_timeout(&path, patience).ok()?);
            }
        }
        Some(Self { _held: locks })
    }
}

/// What a run's result was worked out from, checked before it is saved.
struct Basis<'b> {
    /// The kept file as read, when the run started from one.
    kept: Option<&'b [u8]>,
    /// Per native source (Claude, Codex), the repair count of the parse
    /// cache it read, when it read one.
    seen: [Option<u64>; 2],
}

impl Basis<'_> {
    /// False when a `--no-cache` repair has begun or ended since: the kept
    /// file read is gone or replaced, or a parse cache was rewritten.
    /// Asked under [`RepairLocks`].
    fn holds(&self, config_dir: &Path, path: &Path) -> bool {
        for (source, seen) in [Source::Claude, Source::Codex].into_iter().zip(self.seen) {
            if let Some(seen) = seen
                && native_cache::epoch(config_dir, source) > seen
            {
                return false;
            }
        }
        match self.kept {
            Some(kept) => fs::read(path).ok().as_deref() == Some(kept),
            None => true,
        }
    }
}

fn file_name(key: &[u8; 32]) -> String {
    let hex: String = key[..8].iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{FILE_PREFIX}{hex}.v{FORMAT_VERSION}.bin")
}

fn slot_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(FILE_PREFIX) && name.ends_with(".bin"))
        })
        .collect()
}

/// Marks a kept result as just used, for the least-recently-used bound.
fn touch(path: &Path) {
    if let Ok(file) = fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(std::time::SystemTime::now());
    }
}

// --- What is read ------------------------------------------------------------

/// The files a report over these options reads.
struct Universe {
    config_dir: PathBuf,
    alc: bool,
    claude: Option<Vec<PathBuf>>,
    codex: Option<Vec<PathBuf>>,
}

impl Universe {
    fn new(config_dir: &Path, config: &Config, options: &UsageOptions, query: &Query) -> Self {
        Self {
            config_dir: config_dir.to_owned(),
            alc: query.sources.contains(&Source::Alc),
            claude: query
                .sources
                .contains(&Source::Claude)
                .then(|| roots(config, &options.query, true)),
            codex: query
                .sources
                .contains(&Source::Codex)
                .then(|| roots(config, &options.query, false)),
        }
    }

    /// Every input as a full run finds it, and the warnings finding them
    /// raised. `None` if a path cannot be kept (not valid Unicode).
    fn discover(&self) -> Option<Discovery> {
        let scan = |roots: &Option<Vec<PathBuf>>, source| {
            roots.as_ref().map(|roots| {
                let mut diagnostics = SourceDiagnostics::new(source);
                let (files, scanned) = native::discover(roots, &mut diagnostics);
                (files, scanned, diagnostics.warnings)
            })
        };
        let (claude, codex) = std::thread::scope(|scope| {
            let codex = scope.spawn(|| scan(&self.codex, Source::Codex));
            let claude = scan(&self.claude, Source::Claude);
            (
                claude,
                codex
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            )
        });
        let mut discovery = Discovery::default();
        if self.alc {
            let path = self.config_dir.join(ledger::LEDGER_FILE);
            discovery.nodes.push(Node {
                source: Source::Alc,
                key: path.to_str()?.to_owned(),
                stamp: match fs::metadata(&path) {
                    // `ledger::read_all` reads nothing where `exists` is false.
                    Err(_) => NodeStamp::Absent,
                    Ok(meta) => Stamp::of(&meta).map_or(NodeStamp::Unknown, NodeStamp::Stamped),
                },
                path,
            });
        }
        for (source, found) in [(Source::Claude, claude), (Source::Codex, codex)] {
            let Some((files, scanned, warnings)) = found else {
                continue;
            };
            for (path, stamp) in files {
                discovery.nodes.push(Node {
                    source,
                    key: path.to_str()?.to_owned(),
                    stamp: stamp.map_or(NodeStamp::Unknown, NodeStamp::Stamped),
                    path,
                });
            }
            discovery.scanned.insert(source, scanned);
            discovery.warnings.insert(source, warnings);
        }
        Some(discovery)
    }

    /// The native sources a run reads, whose parse caches' locks guard a
    /// kept result's save.
    fn sources(&self) -> &'static [Source] {
        match (self.claude.is_some(), self.codex.is_some()) {
            (true, true) => &[Source::Claude, Source::Codex],
            (true, false) => &[Source::Claude],
            (false, true) => &[Source::Codex],
            (false, false) => &[],
        }
    }

    /// The selected sources, in the order a report lists them.
    fn selected(&self) -> Vec<Source> {
        let mut sources = Vec::new();
        if self.alc {
            sources.push(Source::Alc);
        }
        if self.claude.is_some() {
            sources.push(Source::Claude);
        }
        if self.codex.is_some() {
            sources.push(Source::Codex);
        }
        sources
    }
}

#[derive(Default)]
struct Discovery {
    /// In (source, path) order: the ledger, then Claude's files, then Codex's.
    nodes: Vec<Node>,
    scanned: BTreeMap<Source, Vec<PathBuf>>,
    /// What discovery itself warned about, per native source, in order.
    warnings: BTreeMap<Source, Vec<String>>,
}

struct Node {
    source: Source,
    path: PathBuf,
    /// The path as kept.
    key: String,
    stamp: NodeStamp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NodeStamp {
    /// The ledger is not there.
    Absent,
    Stamped(Stamp),
    /// There, but with nothing to tell a change by: never trusted.
    Unknown,
}

/// What every kept result for these options must have been built with: the
/// options that change a report, the files it may read, the curated price
/// book and any override (its snapshot ID hashes both), and the build of
/// alc and the version of the parse cache that extracted the records.
fn key(
    universe: &Universe,
    options: &UsageOptions,
    query: &Query,
    base_snapshot: &str,
) -> Option<[u8; 32]> {
    let mut hasher = Sha256::new();
    let mut put = |part: &[u8]| {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part);
    };
    put(MAGIC);
    put(&FORMAT_VERSION.to_le_bytes());
    put(native_cache::BUILD.as_bytes());
    put(&u64::from(native_cache::FORMAT_VERSION).to_le_bytes());
    put(universe.config_dir.to_str()?.as_bytes());
    put(&[u8::from(universe.alc)]);
    for roots in [&universe.claude, &universe.codex] {
        match roots {
            None => put(&[0]),
            Some(roots) => {
                put(&[1]);
                put(&(roots.len() as u64).to_le_bytes());
                for root in roots {
                    put(root.to_str()?.as_bytes());
                }
            }
        }
    }
    for bound in [query.since, query.until] {
        match bound {
            None => put(&[0]),
            Some(at) => {
                put(&[1]);
                put(&at.to_le_bytes());
            }
        }
    }
    put(query.timezone.name().as_bytes());
    let args = &options.query;
    for filter in [
        args.filter_profile.as_deref(),
        args.filter_model.as_deref(),
        args.filter_agent.map(Agent::as_str),
    ] {
        match filter {
            None => put(&[0]),
            Some(value) => {
                put(&[1]);
                put(value.as_bytes());
            }
        }
    }
    put(&[
        u8::from(options.daily),
        u8::from(options.monthly),
        options.window.map_or(0, |window| window as u8 + 1),
    ]);
    put(base_snapshot.as_bytes());
    Some(hasher.finalize().into())
}

// --- One run -----------------------------------------------------------------

struct Run<'a> {
    config_dir: &'a Path,
    options: &'a UsageOptions,
    query: &'a Query,
    network: bool,
    universe: &'a Universe,
    discovery: &'a Discovery,
    prices: Prices,
}

/// The run's result before it is turned into a report or saved. Folds that
/// did not change are still the kept file's bytes (`'s`).
struct Built<'s> {
    /// Nothing was read: the kept result is the report as it stands.
    unchanged: bool,
    /// Everything was read and folded again (only tests ask).
    #[cfg_attr(not(test), allow(dead_code))]
    rebuilt: bool,
    /// The price book's snapshot ID, and LiteLLM's map's stamp when the book
    /// includes it.
    book: String,
    live: Option<Option<Stamp>>,
    combined: Partial,
    ledger: Option<LedgerSummary>,
    /// Per current node, the component it is in.
    node_components: Vec<u32>,
    components: Vec<Component<'s>>,
    blocks: Vec<Block<'s>>,
    /// (identifier, node), sorted.
    index: Vec<(u64, u32)>,
    /// The string table kept folds were encoded with, and its length when
    /// it was last written afresh.
    strings: Vec<&'s str>,
    compacted: u64,
    /// The repair count of each parse cache (Claude, Codex) this run read.
    seen: [Option<u64>; 2],
}

struct Component<'s> {
    volatile: bool,
    has_gaps: bool,
    fold: Fold<'s>,
}

/// Components in groups of [`BLOCK`], each with its members' folds added
/// together, so that a run adds the unchanged blocks' totals rather than
/// every component's fold.
struct Block<'s> {
    members: Vec<u32>,
    fold: Fold<'s>,
}

/// Small in tests, so that their few components make many blocks.
const BLOCK: usize = if cfg!(test) { 3 } else { 64 };

/// A fold as kept (its encoding, in the kept file's string table), or as
/// worked out by this run.
enum Fold<'s> {
    Encoded(&'s [u8]),
    Decoded(Box<Partial>),
}

/// [`combine`] over folds, decoding the kept ones.
fn combine_folds(folds: &[&Fold<'_>], strings: &[&str], prices: &Prices) -> Option<Partial> {
    let mut decoded = Vec::new();
    for fold in folds {
        if let Fold::Encoded(bytes) = fold {
            decoded.push(decode_partial(bytes, strings)?);
        }
    }
    let mut decoded = decoded.iter();
    let mut parts = Vec::with_capacity(folds.len());
    for fold in folds {
        parts.push(match fold {
            Fold::Decoded(partial) => &**partial,
            Fold::Encoded(_) => decoded.next()?,
        });
    }
    combine(parts.into_iter(), prices)
}

/// `members` into blocks of [`BLOCK`], each with its members' folds added
/// together.
fn blocks_of(
    members: &[u32],
    components: &[Component<'_>],
    strings: &[&str],
    prices: &Prices,
) -> Option<Vec<(Vec<u32>, Partial)>> {
    let mut blocks = Vec::new();
    for chunk in members.chunks(BLOCK) {
        let mut folds = Vec::with_capacity(chunk.len());
        for member in chunk {
            folds.push(&components.get(*member as usize)?.fold);
        }
        blocks.push((chunk.to_vec(), combine_folds(&folds, strings, prices)?));
    }
    Some(blocks)
}

/// One file's read, kept until its component is merged.
enum Read {
    Claude(FileRead<ClaudeLines>),
    Codex(FileRead<CodexLines>),
    Ledger(ReadResult),
}

impl Run<'_> {
    fn build<'s>(&mut self, slot: Option<Slot<'s>>, base: PriceBook) -> Option<Built<'s>> {
        let Some(mut slot) = slot else {
            return self.rebuild(&base);
        };
        let nodes = &self.discovery.nodes;
        let mut current: HashMap<(u8, &str), usize> = HashMap::with_capacity(nodes.len());
        for (index, node) in nodes.iter().enumerate() {
            current.insert((bit(node.source), node.key.as_str()), index);
        }
        // A component is dirty when one of its files changed, went or is not
        // to be trusted; a node is kept when it and its component are not.
        let mut dirty: HashSet<u32> = HashSet::new();
        let mut kept_of: Vec<Option<usize>> = vec![None; nodes.len()];
        let mut now_of: Vec<Option<usize>> = vec![None; slot.nodes.len()];
        for (old, kept) in slot.nodes.iter().enumerate() {
            let component = slot.components.get(kept.component as usize)?;
            if component.volatile {
                dirty.insert(kept.component);
            }
            match current.get(&(bit(kept.source), kept.key)) {
                Some(&now) => {
                    kept_of[now] = Some(old);
                    now_of[old] = Some(now);
                    if nodes[now].stamp != kept.stamp || kept.stamp == NodeStamp::Unknown {
                        dirty.insert(kept.component);
                    }
                }
                None => {
                    dirty.insert(kept.component);
                }
            }
        }
        if dirty.is_empty() && kept_of.iter().all(Option::is_some) {
            // Nothing read differs from what the kept total was built from;
            // only the price book still can.
            let combined = decode_partial(slot.combined?, &slot.strings)?;
            let (book, live) = self.book_id(&base, combined.has_gaps, &slot)?;
            if book != slot.book {
                return self.rebuild(&base);
            }
            self.prices = std::mem::take(&mut slot.prices);
            return Some(Built {
                unchanged: true,
                rebuilt: false,
                book,
                live,
                combined,
                ledger: slot.ledger.take(),
                node_components: Vec::new(),
                components: Vec::new(),
                blocks: Vec::new(),
                index: Vec::new(),
                strings: Vec::new(),
                compacted: 0,
                seen: [None; 2],
            });
        }
        self.prices = std::mem::take(&mut slot.prices);
        let mut members: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
        for (now, old) in kept_of.iter().enumerate() {
            if let Some(old) = old {
                members
                    .entry(slot.nodes[*old].component)
                    .or_default()
                    .push(now);
            }
        }
        // Read the dirty components, and every component a file read reaches
        // through an identifier, until nothing new is reached.
        let mut wanted: BTreeSet<usize> = (0..nodes.len())
            .filter(|now| {
                kept_of[*now].is_none_or(|old| dirty.contains(&slot.nodes[old].component))
            })
            .collect();
        let mut reader = Reader::new(self.config_dir, self.discovery);
        loop {
            let pending: Vec<usize> = wanted
                .iter()
                .copied()
                .filter(|index| !reader.reads.contains_key(index))
                .collect();
            if pending.is_empty() {
                break;
            }
            reader.read(&pending);
            for index in pending {
                for hash in &reader.identifiers[&index] {
                    for old in slot.nodes_with(*hash) {
                        let component = slot.nodes.get(old as usize)?.component;
                        if dirty.insert(component) {
                            wanted.extend(members.get(&component).into_iter().flatten());
                        }
                    }
                }
            }
        }
        let groups = components_of(&wanted, &reader.identifiers);
        let computed = self.compute_all(&groups, &mut reader, &base)?;
        let clean = members.keys().any(|component| !dirty.contains(component));
        let mut has_gaps = computed.iter().any(|rows| rows.has_gaps);
        for component in members.keys().filter(|c| !dirty.contains(*c)) {
            has_gaps |= slot.components.get(*component as usize)?.has_gaps;
        }
        let (book, live) = self.book(base, has_gaps);
        let book_id = book.snapshot_id().to_owned();
        if book_id != slot.book && clean {
            // Every kept fold was priced with another book.
            reader.save();
            let base =
                PriceBook::load(self.config_dir, self.options.pricing_file.as_deref()).ok()?;
            return self.rebuild(&base);
        }
        // Unchanged components keep their folds as encoded, unchanged blocks
        // their totals; the rest go into new blocks with the new components.
        let mut components: Vec<Component<'_>> = Vec::with_capacity(slot.components.len());
        let mut blocks: Vec<Block<'_>> = Vec::with_capacity(slot.blocks.len() + 2);
        let mut renumbered: HashMap<u32, u32> = HashMap::new();
        let mut loose: Vec<u32> = Vec::new();
        for block in &slot.blocks {
            let intact = block.members.iter().all(|member| !dirty.contains(member));
            let mut numbers = Vec::with_capacity(block.members.len());
            for member in block.members.iter().filter(|m| !dirty.contains(*m)) {
                let kept = slot.components.get(*member as usize)?;
                let number = components.len() as u32;
                components.push(Component {
                    volatile: false,
                    has_gaps: kept.has_gaps,
                    fold: Fold::Encoded(kept.partial),
                });
                renumbered.insert(*member, number);
                numbers.push(number);
            }
            if intact {
                blocks.push(Block {
                    members: numbers,
                    fold: Fold::Encoded(block.partial),
                });
            } else {
                loose.extend(numbers);
            }
        }
        let mut node_components = vec![u32::MAX; nodes.len()];
        for (now, old) in kept_of.iter().enumerate() {
            if let Some(old) = old
                && !wanted.contains(&now)
            {
                node_components[now] = *renumbered.get(&slot.nodes[*old].component)?;
            }
        }
        for (group, component) in groups.iter().zip(self.fold_all(computed, &book)?) {
            let number = components.len() as u32;
            components.push(component);
            loose.push(number);
            for index in group {
                node_components[*index] = number;
            }
        }
        for (members, partial) in blocks_of(&loose, &components, &slot.strings, &self.prices)? {
            blocks.push(Block {
                members,
                fold: Fold::Decoded(Box::new(partial)),
            });
        }
        let ledger = reader.ledger.take().or_else(|| slot.ledger.take());
        if self.universe.alc && ledger.is_none() {
            return None;
        }
        // The kept index for the nodes that stayed, and each read node's.
        let mut index: Vec<(u64, u32)> = Vec::with_capacity(slot.index_len());
        for (hash, old) in slot.index() {
            if let Some(now) = now_of.get(old as usize).copied().flatten()
                && !wanted.contains(&now)
            {
                index.push((hash, now as u32));
            }
        }
        for (node, hashes) in &reader.identifiers {
            index.extend(hashes.iter().map(|hash| (*hash, *node as u32)));
        }
        index.sort_unstable();
        index.dedup();
        reader.save();
        let folds: Vec<&Fold<'_>> = blocks.iter().map(|block| &block.fold).collect();
        let combined = combine_folds(&folds, &slot.strings, &self.prices)?;
        Some(Built {
            unchanged: false,
            rebuilt: false,
            book: book_id,
            live,
            combined,
            ledger,
            node_components,
            components,
            blocks,
            index,
            strings: std::mem::take(&mut slot.strings),
            compacted: slot.compacted,
            seen: reader.seen(),
        })
    }

    /// Everything read and folded again: no kept result, or one that another
    /// price book makes useless.
    fn rebuild<'s>(&mut self, base: &PriceBook) -> Option<Built<'s>> {
        self.prices = Prices::default();
        let nodes = &self.discovery.nodes;
        let wanted: BTreeSet<usize> = (0..nodes.len()).collect();
        let mut reader = Reader::new(self.config_dir, self.discovery);
        reader.read(&wanted.iter().copied().collect::<Vec<_>>());
        let groups = components_of(&wanted, &reader.identifiers);
        let computed = self.compute_all(&groups, &mut reader, base)?;
        let has_gaps = computed.iter().any(|rows| rows.has_gaps);
        let (book, live) = self.book(
            PriceBook::load(self.config_dir, self.options.pricing_file.as_deref()).ok()?,
            has_gaps,
        );
        let book_id = book.snapshot_id().to_owned();
        let mut components = Vec::with_capacity(groups.len());
        let mut node_components = vec![u32::MAX; nodes.len()];
        for (group, component) in groups.iter().zip(self.fold_all(computed, &book)?) {
            let number = components.len() as u32;
            components.push(component);
            for index in group {
                node_components[*index] = number;
            }
        }
        let ledger = reader.ledger.take();
        if self.universe.alc && ledger.is_none() {
            return None;
        }
        let mut index: Vec<(u64, u32)> = Vec::new();
        for (node, hashes) in &reader.identifiers {
            index.extend(hashes.iter().map(|hash| (*hash, *node as u32)));
        }
        index.sort_unstable();
        index.dedup();
        reader.save();
        let numbers: Vec<u32> = (0..components.len() as u32).collect();
        let blocks: Vec<Block<'_>> = blocks_of(&numbers, &components, &[], &self.prices)?
            .into_iter()
            .map(|(members, partial)| Block {
                members,
                fold: Fold::Decoded(Box::new(partial)),
            })
            .collect();
        let folds: Vec<&Fold<'_>> = blocks.iter().map(|block| &block.fold).collect();
        let combined = combine_folds(&folds, &[], &self.prices)?;
        Some(Built {
            unchanged: false,
            rebuilt: true,
            book: book_id,
            live,
            combined,
            ledger,
            node_components,
            components,
            blocks,
            index,
            strings: Vec::new(),
            compacted: 0,
            seen: reader.seen(),
        })
    }

    /// The book a full run prices with: the curated one, and LiteLLM's map
    /// below it when some selected record has no curated price; with the
    /// map's stamp then. After a fetch the map is fresh, so the stamp names
    /// what was read; a map whose stamp cannot be told is never matched.
    fn book(&self, base: PriceBook, has_gaps: bool) -> (PriceBook, Option<Option<Stamp>>) {
        if has_gaps {
            let before = crate::usage::litellm::cached_stamp(self.config_dir, self.network);
            let book = base.with_live(self.config_dir, self.network);
            let after = crate::usage::litellm::cached_stamp(self.config_dir, self.network);
            // A map that changed while it was read is named by neither stamp.
            (book, if before == after { after } else { None })
        } else {
            (base, None)
        }
    }

    /// The snapshot ID of [`Run::book`], without reading LiteLLM's map when
    /// the kept result was priced with the same file.
    fn book_id(
        &self,
        base: &PriceBook,
        has_gaps: bool,
        slot: &Slot<'_>,
    ) -> Option<(String, Option<Option<Stamp>>)> {
        if !has_gaps {
            return Some((base.snapshot_id().to_owned(), None));
        }
        if let Some(stamp) = crate::usage::litellm::cached_stamp(self.config_dir, self.network)
            && slot.live == Some(stamp)
        {
            return Some((slot.book.clone(), Some(stamp)));
        }
        let base = PriceBook::load(self.config_dir, self.options.pricing_file.as_deref()).ok()?;
        let (book, live) = self.book(base, true);
        Some((book.snapshot_id().to_owned(), live))
    }

    /// Every component's records, worked out side by side: components share
    /// nothing, so each is merged, reconciled and selected on its own.
    fn compute_all(
        &self,
        groups: &[Vec<usize>],
        reader: &mut Reader<'_>,
        base: &PriceBook,
    ) -> Option<Vec<Rows>> {
        let nodes = &self.discovery.nodes;
        let mut inputs = Vec::with_capacity(groups.len());
        for group in groups {
            let mut volatile = false;
            let mut reads = Vec::with_capacity(group.len());
            for index in group {
                volatile |=
                    nodes[*index].stamp == NodeStamp::Unknown || reader.volatile.contains(index);
                reads.push((*index, reader.reads.remove(index)?));
            }
            inputs.push(std::sync::Mutex::new(Some((reads, volatile))));
        }
        parallel_map(&inputs, |input| {
            let (reads, volatile) = input.lock().ok()?.take()?;
            self.compute(reads, volatile, base)
        })
        .into_iter()
        .collect()
    }

    /// Every component's fold, side by side, with the book a full run
    /// prices with. Each fold names price sources in a table of its own;
    /// they are put in the run's table afterwards, in component order.
    fn fold_all<'s>(
        &mut self,
        computed: Vec<Rows>,
        book: &PriceBook,
    ) -> Option<Vec<Component<'s>>> {
        let zone = &self.query.timezone;
        let options = self.options;
        let inputs: Vec<_> = computed
            .into_iter()
            .map(|rows| std::sync::Mutex::new(Some(rows)))
            .collect();
        let folded = parallel_map(&inputs, |input| {
            let rows = input.lock().ok()?.take()?;
            let volatile = rows.volatile;
            let mut prices = Prices::default();
            let partial = rows.fold(book, &mut Calendar::new(zone), options, &mut prices)?;
            Some((volatile, partial, prices))
        });
        let mut components = Vec::with_capacity(folded.len());
        for fold in folded {
            let (volatile, mut partial, prices) = fold?;
            for group in partial.groups.values_mut() {
                for (price, _) in &mut group.price_sources {
                    *price = self.prices.intern(prices.list.get(*price as usize)?);
                }
            }
            components.push(Component {
                volatile,
                has_gaps: partial.has_gaps,
                fold: Fold::Decoded(Box::new(partial)),
            });
        }
        Some(components)
    }

    /// One component's records, merged, reconciled and selected as a full
    /// run treats them.
    fn compute(
        &self,
        inputs: Vec<(usize, Read)>,
        volatile: bool,
        base: &PriceBook,
    ) -> Option<Rows> {
        let nodes = &self.discovery.nodes;
        let mut records = Vec::new();
        let mut diagnostics = Vec::new();
        let mut alc = 0;
        let mut claude_paths = Vec::new();
        let mut claude_reads = Vec::new();
        let mut codex_paths = Vec::new();
        let mut codex_reads = Vec::new();
        for (index, read) in inputs {
            let node = &nodes[index];
            match read {
                Read::Ledger(mut read) => {
                    let mut source = read.diagnostics.pop()?;
                    let warnings = std::mem::take(&mut source.warnings)
                        .into_iter()
                        .enumerate()
                        .map(|(line, warning)| (warning, Position::Line(line as u64)))
                        .collect();
                    diagnostics.push(DiagPart::from(source, warnings));
                    alc = read.records.len();
                    records.extend(read.records);
                }
                Read::Claude(read) => {
                    claude_paths.push(node.path.clone());
                    claude_reads.push(read);
                }
                Read::Codex(read) => {
                    codex_paths.push(node.path.clone());
                    codex_reads.push(read);
                }
            }
        }
        if !claude_paths.is_empty() {
            let merged = native::merge_claude(claude_reads, SourceDiagnostics::new(Source::Claude));
            let (part, read) = positioned(&claude_paths, merged)?;
            diagnostics.push(part);
            records.extend(read.records);
        }
        if !codex_paths.is_empty() {
            let merged = native::merge_codex(
                &codex_paths,
                codex_reads,
                SourceDiagnostics::new(Source::Codex),
            );
            let (part, read) = positioned(&codex_paths, merged)?;
            diagnostics.push(part);
            records.extend(read.records);
        }
        let before = records.len();
        let ids: Vec<usize> = records.iter().map(|record| record.ids.len()).collect();
        let rows = reconcile_indexed(records);
        let deduplicated = before.saturating_sub(rows.len()) as u64;
        let rows: Vec<(Reconciled, usize)> = rows
            .into_iter()
            .filter(|(row, _)| self.query.matches(&row.record, &self.options.query))
            .collect();
        let has_gaps = base.has_gaps(rows.iter().map(|(row, _)| &row.record));
        Some(Rows {
            rows,
            ids,
            alc,
            diagnostics,
            has_gaps,
            deduplicated,
            volatile,
        })
    }

    /// The report from the combined fold.
    fn finish(&self, built: &Built, now: DateTime<Utc>) -> Option<Statistics> {
        let combined = &built.combined;
        let mut groups = BTreeMap::new();
        for (key, part) in &combined.groups {
            let mut tally = Tally::default();
            let mut provenance = 0_u8;
            for (prov, sub) in &part.by_prov {
                provenance |= prov;
                tally
                    .merge(sub, overlaps(&combined.sources, key.4, *prov))
                    .ok()?;
            }
            let mut price_sources = Vec::with_capacity(part.price_sources.len());
            for (price, _) in &part.price_sources {
                price_sources.push(self.prices.list.get(*price as usize)?.clone());
            }
            groups.insert(
                key.clone(),
                UsageGroup {
                    tally,
                    reference_providers: part.reference_providers.clone(),
                    reference_models: part.reference_models.clone(),
                    price_sources,
                    provenance: sources_of(provenance),
                    api_equivalent: part.api_equivalent,
                    assumptions: part.assumptions.clone(),
                    reasons: part.reasons.clone(),
                },
            );
        }
        let by_period = |tallies: &BTreeMap<(String, Agent, u8), Tally>,
                         sources: &BTreeMap<String, BTreeMap<Agent, u8>>|
         -> Option<BTreeMap<String, Tally>> {
            let mut out = BTreeMap::<String, Tally>::new();
            for ((period, agent, prov), tally) in tallies {
                let overlap = overlaps(sources.get(period)?, *agent, *prov);
                out.entry(period.clone())
                    .or_default()
                    .merge(tally, overlap)
                    .ok()?;
            }
            Some(out)
        };
        let days = by_period(&combined.days, &combined.day_sources)?;
        let months = by_period(&combined.months, &combined.month_sources)?;
        let mut overall = Tally::default();
        for ((agent, prov), tally) in &combined.overall {
            overall
                .merge(tally, overlaps(&combined.sources, *agent, *prov))
                .ok()?;
        }
        let mut diagnostics = Vec::new();
        for source in self.universe.selected() {
            let mut out = SourceDiagnostics::new(source);
            for warning in self.discovery.warnings.get(&source).into_iter().flatten() {
                warn(&mut out, warning);
            }
            if let Some(part) = combined
                .diagnostics
                .iter()
                .find(|part| part.source == source)
            {
                out.files = part.files;
                out.records = part.records;
                out.skipped_lines = part.skipped_lines;
                out.unsupported_records = part.unsupported_records;
                out.ambiguous_records = part.ambiguous_records;
                for (warning, _) in &part.warnings {
                    warn(&mut out, warning);
                }
            }
            diagnostics.push(out);
        }
        let folded = Folded {
            groups,
            days,
            months,
            overall,
            activity: Activity {
                sessions: combined.sessions,
                hours: combined.hours,
                providers: combined.providers.clone(),
            },
            any_cumulative: combined.any_cumulative,
            deduplicated_records: combined.deduplicated,
        };
        Some(assemble(
            self.query,
            self.options,
            now,
            built.book.clone(),
            folded,
            diagnostics,
            built.ledger.clone(),
        ))
    }

    /// Writes the result, atomically and under the file's lock, then drops
    /// the least recently used results beyond [`MAX_SLOTS`]. Best effort: a
    /// result that cannot be written only means the next run folds more.
    fn save(&self, built: &Built, dir: &Path, path: &Path, key: &[u8; 32], basis: &Basis<'_>) {
        let Some(bytes) = encode(self, built, key) else {
            return;
        };
        if bytes.len() > MAX_BYTES || fs::create_dir_all(dir).is_err() {
            return;
        }
        {
            // A `--no-cache` repair since this run read its inputs makes what
            // it worked out unfit to keep; checked, and written, while no
            // repair can finish (`forget_repaired`).
            let Some(_repair) = RepairLocks::acquire(self.config_dir, self.universe.sources())
            else {
                return;
            };
            if !basis.holds(self.config_dir, path) {
                return;
            }
            let Ok(_lock) = crate::file_lock::FileLock::acquire_timeout(
                &native_cache::lock_path(path),
                LOCK_TIMEOUT,
            ) else {
                return;
            };
            native_cache::remove_leftovers(dir);
            // Usage metadata is private, as the parse cache's is; not flushed
            // first, as a torn file fails its checksum and is rebuilt.
            if crate::config::atomic_write_cache(path, &bytes).is_err() {
                return;
            }
        }
        bound_slots(dir, path, std::time::SystemTime::now());
    }
}

/// How long another build's kept result may go unused before it is taken for
/// one no running alc will use again (as for the parse caches).
const OTHER_BUILD_UNUSED: Duration = Duration::from_secs(14 * 24 * 3600);

/// Drops this build's least recently used kept results beyond [`MAX_SLOTS`]
/// (`path`, just written, among them), and other builds' that have not been
/// used for [`OTHER_BUILD_UNUSED`] or are past the newest [`MAX_SLOTS`] of
/// theirs. Another build - a hub still running the version before `alc
/// update` - keeps its own results while it uses them: a build only ever
/// pushes out its own.
fn bound_slots(dir: &Path, path: &Path, now: std::time::SystemTime) {
    let mut mine: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    let mut theirs: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for other in slot_files(dir).into_iter().filter(|other| other != path) {
        let Some(modified) = fs::metadata(&other).and_then(|meta| meta.modified()).ok() else {
            continue;
        };
        if written_by_this_build(&other) {
            mine.push((modified, other));
        } else {
            theirs.push((modified, other));
        }
    }
    mine.sort_by_key(|other| std::cmp::Reverse(other.0));
    theirs.sort_by_key(|other| std::cmp::Reverse(other.0));
    let unused = |modified: std::time::SystemTime| {
        now.duration_since(modified)
            .is_ok_and(|age| age > OTHER_BUILD_UNUSED)
    };
    let drop = mine.into_iter().skip(MAX_SLOTS - 1).chain(
        theirs
            .into_iter()
            .enumerate()
            .filter(|(index, (modified, _))| *index >= MAX_SLOTS || unused(*modified))
            .map(|(_, other)| other),
    );
    for (_, other) in drop {
        let _ = fs::remove_file(&other);
        let _ = fs::remove_file(native_cache::lock_path(&other));
    }
}

/// Whether the kept result at `path` names this build in its header. Reads
/// the header only.
fn written_by_this_build(path: &Path) -> bool {
    use std::io::Read as _;
    let mut head = Vec::with_capacity(512);
    if fs::File::open(path)
        .and_then(|file| file.take(512).read_to_end(&mut head))
        .is_err()
    {
        return false;
    }
    header_names_this_build(&head).unwrap_or(false)
}

fn header_names_this_build(head: &[u8]) -> Option<bool> {
    let mut cursor = Cursor { bytes: head, at: 0 };
    Some(
        cursor.take(MAGIC.len())? == MAGIC
            && cursor.u64()? == FORMAT_VERSION
            && cursor.bytes()? == native_cache::BUILD.as_bytes(),
    )
}

fn warn(diagnostics: &mut SourceDiagnostics, message: &str) {
    if !diagnostics
        .warnings
        .iter()
        .any(|warning| warning == message)
    {
        diagnostics.warnings.push(message.to_owned());
    }
}

/// A merge's diagnostics, with where each warning was first raised, checked
/// against the merge's own list: positions that do not reproduce it mean
/// this module's model of the readers is out of date, and the report is
/// built in full.
fn positioned(paths: &[PathBuf], merged: Merged) -> Option<(DiagPart, ReadResult)> {
    let Merged {
        mut result,
        file_warnings,
        overlapping,
    } = merged;
    let mut seen: HashSet<String> = HashSet::new();
    let mut warnings: Vec<(String, Position)> = Vec::new();
    let mut push = |warning: &str, position: &dyn Fn() -> Position| {
        if seen.insert(warning.to_owned()) {
            warnings.push((warning.to_owned(), position()));
        }
    };
    for (path, sequence) in paths.iter().zip(&file_warnings) {
        for warning in sequence {
            push(warning, &|| Position::File(path.clone()));
        }
    }
    for session in &overlapping {
        push(native::UNRECONCILED_SESSION, &|| {
            Position::Session(session.clone())
        });
    }
    for record in &result.records {
        for warning in &record.warnings {
            push(warning, &|| {
                Position::Record(RecordKey::of(record, record.ids.len()))
            });
        }
    }
    let mut source = result.diagnostics.pop()?;
    if !result.diagnostics.is_empty()
        || paths.len() != file_warnings.len()
        || !warnings
            .iter()
            .map(|(warning, _)| warning)
            .eq(source.warnings.iter())
    {
        return None;
    }
    source.warnings.clear();
    Some((DiagPart::from(source, warnings), result))
}

/// Reads input files through the parse caches, keeping each file's read and
/// the identifiers its records carry.
struct Reader<'a> {
    config_dir: &'a Path,
    discovery: &'a Discovery,
    claude: Option<SourceCache>,
    codex: Option<SourceCache>,
    reads: HashMap<usize, Read>,
    identifiers: BTreeMap<usize, Vec<u64>>,
    /// Nodes whose read failed: their component is read again every run.
    volatile: HashSet<usize>,
    changes: BTreeMap<Source, Vec<(usize, Change)>>,
    ledger: Option<LedgerSummary>,
}

impl<'a> Reader<'a> {
    /// The repair counts of the parse caches read (`Built::seen`).
    fn seen(&self) -> [Option<u64>; 2] {
        [
            self.claude.as_ref().map(SourceCache::seen),
            self.codex.as_ref().map(SourceCache::seen),
        ]
    }

    fn new(config_dir: &'a Path, discovery: &'a Discovery) -> Self {
        Self {
            config_dir,
            discovery,
            claude: None,
            codex: None,
            reads: HashMap::new(),
            identifiers: BTreeMap::new(),
            volatile: HashSet::new(),
            changes: BTreeMap::new(),
            ledger: None,
        }
    }

    fn read(&mut self, wanted: &[usize]) {
        let nodes = &self.discovery.nodes;
        let mut claude = Vec::new();
        let mut codex = Vec::new();
        for index in wanted {
            match nodes[*index].source {
                Source::Alc => {
                    let (read, summary) = ledger::read_all(self.config_dir);
                    let mut hashes = Vec::new();
                    for record in &read.records {
                        for id in &record.ids {
                            hashes.push(native::identifier(
                                native::CORRELATION,
                                &id.protocol,
                                &id.id,
                            ));
                        }
                        if let Some(session) = &record.session_id {
                            hashes.push(native::identifier(native::SESSION, "", session));
                        }
                    }
                    if summary.error.is_some() {
                        self.volatile.insert(*index);
                    }
                    self.identifiers.insert(*index, sorted(hashes));
                    self.reads.insert(*index, Read::Ledger(read));
                    self.ledger = Some(summary);
                }
                Source::Claude => claude.push(*index),
                Source::Codex => codex.push(*index),
            }
        }
        if !claude.is_empty() {
            let cache = self
                .claude
                .get_or_insert_with(|| SourceCache::open(self.config_dir, Source::Claude, true));
            let reads: Vec<(FileRead<ClaudeLines>, Change)> = parallel_map(&claude, |index| {
                let node = &nodes[*index];
                cache.read(&node.path, stamp_of(node.stamp))
            });
            for (index, (read, change)) in claude.into_iter().zip(reads) {
                let mut hashes = Vec::new();
                read.state.identifiers(&mut hashes);
                if read.end_warning.is_some() {
                    self.volatile.insert(index);
                }
                self.identifiers.insert(index, sorted(hashes));
                self.changes
                    .entry(Source::Claude)
                    .or_default()
                    .push((index, change));
                self.reads.insert(index, Read::Claude(read));
            }
        }
        if !codex.is_empty() {
            let cache = self
                .codex
                .get_or_insert_with(|| SourceCache::open(self.config_dir, Source::Codex, true));
            let reads: Vec<(FileRead<CodexLines>, Change)> = parallel_map(&codex, |index| {
                let node = &nodes[*index];
                cache.read(&node.path, stamp_of(node.stamp))
            });
            for (index, (read, change)) in codex.into_iter().zip(reads) {
                let mut hashes = Vec::new();
                read.state.identifiers(&mut hashes);
                if read.end_warning.is_some() {
                    self.volatile.insert(index);
                }
                self.identifiers.insert(index, sorted(hashes));
                self.changes
                    .entry(Source::Codex)
                    .or_default()
                    .push((index, change));
                self.reads.insert(index, Read::Codex(read));
            }
        }
    }

    /// Records what the parse caches learned, as a full run does: every
    /// listed file that was not read keeps its entry.
    fn save(&mut self) {
        let nodes = &self.discovery.nodes;
        for (source, cache) in [
            (Source::Claude, self.claude.as_mut()),
            (Source::Codex, self.codex.as_mut()),
        ] {
            let Some(cache) = cache else {
                continue;
            };
            let mut changes: HashMap<usize, Change> = self
                .changes
                .remove(&source)
                .unwrap_or_default()
                .into_iter()
                .collect();
            let all: Vec<(PathBuf, Change)> = nodes
                .iter()
                .enumerate()
                .filter(|(_, node)| node.source == source)
                .map(|(index, node)| {
                    (
                        node.path.clone(),
                        changes.remove(&index).unwrap_or(Change::Keep),
                    )
                })
                .collect();
            let scanned = self
                .discovery
                .scanned
                .get(&source)
                .cloned()
                .unwrap_or_default();
            cache.apply(all, &scanned);
            cache.save();
        }
    }
}

fn stamp_of(stamp: NodeStamp) -> Option<Stamp> {
    match stamp {
        NodeStamp::Stamped(stamp) => Some(stamp),
        NodeStamp::Absent | NodeStamp::Unknown => None,
    }
}

fn sorted(mut hashes: Vec<u64>) -> Vec<u64> {
    hashes.sort_unstable();
    hashes.dedup();
    hashes
}

/// `wanted` split into components: nodes that share an identifier, directly
/// or through others, are one. Each lists its nodes in order.
fn components_of(
    wanted: &BTreeSet<usize>,
    identifiers: &BTreeMap<usize, Vec<u64>>,
) -> Vec<Vec<usize>> {
    let nodes: Vec<usize> = wanted.iter().copied().collect();
    let mut parents: Vec<usize> = (0..nodes.len()).collect();
    fn root(parents: &mut [usize], mut index: usize) -> usize {
        while parents[index] != index {
            parents[index] = parents[parents[index]];
            index = parents[index];
        }
        index
    }
    let mut pairs: Vec<(u64, usize)> = Vec::new();
    for (position, node) in nodes.iter().enumerate() {
        for hash in identifiers.get(node).into_iter().flatten() {
            pairs.push((*hash, position));
        }
    }
    pairs.sort_unstable();
    for pair in pairs.windows(2) {
        if pair[0].0 == pair[1].0 {
            let a = root(&mut parents, pair[0].1);
            let b = root(&mut parents, pair[1].1);
            parents[a.max(b)] = a.min(b);
        }
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (position, node) in nodes.iter().enumerate() {
        let group = root(&mut parents, position);
        groups.entry(group).or_default().push(*node);
    }
    groups.into_values().collect()
}

// --- One component's records and their fold ---------------------------------

/// One component's selected records, before they are priced.
struct Rows {
    /// Selected rows in `reconcile` order, each with the position, in the
    /// component's records, of the record it was built from.
    rows: Vec<(Reconciled, usize)>,
    /// How many correlation IDs each record had before `reconcile` added its
    /// group's others: with the rest of its sort key, its place in the order
    /// a full run meets records.
    ids: Vec<usize>,
    /// How many of the records are the ledger's (they come first).
    alc: usize,
    diagnostics: Vec<DiagPart>,
    has_gaps: bool,
    deduplicated: u64,
    volatile: bool,
}

impl Rows {
    /// Where a row comes in the order a full run meets rows of its source.
    fn position(&self, row: &Reconciled, original: usize) -> Position {
        if original < self.alc {
            Position::Line(original as u64)
        } else {
            Position::Record(RecordKey::of(&row.record, self.ids[original]))
        }
    }

    /// The fold `statistics_full` makes of these rows, without deciding
    /// overlap (see the module documentation).
    fn fold(
        self,
        book: &PriceBook,
        calendar: &mut Calendar<'_>,
        options: &UsageOptions,
        prices: &mut Prices,
    ) -> Option<Partial> {
        let mut partial = Partial {
            has_gaps: self.has_gaps,
            deduplicated: self.deduplicated,
            ..Partial::default()
        };
        let mut sessions = BTreeSet::new();
        for (row, original) in &self.rows {
            let record = &row.record;
            let estimate = book.estimate(record);
            let day = calendar.period(record.timestamp_ms, false);
            let month = calendar.period(record.timestamp_ms, true);
            let period = if options.daily || options.window.is_some() {
                day.clone()
            } else if options.monthly {
                month.clone()
            } else {
                "all-time".to_owned()
            };
            let prov = mask(&row.provenance);
            let agent = record.agent;
            for (map, period) in [
                (&mut partial.day_sources, &day),
                (&mut partial.month_sources, &month),
            ] {
                if !map.contains_key(period) {
                    map.insert(period.clone(), BTreeMap::new());
                }
                if let Some(agents) = map.get_mut(period) {
                    *agents.entry(agent).or_default() |= prov;
                }
            }
            *partial.sources.entry(agent).or_default() |= prov;
            partial
                .days
                .entry((day, agent, prov))
                .or_default()
                .push(record, &estimate, false)
                .ok()?;
            partial
                .months
                .entry((month, agent, prov))
                .or_default()
                .push(record, &estimate, false)
                .ok()?;
            partial
                .overall
                .entry((agent, prov))
                .or_default()
                .push(record, &estimate, false)
                .ok()?;
            let mut known = KnownTokens::default();
            known.push(&estimate.effective_tokens);
            if let Some(at) = timestamp(record.timestamp_ms) {
                let hour = &mut partial.hours[calendar.hour(at) as usize];
                *hour = hour.saturating_add(known.total());
            }
            let provider = partial
                .providers
                .entry(provider_label(
                    record.provider.as_deref(),
                    record.model.as_deref(),
                ))
                .or_default();
            *provider = provider.saturating_add(known.total());
            if let Some(session) = &record.session_id {
                sessions.insert((agent, session.as_str()));
            }
            partial.any_cumulative |= record.granularity == Granularity::CumulativeDelta;
            let key = (
                period,
                record.source,
                record.profile.clone(),
                record.provider.clone(),
                agent,
                record.model.clone(),
                record.granularity,
            );
            let group = partial.groups.entry(key).or_default();
            group
                .by_prov
                .entry(prov)
                .or_default()
                .push(record, &estimate, false)
                .ok()?;
            group.api_equivalent |= record.billing != Billing::Api;
            if let Some(provider) = &estimate.reference_provider {
                group.reference_providers.insert(provider.clone());
            }
            if let Some(model) = &estimate.reference_model {
                group.reference_models.insert(model.clone());
            }
            if let Some(source) = &estimate.price_source
                && !group.price_sources.iter().any(|(known, _)| {
                    let known = &prices.list[*known as usize];
                    known.id == source.id && known.sha256 == source.sha256
                })
            {
                let price = prices.intern(source);
                group
                    .price_sources
                    .push((price, self.position(row, *original)));
            }
            group
                .assumptions
                .extend(estimate.assumptions.iter().cloned());
            group.reasons.extend(estimate.reasons.iter().cloned());
            group.reasons.extend(record.warnings.iter().cloned());
        }
        partial.sessions = sessions.len() as u64;
        partial.diagnostics = self.diagnostics;
        Some(partial)
    }
}

fn mask(sources: &BTreeSet<Source>) -> u8 {
    sources.iter().fold(0, |mask, source| mask | bit(*source))
}

fn bit(source: Source) -> u8 {
    match source {
        Source::Alc => 1,
        Source::Claude => 2,
        Source::Codex => 4,
    }
}

fn sources_of(mask: u8) -> BTreeSet<Source> {
    [Source::Alc, Source::Claude, Source::Codex]
        .into_iter()
        .filter(|source| mask & bit(*source) != 0)
        .collect()
}

/// `has_overlap` for a record of `agent` seen in the sources `prov`.
fn overlaps(sources: &BTreeMap<Agent, u8>, agent: Agent, prov: u8) -> bool {
    sources.get(&agent).is_some_and(|seen| seen & !prov != 0)
}

/// Where a list entry was first met in a full run, within one source: a
/// file's own warnings (by path), a Codex session's, a record's (by the key
/// the readers sort records by), or a ledger line. A full run meets them in
/// this order.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Position {
    File(PathBuf),
    Session(String),
    Record(RecordKey),
    Line(u64),
}

/// The key `native::finish` sorts a source's records by.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct RecordKey {
    timestamp: u64,
    session: Option<String>,
    ids: Vec<(String, String)>,
    model: Option<String>,
}

impl RecordKey {
    /// `record`'s key, with only its first `ids` correlation IDs.
    fn of(record: &UsageRecord, ids: usize) -> Self {
        Self {
            timestamp: record.timestamp_ms,
            session: record.session_id.clone(),
            ids: record.ids[..ids.min(record.ids.len())]
                .iter()
                .map(|id| (id.protocol.clone(), id.id.clone()))
                .collect(),
            model: record.model.clone(),
        }
    }
}

/// Every price source the folds name, once each.
#[derive(Default)]
struct Prices {
    list: Vec<PriceSource>,
}

impl Prices {
    fn intern(&mut self, source: &PriceSource) -> u32 {
        if let Some(index) = self.list.iter().position(|known| known == source) {
            return index as u32;
        }
        self.list.push(source.clone());
        (self.list.len() - 1) as u32
    }
}

/// One component's fold, or several added together.
#[derive(Debug, Default)]
struct Partial {
    days: BTreeMap<(String, Agent, u8), Tally>,
    months: BTreeMap<(String, Agent, u8), Tally>,
    overall: BTreeMap<(Agent, u8), Tally>,
    groups: BTreeMap<GroupKey, GroupPart>,
    day_sources: BTreeMap<String, BTreeMap<Agent, u8>>,
    month_sources: BTreeMap<String, BTreeMap<Agent, u8>>,
    /// The sources each agent's selected records were seen in.
    sources: BTreeMap<Agent, u8>,
    hours: [u64; 24],
    providers: BTreeMap<String, u64>,
    sessions: u64,
    any_cumulative: bool,
    /// Whether some selected record has no curated price.
    has_gaps: bool,
    deduplicated: u64,
    diagnostics: Vec<DiagPart>,
}

#[derive(Debug, Default)]
struct GroupPart {
    by_prov: BTreeMap<u8, Tally>,
    reference_providers: BTreeSet<String>,
    reference_models: BTreeSet<String>,
    /// The first record of each price source, by `Prices` index.
    price_sources: Vec<(u32, Position)>,
    api_equivalent: bool,
    assumptions: BTreeSet<String>,
    reasons: BTreeSet<String>,
}

#[derive(Debug)]
struct DiagPart {
    source: Source,
    files: u64,
    records: u64,
    skipped_lines: u64,
    unsupported_records: u64,
    ambiguous_records: u64,
    /// Each warning once, in the order first raised.
    warnings: Vec<(String, Position)>,
}

impl DiagPart {
    fn from(source: SourceDiagnostics, warnings: Vec<(String, Position)>) -> Self {
        Self {
            source: source.source,
            files: source.files,
            records: source.records,
            skipped_lines: source.skipped_lines,
            unsupported_records: source.unsupported_records,
            ambiguous_records: source.ambiguous_records,
            warnings,
        }
    }

    fn empty(source: Source) -> Self {
        Self {
            source,
            files: 0,
            records: 0,
            skipped_lines: 0,
            unsupported_records: 0,
            ambiguous_records: 0,
            warnings: Vec::new(),
        }
    }
}

/// Adds folds together. `None` when an order is left open (two components
/// with an entry at one position) or a sum overflows.
fn combine<'a>(parts: impl Iterator<Item = &'a Partial>, prices: &Prices) -> Option<Partial> {
    type Entries<T> = Vec<(Position, usize, usize, T)>;
    let mut out = Partial::default();
    let mut price_lists: BTreeMap<GroupKey, Entries<u32>> = BTreeMap::new();
    let mut warning_lists: BTreeMap<Source, Entries<String>> = BTreeMap::new();
    for (number, part) in parts.enumerate() {
        for (key, tally) in &part.days {
            out.days
                .entry(key.clone())
                .or_default()
                .merge(tally, false)
                .ok()?;
        }
        for (key, tally) in &part.months {
            out.months
                .entry(key.clone())
                .or_default()
                .merge(tally, false)
                .ok()?;
        }
        for (key, tally) in &part.overall {
            out.overall
                .entry(*key)
                .or_default()
                .merge(tally, false)
                .ok()?;
        }
        for (key, group) in &part.groups {
            let into = out.groups.entry(key.clone()).or_default();
            for (prov, tally) in &group.by_prov {
                into.by_prov
                    .entry(*prov)
                    .or_default()
                    .merge(tally, false)
                    .ok()?;
            }
            into.reference_providers
                .extend(group.reference_providers.iter().cloned());
            into.reference_models
                .extend(group.reference_models.iter().cloned());
            into.api_equivalent |= group.api_equivalent;
            into.assumptions.extend(group.assumptions.iter().cloned());
            into.reasons.extend(group.reasons.iter().cloned());
            price_lists.entry(key.clone()).or_default().extend(
                group
                    .price_sources
                    .iter()
                    .enumerate()
                    .map(|(at, (price, position))| (position.clone(), number, at, *price)),
            );
        }
        for (into, from) in [
            (&mut out.day_sources, &part.day_sources),
            (&mut out.month_sources, &part.month_sources),
        ] {
            for (period, agents) in from {
                let into = into.entry(period.clone()).or_default();
                for (agent, prov) in agents {
                    *into.entry(*agent).or_default() |= prov;
                }
            }
        }
        for (agent, prov) in &part.sources {
            *out.sources.entry(*agent).or_default() |= prov;
        }
        for (hour, tokens) in out.hours.iter_mut().zip(part.hours) {
            *hour = hour.saturating_add(tokens);
        }
        for (provider, tokens) in &part.providers {
            let into = out.providers.entry(provider.clone()).or_default();
            *into = into.saturating_add(*tokens);
        }
        out.sessions = out.sessions.checked_add(part.sessions)?;
        out.any_cumulative |= part.any_cumulative;
        out.has_gaps |= part.has_gaps;
        out.deduplicated = out.deduplicated.checked_add(part.deduplicated)?;
        for diagnostics in &part.diagnostics {
            let at = match out
                .diagnostics
                .iter()
                .position(|known| known.source == diagnostics.source)
            {
                Some(at) => at,
                None => {
                    out.diagnostics.push(DiagPart::empty(diagnostics.source));
                    out.diagnostics.len() - 1
                }
            };
            let into = &mut out.diagnostics[at];
            into.files = into.files.checked_add(diagnostics.files)?;
            into.records = into.records.checked_add(diagnostics.records)?;
            into.skipped_lines = into.skipped_lines.checked_add(diagnostics.skipped_lines)?;
            into.unsupported_records = into
                .unsupported_records
                .checked_add(diagnostics.unsupported_records)?;
            into.ambiguous_records = into
                .ambiguous_records
                .checked_add(diagnostics.ambiguous_records)?;
            warning_lists.entry(diagnostics.source).or_default().extend(
                diagnostics
                    .warnings
                    .iter()
                    .enumerate()
                    .map(|(at, (warning, position))| {
                        (position.clone(), number, at, warning.clone())
                    }),
            );
        }
    }
    for (key, list) in price_lists {
        let mut kept: Vec<(u32, Position)> = Vec::new();
        for (position, price) in ordered(list)? {
            let source = prices.list.get(price as usize)?;
            if !kept.iter().any(|(known, _)| {
                let known = &prices.list[*known as usize];
                known.id == source.id && known.sha256 == source.sha256
            }) {
                kept.push((price, position));
            }
        }
        out.groups.get_mut(&key)?.price_sources = kept;
    }
    for (source, list) in warning_lists {
        let mut kept: Vec<(String, Position)> = Vec::new();
        for (position, warning) in ordered(list)? {
            if !kept.iter().any(|(known, _)| *known == warning) {
                kept.push((warning, position));
            }
        }
        out.diagnostics
            .iter_mut()
            .find(|part| part.source == source)?
            .warnings = kept;
    }
    Some(out)
}

/// Entries of several parts in the order a full run meets them: by
/// position, and within one part as that part listed them. `None` when two
/// parts have an entry at one position, whose order nothing decides.
fn ordered<T>(mut list: Vec<(Position, usize, usize, T)>) -> Option<Vec<(Position, T)>> {
    list.sort_by(|a, b| (&a.0, a.1, a.2).cmp(&(&b.0, b.1, b.2)));
    if list
        .windows(2)
        .any(|pair| pair[0].0 == pair[1].0 && pair[0].1 != pair[1].1)
    {
        return None;
    }
    Some(
        list.into_iter()
            .map(|(position, _, _, value)| (position, value))
            .collect(),
    )
}

// --- The kept file -----------------------------------------------------------
//
// MAGIC, format version, alc version, key, string table; then the table's
// length when it was last written afresh, the price book's ID, LiteLLM's
// stamp, the ledger summary, the price sources, the combined fold, the
// nodes, each component's flags and encoded fold, the blocks (members and
// encoded total), and the identifier index as fixed-width entries sorted by
// identifier, so that a run looks identifiers up in place. A SHA-256 of
// everything before it closes the file. Folds name strings by their place in
// the table; a run that changes little keeps the table and adds to its end,
// so the unchanged folds are written back as they were read.

/// A kept result as read: what an unchanged run needs is decoded at once;
/// the folds only when a run needs them.
struct Slot<'a> {
    book: String,
    live: Option<Option<Stamp>>,
    /// Where `live` is in the file.
    live_at: std::ops::Range<usize>,
    ledger: Option<LedgerSummary>,
    prices: Prices,
    combined: Option<&'a [u8]>,
    nodes: Vec<SlotNode<'a>>,
    components: Vec<SlotComponent<'a>>,
    blocks: Vec<SlotBlock<'a>>,
    index: &'a [u8],
    strings: Vec<&'a str>,
    compacted: u64,
}

struct SlotBlock<'a> {
    members: Vec<u32>,
    partial: &'a [u8],
}

struct SlotNode<'a> {
    source: Source,
    key: &'a str,
    stamp: NodeStamp,
    component: u32,
}

struct SlotComponent<'a> {
    volatile: bool,
    has_gaps: bool,
    partial: &'a [u8],
}

impl<'a> Slot<'a> {
    fn parse(bytes: &'a [u8], key: &[u8; 32]) -> Option<Self> {
        let body_len = bytes.len().checked_sub(32)?;
        let (body, checksum) = bytes.split_at(body_len);
        if Sha256::digest(body).as_slice() != checksum {
            return None;
        }
        let mut cursor = Cursor { bytes: body, at: 0 };
        if cursor.take(MAGIC.len())? != MAGIC
            || cursor.u64()? != FORMAT_VERSION
            || cursor.bytes()? != native_cache::BUILD.as_bytes()
            || cursor.take(32)? != key
        {
            return None;
        }
        let count = usize::try_from(cursor.u64()?).ok()?;
        let mut strings = Vec::with_capacity(count.min(body.len()));
        for _ in 0..count {
            strings.push(std::str::from_utf8(cursor.bytes()?).ok()?);
        }
        let compacted = cursor.u64()?;
        let mut decoder = Decoder {
            cursor,
            strings: &strings,
        };
        let book = decoder.string()?;
        let live_start = decoder.cursor.at;
        let live = match decoder.byte()? {
            0 => None,
            1 => Some(None),
            2 => Some(Some(decoder.stamp()?)),
            _ => return None,
        };
        let live_at = live_start..decoder.cursor.at;
        let ledger = if decoder.bool()? {
            Some(serde_json::from_slice(decoder.cursor.bytes()?).ok()?)
        } else {
            None
        };
        let count = decoder.count()?;
        let mut list = Vec::with_capacity(count);
        for _ in 0..count {
            list.push(decoder.price()?);
        }
        let combined = if decoder.bool()? {
            Some(decoder.cursor.bytes()?)
        } else {
            None
        };
        let count = decoder.count()?;
        let mut nodes = Vec::with_capacity(count);
        for _ in 0..count {
            nodes.push(SlotNode {
                source: decoder.source()?,
                key: decoder.str()?,
                stamp: match decoder.byte()? {
                    0 => NodeStamp::Absent,
                    1 => NodeStamp::Stamped(decoder.stamp()?),
                    2 => NodeStamp::Unknown,
                    _ => return None,
                },
                component: u32::try_from(decoder.u64()?).ok()?,
            });
        }
        let count = decoder.count()?;
        let mut components = Vec::with_capacity(count);
        for _ in 0..count {
            components.push(SlotComponent {
                volatile: decoder.bool()?,
                has_gaps: decoder.bool()?,
                partial: decoder.cursor.bytes()?,
            });
        }
        let count = decoder.count()?;
        let mut blocks = Vec::with_capacity(count);
        for _ in 0..count {
            let members = decoder.count()?;
            let mut list = Vec::with_capacity(members);
            for _ in 0..members {
                let member = u32::try_from(decoder.u64()?).ok()?;
                if member as usize >= components.len() {
                    return None;
                }
                list.push(member);
            }
            blocks.push(SlotBlock {
                members: list,
                partial: decoder.cursor.bytes()?,
            });
        }
        let entries = decoder.count()?;
        let index = decoder.cursor.take(entries.checked_mul(INDEX_ENTRY)?)?;
        if decoder.cursor.at != body.len() {
            return None;
        }
        // Every component is in exactly one block.
        let mut placed = vec![false; components.len()];
        for member in blocks.iter().flat_map(|block| &block.members) {
            if std::mem::replace(&mut placed[*member as usize], true) {
                return None;
            }
        }
        if placed.contains(&false) {
            return None;
        }
        Some(Self {
            book,
            live,
            live_at,
            ledger,
            prices: Prices { list },
            combined,
            nodes,
            components,
            blocks,
            index,
            strings,
            compacted,
        })
    }

    fn entry(&self, at: usize) -> (u64, u32) {
        let bytes = &self.index[at * INDEX_ENTRY..(at + 1) * INDEX_ENTRY];
        let hash = u64::from_le_bytes(bytes[..8].try_into().unwrap_or_default());
        let node = u32::from_le_bytes(bytes[8..].try_into().unwrap_or_default());
        (hash, node)
    }

    fn index_len(&self) -> usize {
        self.index.len() / INDEX_ENTRY
    }

    fn index(&self) -> impl Iterator<Item = (u64, u32)> + '_ {
        (0..self.index_len()).map(|at| self.entry(at))
    }

    /// The kept nodes whose records carry `hash`.
    fn nodes_with(&self, hash: u64) -> Vec<u32> {
        let len = self.index_len();
        let (mut low, mut high) = (0, len);
        while low < high {
            let middle = (low + high) / 2;
            if self.entry(middle).0 < hash {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        (low..len)
            .map(|at| self.entry(at))
            .take_while(|(found, _)| *found == hash)
            .map(|(_, node)| node)
            .collect()
    }
}

fn decode_partial(bytes: &[u8], strings: &[&str]) -> Option<Partial> {
    let mut decoder = Decoder {
        cursor: Cursor { bytes, at: 0 },
        strings,
    };
    let partial = decoder.partial()?;
    (decoder.cursor.at == bytes.len()).then_some(partial)
}

fn encode(run: &Run<'_>, built: &Built<'_>, key: &[u8; 32]) -> Option<Vec<u8>> {
    // The kept table, grown by this run's new strings, unless it has grown
    // to over twice what it was when last written afresh: then every fold
    // is written again with a table of only the strings still used.
    // Tests also write afresh at random (by the table's length), as their
    // small histories seldom grow a table that far.
    let fresh = built.strings.is_empty()
        || built.strings.len() as u64 > built.compacted.saturating_mul(2) + 4096
        || (cfg!(test) && built.strings.len().is_multiple_of(3));
    let mut writer = Writer::default();
    if !fresh {
        for string in &built.strings {
            writer
                .strings
                .insert((*string).to_owned(), writer.order.len() as u64);
            writer.order.push((*string).to_owned());
        }
    }
    let fold = |writer: &mut Writer, fold: &Fold<'_>| -> Option<()> {
        match fold {
            Fold::Encoded(bytes) if !fresh => writer.bytes(bytes),
            Fold::Encoded(bytes) => {
                let partial = decode_partial(bytes, &built.strings)?;
                let start = writer.body.len();
                writer.partial(&partial);
                let encoded = writer.body.split_off(start);
                writer.bytes(&encoded);
            }
            Fold::Decoded(partial) => {
                let start = writer.body.len();
                writer.partial(partial);
                let encoded = writer.body.split_off(start);
                writer.bytes(&encoded);
            }
        }
        Some(())
    };
    writer.str(&built.book);
    writer.live(built.live);
    match &built.ledger {
        None => writer.bool(false),
        Some(summary) => {
            writer.bool(true);
            writer.bytes(&serde_json::to_vec(summary).ok()?);
        }
    }
    writer.u64(run.prices.list.len() as u64);
    for price in &run.prices.list {
        writer.price(price);
    }
    writer.bool(true);
    let start = writer.body.len();
    writer.partial(&built.combined);
    let encoded = writer.body.split_off(start);
    writer.bytes(&encoded);
    let nodes = &run.discovery.nodes;
    writer.u64(nodes.len() as u64);
    for (node, component) in nodes.iter().zip(&built.node_components) {
        writer.source(node.source);
        writer.str(&node.key);
        match node.stamp {
            NodeStamp::Absent => writer.byte(0),
            NodeStamp::Stamped(stamp) => {
                writer.byte(1);
                writer.stamp(&stamp);
            }
            NodeStamp::Unknown => writer.byte(2),
        }
        writer.u64(u64::from(*component));
    }
    writer.u64(built.components.len() as u64);
    for component in &built.components {
        writer.bool(component.volatile);
        writer.bool(component.has_gaps);
        fold(&mut writer, &component.fold)?;
    }
    writer.u64(built.blocks.len() as u64);
    for block in &built.blocks {
        writer.u64(block.members.len() as u64);
        for member in &block.members {
            writer.u64(u64::from(*member));
        }
        fold(&mut writer, &block.fold)?;
    }
    writer.u64(built.index.len() as u64);
    for (hash, node) in &built.index {
        writer.body.extend_from_slice(&hash.to_le_bytes());
        writer.body.extend_from_slice(&node.to_le_bytes());
    }
    let mut out = Vec::with_capacity(writer.body.len() + writer.order.len() * 64 + 128);
    out.extend_from_slice(MAGIC);
    put_u64(&mut out, FORMAT_VERSION);
    put_bytes(&mut out, native_cache::BUILD.as_bytes());
    out.extend_from_slice(key);
    put_u64(&mut out, writer.order.len() as u64);
    for string in &writer.order {
        put_bytes(&mut out, string.as_bytes());
    }
    let compacted = if fresh {
        writer.order.len() as u64
    } else {
        built.compacted
    };
    put_u64(&mut out, compacted);
    out.extend_from_slice(&writer.body);
    let checksum = Sha256::digest(&out);
    out.extend_from_slice(&checksum);
    Some(out)
}

fn put_u64(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    put_u64(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

#[derive(Default)]
struct Writer {
    body: Vec<u8>,
    strings: HashMap<String, u64>,
    order: Vec<String>,
}

impl Writer {
    fn u64(&mut self, value: u64) {
        put_u64(&mut self.body, value);
    }

    fn byte(&mut self, value: u8) {
        self.body.push(value);
    }

    fn bool(&mut self, value: bool) {
        self.body.push(u8::from(value));
    }

    fn bytes(&mut self, bytes: &[u8]) {
        put_bytes(&mut self.body, bytes);
    }

    fn str(&mut self, value: &str) {
        let index = match self.strings.get(value) {
            Some(index) => *index,
            None => {
                let index = self.order.len() as u64;
                self.strings.insert(value.to_owned(), index);
                self.order.push(value.to_owned());
                index
            }
        };
        self.u64(index);
    }

    fn opt_str(&mut self, value: Option<&str>) {
        match value {
            None => self.byte(0),
            Some(value) => {
                self.byte(1);
                self.str(value);
            }
        }
    }

    fn strs<'s>(&mut self, values: impl ExactSizeIterator<Item = &'s String>) {
        self.u64(values.len() as u64);
        for value in values {
            self.str(value);
        }
    }

    fn opt_u64(&mut self, value: Option<u64>) {
        match value {
            None => self.byte(0),
            Some(value) => {
                self.byte(1);
                self.u64(value);
            }
        }
    }

    fn money(&mut self, value: Money) {
        let pico = value.pico_usd();
        self.u64(pico as u64);
        self.u64((pico >> 64) as u64);
    }

    fn opt_money(&mut self, value: Option<Money>) {
        match value {
            None => self.byte(0),
            Some(value) => {
                self.byte(1);
                self.money(value);
            }
        }
    }

    fn source(&mut self, source: Source) {
        self.byte(match source {
            Source::Alc => 0,
            Source::Claude => 1,
            Source::Codex => 2,
        });
    }

    fn agent(&mut self, agent: Agent) {
        let index = Agent::ALL
            .iter()
            .position(|known| *known == agent)
            .unwrap_or(usize::MAX);
        self.u64(index as u64);
    }

    fn live(&mut self, live: Option<Option<Stamp>>) {
        match live {
            None => self.byte(0),
            Some(None) => self.byte(1),
            Some(Some(stamp)) => {
                self.byte(2);
                self.stamp(&stamp);
            }
        }
    }

    fn stamp(&mut self, stamp: &Stamp) {
        self.u64(stamp.identity.0);
        self.u64(stamp.identity.1);
        self.u64(stamp.size);
        self.u64(stamp.modified.0);
        self.u64(u64::from(stamp.modified.1));
    }

    fn price(&mut self, price: &PriceSource) {
        self.str(&price.kind);
        self.str(&price.id);
        self.opt_str(price.date.as_deref());
        self.strs(price.urls.iter());
        self.str(&price.sha256);
        self.opt_str(price.upstream_commit.as_deref());
        self.opt_str(price.upstream_sha256.as_deref());
        self.opt_str(price.license.as_deref());
        self.strs(price.notes.iter());
    }

    fn position(&mut self, position: &Position) {
        match position {
            Position::File(path) => {
                self.byte(0);
                self.str(path.to_str().unwrap_or_default());
            }
            Position::Session(session) => {
                self.byte(1);
                self.str(session);
            }
            Position::Record(key) => {
                self.byte(2);
                self.u64(key.timestamp);
                self.opt_str(key.session.as_deref());
                self.u64(key.ids.len() as u64);
                for (protocol, id) in &key.ids {
                    self.str(protocol);
                    self.str(id);
                }
                self.opt_str(key.model.as_deref());
            }
            Position::Line(line) => {
                self.byte(3);
                self.u64(*line);
            }
        }
    }

    fn tally(&mut self, tally: &Tally) {
        self.u64(tally.records);
        self.opt_u64(tally.requests);
        self.u64(tally.known_requests);
        for value in [
            tally.tokens.input,
            tally.tokens.uncached_input,
            tally.tokens.cache_read,
            tally.tokens.cache_write,
            tally.tokens.output,
        ] {
            self.opt_u64(value);
        }
        let known = &tally.known;
        for value in [
            known.uncached_input,
            known.cache_read,
            known.cache_write,
            known.output,
        ] {
            self.u64(value);
        }
        self.bool(known.incomplete);
        let components = &tally.cost_components;
        for component in [
            components.uncached_input,
            components.cache_read,
            components.cache_write,
            components.output,
        ] {
            self.opt_money(component.known_subtotal_usd);
            self.opt_money(component.total_usd);
        }
        self.money(tally.subtotal);
        self.opt_money(tally.total);
        self.u64(tally.priced_records);
        self.u64(tally.partial_records);
        self.u64(tally.unpriced_records);
        self.bool(tally.possible_overlap);
        self.u64(tally.agents.len() as u64);
        for agent in &tally.agents {
            self.agent(*agent);
        }
        self.strs(tally.models.iter());
    }

    fn sources(&mut self, sources: &BTreeMap<Agent, u8>) {
        self.u64(sources.len() as u64);
        for (agent, prov) in sources {
            self.agent(*agent);
            self.byte(*prov);
        }
    }

    fn partial(&mut self, partial: &Partial) {
        for tallies in [&partial.days, &partial.months] {
            self.u64(tallies.len() as u64);
            for ((period, agent, prov), tally) in tallies {
                self.str(period);
                self.agent(*agent);
                self.byte(*prov);
                self.tally(tally);
            }
        }
        self.u64(partial.overall.len() as u64);
        for ((agent, prov), tally) in &partial.overall {
            self.agent(*agent);
            self.byte(*prov);
            self.tally(tally);
        }
        self.u64(partial.groups.len() as u64);
        for (key, group) in &partial.groups {
            let (period, source, profile, provider, agent, model, granularity) = key;
            self.str(period);
            self.source(*source);
            self.opt_str(profile.as_deref());
            self.opt_str(provider.as_deref());
            self.agent(*agent);
            self.opt_str(model.as_deref());
            self.byte(match granularity {
                Granularity::Request => 0,
                Granularity::CumulativeDelta => 1,
                Granularity::Checkpoint => 2,
            });
            self.u64(group.by_prov.len() as u64);
            for (prov, tally) in &group.by_prov {
                self.byte(*prov);
                self.tally(tally);
            }
            self.strs(group.reference_providers.iter());
            self.strs(group.reference_models.iter());
            self.u64(group.price_sources.len() as u64);
            for (price, position) in &group.price_sources {
                self.u64(u64::from(*price));
                self.position(position);
            }
            self.bool(group.api_equivalent);
            self.strs(group.assumptions.iter());
            self.strs(group.reasons.iter());
        }
        for periods in [&partial.day_sources, &partial.month_sources] {
            self.u64(periods.len() as u64);
            for (period, sources) in periods {
                self.str(period);
                self.sources(sources);
            }
        }
        self.sources(&partial.sources);
        for hour in partial.hours {
            self.u64(hour);
        }
        self.u64(partial.providers.len() as u64);
        for (provider, tokens) in &partial.providers {
            self.str(provider);
            self.u64(*tokens);
        }
        self.u64(partial.sessions);
        self.bool(partial.any_cumulative);
        self.bool(partial.has_gaps);
        self.u64(partial.deduplicated);
        self.u64(partial.diagnostics.len() as u64);
        for part in &partial.diagnostics {
            self.source(part.source);
            for value in [
                part.files,
                part.records,
                part.skipped_lines,
                part.unsupported_records,
                part.ambiguous_records,
            ] {
                self.u64(value);
            }
            self.u64(part.warnings.len() as u64);
            for (warning, position) in &part.warnings {
                self.str(warning);
                self.position(position);
            }
        }
    }
}

struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(len)?;
        let slice = self.bytes.get(self.at..end)?;
        self.at = end;
        Some(slice)
    }

    fn u64(&mut self) -> Option<u64> {
        let mut value = 0_u64;
        for shift in (0..64).step_by(7) {
            let byte = *self.bytes.get(self.at)?;
            self.at += 1;
            let bits = u64::from(byte & 0x7f);
            if shift == 63 && bits > 1 {
                return None;
            }
            value |= bits << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }

    fn bytes(&mut self) -> Option<&'a [u8]> {
        let len = usize::try_from(self.u64()?).ok()?;
        self.take(len)
    }
}

struct Decoder<'a, 's> {
    cursor: Cursor<'a>,
    strings: &'s [&'a str],
}

impl<'a> Decoder<'a, '_> {
    fn u64(&mut self) -> Option<u64> {
        self.cursor.u64()
    }

    fn count(&mut self) -> Option<usize> {
        let count = usize::try_from(self.u64()?).ok()?;
        (count <= self.cursor.bytes.len()).then_some(count)
    }

    fn byte(&mut self) -> Option<u8> {
        Some(self.cursor.take(1)?[0])
    }

    fn bool(&mut self) -> Option<bool> {
        match self.byte()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    fn str(&mut self) -> Option<&'a str> {
        let index = usize::try_from(self.u64()?).ok()?;
        self.strings.get(index).copied()
    }

    fn string(&mut self) -> Option<String> {
        self.str().map(str::to_owned)
    }

    fn opt_string(&mut self) -> Option<Option<String>> {
        Some(if self.bool()? {
            Some(self.string()?)
        } else {
            None
        })
    }

    fn strings(&mut self) -> Option<Vec<String>> {
        let count = self.count()?;
        let mut values = Vec::with_capacity(count);
        for _ in 0..count {
            values.push(self.string()?);
        }
        Some(values)
    }

    fn string_set(&mut self) -> Option<BTreeSet<String>> {
        let count = self.count()?;
        let mut values = BTreeSet::new();
        for _ in 0..count {
            values.insert(self.string()?);
        }
        (values.len() == count).then_some(values)
    }

    fn opt_u64(&mut self) -> Option<Option<u64>> {
        Some(if self.bool()? {
            Some(self.u64()?)
        } else {
            None
        })
    }

    fn money(&mut self) -> Option<Money> {
        let low = u128::from(self.u64()?);
        let high = u128::from(self.u64()?);
        Some(Money::from_pico_usd(low | (high << 64)))
    }

    fn opt_money(&mut self) -> Option<Option<Money>> {
        Some(if self.bool()? {
            Some(self.money()?)
        } else {
            None
        })
    }

    fn source(&mut self) -> Option<Source> {
        match self.byte()? {
            0 => Some(Source::Alc),
            1 => Some(Source::Claude),
            2 => Some(Source::Codex),
            _ => None,
        }
    }

    fn agent(&mut self) -> Option<Agent> {
        Agent::ALL.get(usize::try_from(self.u64()?).ok()?).copied()
    }

    fn stamp(&mut self) -> Option<Stamp> {
        Some(Stamp {
            identity: (self.u64()?, self.u64()?),
            size: self.u64()?,
            modified: (self.u64()?, u32::try_from(self.u64()?).ok()?),
        })
    }

    fn price(&mut self) -> Option<PriceSource> {
        Some(PriceSource {
            kind: self.string()?,
            id: self.string()?,
            date: self.opt_string()?,
            urls: self.strings()?,
            sha256: self.string()?,
            upstream_commit: self.opt_string()?,
            upstream_sha256: self.opt_string()?,
            license: self.opt_string()?,
            notes: self.strings()?,
        })
    }

    fn position(&mut self) -> Option<Position> {
        Some(match self.byte()? {
            0 => Position::File(PathBuf::from(self.str()?)),
            1 => Position::Session(self.string()?),
            2 => {
                let timestamp = self.u64()?;
                let session = self.opt_string()?;
                let count = self.count()?;
                let mut ids = Vec::with_capacity(count);
                for _ in 0..count {
                    ids.push((self.string()?, self.string()?));
                }
                Position::Record(RecordKey {
                    timestamp,
                    session,
                    ids,
                    model: self.opt_string()?,
                })
            }
            3 => Position::Line(self.u64()?),
            _ => return None,
        })
    }

    fn tally(&mut self) -> Option<Tally> {
        let records = self.u64()?;
        let requests = self.opt_u64()?;
        let known_requests = self.u64()?;
        let tokens = TokenTotals {
            input: self.opt_u64()?,
            uncached_input: self.opt_u64()?,
            cache_read: self.opt_u64()?,
            cache_write: self.opt_u64()?,
            output: self.opt_u64()?,
        };
        let known = KnownTokens {
            uncached_input: self.u64()?,
            cache_read: self.u64()?,
            cache_write: self.u64()?,
            output: self.u64()?,
            incomplete: self.bool()?,
        };
        let mut component = || -> Option<CostComponent> {
            Some(CostComponent {
                known_subtotal_usd: self.opt_money()?,
                total_usd: self.opt_money()?,
            })
        };
        let cost_components = CostComponents {
            uncached_input: component()?,
            cache_read: component()?,
            cache_write: component()?,
            output: component()?,
        };
        let subtotal = self.money()?;
        let total = self.opt_money()?;
        let priced_records = self.u64()?;
        let partial_records = self.u64()?;
        let unpriced_records = self.u64()?;
        let possible_overlap = self.bool()?;
        let count = self.count()?;
        let mut agents = BTreeSet::new();
        for _ in 0..count {
            agents.insert(self.agent()?);
        }
        let models = self.string_set()?;
        Some(Tally {
            records,
            requests,
            known_requests,
            tokens,
            known,
            cost_components,
            subtotal,
            total,
            priced_records,
            partial_records,
            unpriced_records,
            possible_overlap,
            agents,
            models,
        })
    }

    fn sources(&mut self) -> Option<BTreeMap<Agent, u8>> {
        let count = self.count()?;
        let mut sources = BTreeMap::new();
        for _ in 0..count {
            let agent = self.agent()?;
            sources.insert(agent, self.byte()?);
        }
        Some(sources)
    }

    fn partial(&mut self) -> Option<Partial> {
        let mut partial = Partial::default();
        for into in [&mut partial.days, &mut partial.months] {
            let count = self.count()?;
            for _ in 0..count {
                let period = self.string()?;
                let agent = self.agent()?;
                let prov = self.byte()?;
                into.insert((period, agent, prov), self.tally()?);
            }
        }
        let count = self.count()?;
        for _ in 0..count {
            let agent = self.agent()?;
            let prov = self.byte()?;
            partial.overall.insert((agent, prov), self.tally()?);
        }
        let count = self.count()?;
        for _ in 0..count {
            let key = (
                self.string()?,
                self.source()?,
                self.opt_string()?,
                self.opt_string()?,
                self.agent()?,
                self.opt_string()?,
                match self.byte()? {
                    0 => Granularity::Request,
                    1 => Granularity::CumulativeDelta,
                    2 => Granularity::Checkpoint,
                    _ => return None,
                },
            );
            let mut group = GroupPart::default();
            let count = self.count()?;
            for _ in 0..count {
                let prov = self.byte()?;
                group.by_prov.insert(prov, self.tally()?);
            }
            group.reference_providers = self.string_set()?;
            group.reference_models = self.string_set()?;
            let count = self.count()?;
            for _ in 0..count {
                let price = u32::try_from(self.u64()?).ok()?;
                group.price_sources.push((price, self.position()?));
            }
            group.api_equivalent = self.bool()?;
            group.assumptions = self.string_set()?;
            group.reasons = self.string_set()?;
            partial.groups.insert(key, group);
        }
        for into in [&mut partial.day_sources, &mut partial.month_sources] {
            let count = self.count()?;
            for _ in 0..count {
                let period = self.string()?;
                into.insert(period, self.sources()?);
            }
        }
        partial.sources = self.sources()?;
        for hour in &mut partial.hours {
            *hour = self.u64()?;
        }
        let count = self.count()?;
        for _ in 0..count {
            let provider = self.string()?;
            partial.providers.insert(provider, self.u64()?);
        }
        partial.sessions = self.u64()?;
        partial.any_cumulative = self.bool()?;
        partial.has_gaps = self.bool()?;
        partial.deduplicated = self.u64()?;
        let count = self.count()?;
        for _ in 0..count {
            let mut part = DiagPart::empty(self.source()?);
            part.files = self.u64()?;
            part.records = self.u64()?;
            part.skipped_lines = self.u64()?;
            part.unsupported_records = self.u64()?;
            part.ambiguous_records = self.u64()?;
            let count = self.count()?;
            for _ in 0..count {
                let warning = self.string()?;
                part.warnings.push((warning, self.position()?));
            }
            partial.diagnostics.push(part);
        }
        Some(partial)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs::OpenOptions;
    use std::io::Write as _;
    use std::time::SystemTime;

    use super::super::{CalendarWindow, QueryArgs, statistics_at, statistics_full};
    use super::*;

    thread_local! {
        // Clippy 1.96's false positive on an initializer that is already
        // const; see `dashboard`'s thread_local.
        #[allow(
            clippy::missing_const_for_thread_local,
            reason = "false positive on an initializer that is already const"
        )]
        static NOTES: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
    }

    thread_local! {
        #[allow(
            clippy::missing_const_for_thread_local,
            reason = "false positive on an initializer that is already const"
        )]
        static BEFORE_SAVE: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    }

    /// Runs `hook` once, when the next kept run on this thread is about to
    /// save: what another process may do between its read and its write.
    fn set_before_save(hook: Box<dyn FnOnce()>) {
        BEFORE_SAVE.with(|slot| *slot.borrow_mut() = Some(hook));
    }

    pub(super) fn before_save() {
        if let Some(hook) = BEFORE_SAVE.with(|slot| slot.borrow_mut().take()) {
            hook();
        }
    }

    /// What the last kept run did: "unchanged", "updated" or "rebuilt".
    pub(super) fn note(what: &'static str) {
        NOTES.with(|notes| notes.borrow_mut().push(what));
    }

    fn take_notes() -> Vec<&'static str> {
        NOTES.with(|notes| std::mem::take(&mut *notes.borrow_mut()))
    }

    /// xorshift64*: deterministic, no dependency.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n.max(1)
        }

        fn chance(&mut self, percent: u64) -> bool {
            self.below(100) < percent
        }

        fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
            &items[self.below(items.len() as u64) as usize]
        }
    }

    const CLAUDE_MODELS: [&str; 4] = [
        "claude-sonnet-4-5-20250929",
        "claude-opus-4-6",
        "claude-haiku-4-5-20251001",
        // No curated price: LiteLLM's map, when there is one, prices it.
        "claude-kept-test-1",
    ];
    const CODEX_MODELS: [&str; 3] = ["gpt-5-codex", "gpt-5", "gpt-kept-test-1"];

    /// The zones the property runs under: none, a 45-minute offset with no
    /// daylight saving, an hour's change on 2026-11-01, and Lord Howe's
    /// 30-minute change on 2026-10-04.
    const ZONES: [&str; 5] = [
        "UTC",
        "Asia/Kathmandu",
        "America/New_York",
        "Australia/Lord_Howe",
        "Europe/London",
    ];

    /// 2026-08-29: records span ten weeks from here, across two month ends
    /// and both daylight-saving changes above.
    const FIRST_MS: u64 = 1_788_000_000_000;
    const SPAN_MS: u64 = 70 * 86_400_000;

    /// Instants a period starts at in some zone under test - midnights that
    /// begin a day, a week (Mondays), a month - and the daylight-saving
    /// changes themselves, each also a millisecond before.
    fn boundaries() -> &'static [u64] {
        static BOUNDARIES: std::sync::OnceLock<Vec<u64>> = std::sync::OnceLock::new();
        BOUNDARIES.get_or_init(|| {
            use chrono::TimeZone as _;
            let mut out = Vec::new();
            let days = [
                (2026, 8, 31),
                (2026, 9, 1),
                (2026, 9, 14),
                (2026, 9, 21),
                (2026, 10, 1),
                (2026, 10, 4),
                (2026, 10, 25),
                (2026, 11, 1),
                (2026, 11, 2),
            ];
            for zone in ZONES {
                let zone: chrono_tz::Tz = zone.parse().unwrap();
                for (year, month, day) in days {
                    let start = zone
                        .with_ymd_and_hms(year, month, day, 0, 0, 0)
                        .earliest()
                        .unwrap();
                    out.push(start.timestamp_millis() as u64);
                }
            }
            // New York 02:00 EDT -> 01:00 EST; Lord Howe 02:00 -> 02:30;
            // London 02:00 BST -> 01:00 GMT.
            for at in [
                "2026-11-01T06:00:00Z",
                "2026-10-03T15:30:00Z",
                "2026-10-25T01:00:00Z",
            ] {
                out.push(DateTime::parse_from_rfc3339(at).unwrap().timestamp_millis() as u64);
            }
            let before: Vec<u64> = out.iter().map(|at| at - 1).collect();
            out.extend(before);
            out
        })
    }

    /// A record's time: now and then exactly on (or just before) a period
    /// boundary, otherwise anywhere in the span.
    fn instant(rng: &mut Rng) -> u64 {
        if rng.chance(12) {
            *rng.pick(boundaries())
        } else {
            FIRST_MS + rng.below(SPAN_MS)
        }
    }

    /// A throwaway history: Claude transcripts, Codex rollouts and a ledger,
    /// with identifiers drawn from small pools so that files share messages,
    /// requests, responses and sessions.
    struct History {
        _temp: tempfile::TempDir,
        config: PathBuf,
        claude: PathBuf,
        codex: PathBuf,
        files: Vec<PathBuf>,
        made: u64,
        clock: u64,
    }

    impl History {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().to_path_buf();
            let config = root.join("config");
            let claude = root.join("claude");
            let codex = root.join("codex");
            for dir in [
                &config,
                &claude.join("projects"),
                &codex.join("sessions"),
                &codex.join("archived_sessions"),
            ] {
                fs::create_dir_all(dir).unwrap();
            }
            Self {
                _temp: temp,
                config,
                claude,
                codex,
                files: Vec::new(),
                made: 0,
                clock: 0,
            }
        }

        fn options(&self) -> UsageOptions {
            UsageOptions {
                query: QueryArgs {
                    claude_dir: vec![self.claude.clone()],
                    codex_dir: vec![self.codex.clone()],
                    ..QueryArgs::default()
                },
                offline: true,
                ..UsageOptions::default()
            }
        }

        fn stamp(rng: &mut Rng) -> String {
            DateTime::<Utc>::from_timestamp_millis(instant(rng) as i64)
                .unwrap()
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        }

        /// An identifier of this file alone, or now and then one from a small
        /// pool that other files draw from too.
        fn id(rng: &mut Rng, prefix: &str, own: &str, shared_percent: u64, pool: u64) -> String {
            if rng.chance(shared_percent) {
                format!("{prefix}{}", rng.below(pool))
            } else {
                format!("{prefix}{own}-{}", rng.next() % 1_000_000)
            }
        }

        fn claude_row(rng: &mut Rng, own: &str) -> String {
            let session = if rng.chance(4) {
                format!("s{}", rng.below(6))
            } else {
                format!("s{own}")
            };
            let at = Self::stamp(rng);
            match rng.below(20) {
                0 => "{not json".to_owned(),
                1 => format!(r#"{{"type":"user","timestamp":"{at}","sessionId":"{session}"}}"#),
                2 => format!(r#"{{"type":"mystery","timestamp":"{at}"}}"#),
                3 => format!(
                    r#"{{"type":"assistant","sessionId":"{session}","message":{{"id":"m1","usage":{{"input_tokens":1}}}}}}"#
                ),
                4 => format!(
                    r#"{{"type":"assistant","timestamp":"{at}","sessionId":"{session}","isApiErrorMessage":true,"message":{{"id":"err{}","model":"<synthetic>","usage":{{"input_tokens":0,"output_tokens":0}}}}}}"#,
                    rng.below(5)
                ),
                _ => {
                    let message = (!rng.chance(10)).then(|| Self::id(rng, "msg", own, 15, 10));
                    let request = (!rng.chance(10)).then(|| Self::id(rng, "req", own, 8, 30));
                    let model = rng.pick(&CLAUDE_MODELS);
                    let stop = if rng.chance(70) {
                        r#""end_turn""#
                    } else {
                        "null"
                    };
                    let mut row = serde_json::json!({
                        "type": "assistant", "timestamp": at, "sessionId": session,
                        "message": {"model": model, "stop_reason": null, "usage": {
                            "input_tokens": rng.below(50), "output_tokens": rng.below(900),
                            "cache_read_input_tokens": rng.below(9000),
                            "cache_creation_input_tokens": rng.below(700)}}
                    });
                    if let Some(message) = message {
                        row["message"]["id"] = message.into();
                    }
                    if let Some(request) = request {
                        row["requestId"] = request.into();
                    }
                    if rng.chance(20) {
                        row["message"]["usage"]["service_tier"] = "priority".into();
                    }
                    row.to_string()
                        .replace(r#""stop_reason":null"#, &format!(r#""stop_reason":{stop}"#))
                }
            }
        }

        fn codex_rows(rng: &mut Rng, rows: u64, own: &str) -> String {
            let session = if rng.chance(15) {
                format!("cx{}", rng.below(4))
            } else {
                format!("cx{own}")
            };
            let mut out = String::new();
            let at = Self::stamp(rng);
            out.push_str(&format!(
                r#"{{"timestamp":"{at}","type":"session_meta","payload":{{"id":"{session}","model_provider":"openai"}}}}"#
            ));
            out.push('\n');
            let (mut input, mut cached, mut output) = (0_u64, 0_u64, 0_u64);
            for turn in 0..rows {
                let at = Self::stamp(rng);
                match rng.below(6) {
                    0 => out.push_str(&format!(
                        r#"{{"timestamp":"{at}","type":"turn_context","payload":{{"turn_id":"t{turn}","model":"{}"}}}}"#,
                        rng.pick(&CODEX_MODELS)
                    )),
                    1 => {
                        let response = Self::id(rng, "resp", own, 15, 20);
                        out.push_str(&format!(
                            r#"{{"timestamp":"{at}","type":"token_usage_record","payload":{{"thread_id":"{session}","turn_id":"t{turn}","response_id":"{response}","usage":{{"input_tokens":{},"cached_input_tokens":0,"output_tokens":{},"total_tokens":10}}}}}}"#,
                            rng.below(100) + 10,
                            rng.below(50)
                        ));
                    }
                    2 if rng.chance(30) => out.push_str("{broken"),
                    _ => {
                        let step = rng.below(5000);
                        input += step;
                        cached += step / 2;
                        output += rng.below(300);
                        out.push_str(&format!(
                            r#"{{"timestamp":"{at}","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":{input},"cached_input_tokens":{cached},"output_tokens":{output},"reasoning_output_tokens":0,"total_tokens":{}}},"model_context_window":272000}}}}}}"#,
                            input + output
                        ));
                    }
                }
                out.push('\n');
            }
            out
        }

        fn ledger_rows(rng: &mut Rng, rows: u64) -> String {
            let mut out = String::new();
            for _ in 0..rows {
                let at = instant(rng);
                let mut record = UsageRecord::new(Source::Alc, Agent::Claude, at);
                if rng.chance(50) {
                    record.profile = Some(rng.pick(&["work", "home"]).to_string());
                }
                record.provider = Some("anthropic".to_owned());
                record.model = Some(rng.pick(&CLAUDE_MODELS).to_string());
                record.billing = Billing::Api;
                record.session_id = Some(format!("s{}", rng.below(6)));
                if rng.chance(60) {
                    record.ids.push(crate::usage::records::CorrelationId {
                        protocol: "messages".to_owned(),
                        id: format!("msg{}", rng.below(30)),
                    });
                }
                record.tokens.input_tokens = Some(rng.below(100));
                record.tokens.output_tokens = Some(rng.below(100));
                record.tokens.cache_read_tokens = Some(0);
                record.tokens.cache_write_tokens = Some(0);
                record.tokens.input_basis = crate::usage::records::InputBasis::Separate;
                let entry = serde_json::json!({ "t": "request", "v": 3, "record": record });
                out.push_str(&format!("{entry}\n"));
            }
            out
        }

        fn new_file(&mut self, rng: &mut Rng) {
            self.made += 1;
            // Now and then one larger than the parse cache's two checked
            // windows together, so that a change between them is possible.
            let rows = if rng.chance(12) {
                50 + rng.below(60)
            } else {
                1 + rng.below(8)
            };
            let path = if rng.chance(55) {
                let dir = self
                    .claude
                    .join("projects")
                    .join(format!("p{}", rng.below(3)));
                fs::create_dir_all(&dir).unwrap();
                let own = format!("f{}", self.made);
                let rows: Vec<String> = (0..rows).map(|_| Self::claude_row(rng, &own)).collect();
                let path = dir.join(format!("{own}.jsonl"));
                fs::write(&path, rows.join("\n") + "\n").unwrap();
                path
            } else {
                let dir = self.codex.join(if rng.chance(80) {
                    "sessions"
                } else {
                    "archived_sessions"
                });
                let own = format!("r{}", self.made);
                let path = dir.join(format!("{own}.jsonl"));
                fs::write(&path, Self::codex_rows(rng, rows, &own)).unwrap();
                path
            };
            self.files.push(path);
        }

        /// Rows a file of `path`'s kind would gain next.
        fn more_rows(&self, rng: &mut Rng, path: &Path, rows: u64) -> String {
            let own = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or_default()
                .to_owned();
            if path.starts_with(&self.claude) {
                (0..rows)
                    .map(|_| Self::claude_row(rng, &own) + "\n")
                    .collect()
            } else {
                Self::codex_rows(rng, rows, &own)
                    .split_once('\n')
                    .map(|(_, rest)| rest.to_owned())
                    .unwrap_or_default()
            }
        }

        /// Many rows at once: a file past the parse cache's checked windows.
        fn grow(&mut self, rng: &mut Rng) {
            let Some(path) = self.pick_file(rng) else {
                return;
            };
            let rows = 40 + rng.below(40);
            let text = self.more_rows(rng, &path, rows);
            OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap()
                .write_all(text.as_bytes())
                .unwrap();
        }

        /// The same content under a new path: renamed in its folder, or moved
        /// to another project folder, or between live and archived sessions.
        fn rename(&mut self, rng: &mut Rng) {
            let Some(from) = self.pick_file(rng) else {
                return;
            };
            self.made += 1;
            let dir = if from.starts_with(&self.claude) {
                self.claude
                    .join("projects")
                    .join(format!("p{}", rng.below(4)))
            } else {
                self.codex.join(if rng.chance(50) {
                    "sessions"
                } else {
                    "archived_sessions"
                })
            };
            fs::create_dir_all(&dir).unwrap();
            let to = if rng.chance(50) {
                dir.join(from.file_name().unwrap())
            } else {
                dir.join(format!("moved{}.jsonl", self.made))
            };
            if to == from || to.exists() {
                return;
            }
            fs::rename(&from, &to).unwrap();
            for file in &mut self.files {
                if *file == from {
                    file.clone_from(&to);
                }
            }
        }

        /// Deleted and written again under the same name at once - one digit
        /// changed in the middle, a row added - as an editor or a sync tool
        /// replaces a file. On NTFS the new file keeps the old one's creation
        /// time; on Unix it may get the old inode number.
        fn recreate(&mut self, rng: &mut Rng) {
            let large: Vec<PathBuf> = self
                .files
                .iter()
                .filter(|path| fs::metadata(path).is_ok_and(|meta| meta.len() > 3 * 4096))
                .cloned()
                .collect();
            let path = if large.is_empty() {
                match self.pick_file(rng) {
                    Some(path) => path,
                    None => return,
                }
            } else {
                rng.pick(&large).clone()
            };
            let mut bytes = fs::read(&path).unwrap();
            let (low, high) = if bytes.len() > 3 * 4096 {
                (4097, bytes.len() - 4097)
            } else {
                (0, bytes.len())
            };
            let from = low + rng.below((high - low) as u64) as usize;
            if let Some(offset) = bytes[from..high].iter().position(u8::is_ascii_digit) {
                let at = from + offset;
                bytes[at] = if bytes[at] == b'9' {
                    b'1'
                } else {
                    bytes[at] + 1
                };
            }
            let text = self.more_rows(rng, &path, 1);
            bytes.extend_from_slice(text.as_bytes());
            fs::remove_file(&path).unwrap();
            fs::write(&path, bytes).unwrap();
        }

        fn append(&mut self, rng: &mut Rng) {
            if rng.chance(15) {
                let path = self.config.join(ledger::LEDGER_FILE);
                let rows = 1 + rng.below(3);
                let text = Self::ledger_rows(rng, rows);
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .unwrap()
                    .write_all(text.as_bytes())
                    .unwrap();
                return;
            }
            let Some(path) = self.pick_file(rng) else {
                return;
            };
            let rows = if path.starts_with(&self.claude) {
                1
            } else {
                1 + rng.below(3)
            };
            let text = self.more_rows(rng, &path, rows);
            // Now and then half a row, finished by a later append.
            let text = if rng.chance(15) {
                text[..text.len() / 2].to_owned()
            } else {
                text
            };
            OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap()
                .write_all(text.as_bytes())
                .unwrap();
        }

        fn pick_file(&self, rng: &mut Rng) -> Option<PathBuf> {
            (!self.files.is_empty()).then(|| rng.pick(&self.files).clone())
        }

        fn delete(&mut self, rng: &mut Rng) {
            if let Some(path) = self.pick_file(rng) {
                fs::remove_file(&path).unwrap();
                self.files.retain(|file| *file != path);
            }
        }

        fn truncate(&mut self, rng: &mut Rng) {
            if let Some(path) = self.pick_file(rng) {
                let text = fs::read(&path).unwrap();
                let cut = rng.below(text.len() as u64) as usize;
                fs::write(&path, &text[..cut]).unwrap();
                self.bump(&path);
            }
        }

        /// The same bytes rewritten with one counter changed: a file of the
        /// same size whose content differs.
        fn rewrite(&mut self, rng: &mut Rng) {
            if let Some(path) = self.pick_file(rng) {
                let text = fs::read_to_string(&path).unwrap_or_default();
                let digit = rng.below(10).to_string();
                let changed = text.replacen(char::is_numeric, &digit, 1);
                fs::write(&path, changed).unwrap();
                self.bump(&path);
            }
        }

        /// Rewritten in place - the same file opened for writing, truncated
        /// and written again, not deleted - one digit changed in the middle
        /// and a row added, as a program that rewrites a log in place would.
        fn rewrite_longer(&mut self, rng: &mut Rng) {
            let large: Vec<PathBuf> = self
                .files
                .iter()
                .filter(|path| fs::metadata(path).is_ok_and(|meta| meta.len() > 3 * 4096))
                .cloned()
                .collect();
            let path = if large.is_empty() {
                match self.pick_file(rng) {
                    Some(path) => path,
                    None => return,
                }
            } else {
                rng.pick(&large).clone()
            };
            let mut bytes = fs::read(&path).unwrap();
            let (low, high) = if bytes.len() > 3 * 4096 {
                (4097, bytes.len() - 4097)
            } else {
                (0, bytes.len())
            };
            let from = low + rng.below((high - low) as u64) as usize;
            if let Some(offset) = bytes[from..high].iter().position(u8::is_ascii_digit) {
                let at = from + offset;
                bytes[at] = if bytes[at] == b'9' {
                    b'1'
                } else {
                    bytes[at] + 1
                };
            }
            let text = self.more_rows(rng, &path, 1);
            bytes.extend_from_slice(text.as_bytes());
            let mut file = OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&path)
                .unwrap();
            file.write_all(&bytes).unwrap();
        }

        /// A copy of a file's first rows in another file: copied messages,
        /// or an archived prefix of a Codex session.
        fn copy(&mut self, rng: &mut Rng) {
            let Some(from) = self.pick_file(rng) else {
                return;
            };
            let text = fs::read_to_string(&from).unwrap_or_default();
            let lines: Vec<&str> = text.lines().collect();
            let keep = 1 + rng.below(lines.len().max(1) as u64) as usize;
            self.made += 1;
            let to = from.with_file_name(format!("copy{}.jsonl", self.made));
            fs::write(&to, lines[..keep.min(lines.len())].join("\n") + "\n").unwrap();
            self.files.push(to);
        }

        fn prices(&mut self, rng: &mut Rng) {
            let override_path = self.config.join("pricing.toml");
            let map = self.config.join("litellm-prices.json");
            match rng.below(4) {
                0 => {
                    let rate = 1 + rng.below(9);
                    fs::write(
                        &override_path,
                        format!(
                            "version=1\ncurrency=\"USD\"\nunits=\"USD-per-million-tokens\"\n[[models]]\nprovider=\"anthropic\"\nmodel=\"claude-opus-4-6\"\ninput=\"{rate}\"\noutput=\"{}\"\ncache_read=\"0.5\"\ncache_write=\"6\"\n",
                            rate * 5
                        ),
                    )
                    .unwrap();
                }
                1 => {
                    let _ = fs::remove_file(&override_path);
                }
                2 => {
                    let rate = 1 + rng.below(9);
                    fs::write(
                        &map,
                        format!(
                            r#"{{"claude-kept-test-1":{{"litellm_provider":"anthropic","input_cost_per_token":{rate}e-06,"output_cost_per_token":{rate}e-05,"cache_read_input_token_cost":1e-07,"cache_creation_input_token_cost":1e-06}},"gpt-kept-test-1":{{"litellm_provider":"openai","input_cost_per_token":2e-06,"output_cost_per_token":8e-06}}}}"#
                        ),
                    )
                    .unwrap();
                    self.bump(&map);
                }
                _ => {
                    let _ = fs::remove_file(&map);
                }
            }
        }

        /// Moves a rewritten file's modification time on, as any later write
        /// would: a same-size rewrite within one clock tick is the one change
        /// no stamp can see, for the parse cache as for this.
        fn bump(&mut self, path: &Path) {
            self.clock += 1;
            let when = SystemTime::now() + Duration::from_secs(self.clock);
            OpenOptions::new()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(when)
                .unwrap();
        }
    }

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-09-20T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    /// The report a full build gives from the files as they are on disk,
    /// with no cache of any kind: a fresh configuration directory holding
    /// copies of the ledger and the price files, and every history file read
    /// whole. Printed with `Debug` (every field, those JSON leaves out
    /// included), the fresh directory's name replaced by the real one.
    fn reference(
        history: &History,
        options: &UsageOptions,
        query: &Query,
    ) -> Result<String, String> {
        let fresh = tempfile::tempdir().unwrap();
        for name in [ledger::LEDGER_FILE, "pricing.toml", "litellm-prices.json"] {
            let from = history.config.join(name);
            if let Ok(meta) = fs::metadata(&from) {
                let to = fresh.path().join(name);
                fs::copy(&from, &to).unwrap();
                OpenOptions::new()
                    .write(true)
                    .open(&to)
                    .unwrap()
                    .set_modified(meta.modified().unwrap())
                    .unwrap();
            }
        }
        let mut options = options.clone();
        options.query.no_cache = true;
        let full = statistics_full(
            fresh.path(),
            &Config::default(),
            &options,
            query,
            now(),
            false,
        )
        .map_err(|error| error.to_string())?;
        let quoted = |path: &Path| {
            let debug = format!("{path:?}");
            debug[1..debug.len() - 1].to_owned()
        };
        Ok(format!("{full:#?}")
            .replace(&quoted(fresh.path()), &quoted(&history.config))
            .replace(
                &fresh.path().display().to_string(),
                &history.config.display().to_string(),
            ))
    }

    fn assert_same(what: &str, expected: &str, actual: &str) {
        if expected != actual {
            let at = expected
                .lines()
                .zip(actual.lines())
                .position(|(a, b)| a != b)
                .unwrap_or(0);
            let window = |text: &str| {
                text.lines()
                    .skip(at.saturating_sub(8))
                    .take(16)
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            panic!(
                "{what} differs from a cacheless build at line {at}\n--- reference\n{}\n--- {what}\n{}",
                window(expected),
                window(actual)
            );
        }
    }

    /// The kept report, and the full build a run falls back to (which reads
    /// through the parse cache), each against [`reference`]. The reference
    /// is worked out first and touches none of the history's caches, so a
    /// stale parse cache cannot make it wrong in the same way. Returns what
    /// the kept run did, or `None` where it built in full instead.
    fn compare(history: &History, options: &UsageOptions) -> Option<&'static str> {
        let config = Config::default();
        let query = Query::new(&options.query, true, options.window, now()).unwrap();
        let reference = reference(history, options, &query);
        let kept = statistics(&history.config, &config, options, &query, now(), false);
        let notes = take_notes();
        let full = statistics_full(&history.config, &config, options, &query, now(), false);
        match (&reference, &full) {
            (Ok(reference), Ok(full)) => {
                assert_same("full build", reference, &format!("{full:#?}"))
            }
            (Err(_), Err(_)) => {}
            _ => panic!(
                "reference {:?}, full build {:?}",
                reference.as_ref().err(),
                full.as_ref().err()
            ),
        }
        match (reference, kept) {
            (Ok(reference), Some(kept)) => {
                assert_same("kept report", &reference, &format!("{kept:#?}"));
                notes.last().copied()
            }
            (Err(error), Some(_)) => panic!("full build failed ({error}) but kept answered"),
            (_, None) => None,
        }
    }

    fn claude_message(
        session: &str,
        message: &str,
        request: &str,
        at: &str,
        output: u64,
    ) -> String {
        serde_json::json!({
            "type": "assistant", "timestamp": at, "sessionId": session, "requestId": request,
            "message": {"id": message, "model": "claude-sonnet-4-5-20250929", "stop_reason": "end_turn",
                "usage": {"input_tokens": 3, "output_tokens": output,
                    "cache_read_input_tokens": 10, "cache_creation_input_tokens": 2}}
        })
        .to_string()
            + "\n"
    }

    /// One message copied into a second transcript of another session (a
    /// resumed or forked conversation) is counted once: the two files are
    /// one component, and stay one as either grows.
    #[test]
    fn a_message_in_two_transcripts_is_counted_once_as_either_grows() {
        let history = History::new();
        let dir = history.claude.join("projects").join("p");
        fs::create_dir_all(&dir).unwrap();
        let first = dir.join("a.jsonl");
        let second = dir.join("b.jsonl");
        fs::write(
            &first,
            claude_message("sa", "msg-shared", "req-1", "2026-09-01T00:00:00Z", 10),
        )
        .unwrap();
        fs::write(
            &second,
            claude_message("sb", "msg-other", "req-2", "2026-09-02T00:00:00Z", 20),
        )
        .unwrap();
        let options = history.options();
        assert_eq!(compare(&history, &options), Some("rebuilt"));
        // The copy arrives in the second file: it now shares a message with
        // the first, whose component was kept.
        OpenOptions::new()
            .append(true)
            .open(&second)
            .unwrap()
            .write_all(
                claude_message("sb", "msg-shared", "req-3", "2026-09-03T00:00:00Z", 10).as_bytes(),
            )
            .unwrap();
        assert_eq!(compare(&history, &options), Some("updated"));
        assert_eq!(compare(&history, &options), Some("unchanged"));
        // And the first grows on its own.
        OpenOptions::new()
            .append(true)
            .open(&first)
            .unwrap()
            .write_all(
                claude_message("sa", "msg-new", "req-4", "2026-09-04T00:00:00Z", 30).as_bytes(),
            )
            .unwrap();
        assert_eq!(compare(&history, &options), Some("updated"));
        let config = Config::default();
        let query = Query::new(&options.query, true, None, now()).unwrap();
        let kept = statistics(&history.config, &config, &options, &query, now(), false).unwrap();
        assert_eq!(kept.records, 3);
        assert_eq!(kept.deduplicated_records, 0);
    }

    /// One set of options a report may be asked with: a zone, and a grouping,
    /// window, bound, filter or source, now and then two of them.
    fn random_options(history: &History, rng: &mut Rng) -> UsageOptions {
        let mut options = history.options();
        options.query.timezone = rng.pick(&ZONES).to_string();
        for _ in 0..1 + u64::from(rng.chance(30)) {
            match rng.below(12) {
                0 => options.daily = true,
                1 => options.monthly = true,
                2 => options.window = Some(CalendarWindow::Monthly),
                3 => options.window = Some(CalendarWindow::Weekly),
                4 => options.window = Some(CalendarWindow::Yearly),
                5 => {
                    options.query.since = Some(
                        rng.pick(&["2026-08-30", "2026-10-04", "2026-09-01"])
                            .to_string(),
                    );
                }
                6 => {
                    options.query.until = Some(
                        rng.pick(&["2026-10-04", "2026-11-01", "2026-09-21T00:00:00Z"])
                            .to_string(),
                    );
                }
                7 => options.query.filter_model = Some(rng.pick(&CLAUDE_MODELS).to_string()),
                8 => options.query.filter_agent = Some(*rng.pick(&[Agent::Claude, Agent::Codex])),
                9 => options.query.filter_profile = Some(rng.pick(&["work", "home"]).to_string()),
                _ => {
                    options.query.source = vec![rng.pick(&["claude", "codex", "alc"]).to_string()];
                }
            }
        }
        // A window and an explicit bound together are refused; keep one.
        if options.window.is_some() {
            options.query.since = None;
            options.query.until = None;
        }
        options
    }

    /// The property: over many random histories and changes - appends (half
    /// rows included), new files, deletions, truncations, same-size
    /// rewrites, copied messages and archived prefixes across files, renames
    /// and moves across folders, files deleted and written again under the
    /// same name or rewritten in place longer (changed in the middle), the
    /// ledger joining Claude's records, records on period boundaries and
    /// across daylight-saving changes, zones, groupings, windows, bounds,
    /// filters, price overrides and LiteLLM map changes - the kept report,
    /// and the full build through the parse cache, always equal a build with
    /// no cache at all.
    #[test]
    fn kept_statistics_equal_a_full_build_through_random_histories() {
        let mut runs = BTreeMap::<&str, u64>::new();
        for seed in 1..=12_u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
            let mut history = History::new();
            for _ in 0..6 {
                history.new_file(&mut rng);
            }
            let mut options = history.options();
            for step in 0..30 {
                let change = rng.below(17);
                match change {
                    0..=3 => history.append(&mut rng),
                    4 | 5 => history.new_file(&mut rng),
                    6 => history.delete(&mut rng),
                    7 => history.truncate(&mut rng),
                    8 => history.rewrite(&mut rng),
                    9 => history.copy(&mut rng),
                    10 => history.prices(&mut rng),
                    11 => history.rename(&mut rng),
                    12 => history.recreate(&mut rng),
                    13 => history.grow(&mut rng),
                    14 => history.rewrite_longer(&mut rng),
                    _ => options = random_options(&history, &mut rng),
                }
                eprintln!("seed {seed} step {step}: change {change}");
                let what = compare(&history, &options).unwrap_or("full");
                *runs.entry(what).or_default() += 1;
                // The same inputs again: from the kept result as it stands.
                if step % 3 == 0 {
                    let again = compare(&history, &options).unwrap_or("full");
                    assert_eq!(again, "unchanged", "seed {seed} step {step}");
                    *runs.entry(again).or_default() += 1;
                }
            }
        }
        // Most runs must have answered from kept results, not by falling
        // back, or this test would prove nothing.
        eprintln!("kept runs: {runs:?}");
        let total: u64 = runs.values().sum();
        assert!(
            runs.get("full").copied().unwrap_or(0) * 10 < total,
            "{runs:?}"
        );
        assert!(
            runs.get("updated").copied().unwrap_or(0) > total / 4,
            "{runs:?}"
        );
    }

    // --- One test per thing that must invalidate a kept result -------------

    /// A history of a few files, kept once: the start of each test below.
    fn kept_history(seed: u64) -> (History, Rng, UsageOptions) {
        let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let mut history = History::new();
        for _ in 0..5 {
            history.new_file(&mut rng);
        }
        let options = history.options();
        assert_eq!(compare(&history, &options), Some("rebuilt"));
        assert_eq!(compare(&history, &options), Some("unchanged"));
        (history, rng, options)
    }

    fn slots(history: &History) -> Vec<PathBuf> {
        slot_files(&native_cache::cache_dir(&history.config))
    }

    #[test]
    fn an_appended_transcript_updates_only_its_component() {
        let (mut history, mut rng, options) = kept_history(101);
        let path = history.files[0].clone();
        let own = path.file_stem().unwrap().to_str().unwrap().to_owned();
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all((History::claude_row(&mut rng, &own) + "\n").as_bytes())
            .unwrap();
        history.bump(&path);
        assert_eq!(compare(&history, &options), Some("updated"));
        assert_eq!(compare(&history, &options), Some("unchanged"));
    }

    #[test]
    fn a_new_deleted_or_truncated_file_updates() {
        let (mut history, mut rng, options) = kept_history(102);
        history.new_file(&mut rng);
        assert_eq!(compare(&history, &options), Some("updated"));
        history.delete(&mut rng);
        assert_eq!(compare(&history, &options), Some("updated"));
        history.truncate(&mut rng);
        assert_eq!(compare(&history, &options), Some("updated"));
        assert_eq!(compare(&history, &options), Some("unchanged"));
    }

    #[test]
    fn a_same_size_rewrite_with_a_new_time_updates() {
        let (mut history, mut rng, options) = kept_history(103);
        history.rewrite(&mut rng);
        assert_eq!(compare(&history, &options), Some("updated"));
    }

    #[test]
    fn a_ledger_change_updates() {
        let (history, mut rng, options) = kept_history(104);
        let rows = History::ledger_rows(&mut rng, 2);
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(history.config.join(ledger::LEDGER_FILE))
            .unwrap()
            .write_all(rows.as_bytes())
            .unwrap();
        assert_eq!(compare(&history, &options), Some("updated"));
        assert_eq!(compare(&history, &options), Some("unchanged"));
    }

    /// Other options are another kept result; the first stays usable.
    #[test]
    fn other_options_keep_their_own_result() {
        let (history, _, options) = kept_history(105);
        let variants = {
            let mut daily = options.clone();
            daily.daily = true;
            let mut zone = options.clone();
            zone.query.timezone = "Asia/Kathmandu".to_owned();
            let mut since = options.clone();
            since.query.since = Some("2026-08-30".to_owned());
            let mut model = options.clone();
            model.query.filter_model = Some("claude-opus-4-6".to_owned());
            let mut source = options.clone();
            source.query.source = vec!["codex".to_owned()];
            [daily, zone, since, model, source]
        };
        for variant in &variants {
            assert_eq!(compare(&history, variant), Some("rebuilt"));
            assert_eq!(compare(&history, variant), Some("unchanged"));
        }
        assert_eq!(compare(&history, &options), Some("unchanged"));
        assert_eq!(slots(&history).len(), 1 + variants.len());
    }

    /// The machine's zone can change with no file changing: never kept.
    #[test]
    fn the_local_zone_is_never_kept() {
        let history = History::new();
        let mut options = history.options();
        options.query.timezone = "local".to_owned();
        assert_eq!(compare(&history, &options), None);
        assert!(slots(&history).is_empty());
    }

    #[test]
    fn a_price_override_change_rebuilds() {
        let (history, _, options) = kept_history(106);
        fs::write(
            history.config.join("pricing.toml"),
            "version=1\ncurrency=\"USD\"\nunits=\"USD-per-million-tokens\"\n[[models]]\nprovider=\"anthropic\"\nmodel=\"claude-opus-4-6\"\ninput=\"7\"\noutput=\"35\"\ncache_read=\"0.5\"\ncache_write=\"6\"\n",
        )
        .unwrap();
        assert_eq!(compare(&history, &options), Some("rebuilt"));
        assert_eq!(compare(&history, &options), Some("unchanged"));
    }

    /// LiteLLM's map prices a model with no curated price; a new map is
    /// another book.
    #[test]
    fn a_litellm_map_change_rebuilds_when_the_map_prices_something() {
        let history = History::new();
        let dir = history.claude.join("projects").join("p");
        fs::create_dir_all(&dir).unwrap();
        let row = claude_message("s", "m1", "r1", "2026-09-01T00:00:00Z", 10)
            .replace("claude-sonnet-4-5-20250929", "claude-kept-test-1");
        fs::write(dir.join("a.jsonl"), row).unwrap();
        let map = history.config.join("litellm-prices.json");
        let write_map = |rate: u32| {
            fs::write(
                &map,
                format!(
                    r#"{{"claude-kept-test-1":{{"litellm_provider":"anthropic","input_cost_per_token":{rate}e-06,"output_cost_per_token":{rate}e-05}}}}"#
                ),
            )
            .unwrap();
        };
        write_map(1);
        let options = history.options();
        assert_eq!(compare(&history, &options), Some("rebuilt"));
        assert_eq!(compare(&history, &options), Some("unchanged"));
        write_map(3);
        let mut history = history;
        history.bump(&map);
        assert_eq!(compare(&history, &options), Some("rebuilt"));
        assert_eq!(compare(&history, &options), Some("unchanged"));
        fs::remove_file(&map).unwrap();
        assert_eq!(compare(&history, &options), Some("rebuilt"));
    }

    /// A corrupt, cut short or foreign file is not used, and is replaced.
    #[test]
    fn a_damaged_or_foreign_kept_file_is_rebuilt() {
        let (history, _, options) = kept_history(107);
        let path = slots(&history).pop().unwrap();
        let good = fs::read(&path).unwrap();
        let mut flipped = good.clone();
        let middle = flipped.len() / 2;
        flipped[middle] ^= 0x40;
        fs::write(&path, &flipped).unwrap();
        assert_eq!(compare(&history, &options), Some("rebuilt"));
        fs::write(&path, &good[..good.len() - 7]).unwrap();
        assert_eq!(compare(&history, &options), Some("rebuilt"));
        // Another build's file with a valid checksum: the same version, other
        // sources (the last character of the build's hash differs).
        let build = native_cache::BUILD.as_bytes();
        let at = good
            .windows(build.len())
            .position(|window| window == build)
            .unwrap()
            + build.len()
            - 1;
        let mut foreign = good.clone();
        foreign[at] = if foreign[at] == b'0' { b'1' } else { b'0' };
        let body = foreign.len() - 32;
        let checksum = Sha256::digest(&foreign[..body]);
        foreign[body..].copy_from_slice(&checksum);
        fs::write(&path, &foreign).unwrap();
        assert_eq!(compare(&history, &options), Some("rebuilt"));
        // Another key's file under this key's name.
        let mut daily = options.clone();
        daily.daily = true;
        assert_eq!(compare(&history, &daily), Some("rebuilt"));
        let other = slots(&history)
            .into_iter()
            .find(|other| *other != path)
            .unwrap();
        fs::copy(&other, &path).unwrap();
        assert_eq!(compare(&history, &options), Some("rebuilt"));
        assert_eq!(compare(&history, &options), Some("unchanged"));
    }

    /// `--no-cache` uses no kept result and drops them all.
    #[test]
    fn no_cache_drops_every_kept_result() {
        let (history, _, options) = kept_history(108);
        let mut daily = options.clone();
        daily.daily = true;
        compare(&history, &daily);
        assert_eq!(slots(&history).len(), 2);
        let mut no_cache = options.clone();
        no_cache.query.no_cache = true;
        let full = statistics_at(&history.config, &Config::default(), &no_cache, now(), false);
        assert!(full.is_ok());
        assert!(take_notes().is_empty(), "--no-cache used a kept result");
        assert!(slots(&history).is_empty());
    }

    /// The bound on kept results is per build: another build's - a hub
    /// still running the version before `alc update` - is left byte for byte
    /// while it is used, and goes only once unused for
    /// `OTHER_BUILD_UNUSED` (or past `MAX_SLOTS` of its own).
    #[test]
    fn a_build_only_pushes_out_its_own_kept_results() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let now = std::time::SystemTime::now();
        let slot = |name: &str, build: &[u8], age_hours: u64| {
            let mut bytes = MAGIC.to_vec();
            put_u64(&mut bytes, FORMAT_VERSION);
            put_bytes(&mut bytes, build);
            bytes.extend_from_slice(name.as_bytes());
            let path = dir.join(format!("{FILE_PREFIX}{name}.v{FORMAT_VERSION}.bin"));
            fs::write(&path, &bytes).unwrap();
            fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(now - Duration::from_secs(age_hours * 3600))
                .unwrap();
            (path, bytes)
        };
        let ours = native_cache::BUILD.as_bytes();
        let mine: Vec<_> = (0..MAX_SLOTS + 2)
            .map(|at| slot(&format!("{at:016}"), ours, at as u64))
            .collect();
        // Older than all of this build's, but another build's and in use.
        let theirs = slot("1111111111111111", b"0.0.0+another", 48);
        let gone = slot("2222222222222222", b"0.0.0+another", 15 * 24);
        bound_slots(dir, &mine[0].0, now);
        for (at, (path, _)) in mine.iter().enumerate() {
            assert_eq!(path.exists(), at < MAX_SLOTS, "{}", path.display());
        }
        assert_eq!(fs::read(&theirs.0).unwrap(), theirs.1);
        assert!(!gone.0.exists());
    }

    /// At most [`MAX_SLOTS`] kept results; the least recently used go.
    #[test]
    fn kept_results_are_bounded_least_recently_used_first() {
        let (history, _, options) = kept_history(109);
        let first = slots(&history).pop().unwrap();
        for day in 1..=MAX_SLOTS {
            // Older than any other, and then used again: it stays.
            compare(&history, &options);
            let mut since = options.clone();
            since.query.since = Some(format!("2026-08-{day:02}"));
            assert_eq!(compare(&history, &since), Some("rebuilt"));
            std::thread::sleep(Duration::from_millis(20));
        }
        let kept = slots(&history);
        assert_eq!(kept.len(), MAX_SLOTS);
        assert!(kept.contains(&first));
        let mut oldest = options.clone();
        oldest.query.since = Some("2026-08-01".to_owned());
        assert_eq!(compare(&history, &oldest), Some("rebuilt"));
    }

    /// Reports with different options asked at once of one configuration
    /// directory - a hub and a terminal, say - each equal a build with no
    /// cache, leave no temp file behind, and keep at most [`MAX_SLOTS`]
    /// kept results however many option sets went by.
    #[test]
    fn runs_at_once_with_different_options_each_give_their_reference() {
        let (mut history, mut rng, options) = kept_history(111);
        let config = Config::default();
        for round in 0..4_u64 {
            history.append(&mut rng);
            history.new_file(&mut rng);
            let variants: Vec<UsageOptions> = (0..5)
                .map(|variant| {
                    let mut options = options.clone();
                    match variant {
                        0 => {}
                        1 => {
                            options.daily = true;
                            options.query.timezone = "Australia/Lord_Howe".to_owned();
                        }
                        2 => options.window = Some(CalendarWindow::Weekly),
                        3 => options.query.source = vec!["codex".to_owned()],
                        _ => options.query.since = Some(format!("2026-09-{:02}", round + 1)),
                    }
                    options
                })
                .collect();
            let history = &history;
            let config = &config;
            let variants = &variants;
            let results: Vec<(usize, String)> = std::thread::scope(|scope| {
                let handles: Vec<_> = (0..variants.len() * 2)
                    .map(|thread| {
                        let options = &variants[thread % variants.len()];
                        scope.spawn(move || {
                            let report =
                                statistics_at(&history.config, config, options, now(), false)
                                    .unwrap();
                            (thread % variants.len(), format!("{report:#?}"))
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| handle.join().unwrap())
                    .collect()
            });
            for (variant, report) in results {
                let options = &variants[variant];
                let query = Query::new(&options.query, true, options.window, now()).unwrap();
                let expected = reference(history, options, &query).unwrap();
                assert_same(
                    &format!("round {round} variant {variant}"),
                    &expected,
                    &report,
                );
            }
        }
        let dir = native_cache::cache_dir(&history.config);
        let strays: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(strays.is_empty(), "temp files left behind: {strays:?}");
        let kept = slots(&history).len();
        assert!((2..=MAX_SLOTS).contains(&kept), "{kept} kept results");
    }

    /// A transcript whose content changed with its size and time put back -
    /// the one change no stamp sees - is repaired by `--no-cache`. A kept
    /// run that read before the repair and saves after it (a hub's) would
    /// write what it worked out from the stale data: from the kept result it
    /// read, or, with none, from the parse cache. It must save nothing, and
    /// the next run must equal a build with no cache.
    #[test]
    fn a_kept_run_that_read_before_a_repair_saves_nothing_after_it() {
        for from_kept in [true, false] {
            let (history, mut rng, options) = kept_history(112);
            let dir = history.claude.join("projects").join("p0");
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join("stale.jsonl");
            fs::write(
                &path,
                claude_message("sz", "msg-stale", "req-stale", "2026-09-05T00:00:00Z", 10),
            )
            .unwrap();
            assert_eq!(compare(&history, &options), Some("updated"));
            let query = Query::new(&options.query, true, options.window, now()).unwrap();
            let before = reference(&history, &options, &query).unwrap();

            let modified = fs::metadata(&path).unwrap().modified().unwrap();
            let text = fs::read_to_string(&path).unwrap();
            fs::write(
                &path,
                text.replace("\"output_tokens\":10", "\"output_tokens\":19"),
            )
            .unwrap();
            OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(modified)
                .unwrap();
            assert_ne!(before, reference(&history, &options, &query).unwrap());
            if from_kept {
                // The ledger changed too, so the run has something to save -
                // and, reading no history file, opens no parse cache: only
                // the kept result it read tells it a repair came between.
                let rows = History::ledger_rows(&mut rng, 2);
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(history.config.join(ledger::LEDGER_FILE))
                    .unwrap()
                    .write_all(rows.as_bytes())
                    .unwrap();
            } else {
                // No kept result: the run reads every file, the stale one
                // from the parse cache.
                for slot in slots(&history) {
                    fs::remove_file(slot).unwrap();
                }
            }

            // The repair runs while that run is between reading and saving.
            let config_dir = history.config.clone();
            let repair_options = {
                let mut options = options.clone();
                options.query.no_cache = true;
                options
            };
            set_before_save(Box::new(move || {
                statistics_at(
                    &config_dir,
                    &Config::default(),
                    &repair_options,
                    now(),
                    false,
                )
                .unwrap();
            }));
            let config = Config::default();
            statistics(&history.config, &config, &options, &query, now(), false).unwrap();
            take_notes();
            assert!(
                slots(&history).is_empty(),
                "a result from before the repair was kept"
            );
            assert_eq!(compare(&history, &options), Some("rebuilt"));
            assert_eq!(compare(&history, &options), Some("unchanged"));
        }
    }

    /// A kept run that both reads and saves while a `--no-cache` repair is
    /// under way - after it dropped the kept results, before it rewrote the
    /// parse caches - saves what it worked out from the stale parse cache
    /// with nothing yet to tell it so. The repair drops it when it is done.
    #[test]
    fn a_kept_result_saved_during_a_repair_does_not_outlive_it() {
        let (history, _, options) = kept_history(113);
        let dir = history.claude.join("projects").join("p0");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("stale.jsonl");
        fs::write(
            &path,
            claude_message("sy", "msg-stale", "req-stale", "2026-09-05T00:00:00Z", 10),
        )
        .unwrap();
        assert_eq!(compare(&history, &options), Some("updated"));
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        let text = fs::read_to_string(&path).unwrap();
        fs::write(
            &path,
            text.replace("\"output_tokens\":10", "\"output_tokens\":19"),
        )
        .unwrap();
        OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        let config = Config::default();
        let query = Query::new(&options.query, true, options.window, now()).unwrap();
        let mut no_cache = options.clone();
        no_cache.query.no_cache = true;
        // `statistics_at` with `--no-cache`, step by step, and the other run
        // in the middle.
        forget(&history.config);
        statistics(&history.config, &config, &options, &query, now(), false).unwrap();
        take_notes();
        assert!(
            !slots(&history).is_empty(),
            "the run in the middle kept nothing"
        );
        statistics_full(&history.config, &config, &no_cache, &query, now(), false).unwrap();
        forget_repaired(&history.config);
        assert_eq!(compare(&history, &options), Some("rebuilt"));
    }

    /// A repair whose final step cannot get a parse cache's lock in time
    /// (another run holds it) still drops every kept result.
    #[test]
    fn a_repair_that_cannot_get_the_locks_still_drops_kept_results() {
        let (history, _, _) = kept_history(114);
        assert!(!slots(&history).is_empty());
        let lock = native_cache::lock_path(&native_cache::path_of(&history.config, Source::Codex));
        let _held =
            crate::file_lock::FileLock::acquire_timeout(&lock, Duration::from_secs(5)).unwrap();
        let started = std::time::Instant::now();
        forget_repaired_within(&history.config, Duration::from_millis(200));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(
            slots(&history).is_empty(),
            "a kept result outlived the repair"
        );
    }

    /// The LiteLLM stamp's re-save of a kept result read before a repair,
    /// written after it, must not bring that result back.
    #[test]
    fn a_stamp_re_save_after_a_repair_writes_nothing() {
        let history = History::new();
        let dir = history.claude.join("projects").join("p");
        fs::create_dir_all(&dir).unwrap();
        let row = claude_message("s", "m1", "r1", "2026-09-01T00:00:00Z", 10)
            .replace("claude-sonnet-4-5-20250929", "claude-kept-test-1");
        fs::write(dir.join("a.jsonl"), row).unwrap();
        fs::write(
            history.config.join("litellm-prices.json"),
            r#"{"claude-kept-test-1":{"litellm_provider":"anthropic","input_cost_per_token":1e-06,"output_cost_per_token":1e-05}}"#,
        )
        .unwrap();
        let options = history.options();
        assert_eq!(compare(&history, &options), Some("rebuilt"));
        let path = slots(&history).pop().unwrap();
        // What the run read, before the repair.
        let bytes = fs::read(&path).unwrap();
        let at = Slot::parse(&bytes, &key_in(&bytes)).unwrap().live_at;
        let mut no_cache = options.clone();
        no_cache.query.no_cache = true;
        statistics_at(&history.config, &Config::default(), &no_cache, now(), false).unwrap();
        assert!(slots(&history).is_empty());
        // And its re-save, after it.
        let query = Query::new(&options.query, true, options.window, now()).unwrap();
        let universe = Universe::new(&history.config, &Config::default(), &options, &query);
        relive(&bytes, at, None, &path, &history.config, &universe);
        assert!(
            slots(&history).is_empty(),
            "the re-save brought back a kept result"
        );
    }

    /// A kept result priced with LiteLLM's map by a run that fetched the
    /// map could not name the map it read; the first run after names it, so
    /// that later ones need not load and check three megabytes again.
    #[test]
    fn a_kept_result_learns_the_map_it_was_priced_with() {
        let history = History::new();
        let dir = history.claude.join("projects").join("p");
        fs::create_dir_all(&dir).unwrap();
        let row = claude_message("s", "m1", "r1", "2026-09-01T00:00:00Z", 10)
            .replace("claude-sonnet-4-5-20250929", "claude-kept-test-1");
        fs::write(dir.join("a.jsonl"), row).unwrap();
        fs::write(
            history.config.join("litellm-prices.json"),
            r#"{"claude-kept-test-1":{"litellm_provider":"anthropic","input_cost_per_token":1e-06,"output_cost_per_token":1e-05}}"#,
        )
        .unwrap();
        let options = history.options();
        assert_eq!(compare(&history, &options), Some("rebuilt"));
        let path = slots(&history).pop().unwrap();
        let live = |bytes: &[u8]| Slot::parse(bytes, &key_in(bytes)).unwrap().live;
        let named = live(&fs::read(&path).unwrap());
        assert!(matches!(named, Some(Some(_))), "{named:?}");
        // What a run that fetched the map keeps: no name for it.
        let bytes = fs::read(&path).unwrap();
        let at = Slot::parse(&bytes, &key_in(&bytes)).unwrap().live_at;
        let query = Query::new(&options.query, true, options.window, now()).unwrap();
        let universe = Universe::new(&history.config, &Config::default(), &options, &query);
        relive(&bytes, at, None, &path, &history.config, &universe);
        assert_eq!(live(&fs::read(&path).unwrap()), None);
        assert_eq!(compare(&history, &options), Some("unchanged"));
        assert_eq!(
            live(&fs::read(&path).unwrap()),
            named,
            "the map was not named"
        );
        assert_eq!(compare(&history, &options), Some("unchanged"));
    }

    /// The key a kept file says it was written under.
    fn key_in(bytes: &[u8]) -> [u8; 32] {
        let mut cursor = Cursor { bytes, at: 0 };
        cursor.take(MAGIC.len()).unwrap();
        cursor.u64().unwrap();
        cursor.bytes().unwrap();
        cursor.take(32).unwrap().try_into().unwrap()
    }

    /// A file that cannot be read is read again on every run, never taken
    /// as unchanged.
    #[cfg(windows)]
    #[test]
    fn an_unreadable_file_is_read_again_every_run() {
        use std::os::windows::fs::OpenOptionsExt;
        let (mut history, mut rng, options) = kept_history(110);
        let path = history
            .files
            .iter()
            .find(|path| path.starts_with(&history.claude))
            .unwrap()
            .clone();
        // Changed, so that it has to be read (an unchanged file is answered
        // from the parse cache, by a full build too).
        let own = path.file_stem().unwrap().to_str().unwrap().to_owned();
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all((History::claude_row(&mut rng, &own) + "\n").as_bytes())
            .unwrap();
        history.bump(&path);
        {
            // No sharing: nothing else can open it while this is held.
            let _held = OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&path)
                .unwrap();
            assert_eq!(compare(&history, &options), Some("updated"));
            assert_eq!(compare(&history, &options), Some("updated"));
        }
        assert_eq!(compare(&history, &options), Some("updated"));
        assert_eq!(compare(&history, &options), Some("unchanged"));
    }
}
