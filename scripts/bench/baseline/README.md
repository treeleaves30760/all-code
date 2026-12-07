# Benchmark baselines

Sets taken on the same machine (Windows 11 Pro 26200, i7-13700, 64 GB, NVMe) in two states.
Read every number next to the spawn baseline recorded in its own file.

## Sick machine (2026-12-03/04, before the reboot)

Process creation leaked in the kernel and took seconds per spawn. These files are the record of
that state; their absolute times mostly measure the leak. Do not compare them with the healthy set.

| File | What | Spawn baseline (median) |
|---|---|---|
| `installed-3.2.0.json` | bench-cli, the owner's installed alc (front 2.2.0 dispatching to a 3.2.0 generation), real config, read-only cases | `cmd /c exit` 1517 ms, `hostname.exe` 1453 ms |
| `worktree-3.2.0.json` | bench-cli, a perf/20x release build run standalone (no front) | 1409 / 1307 ms |
| `wp5-before-85d2ead.json` | bench-cli, origin/main 85d2ead, front + generation | 1381 / 1392 ms |
| `wp5-after-startup-doctor.json` | bench-cli, WP5 build, front + generation | 158 / 712 ms |
| `hub-origin-main.json`, `hub-wp3.json` | bench-hub, base and WP3, 10 sessions | `cmd.exe /c exit` 1674 / 3983 ms (Process.Start) |
| `usage-wp4.json` | usage-wp4, the owner's real histories (41 GB) read-only | `alc --version` wall 0.13-1.41 s |

## Healthy machine (2026-12-04, after the reboot)

base = origin/main `85d2ead` built in a throwaway worktree (sha256 `5574a3ba…`); new = the alc-main
tree with work packages 1-5 and the slow-machine fixes (sha256 `3ca64106…`). Both run from the
same installed layout: `alc.exe __install --install-to <dir>\alc.exe --version 3.2.0`, so the
front is a copy of the binary and `.alc\generations\<digest>\alc.exe` is the active generation.
base's front re-executes the generation (2 processes per command); new's front recognises
itself and runs in-process (1). Every agent CLI and pairmux was a stub (`StubAgent.cs`), homes
were throwaway, every config dir was throwaway, and hubs listened on ephemeral ports.

Spawn baseline: `cmd /c exit` median 6.8 ms at the start and at the end (JobRunner), `hostname.exe`
7.4 / 7.6 ms; `cmd /c exit` via Process.Start (as bench-hub measures it) 14.6 / 14.2 ms.

| File | What |
|---|---|
| `spawn-healthy-2026-12-04-start.json`, `-end.json` | the spawn baseline before and after everything below |
| `cli-healthy-2026-12-04-base.json`, `-new.json` | bench-cli, every case, defaults (15 iterations, 5 for doctor/usage), throwaway config dir, synthetic usage home; run base, new, base, new |
| `cli-healthy-2026-12-04-base-round2.json`, `-new-round2.json` | the second base/new pair of that sequence |
| `doctor-no-ollama-healthy-2026-12-04-base.json`, `-new.json` | `doctor --plain`, 15 runs, with the default Ollama profile disabled (without it doctor waits 1.5 s for a refused localhost connect) |
| `hub-healthy-2026-12-04-{base,new}-{1session,10sessions}.json` | bench-hub, defaults (40 polls, 7 reloads, 80 ticks, 30 s idle) |
| `usage-healthy-2026-12-04.json` | usage-wp4 on a synthetic home made by `new-usage-home.ps1` defaults: 6,000 files, 2.83 GiB, 240,000 records |
| `model-latency-healthy-2026-12-04-{base,new}-{plain,mux}.json` | model-latency.mjs: from the stub printing `Set model to …` to a page client having the new model. new: 20 trials; base: 3 trials of 15 s each (it never learns the model) |

## Healthy machine, work package 7 (2026-12-04, later the same day)

before = the tree as WP7 found it, a release build (`bin-wp6-alc.exe`, runtime `69ae2ac00ea9`);
after = the tree with WP7 (runtime `c55b774e8916`); base = origin/main `85d2ead` as above. Same
machine, same sandbox rules (stubs for every agent and pairmux, throwaway homes and config dirs,
hubs on port 0). `doctor` and `bench-hub` ran each build from its installed layout; `model-latency`
and `usage-wp4` ran the release binaries directly.

Spawn baseline: `cmd /c exit` median 7.6 ms at the start and 7.2 ms at the end (JobRunner),
`hostname.exe` 9.5 / 7.4 ms; `cmd /c exit` via Process.Start 14.2 / 15.0 ms.

| File | What |
|---|---|
| `spawn-healthy-2026-12-04-wp7-start.json`, `-end.json` | the spawn baseline before and after everything below |
| `model-latency-healthy-2026-12-04-wp7-{before,after}-{plain,mux}.json` | model-latency.mjs, 20 trials each. Card median 104.1 → 9.0 ms plain, 89.8 → 8.8 ms `--mux`; output itself unchanged (≈0 / 18 ms) |
| `doctor-healthy-2026-12-04-wp7-{before,after}.json` | `doctor --plain`, 15 runs, default config (the Ollama profile enabled, no Ollama running): 1537 → 55.6 ms median |
| `doctor-no-ollama-healthy-2026-12-04-wp7-{before,after}.json` | the same with the Ollama profile disabled, for reference: 54.7 / 56.5 ms |
| `hub-healthy-2026-12-04-wp7-{base,before,after}-{1session,10sessions}.json` | bench-hub, defaults. bench-hub now also takes `first_load_median_ms` over `$Reloads` fresh clients (`first_load_ms` is still the first sample). First load, first sample / median of 7: base 8.9 / 6.7 ms, before 6.7 / 4.8 ms, after 6.6 / 4.7 ms (1 session; 10 sessions alike); reload base 7.0 ms (full bytes), before and after 3.4–3.7 ms (all 304) |
| `usage-healthy-2026-12-04-wp7.json` | usage-wp4.ps1 with -Before = before, -After = after, on the same synthetic home as `usage-healthy-2026-12-04.json`. Both builds have the parse cache, so `before_repeat` is before's warm run: warm 1.63–1.67 → 1.45–1.49 s, cold (no parse cache) 1.86 → 1.70 s. Files were in the OS page cache |

The 18.3 ms "first load" of `hub-healthy-2026-12-04-new-1session.json` was one sample of a few
milliseconds, not a regression: 30 rounds per build (fresh HttpClient each, the same requests)
gave base 6.5 ms and before 4.6 ms median, and five cold hubs per build gave base 12.8 ms and
before 9.0 ms median for the hub's very first page.

`scripts/bench/usage-same-output.ps1` compared base's and after's `usage --offline` output on the
same synthetic home in 16 cases (plain, `--details`, `--daily`, `--monthly`, the weekly and yearly
windows, JSON in five groupings and zones, `--since/--until`, one source at a time, `--chart` and
`--wrapped` PNGs), after both without and with its parse cache: every case byte-identical.

## Healthy machine, work package 8 (2026-12-04, evening): kept usage statistics

base = origin/main `85d2ead` (sha256 `5574a3ba…`); before = the WP7 build (`alc-wp7.exe`, sha256
`9ed1011a…`); after = the tree with WP8 (sha256 `91cc873a…`). All three ran as release binaries
copied side by side into `target\wp8-bench\`: run from under `%TEMP%`, the same after build took
about 60 ms longer in the changed state only (it writes ~30 MB of cache files; the time fell
outside alc's own work), so the builds must share a location to be compared. Same sandbox rules:
stubs for every agent and pairmux, the synthetic home of `usage-healthy-2026-12-04.json` (6,000
files, 240,000 records), throwaway config dirs, hubs on port 0, files in the OS page cache.

Spawn baseline (in each file): `cmd /c exit` median 6.8 ms at the start and the end, `alc --version`
16.4 / 16.3 ms (usage-kept); `cmd /c exit` via Process.Start 14.5 / 15.4 ms (usage-hub-history).

| File | What |
|---|---|
| `usage-kept-healthy-2026-12-04-wp8.json` | `usage-kept.ps1`, 10 runs per state, median (min) ms. cold: base 5818, before 1713, after 849 (832). parse cache only: 5811, 1483, 657 (618). unchanged (case A): 5870, 1481, **118 (116)**. changed (case B, 2 transcripts and 1 rollout grown and 1 transcript added before each run, `UsageChanges.ps1`): 5840, 1496, **260 (259)** |
| `usage-hub-history-healthy-2026-12-04-wp8.json` | `usage-hub-history.ps1`: `GET /api/usage/history?days=30&tz=UTC` on a hub with nothing in memory, a fresh hub per sample, 10 per state, median (min) ms. parse cache only: base 5219, before 1008, after 530 (516). unchanged: 5195, 1021, **98 (95)**. changed: 5187, 1042, **293 (234)** |

`usage-same-output.ps1 -Kept` compared base's and after's output in the same 16 cases with after in
six states each - cold, warm, kept result fresh, `--no-cache`, parse cache only, and after the
changes above (base run on the same changed home) - every case byte-identical in every state.

## Healthy machine, work package 10 (2026-12-04, night): the page

before = the tree as WP10 found it, a release build (sha256 `dfbcd74c…`, runtime `dfbcd74cf3f1`);
after = the tree with WP10 (sha256 `23a29469…`). Both run as release binaries from the session's
scratch folder. The page ran in Chrome 158, headless, with its own profile under the run's root,
driven over the DevTools protocol from Node's built-in WebSocket (`page-harness.mjs`; no new
dependency). Same sandbox rules as above: stubs for every agent and pairmux (`StubAgent.cs`, new
`flood` and `tui` modes), throwaway homes and config dirs, hubs on port 0, everything stopped by
proof (`owned.mjs`) and verified gone (`left_after_stop: []` in every file).

Spawn baseline (in each file): `cmd /c exit` via node `spawnSync`, median 15.4-17.8 ms (this measures
node's spawn path, which is slower than JobRunner's 6.8 ms for the same command).

| File | What |
|---|---|
| `list-latency-healthy-2026-12-04-wp10-{before,after}.json` | `list-latency.mjs`, 20 trials x 3 events (new, renamed, ended), the hub polled every 5 ms for what it knew. From the hub knowing to the page's DOM showing it, upper bound (`latency_hi`): before median 4316 / 4759 / 4706 ms, worst 4772 ms (the 5 s poll; the trials fell late in its period, so the median is not the 2.5 s an unsynchronised change would see); after median **8.5 / 14.6 / 8.7 ms, worst 17.1 ms**. The lower bound after is about 0 (the page usually showed it before the 5 ms poller saw it): the true latency is a few ms, the rest is the poller's resolution. A dropped list connection (sockets closed from the page, a rename made while it reconnects): before 4949 ms, after 254 ms, no reload. Idle requests in 30 s: before 6 `/api/sessions` + 7 `/api/web` visible, 6 `/api/sessions` hidden; after 0 `/api/sessions` + 7 `/api/web` visible, **0 hidden** |
| `terminal-load-healthy-2026-12-04-wp10-{before,after}.json` | `terminal-load.mjs` at 2560x1440. No terminal change shipped; before and after agree within noise. flood (25 MB/s into a 120x30 grid): main thread 55-58 %, no long tasks, echo shown median 14-16 ms (p95 33-34 ms); hidden 8 s: 38-42 % main thread, all of it xterm parsing (layout and style 0 %), current 14-46 ms after coming back. tui (305x74 cells repainted 30 times a second, a colour every 8 columns): main thread 83-86 % (layout 23-24 %, style 10-11 %), frames median 18.7 ms, p95 37 ms, 1-2 long tasks of ~52 ms in 10 s; echo shown median 37-41 ms, of which 32-37 ms is before the page (the socket's arrival); hidden 4-5 %, current 61-86 ms after coming back |
| `terminal-load-healthy-2026-12-04-wp10-before-cpu4x.json` | the same with Chrome's CPU throttled 4x (a slower machine; the load window stretches because each key waits for its echo: 42.5 s for tui, 293 s for flood). tui: main thread 99.8 %, 9.3 fps (frames median 119 ms, max 263 ms), 289 long tasks totalling 36.6 s of the 42.5 s (max 242 ms), echo median 1.65 s, nearly all of it queued in the page before the socket's message was handled. flood: the page parses only 5.2 MB/s at this speed, 19 of 20 echoes never shown within 15 s; hidden, xterm's write queue reached its 50 MB discard limit (xterm drops output there, so the screen is wrong) and did not catch up within a minute |
| `model-latency-healthy-2026-12-04-wp10-after-plain.json` | model-latency.mjs on after: card median 8.1 ms (WP7: 9.0 ms), no missing card; the list socket did not slow the card push |

Tried and not kept, with the number that decided it:
- Merging output frames queued back to back into one WebSocket message (up to 256 KiB): flood
  messages 4555/s → 3553/s, main thread 57 % → 58 %, echo unchanged; but in a hidden tab the
  large writes exceeded xterm's 12 ms slice, its continuation runs on timers a hidden tab
  throttles, and the write queue reached 50 MB (xterm then drops output) within 8 s. Reverted.
  (`terminal-load-healthy-2026-12-04-wp10-tried-merge-{base-flood,flood}.json`)
- `contain: strict` on xterm's rows for the tui case (`--css`): layout 20.0 % → 20.3 %, frames
  unchanged (`terminal-load-healthy-2026-12-04-wp10-tried-contain-{base-tui,tui}.json`).

## Healthy machine, work package 11a (2026-12-05, night): page-side flow control

before = `alc-wp11-base` (the tree WP11 started from), a release build (sha256 `9107c80e…`);
after = `alc-wp11a` (sha256 `3dfbb9cf…`). Both run as release binaries from the session's scratch
folder, through the same scripts (this tree's `terminal-load.mjs`, `StubAgent.cs`), in Chrome 158
headless at 2560x1440. Same sandbox rules as WP10; `left_after_stop: []` and `stops: []` in every
file, every hub stopped with `hub stop --drain` (exit 0).

Spawn baseline (in each file, node `spawnSync` of `cmd /c exit`): median 15.1-16.1 ms, one start
at 20.0 ms (the before-cpu4x run).

What changed (the first version, `3dfbb9cf`; the follow-up below replaces how resyncs are drawn):
the page hands xterm at most 256 KiB it has not parsed and holds the rest itself
(`createFlow`, `web/core.js`). A visible backlog of 1 MiB that has waited 1 s, or 8 MiB in any
case, is dropped and the hub is asked for the screen (`{"t":"screen"}`, a new client frame); a
hidden tab past 8 MiB stops parsing until it is seen and asks then. A screen the hub sends
(asked for, or because this viewer's queue on the hub overflowed) is drawn below the history the
page had already parsed, after one dim line saying how much output was skipped; before, the
hub's own resync cleared the scrollback. Output frames at or below a snapshot's sequence are
dropped (the hub now reads the screen and its sequence under one lock).

| Case | before | after |
|---|---|---|
| 1x flood, visible: MB/s, main thread, echo shown median (p95) | 26.1, 58.0 %, 14.1 ms (36.1) | 25.8, 57.3 %, 13.9 ms (34.1) |
| 1x tui, visible: frames median, fps, echo shown median (p95) | 25.0 ms, 42.3, 55.7 ms (126.8) | 18.8 ms, 53.3, 44.7 ms (95.8) |
| 1x moderate burst (3000 lines, ~280 KB): lines in scrollback, in order, marker kept | 3000, yes, yes | 3000, yes, yes |
| 1x, screens asked for (flood, tui) | - | 0, 0 |
| 1x hidden flood 8 s: received, most xterm held, current after | 223 MB, 0.01 MB, 8 ms | 165 MB, 0.01 MB, 11 ms |
| 1x page screen = hub screen after the load (flood, tui) | yes, yes | yes, yes |
| 4x flood, visible: MB/s taken off the socket, echoes shown of 20, shown median | 5.4, 1, 8471 ms | 19.8, 4, 165 ms |
| 4x flood, hidden 8 s: most xterm held, current after coming back | **50.0 MB** (xterm's discard limit), 26 781 ms | **0.27 MB**, 81 ms |
| 4x tui, visible: echo shown median (p95), fps | 1680 ms (2427), 9.9 | 1266 ms (3746), 10.7 |
| 4x tui, hidden: current after | 255 ms | 123 ms |
| 4x page screen = hub screen after the load (flood, tui) | yes, **no** (the echo row kept 120 stale characters) | yes, yes |
| 4x screens the hub sent (flood, tui; `snapshots_total` is cumulative per page, so tui is the difference) | 4816, 94 (each cleared the scrollback) | 3558, 23 (drawn below the history; one of the flood's was asked for) |

Reading it:
- At ordinary rates (1x) the two agree within the noise of WP10's own before/after (tui frames
  18.7-25 ms and 1-14 long tasks across runs of the same binary); no screen was asked for, and the
  moderate burst arrived whole.
- 4x flood, visible: the page could not even read its socket fast enough before, so the hub's
  own queue overflowed and it resynced the page ~16 times a second, each time clearing the
  scrollback. The page now reads 3.7x the bytes, and the hub's resyncs keep history. An echo in a
  flood scrolls off within milliseconds, so most echoes are inside skipped output in both builds:
  "missing" is not "late" here.
- 4x flood, hidden: the case this package exists for. Before, xterm's queue sat at its 50 MB
  discard limit and took 27 s to show the present after coming back; after, xterm never held
  more than 0.27 MB, the page stopped parsing once 8 MiB waited, and showed the hub's screen 81 ms
  after coming back.
- 4x tui, visible: not fixed. Its echo latency is the DOM renderer (frames of 119 ms, 280-300
  long tasks), not a parse backlog: the page never asked for a screen. The WebGL renderer (the
  owner's decision) is what would address it.

| File | What |
|---|---|
| `terminal-load-healthy-2026-12-05-wp11a-{before,after}.json` | `terminal-load.mjs` at 1x, defaults (10 s load, 20 keys, 8 s hidden), with the new burst and truth phases |
| `terminal-load-healthy-2026-12-05-wp11a-{before,after}-cpu4x.json` | the same at `--cpu-throttle 4`; after ran with `--assert` (all checks pass); before fails two (xterm at 50 MB, tui screen wrong) |
| `model-latency-healthy-2026-12-05-wp11a-after-{plain,mux}.json` | `model-latency.mjs` with the stub-clock reference: no negative `output_ms` (min 0.2 / 8.5 ms); the measured offset was -0.8 ms (plain) and -0.2 ms (mux) in two runs minutes apart, and -1.0 ms in a third: the error the old arithmetic carried. `--mux` with the private pairmux 1.10.0: `mux_card.runtime_dir` is the run's own `%TEMP%\alcb-*\alc-mux`, removed at the end (`mux_tmp_removed: true`) |

### Follow-up: a run of resyncs is one stretch, with one marker

The first version drew every resync below the history: in the visible 4x flood the hub resynced
the page about 15 times a second, and each left a screen and a marker line in the scrollback
(2632 markers written in one load). Now (`06511143…`) falling behind starts a stretch, decided in
`createFlow` (`web/core.js`, unit-tested) and only drawn by `app.js`:
- the page stops parsing output and shows the hub's screens instead, asked for at most once
  every 150 ms (`FLOW_SCREEN_MS`) and one at a time, while the tab is seen; none while hidden;
- the first screen is drawn below the history parsed before the stretch, which stays as it was;
  every later one replaces the one before in place (the scrollback is not touched);
- the stretch ends with the first screen after which output arrived slower than 0.75 of the rate
  xterm was measured to parse at (or 1 MiB/s when never measured). That screen gets one dim
  marker line just above it, in the scrollback, with the whole stretch's skipped bytes (exact,
  from sequence numbers), and output is parsed in full again from its sequence on.
So "history" is defined as output xterm parsed in full: between what was parsed before a stretch
and what is parsed after it there is exactly one marker line and nothing else. 150 ms because
the screen must stay current within a bound a person does not notice as lag while typing, and a
screen costs about one full repaint (a 305x74 one is ~100 KB): 6.7 a second is well under what
xterm parses at 4x, where the 30 repaints a second the tui stub sends were not.

New bench counts (`terminal-load.mjs`): `markers_written` (every marker the page writes, counted
at the write, since a flood evicts the scrollback within a second) and `history` (lines in the
normal buffer, markers among them, and for the flood, whose lines are numbered, how often the
numbering jumps: each jump is a fragment edge). `--assert` now also requires at most 3 markers in
the history at the end of the load and after it. The harness wraps xterm's `write` once for all
scenarios (it used to wrap it again per scenario).

| Case (spawn 15.3-16.0 ms) | first version (`3dfbb9cf`) | stretch (`06511143`) |
|---|---|---|
| 4x flood, visible load: markers written / markers, fragment edges in the history at its end | **2632** / 0, 0 (the flood evicted them) | **0** / 0, 1 |
| 4x flood, after the stop: markers written in all / in the history | 2715 / 1 | 1 / 1 |
| 4x flood, visible: MB/s taken off the socket, main thread, screens the hub sent | 18.8, 96.7 %, 2716 in the whole scenario, none asked for | 23.6, 34.4 %, 2017 in the whole scenario, 2013 of them asked for (2002 during the load: one per 150 ms) |
| 4x flood, hidden: most xterm held, current after | 0.22 MB, 33 ms | 0 MB, 31 ms |
| 4x tui, visible: markers in the history, history lines | **18**, 1424 (pushed screens) | **0** during the load, 1 after; 149 |
| 4x tui, visible: echo shown median (p95), fps, main thread | 1093 ms (3461), 11.6, 99.4 % | **71.8 ms (444)**, 38.4, 90.1 % |
| 4x page screen = hub screen (flood, tui) | yes, yes | yes, yes |
| 1x: screens asked for, markers written, burst intact (3000 lines in order), flood history fragment edges | - | 0, 0, yes, 0 |
| 1x flood / tui echo shown median | 13.9 / 44.7 ms (first version) | 13.4 / 33.0 ms |

The echoes in the 4x flood are still missing in both (16-20 of 20): the echo line scrolls off in
milliseconds, and a stretch shows a screen every 150 ms. In the tui, whose echo row stays on the
screen, a stretch shows it in 72 ms median: the page no longer parses and renders 30 repaints a
second it cannot keep up with, only the screens. The tui load still enters and leaves stretches
(one marker each time output was parsed in full in between).

| File | What |
|---|---|
| `terminal-load-healthy-2026-12-05-wp11a-prestretch-cpu4x.json` | the first version at 4x with the new counts (fails the new marker check: 18 in the tui) |
| `terminal-load-healthy-2026-12-05-wp11a-stretch-cpu4x.json` | the stretch at 4x, `--assert`, all checks pass |
| `terminal-load-healthy-2026-12-05-wp11a-stretch.json` | the stretch at 1x, `--assert`, all checks pass |

## Healthy machine, work package 17 (2026-12-08): the page's folder, pushed

before = `main` at `cf40fe3` (3.4.0), a release build (sha256 `9f71fd51…`); after = `wp/web-push`
(sha256 `9a8e4ad6…`). Both run as release binaries from the session's scratch folder through this
tree's `web-push.mjs`, in Chrome 158 headless, one stub session (`StubAgent.cs`, `model` mode), one
page. Same sandbox rules as WP10 (`ALC_CONFIG_DIR` set to the run's config dir as well);
`left_after_stop: []` and `stops: []` in both files, both hubs stopped with `hub stop --drain`
(exit 0). Spawn baseline (node `spawnSync` of `cmd /c exit`), median: before 17.8 / 19.2 ms,
after 19.1 / 18.5 ms (start / end).

`node scripts/bench/web-push.mjs --alc <alc.exe> --root <fresh dir> --out <file>` (defaults:
60 s per idle window, 10 trials of each change).

| Case | before | after |
|---|---|---|
| Requests from an idle, visible page in 60 s | 16 (`/api/web` every 4 s) | **0** |
| Requests from an idle, hidden page in 60 s | 0 | 0 |
| Requests when the tab is seen again | 2 `/api/web` | 1 `/api/web` |
| A change through the hub (`POST /api/web/settings` by another client) to the page's `web` event, median (p95, max) | 1556 ms (3169, 3169) | **7.7 ms (18.3, 18.3)** |
| A file written by hand under `web/mods/` to the page's `web` event, median (p95, max) | 1448 ms (3793, 3793) | **32.7 ms (33.7, 33.7)** (20 ms of it is the settle wait after the notification) |
| Hub, idle visible page: CPU megacycles / other I/O operations per minute | 72.1 / 1090 | **27.9 / 7.8** |
| Hub, idle hidden page | 22.8 / 8.8 | 25.5 / 6.8 |
| Hub, no page at all | 27.3 / 2.9 | 21.9 / 2.9 |

The hub's CPU is read as cycles (`QueryProcessCycleTime`): kernel and user time come in 15.6 ms
clock ticks, too coarse here (both builds read 0-61 ms per minute in the same states). At the
2.1 GHz base clock 72.1 megacycles is about 34 ms; the session's own upkeep (the no-page row,
22-27 megacycles) is in every row. Read and write operation counts stayed 0: the hub's socket
and folder I/O are counted as "other". So the poll cost the hub about 45-50 megacycles and about
1,080 operations a minute per seen page; the push costs nothing measurable above the session's
own upkeep with a page open, seen or hidden.

The periodic check that the Unix build uses (and Windows, where the folder cannot be watched)
was timed separately (`cargo test --release --bin alc -- --ignored
web_watch::tests::one_walk_of_the_folder --nocapture`): one walk of a folder with the shipped
examples and ten mods takes 723 µs on this Windows machine, so 87 ms a minute at one walk per
500 ms. That is more than one polling page cost the hub here, which is why Windows watches the
folder instead. It has not been measured on Linux or macOS, where a walk opens no handles.

| File | What |
|---|---|
| `web-push-healthy-2026-12-08-wp17-{before,after}.json` | `web-push.mjs`, defaults. An earlier after run (not kept) had the page's 30 s list check walk the folder too: 50 other operations a minute with a page open, seen or hidden; that check now walks only when no watch thread runs |
