# Roadmap

What should be built next, in order. Finished work leaves this file; its record is the
development changelog.

## Now: make everything about 20x more responsive, with no feature removed

The target is the owner's. Two things decide how a command feels: what alc itself does, and how
many processes it starts — on Windows a process start can cost from tens of milliseconds to
seconds. So the work is measured two ways: milliseconds, and processes started per action.
Baselines and the harness live in `scripts/bench/`.

| # | Work | State |
|---|---|---|
| 2 | The page learns of a session's model, name and permission changes at once (today the model shown never changes after launch) | integrated in this tree and operated in Chrome with a stub agent (the card shows the new model 71 ms after Enter, with no poll; 9 ms median since WP7, measured with model-latency.mjs). Seen with the real Codex CLI (0.171.0 and 0.174.0, 2026-12-05, plain and `--mux`): after `/model` the header and the card show the new model in the next screenshot. Still owed: a real Claude Code screen, which only the owner may run |
| 3 | `--mux`: no `pairmux` process per browser keystroke; far fewer `peek` polls; fewer spawns per session create | integrated in this tree. One process per batch remains until pairmux offers a long-lived input client |
| 4 | Hub: stop rebuilding every card each second; conditional `/api/web` and `/api/sessions`; wake output writers on data instead of every 40 ms; serve the usage report stale while refreshing; cache static assets and keep connections alive | integrated in this tree; seen in Chrome (polls answer 304 until something changes) |
| 5 | `alc usage`: a per-file cache of extracted records, tail reads of append-only files, a parallel cold read, indexed prices, parallel account fetches, and kept statistics (WP8: the finished totals per component of files that share an identifier, so an unchanged run reads nothing and a changed one reads only what changed). Today it re-reads 42 GB and takes three minutes | integrated in this tree (real histories 186 s → 5–8 s warm, 16.5 s uncached; synthetic 240,000 records 5.8 s base → 118 ms unchanged, 260 ms after a few files grew, 849 ms uncached; identical output) |
| 6 | `alc doctor`: run checks side by side, stop spawning `codex` twice (a shim costs five processes a call), reuse the `pairmux version` answer. Today 40 s | integrated in this tree (29 s → 13 s, same output). What remains is two `codex` shim calls, five processes each |
| 7 | Stop hashing the executable five times per command (91 MB): verify once, then trust size + modification time + file identity until one changes | integrated in this tree (78.6 MB → 0 read per command) |
| 8 | One process per command instead of two: remove the front → generation re-exec, and teach update to replace the front (the installed front is frozen at 2.2.0, so without that no dispatch fix reaches a user). Touches update and rollback: the front becomes a hard link to the active generation and recognises itself; every other case keeps today's spawn | integrated in this tree as a verified copy rather than a link (2 → 1 process per command, measured on the integrated binary). Windows only |
| 9 | Sharing and credentials: point `apiKeyHelper` at the executable without `cmd` in between; one `pairmux version` check across client and hub; ~~local model probes side by side; a short connect timeout for stale hub files~~ | the struck part is integrated in this tree (WP7): probes were already side by side; the slow part was Windows retrying a refused loopback connect for 2 s, now asked without SYN retries (`src/local_net.rs`) for local model servers, the hub's control record and the bridge's remembered port. `apiKeyHelper` (WP11b): nothing to remove - alc already writes the pinned generation's executable with no shell of its own; the second process is Claude Code's own `cmd /d /s /c` (it runs the helper through a shell: 2 processes and 20.3 ms against 1 and 9.8 ms, read from the installed binary's strings, not run). One `pairmux version` across client and hub (WP11b): integrated - the first `--mux` create on a new hub 2 → 1, later creates were already 1 |
| 10 | The page: push session-list changes instead of polling every 5 s; pause polling in hidden tabs; a WebGL renderer for heavy repaints, falling back to DOM | the list push is integrated in this tree (a second socket, `/ws?list=1`; a new, renamed or ended session is on the page in 8.5-14.6 ms median, 17 ms worst, where the poll took 4.3-4.8 s; no `/api/sessions` request while idle, seen or hidden; a 30 s check over the same socket and a 5 s poll when the socket is down) and operated in Chrome. The timers are audited (`baseline/README.md`, "work package 10"). No terminal change shipped: the DOM renderer holds on this machine. **WebGL waits for the owner** - see Next |

| 11 | What work package 10 and the list below left: page-side flow control for terminal output (11a); process identity for the hub's records, `apiKeyHelper` with no shell of ours in between, one pairmux version check, the relink kept out of helper calls (11b) | 11b integrated in this tree (a recycled PID is no longer taken for the hub; a helper call after an update reads 2.4 KB instead of copying and hashing the executable). 11a integrated in this tree: the page hands xterm at most 256 KiB it has not parsed, and when it falls behind it stops parsing and shows the hub's screen (a new `{"t":"screen"}` request) at most every 150 ms until output slows, leaving one marker line in the scrollback for the whole stretch. With Chrome throttled 4x: a hidden flood no longer reaches xterm's 50 MB discard limit (0 MB held, current 31 ms after return, 26.8 s before); a visible flood leaves 1 marker; the full-screen repaint case echoes a key in 72 ms median (1.68 s before) and the page's screen equals the hub's. Unthrottled nothing changes: no screen is asked for, a 3000-line burst arrives whole, echo 14 ms under a flood |
| 12 | What an independent read of the whole uncommitted tree against `origin/main` found (three read-only reviewers; `../changelogs/2026-12-05.md`): a failed relink that blocks its own repair, update and rollback for 24 h; a hub or bridge start that fails at once in a race the old code waited out; the verification cache and the pairmux version cache trusting stamps some file systems cannot back (12a). `alc hub sessions` printing a different table; the list socket taking a slot ordinary requests need; a missed wake-up in the list push; the page's list state surviving a hub restart; the hub's usage report up to 5 min old where it was 60 s; two builds wiping each other's usage cache; cache entries never aged out (12b) | integrated in this tree. Usage output re-checked byte for byte against `origin/main` after it (16 cases, 6 cache states). `alc sessions` prints `origin/main`'s table again; a report older than 60 s is never served (at 61 s `/api/usage` 2 ms and the 30-day history 150-210 ms on the 2.9 GB synthetic set, no accounts) |
| 13 | The usage pane asks nothing while the tab is hidden, says how current its figures are, and is current again as fast as the hub can build | accepted 2026-12-05; in 3.3.0. Seen in a really hidden tab (a headed Chrome driven by raw DevTools Protocol, no focus or visibility emulation, one run on a shared machine): no usage request in 200 s behind another tab, in 150 s minimised, or in 100 s on the page's Session tab; on return "Not current" within 1 ms, the requests within 1 ms, fresh figures in 0.76-0.97 s (the real vendors' answers); after 20 s hidden the hub's kept report counted as current again in 8 ms. Measured before that with a stand-in: no usage request while hidden (base: one report and one history a minute). Back to visible, measured with `usage-return.mjs` (debug builds, a stand-in vendor answering in 800 ms, simulated hiding, spawn 16.7 ms median): the old figures marked "Not current" in 0.5 ms (base never marked them); fresh figures 809 ms median after a return past the hub's minute (the vendor's 800 ms; base 1.3-815 ms, depending on whether its hidden poll had kept the hub warm), 6.5 ms after a short one (base 1-2 ms, unmarked). The history is now asked beside the report rather than after its answer |
| 14 | What the reviewer found operating the page against the real Codex CLI 0.171.0 (blocks the release): the send button never pressed Enter, and an Enter right behind a paste is a line break to Codex; a Codex session showed no model until `/model` (0.171 dropped the header line alc read); the session rail scrolled sideways; a plain session's framed grid could be drawn taller than its frame, the last row cut in half | accepted 2026-12-05; in 3.3.0. Operated again in Chrome on the release build against the real Codex CLI 0.174.0, plain and `--mux`: the send button and Ctrl+Enter submit, the model shows from the start, the rail and the last row are whole. Send: the hub presses Enter once the agent has the text (its echo and a 30 ms pause, or 150 ms of quiet, at most 1 s after the text); with the real Codex the Enter went about 30 ms after the echo, 170-200 ms after the click, plain and `--mux`. Model: read from Codex 0.171's status line from the start, one spelling for id and display name. Rail: the column and the rail's splitter no longer overflow it. Fit: a fit remembers the font sizes that fitted and overflowed, so whole-pixel cells can no longer make it oscillate |

Each item ships with the test or benchmark that would catch it regressing.

What the baseline says (`scripts/bench/baseline/`, measured 2026-12-04): for every ordinary
command alc's own work is 10–80 ms; the rest is process creation, paid twice because of the
re-exec. So 20x is reachable in alc itself for `usage` and `doctor`; for the others alc can
give about 2x, and the remainder is the machine's process-creation cost. The harness reports
processes started per command so that this stays visible on a fast machine too.

Re-measured on the healthy machine the same day (`baseline/README.md`; a spawn costs 7 ms):
ordinary commands 62–72 ms → 8–12 ms (about 7.5x, 2 → 1 process, 78.6 MB → 0 read); new is
within 1 ms of a bare `hostname.exe`, so 20x is below the cost of starting any process. `usage`
on a 2.8 GiB synthetic set 6.3 s → 1.7 s (3.7x), `doctor` 3.15 s → 1.53 s (2.1x), the WebSocket
output path 47 ms → 0.23 ms (200x), and a model change now reaches the page in about 0.1 s where
base never showed it.

Work package 7 the same day (`baseline/README.md`, "work package 7"): a model change reaches the
page in 9 ms median (104 ms before; the screen watcher now wakes on output instead of a 150 ms
clock, at the same read rate under a stream and no wake-ups when idle); `doctor` with the default
Ollama profile and no Ollama 1.54 s → 56 ms (24.6x on the 2.1x above), as fast as with the profile
disabled, and a launch on a local profile with its server down 1.52 s → 12 ms; `usage` warm
1.65 s → 1.47 s. The page's first load was never slower than base (one noisy sample): median of
repeated loads 6.7 ms base, 4.7 ms now.

Work package 8 the same evening (`baseline/README.md`, "work package 8"; spawn 6.8 ms): `usage` on
the synthetic set keeps its finished statistics. Nothing changed: 5.87 s base → 1.48 s before →
118 ms (49.6x base, 12.5x before). Two transcripts and a rollout grown and one added: 5.84 s →
1.50 s → 260 ms (22.5x). No kept statistics (parse cache only): 5.81 s → 1.48 s → 657 ms; nothing
cached: 5.82 s → 1.71 s → 849 ms. The hub's usage history with nothing in memory: 5.19 s → 1.02 s
→ 98 ms unchanged, 293 ms changed. Output byte-identical to base in all 16 cases and 6 states.

## Next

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
- **The owner decides: vendor xterm's WebGL renderer** (`@xterm/addon-webgl@0.19.0`, the one that
  pairs with the `@xterm/xterm@6.0.0` in `VENDOR.lock`; `lib/addon-webgl.js` is 247,535 bytes;
  nothing was downloaded). On this machine the DOM renderer is enough (a 305x74 screen repainted
  30 times a second: 18.7 ms a frame, echo 37-41 ms). With Chrome's CPU throttled 4x, standing in
  for a slower machine, the same case gives 9.3 frames a second, 289 long tasks and a 1.65 s
  keypress echo. The DOM renderer would stay as the fallback. Since WP11a the page falls back
  to showing the hub's screen every 150 ms in that case (echo 72 ms median, 311 ms p95), so the
  slow machine is usable without it; WebGL would give it smooth repaints instead of 6.7 a second.
- **Page timers left as they were:** `/api/web` is still polled every 4 s while the tab is
  seen; pushing it needs the hub to watch the folder. (The usage report no longer is fetched in
  a hidden tab: work package 13.)
- **Left by work package 13 (usage when hidden):** really hidden tabs were seen once, in one
  headed Chrome on Windows (another tab in front, and the window minimised); not seen: a
  phone's background tab, a window hidden only by another window over it, a page the browser
  froze and thawed, a laptop's sleep. `usage-return.mjs` still simulates hiding. A cold return still waits one
  full rebuild for fresh figures - on a real machine the slowest vendor's answer - because the
  hub builds nothing while no page asks; what the page shows meanwhile is the hub's newest
  report, marked "Not current". Mods get the `usage` event only from the ordinary answer, so a
  mod sees nothing until that rebuild lands. The quota-meter example reads `generated_at` by
  the browser's clock (`alc.api` hides the `x-alc-age` header); give mods the age if a second
  one needs it. Account cards' "resets in" countdowns are still drawn only when figures
  arrive, not on the marker's one-second clock.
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
- **A damaged active generation cannot be repaired by reinstalling over it** ("existing
  generation metadata does not match"); `doctor` has to tell the user to delete the generation
  folder first. Give `update`/install a repair path.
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
