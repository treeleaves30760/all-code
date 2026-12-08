# Roadmap

What should be built next, in order. Finished work leaves this file; its record is the
development changelog.

## Now: the macOS and Linux front follows updates (work package 22, open)

Being built on `wp/unix-front-refresh`, not merged. On macOS and Linux the front (the `alc` on
`PATH`) used to stay the binary the first installation put there, so a fix to what the front
does itself never reached an existing install. Now every activation on Unix - online `update`,
`update --from`, the installer's `__install`, and finishing a pending activation - also
replaces the front with a copy of the generation it activates, under `publish.lock`: only a
front that hashes to what `front.json` records and is not a symbolic link, never with a
generation older (by version) than the front; staged in the front's own directory (mode 0755,
flushed, hashed), one rename over it, the directory flushed, then `front.json`. A refresh
killed after staging leaves a stray `.alc-front-*` directory that the next refresh removes;
killed after the rename, `read_front`'s existing rule (the front is the active generation's
copy under the old record) writes the record. A front that cannot be replaced leaves the
activation standing, with one line saying so; the next activation tries again. Rollback
leaves the front (the newest copy it has been). Ordinary commands are unchanged: they never
read `front.json` or hash the front. Windows is unchanged. The Unix tests run only in CI.

What it leaves: the refresh is done by the code that makes the update, so `alc update` from
3.5.0 or earlier *to* the release with this does not refresh the front; the update after it
does, and so does that release's installer. Asking the newly activated generation to refresh
the front itself would close that gap. A front that is the resolved target of a symbolic link
(a package manager's store) is the install's own front by the same rule the first install
uses, and is replaced like any other; a read-only store fails softly. Nothing here has been
run by hand on Linux or macOS.

On `main` since 2026-12-08 (work package 21), not yet in a release: **a damaged active
generation is repaired by `alc update`**, or by running the installer again, with no folder
deleted by hand. Before, every command, `alc update`, `alc doctor` and the installer itself
stopped at the damaged generation ("generation executable checksum mismatch", or "existing
generation metadata does not match the payload" when its manifest named another version), and
`doctor` said to delete the generation folder. Now a front whose active generation fails its
check runs `update` and `doctor` itself and refuses every other command with that advice;
`update` treats a damaged installation as not up to date, and installing its release (or a newer
one) replaces a generation that fails its check - a changed, truncated or missing executable, a
missing, unreadable or disagreeing manifest, a missing directory - with a complete verified copy:
staged in full beside it, the damaged directory renamed aside, the copy renamed in, all under
`publish.lock`. A generation that verifies is never written (bytes and times checked); a file
that cannot be read for another reason (access denied, held by a scanner) is an error, not
damage. A crash at each step is finished by the next run (`ALC_PUBLISH_CRASH`, debug builds),
which also removes the stages and replaced copies a crash leaves. A process running the damaged
executable keeps running (Windows renames a directory holding a running image); its copy goes at
a later update. Two repairs, or a repair and an update, are serialised by the lock. An update
still never downgrades: if the latest release is older than the damaged one, it says which
release to install (`--check` says the same). A newer release over a damaged one sets the damaged
generation aside (rename, then removal once nothing runs it) and keeps the one before it for
`--rollback`. A pending `activation.json` naming a damaged generation no longer blocks the repair:
with an installation to fall back on it is abandoned, said. Whether the front may run a command
is decided after clap has parsed it, not on a scan of the raw words. A linked `.alc` or
`generations` is refused as a link, before anything is listed or swept through it. The same rule
holds for development and standalone binaries pinned under the config's `runtime/.alc`
(`materialize_exe`): a damaged pinned copy is replaced at the next spawn, where it used to be
refused. Also: `agents::pi`'s tests read `PI_CODING_AGENT_DIR` through a pure `config_path` and
a per-thread path, as `agents::kimi` does.

**3.5.0** was released on 2026-12-08. It ships work packages 16 to 20 (pull requests #86, #87,
#88, #90 and #91), described below until the next pass moves them out of this file.

Released in 3.5.0 (work package 20): **two more tests that
failed once each are steady**, neither for alc's sake. The screen watcher's idle test counted a
condition variable's spurious return as a wake; the watcher did no work on it (it looked at its
flag and waited again), and the wait is now a `wait_while`, so a spurious return never reaches
the count (`a_spurious_return_from_the_wait_is_not_a_wake`). The bridge observer test's stand-in
server took a request that arrived after one second for `local_net`'s probe; it now tells them
apart by what arrives (`the_stand_in_tells_a_slow_request_from_a_probe`).

Released in 3.5.0 (work package 19): **every connection gives
its place under `max_connections` back before its client can see it end.** Work package 18 had
moved the release ahead of the close, but a client that reads an answer by its length, as a
browser does, has it before the close: on GitHub's Windows runner the test client did exactly
that, asked for a list socket at once, and was refused "too many connections" for the slot the
answer still held (shown by delaying the release under test: the general slot, not the list
budget). Each connection now holds a `Place` (an ordinary slot, or a place in the list budget)
given back once, just before the last piece of an answer that closes the connection, before a
WebSocket's closing frame or shutdown (closed by the page, by the hub when a session ends, on a
missed pong or a stalled write), and before refusing a token, an unknown session, a full list
budget or a bad origin. The list budget keeps its meaning. One test per kind fails without it.
A thread that gave its place back early is still writing its last piece (up to 64 KiB, each write
bounded by 30 s), so such threads have a bound of their own (`max_connections`, at least two);
one that finds it full keeps its place until it ends, and connection threads stay bounded
however a client reads (`clients_that_stall_on_the_last_piece_hold_a_bounded_number_of_threads`).
Two `web_watch` tests that failed under load were the tests' own races, now closed: one took the
first noticed change (the new folder) for the last (its file), the other let the watch's own
thread notice a change before the test's check could.

Released in 3.5.0 (work package 18): **the unit tests that
failed now and then are steady**, each cause shown rather than guessed. One was alc's own: the
thread serving a connection closed it before giving its slot under `max_connections` back, so a
client that asked again the moment it saw the close could be refused "too many connections"; the
slot is now released first (`a_connection_that_has_ended_no_longer_holds_its_slot` fails without
it). The rest were tests: the idle-watcher test took "500 ms after the first read" as idle; the
`kimi` tests shared the process's `ALC_KIMI_CONFIG` (now a per-thread path under test, the
variable read through a tested pure function in production), as `remote::settings`' token race
test shared `ALC_REMOTE_OPERATOR` without its lock; and the held-file test expected the patience
where the message rightly says the time alc waited (a save waits at most its 3 s patience plus
one try's file-system time, traced under load). 30 runs one at a time and 30 in parallel, all
clean.

Released in 3.5.0 (work package 17): **an idle page sends no
periodic request.** Measured in `scripts/bench/baseline/README.md` (work package 17):

- The page's folder is pushed: the hub sends `{"t":"web","rev":…}` on the list socket after the
  first list and whenever the folder's revision moves, and the page fetches `/api/web` only
  then, at boot, and when the tab is seen again. A change through the hub reaches another page
  in 7.7 ms median (was 1.6 s, up to 4 s); a file saved by hand in 33 ms on Windows, where the
  hub watches the folder with `ReadDirectoryChangesW` (was 1.4 s, up to 4 s). Elsewhere, and on
  Windows where the folder cannot be watched, the hub walks it every 500 ms. Nothing is watched
  or walked while no page holds a list socket. The frame carries the revision only. Without a
  push (no socket, an older hub) the page polls every 4 s while seen, as before.
- The open file's 4 s look is answered `304` with no body while the file's size and time are
  unchanged (`files::stamp`), and the page redraws nothing.
- Account cards' "resets in" countdowns tick on the usage marker's one-second clock.

Operated in a headed Chrome as well as measured headless: an idle seen page made no request in
85 s, and a change in another tab or on disk reached operator and viewer tabs in 7-29 ms.

Released in 3.5.0 (work package 16):

- **alc supports Codex CLI 0.171.0 or newer** (the owner's rule, 2026-12-07: follow Codex
  forward as it gains models, do not carry old releases; upgrading is `codex update`). The
  minimum is `agents::codex::MINIMUM_VERSION`; `alc doctor` marks an older Codex's row with a
  warning naming both versions and `codex update`, and changes nothing else. Launching is not
  gated. Seen with the real Codex CLI 0.174.0: its row reads as before, with
  no warning; the warning itself has only been seen with stand-ins.
- **`zip` 8.6 → 9.7.3**, one source line (`ZipFile::name` now returns a `Result`). It superseded
  Dependabot's pull request #85.

Raise the minimum, in the same pass, whenever alc starts to depend on something a newer Codex
brings: a model in the shipped catalog that an older Codex cannot run, a screen layout the page
reads, a flag alc passes. The declared client version alc tells chatgpt.com
(`CODEX_CLIENT_VERSION_FLOOR`, 0.173.0) is a different number and need not move with it.

## Before that: the 20x work

The owner's target was "about 20x more responsive, with no feature removed". That work shipped
as **3.3.0** on 2026-12-05 (pull request #82). What was built, how it was measured and every
number are in `scripts/bench/baseline/README.md` and the 3.3.0 release notes, and the table of
work packages this section used to hold is in this file's history (`916ee1b`).

In short, on the development machine (Windows 11, a process start costs about 7 ms): ordinary
commands 62-72 ms → 8-12 ms (two processes → one, 78.6 MB → 0 read per command); `alc usage`
on a 2.8 GiB synthetic set 5.8 s → 118 ms when nothing changed; `alc doctor` 3.15 s → 56 ms; a
model change is on the page in 9 ms, where 3.2.0 never showed it; the session list is pushed
instead of polled; the terminal on the page keeps up under a flood; the Usage tab asks nothing
while hidden; the Send button submits. So 20x is reached where alc's own work was the cost
(`usage`, `doctor`, the page) and about 7x where the cost is the process itself: an ordinary
command is now within 1 ms of starting any process at all on that machine.

What that work left unfinished, besides the list under Next:

- **`--mux`:** one `pairmux` process per batch of page input remains until pairmux offers a
  long-lived input client.
- **`alc doctor`** still makes two `codex` shim calls, five processes each.
- **One process per command is Windows on local NTFS only.** On ReFS (Dev Drive), FAT, exFAT,
  network and removable drives alc still starts two.
- **`apiKeyHelper`:** the second process is Claude Code's own `cmd /d /s /c`; there is nothing
  of alc's left to remove.
- **`/model` on a real screen:** seen with the real Codex CLI (0.171.0 and 0.174.0, plain and
  `--mux`). A real Claude Code screen is still owed; only the owner may run it.
- **The local gate now runs CI's compiler** (Rust 1.100.1 since 2026-12-07; the whole gate was
  clean on `main` at 3.4.0 with it, and the 1.88 MSRV check runs locally too). It is still not
  CI: the machine's toolchain is `windows-gnu` where CI's Windows jobs use MSVC, and Linux and
  macOS are only type-checked here, so a branch is still not ready before CI has run on it.
- **Linux and macOS** were first linked and tested by CI on that pull request (all green);
  nothing there has been timed or operated by hand.

## Next

- **Left by work package 21 (generation repair):** seen on Windows only; Linux and macOS are
  type-checked, not run (the directory rename and the exec path there are untested at run time).
  Not repaired: a damaged *front* (`stable front checksum mismatch` still stops an update or
  reinstall), an `active.json` that cannot be read (it fails closed: an unknown schema may be a
  newer alc's), and `--rollback` while the active generation is damaged (refused, with the
  advice to repair first). On Unix a front older than this change cannot run `update` for a
  damaged install; the installer can (work package 22, under Now, makes the Unix front follow
  updates from the release after it). When the front runs `update` or `doctor` for a damaged
  install it runs its own compiled code, which may be older (on Unix, until an update has
  refreshed it, the first version installed); `doctor` says so in one line, leaves out the hub and
  background-session rows (they would describe the front's runtime scope) and does not finish
  stale Claude Code default records. The version the downgrade rule (and the rule for
  finishing a pending activation) compares with is the generation's own manifest's when the
  generation verifies by itself - only `active.json`'s record is wrong - and otherwise
  `active.json`'s: when the executable itself is damaged, a wrong, higher version there still
  makes the refusal name a release that may not exist (nothing verifiable records the version
  of a damaged executable). A generation whose record alone was wrong is kept untouched when a
  newer release replaces it, but is then neither a rollback target nor ever removed (about 90 MB
  left behind, and a verified rollback target lost): offering the copy's own manifest record as
  `previous` would keep the rollback. In that same case the front's refusal and `doctor` name the
  version from `active.json` while `update` and `--rollback` name the copy's own manifest's
  (cosmetic; one source for both would do). A repair interrupted between its two renames leaves no generation
  directory for that moment: a command started then is refused with the repair advice and runs
  nothing; the next run publishes it. Linux's `renameat2(RENAME_EXCHANGE)` would close that
  window there; Windows has no directory exchange.
- **Left by work package 19:** a connection refused because every slot is in use is answered
  `503` without its request being read, so on Windows the client may get a reset (10053/10054)
  instead of the `503`: the page retries either way, but sees a failed connection rather than
  "too many connections". Reading the head first (bounded by the head timeout) would fix it at
  the cost of the accept thread waiting on a slow client. A kept-alive connection holds its slot
  after its answer by design, only while half the slots are free.
- **Left by work package 17:** the periodic walk of the page's folder is not cheap on Windows
  (723 µs a walk with ten mods, 87 ms a minute at 500 ms: more than one polling page cost); it
  runs only where `ReadDirectoryChangesW` cannot be had (a missing folder, a share that
  refuses), and on Unix, where it has not been timed. On Linux, inotify through `libc` (already
  a dependency) would make it free; macOS would need kqueue per directory or FSEvents. Not seen:
  a phone, a proxy or tunnel that refuses WebSockets (the fallback is unit-tested only), Linux
  and macOS at run time. While a page is open the hub holds a handle on `web/` (every sharing
  mode granted), so the folder itself cannot be renamed or removed until the page closes; its
  files can. The open file's tag is size and modification time: a rewrite to the same size
  within the file system's time resolution would be missed until the next change.
- **Left by work package 12, for the owner to confirm or undo:** an empty `HOME`/`APPDATA`
  counts as unset; the permission label follows what the screen shows even when alc set the
  mode at launch; the hub's "fell behind" repair keeps the scrollback. And what it could not
  see: a list socket refused for its own budget (the page should fall back to its 5 s poll),
  mods' `sessions` events in a hidden tab, and the list state after a hub restart are covered
  by unit tests only; the verification cache's rule was not run on a real FAT, exFAT or network
  volume; two real hubs or bridges were not raced (stand-ins hold the lock in the tests).
- **Smaller things work package 12 left:** where the front's stamp cannot be trusted (not
  local NTFS), a front that only needs `front.json` still waits out the back-off, now a minute.
  `usage --no-cache` removes every build's kept results, not only its own. A usage cache file
  per build means up to four per source on disk for 14 days after updates. `ALC_RELINK_FAIL`
  is a test seam in debug builds only.
- **Terminal flow control (WP11a) has been measured headless and operated in one headed
  Chrome at full speed, where it never engages.** Not seen by eye: a stretch on a really slow
  machine or phone (only Chrome's 4x CPU throttle), and a hidden tab's return (the browser tool
  cannot hide a tab; the headless run does). Open points: while a visible page is behind, output
  that scrolled past is not in its scrollback (one marker says how much; the hub's history has
  it); in an unbroken flood a typed key's echo scrolls away between two screens; the thresholds
  (256 KiB in flight, 1 MiB for 1 s, 8 MiB, 150 ms) were chosen from one machine; a reconnect's
  first screen still clears the scrollback when the page was not behind. `terminal-load.mjs`
  still counts the full-screen case's renders twice (`renders_per_s`), and with 4x throttle its
  flood load lasts 300 s because every echo times out.
- **The relink after an update now waits for the next ordinary command** (WP11b): calls that
  something waits on (`claude-credential`, `mcp`, `bridge serve`, `hub start --foreground`)
  leave it. Until the user types any `alc` command after an update, ordinary commands still go
  through the stale front (two processes). The list of global options that take a value in
  `front::waited_on` is written out by hand; a misread only moves the relink to another
  command, but tie it to the argument parser if that list grows.
- **Left by work package 13 (usage when hidden):** really hidden tabs were seen once, in one
  headed Chrome on Windows (another tab in front, and the window minimised); not seen: a
  phone's background tab, a window hidden only by another window over it, a page the browser
  froze and thawed, a laptop's sleep. `usage-return.mjs` still simulates hiding. A cold return still waits one
  full rebuild for fresh figures - on a real machine the slowest vendor's answer - because the
  hub builds nothing while no page asks; what the page shows meanwhile is the hub's newest
  report, marked "Not current". Mods get the `usage` event only from the ordinary answer, so a
  mod sees nothing until that rebuild lands. The quota-meter example reads `generated_at` by
  the browser's clock (`alc.api` hides the `x-alc-age` header); give mods the age if a second
  one needs it.
- **Left by work package 14:** the send button's Enter was checked with the real Codex 0.171.0
  and 0.174.0 (plain and `--mux`) and a Codex-like stand-in; Claude Code and the other agents were not run
  (an Enter 30-150 ms after a paste is what they get from a person, but it is unseen). The
  bounds (30 ms after the echo, 150 ms of quiet, 1 s at most) rest on one Codex build's ~100 ms
  burst window: re-check them when Codex changes its paste handling. When no echo is seen the
  Enter still goes after 1 s, so a send pressed while the agent shows a dialog answers that
  dialog with its default; the person pressing it has the terminal in view, which is why it
  stays, but nothing unattended may use `alc.submit` on that assumption. The status-line model
  reading rests on the layout 0.171 and 0.174 share. A framed fit was
  measured in headless Chrome only (the reviewer's harness, six window sizes).
- **The list push has only been measured in headless Chrome and operated in one headed Chrome on
  the development machine.** Not seen: a phone, another browser, and the 50 s dead-socket rule
  after a real sleep and resume (unit-tested only).
- **Run the gate on real Linux and macOS.** `scripts/check-unix.ps1` type-checks and lints the
  Linux build from Windows (clean as of 2026-12-04), but nothing Unix has been linked or run
  here: the process identity's Linux half (`/proc/<pid>/stat`), the usage cache's `FileId`
  (device, inode, birth time), the digest record's stamp, the cache locations and the bounded
  pairmux runner's Unix stubs. The macOS half of the process identity (`proc_pidinfo`) has
  never even been compiled - the target is not installed on the development machine.
- **The front's proof of what it is running is trusted only on a fixed NTFS disk**
  (`runtime::front::runs_as`). Everywhere else - ReFS, so every Windows 11 Dev Drive; FAT and
  exFAT; network shares; removable media - a command takes the second process again (about
  twice the start-up time, always correct). Repeat the rename experiment on a ReFS volume
  (does `QueryFullProcessImageNameW` follow a rename of the running image there?) and accept
  ReFS if it holds.
- **Differences under about 2 ms on `alc usage` cannot be attributed on the development
  machine.** Builds of one tree that differ only by an unused function measured up to 2 ms
  apart on the unchanged state (code layout). To judge a change of that size, compare stage
  times and I/O counts (`GetProcessIoCounters`), not end-to-end medians; a kept stage-timing
  switch for benchmarks would make that repeatable.
- **A development build hashes its whole executable on every run** (`generation_scope`, 9.4 ms
  of the 117 ms unchanged run in every benchmark here). Installed builds do not pay it; either
  benchmark an installed layout or cache that hash for development builds too.
- **Fixed waits left alone on purpose:** `publish.lock`'s 30 s in `materialize_exe`, and
  `bridge stop`'s "did not stop within ten seconds". Give them the same treatment if either is
  seen to run out.
- **Why a rename is sometimes refused is still not known** (not reproduced in 20,000 tries);
  the retry treats the symptom.
- **Ask pairmux for a long-lived input client** (`send --stdin-stream`, or `mcp serve` sending
  in-process with a `--socket`). pairmux 1.10.0 has none that keeps exact bytes, so input still
  costs one process per batch. With one, the queue's delivery function is the only thing to swap.
- **Why the first `--share --mux` after a reboot once hung with no word** is still not known
  (not reproduced). Every pairmux step is now bounded and logged to the hub's `hub.log`, so the
  next occurrence says which step it was. A lead to check against that log: pairmux unpacks an
  unsigned helper (`pairmux-muxd-<hash>.exe`, 8.9 MB) into `%TEMP%\alc-mux\run`, and the first
  run of it after a boot may be held by an antivirus scan.
- **Read Claude Code's permission mode from its transcript** if the JSONL records it (not yet
  checked). The chip now says "at launch" wherever the screen cannot tell, and Claude Code's
  default mode shows nothing on screen, so a transcript reading would turn the `?` after a
  cycle back to `ask` into a known mode. The same question for Codex's rollout files.
- **A `--mux` terminal whose agent died but whose mirror pairmux could not stop** keeps an
  attached terminal open until the mirror ends; the relay used to let go of it on its 250 ms
  tick once the exit was recorded. Only reachable when `pairmux kill` fails.
- **What is left of `usage`'s time after kept statistics** (WP8, 240,000 records, 6,000 files).
  Unchanged (118 ms) is now mostly finding the files: the walk ~45 ms and one attribute call per
  file ~45 ms. Directory listings cannot replace the per-file call on Windows - a listing showed 6
  bytes for a file holding 5,007 through an open handle - but a faster walk (`FindFirstFileExW`
  with large fetch; a C# walk took 23–31 ms) is worth trying. Changed (260 ms) adds opening and
  rewriting both parse caches (~30 ms each, 22 MB) to read four files: an index into the parse
  cache, or appending to it instead of rewriting it, would take most of that. Uncached runs
  (849 ms) still price every record with a cloned `PriceSource` and several `String`s; the
  estimates could borrow, and Claude's merge could stop cloning every id.
  Since 2026-12-04 an uncached run also hashes every byte it reads (the keyed SipHash-1-3 a
  later resume is checked against): about +25 ms of 855 ms on the same data.
- **Kept statistics are rebuilt once a day per range for the hub's usage history** (its `since`
  is a date, and the key holds the resolved range), and on every LiteLLM map refresh when a
  record needs the map. Both are a full read of the parse caches, as before WP8.
- **`--timezone local` is never kept**: the machine's zone can change with no file changing.
  Keying it by the zone's resolved name would make it keepable.
- **A loopback server with a full listen backlog is now reported absent** where Windows used to
  retry for 2 s (`src/local_net.rs` turns SYN retries off for loopback only). Hundreds of
  unaccepted connections on a local model server is not a state anyone has reported; revisit if
  one does. The same module relies on ureq's `unversioned` resolver API: re-check it when ureq
  moves past 3.5.
- **Each local-server request now opens one extra, empty connection** (the loopback probe in
  `local_net::LoopbackFirst`) before ureq's own. Harmless to Ollama, llama.cpp, vLLM and the
  bridge; it goes away if ureq ever accepts a pre-connected socket.
- **`doctor` still pays for two `codex` shim calls** (ten processes under mise). They already
  run side by side (`doctor::Probes::start`, checked in WP8), so the wait is one shim call, not
  two. Ask Codex for version and login state in one call if it ever offers one, or resolve the
  shim once and call the real binary - only where the environment the shim would set up is
  known to be identical.
- **Benchmarks that use `--mux` need a short `PAIRMUX_TMPDIR`**: a socket path over about 100
  bytes keeps pairmux from starting, and the scratch directories the bench scripts make are
  longer than that. Have the scripts set one.
- **`scripts/bench/model-latency.mjs` can report a negative `output_ms`** (seen in its Ctrl-C
  test; looks older than the 2026-12-04 changes). Find which stamp is taken out of order.

## Decided against

- **Vendoring xterm's WebGL renderer, for now** (the owner, 2026-12-05: not yet) (`@xterm/addon-webgl@0.19.0`, the one that
  pairs with the `@xterm/xterm@6.0.0` in `VENDOR.lock`; `lib/addon-webgl.js` is 247,535 bytes;
  nothing was downloaded). On this machine the DOM renderer is enough (a 305x74 screen repainted
  30 times a second: 18.7 ms a frame, echo 37-41 ms). With Chrome's CPU throttled 4x, standing in
  for a slower machine, the same case gives 9.3 frames a second, 289 long tasks and a 1.65 s
  keypress echo. The DOM renderer would stay as the fallback. Since WP11a the page falls back
  to showing the hub's screen every 150 ms in that case (echo 72 ms median, 311 ms p95), so the
  slow machine is usable without it; WebGL would give it smooth repaints instead of 6.7 a second.
- **Chasing 20x on ordinary commands** (`--version`, `sessions`, `hub status`, `config path`, …).
  Measured on a healthy machine (2026-12-04): 62 ms → 8 ms, and 8 ms is within 1 ms of starting
  any process at all here (7.4 ms). alc's own share went from about 55 ms to under 1 ms. Going
  further means not starting a process — a resident client — which is a different product shape
  and not worth it for commands a person types. The 20x effort goes where alc still owns the
  time: the page's model update, `doctor`, `usage`.
- **Turning the remote page into a herdr-style agent workspace inside alc** (the unmerged
  `feat/workspaces` branch: workspaces, layouts, plugins, a Vue rewrite). It makes alc too
  large and competes with the page's own studio (themes, mods, layouts). That layer is being
  built as a separate tool, pondlet, which uses alc only as one optional way to launch an agent.
  The branch stays as a source to port from. *(Proposed by the maintainer's assistant; the
  owner has agreed alc should not grow this way but has not yet said the branch is retired.)*

## Later, unordered

- Let state hooks that alc injects into Claude Code call whatever reporter the environment
  names, so tools above alc (pondlet) can receive agent state without alc knowing them.
