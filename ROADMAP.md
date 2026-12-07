# Roadmap

What should be built next, in order. Finished work leaves this file; its record is the
development changelog.

## Now: work package 18, awaiting review (branch `wp/steady-tests`)

The unit tests that failed now and then, each with its cause shown, not guessed:

- **A connection's slot outlived the connection (a product fault).** The thread serving a
  connection closed it, then gave its slot under `max_connections` back; a client that asked
  again the moment it saw the close - after a refusal, or a request answered with
  `Connection: close` - could be refused "too many connections". The slot is now released
  before the socket is closed (`server::serve`). Shown by
  `a_connection_that_has_ended_no_longer_holds_its_slot`, which makes the serving thread slow
  to give the slot back and fails without the fix; it is what failed
  `a_list_socket_does_not_take_a_slot_from_requests`.
- **The idle-watcher test measured catching up (a test fault).** The stand-in prints its
  console title and its line in two bursts; the test took "500 ms after the first read" as idle,
  so a line held back by a loaded machine was counted as idle work. It now waits until the line
  is on the screen and the watcher has read it and sleeps, and still demands zero reads and
  wake-ups for 1.5 s, with the watcher's pacing naps made 400 ms late on purpose. The watcher
  itself does nothing while a session is idle.
- **The `kimi` tests shared the process's `ALC_KIMI_CONFIG` (a test fault).** One test pointed
  it at a temporary file and deleted it while the others read it unlocked. Tests now get the
  path per thread; production still reads the variable or `~/.kimi/config.toml`, through a pure
  function that is tested on its own. No test reads the real `~/.kimi/config.toml` any more.
- The same fault in `remote::settings`: the token race test read `ALC_REMOTE_OPERATOR` without
  the lock the override test holds; it takes it now.
- **The held-file test expected the patience where the message says the time waited (a test
  fault).** "Another program kept … open for 0.3s" after a 0.2 s patience is right: the message
  says how long alc really waited, to a tenth of a second. Traced under load, every pause slept
  what it asked; what runs past the patience is the last try, started before it ran out, whose
  refused rename alone took 15-88 ms on the loaded machine (0 ms idle). So a save waits at most
  its patience (3 s) plus one try's file-system time, never an extra pause. The test now demands
  a time no shorter than the patience and no longer than the call took.

Left open by this package:

- **When a WebSocket ends, its socket is shut down before its slot is given back** (`drive`
  shuts it to stop the reader thread). What a user could see: with every connection in use, a
  page whose session socket just closed and that reconnects at once can be refused one attempt
  and retry after its back-off. Fixing it means handing the slot to `drive` without breaking
  the list budget's accounting.
- `agents::pi` sets `PI_CODING_AGENT_DIR` in one test while others read it unlocked; the
  readers only compute a path and assert nothing on it, so it cannot fail a test today. The
  same per-thread path would remove it.

On `main` since 2026-12-08 and not yet in a release (work package 17): **an idle page sends no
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

Also on `main` and not yet in a release (work package 16):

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

- **A damaged active generation cannot be repaired by reinstalling over it** ("existing
  generation metadata does not match"); `doctor` has to tell the user to delete the generation
  folder first. Give `update`/install a repair path.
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
