#!/usr/bin/env node
/* What a heavy terminal costs the page, measured in a real Chrome (headless,
 * its own profile under --root): frame times, long tasks, main-thread time,
 * and how long a key takes to come back on screen while the terminal works.
 *
 *   node scripts/bench/terminal-load.mjs --alc <alc.exe> --root <fresh dir>
 *        [--seconds 10] [--keys 20] [--width 2560] [--height 1440]
 *        [--hidden-seconds 8] [--only flood,tui]
 *        [--cpu-throttle 1] [--chrome <chrome.exe>] [--out <file.json>] [--assert]
 *
 * The sandbox and the clean-up are page-harness.mjs's (model-latency.mjs's
 * rules). Two sessions, each the stub of StubAgent.cs:
 *   flood  coloured 160-column lines, as fast as the pty takes them
 *   tui    a full-screen repaint of the session's size ~30 times a second,
 *          every row, a colour change every 8 columns. The page is told to
 *          "Fit to this page" first, so the grid is the window's (at 2560x1440
 *          about 300 x 90 cells): the large-terminal case
 * The stub loads only between 'g' and 'q', and echoes any other key at once.
 *
 * Per session, these phases in order:
 *   quiet   keys with no load: the echo latency floor
 *   load    `--seconds` of load, with `--keys` keys spread over it. Recorded in
 *           the page: every requestAnimationFrame interval, every long task
 *           (PerformanceObserver), main-thread time (Performance.getMetrics),
 *           xterm renders (its onRender), bytes received; per key: from the
 *           key event dispatched (CDP Input.dispatchKeyEvent) to the echo
 *           arriving on the socket (net), to xterm having parsed it (parsed:
 *           a write callback), to the first xterm render after that (shown)
 *   hidden  the load left running while another tab is in front for
 *           `--hidden-seconds`: main-thread time spent while hidden, the bytes
 *           xterm still had to parse when the tab came back (and the most it
 *           held at any point while hidden, sampled every 200 ms: xterm drops
 *           output past 50 MB), and the time from coming back to the screen
 *           being current (write queue empty, no screen the page asked the hub
 *           for still to come, and a render after it)
 *   truth   the load stopped ('q') once current, and, when the socket has been
 *           quiet for 1.5 s and xterm has parsed everything, the page's screen
 *           compared row by row with the hub's own: the snapshot a second,
 *           fresh viewer is sent, parsed by a second xterm of the same size
 *           that is never shown
 * and, for flood only, before the load:
 *   burst   'm': a marker line, 3000 numbered lines (~280 KB) and an end
 *           marker, all at once - a moderate burst, which must arrive in full:
 *           the marker still in the scrollback, every numbered line once, in
 *           order, and no screen asked for
 *
 * With --assert, the run fails unless: the burst is intact, xterm never held
 * more than 16 MB, every screen asked for came, and each truth check matched.
 * The page's own flow control is seen only from outside: the `screen` frames
 * it sends and the snapshots it is sent (`asks`, `snapshots`).
 *
 * The xterm instance is found with Runtime.queryObjects(Terminal.prototype),
 * and the page's sockets are watched through a WebSocket subclass installed
 * before the page's own scripts: nothing in the page is changed to be measured.
 */
import fs from 'node:fs';
import path from 'node:path';
import { PageBench, arg, nowMs, sleep, spawnBaseline, stats, until } from './page-harness.mjs';

const alc = arg('--alc', '');
const root = path.resolve(arg('--root', ''));
const seconds = Number(arg('--seconds', '10'));
const keys = Number(arg('--keys', '20'));
const width = Number(arg('--width', '2560'));
const height = Number(arg('--height', '1440'));
const hiddenSeconds = Number(arg('--hidden-seconds', '8'));
const only = arg('--only', 'flood,tui').split(',');
const outFile = arg('--out', '');
// For trying a stylesheet change without a rebuild: CSS added to the page
// before it loads (recorded in the result). Empty for every recorded run.
const extraCss = arg('--css', '');
// A slower machine, as Chrome's own CPU throttling makes one (1 = none).
const throttle = Number(arg('--cpu-throttle', '1'));
const asserting = process.argv.includes('--assert');
// xterm discards writes once 50 MB wait; a third of that is "near".
const XTERM_NEAR = 16 * 1024 * 1024;
const checks = [];
function check(name, ok, detail) {
  checks.push({ name, ok: !!ok, detail });
  if (!ok) console.error(`CHECK FAILED: ${name} ${JSON.stringify(detail)}`);
}

const result = { alc: path.resolve(alc), seconds, keys, width, height, cpu_throttle: throttle, css: extraCss || null, when: new Date().toISOString() };
result.spawn_start = spawnBaseline();
let failed = false;
let bench = null;

/* Installed before the page's scripts: socket bytes and echo arrival, long
 * tasks, and a frame clock. */
const INSTRUMENT = `(() => {
  const now = () => performance.timeOrigin + performance.now();
  const b = { bytes: 0, messages: 0, frames: [], longtasks: [], recording: false, marks: new Map(), want: null, asks: 0, snapshots: 0, sessionUrl: null, token: null, arrivals: new WeakMap(), parsedArrival: 0, parsedWhen: 0 };
  window.__bench = b;
  const Native = window.WebSocket;
  b.Native = Native;
  const decoder = new TextDecoder();
  window.WebSocket = class extends Native {
    constructor(...args) {
      super(...args);
      const url = String(args[0]);
      const session = url.includes('session=');
      if (session) b.sessionUrl = url;
      this.addEventListener('message', (event) => {
        if (typeof event.data === 'string') return;
        b.messages += 1;
        b.bytes += event.data.byteLength;
        if (session) b.arrivals.set(event.data, now());
        if (session && new Uint8Array(event.data, 0, 1)[0] === 2) {
          b.snapshots += 1;
          b.lastSnap = now();
        }
        if (b.want && !b.marks.has(b.want)) {
          const text = decoder.decode(new Uint8Array(event.data, 9));
          if (text.includes(b.want)) b.marks.set(b.want, { net: now() });
        }
      });
    }
    send(data) {
      // The page asking for a fresh screen (flow control), and its token,
      // which the reference viewer below authenticates with.
      if (typeof data === 'string' && data.startsWith('{')) {
        try {
          const frame = JSON.parse(data);
          if (frame.t === 'screen') {
            b.asks += 1;
            b.lastAsk = now();
          }
          if (frame.t === 'auth' && frame.token) b.token = frame.token;
        } catch {}
      }
      return super.send(data);
    }
  };
  try {
    new PerformanceObserver((list) => {
      if (!b.recording) return;
      for (const entry of list.getEntries()) b.longtasks.push(entry.duration);
    }).observe({ type: 'longtask', buffered: false });
  } catch {}
  let last = 0;
  const tick = (t) => {
    if (b.recording && last) b.frames.push(t - last);
    last = t;
    requestAnimationFrame(tick);
  };
  requestAnimationFrame(tick);
})();`;

/* Run in the page once the terminal exists: wraps the instance's write so
 * the parse of an echo is seen, and counts renders. */
const HOOK_TERM = `function () {
  const term = this[0];
  const b = window.__bench;
  b.term = term;
  b.renders = 0;
  b.lastRender = 0;
  term.onRender(() => { b.renders += 1; b.lastRender = performance.timeOrigin + performance.now(); });
  b.markersWritten = 0;
  // The same xterm serves every scenario: its write is wrapped once.
  if (b.wrapped === term) return term.cols + 'x' + term.rows;
  b.wrapped = term;
  const write = term.write.bind(term);
  const decoder = new TextDecoder();
  term.write = (data, given) => {
    // Every "output skipped" marker the page writes, whether or not the
    // scrollback still holds it later (a flood evicts it within a second).
    if (typeof data === 'string' && data.includes('··· ')) b.markersWritten += 1;
    // When the socket message a write came from arrived (its payload is a
    // view of that message's buffer), noted once it has been parsed.
    const arrived = data && data.buffer ? b.arrivals.get(data.buffer) : undefined;
    const done = arrived === undefined ? given : () => {
      if (arrived > b.parsedArrival) {
        b.parsedArrival = arrived;
        b.parsedWhen = performance.timeOrigin + performance.now();
      }
      if (given) given();
    };
    const want = b.want;
    if (want && b.marks.has(want) && !b.marks.get(want).parsed) {
      const text = typeof data === 'string' ? data : decoder.decode(data);
      if (text.includes(want)) {
        return write(data, () => {
          const mark = b.marks.get(want);
          mark.parsed = performance.timeOrigin + performance.now();
          const seen = b.renders;
          const wait = () => { if (b.renders > seen) mark.shown = b.lastRender; else requestAnimationFrame(wait); };
          // The render that follows a parse is xterm's own next frame.
          requestAnimationFrame(wait);
          if (done) done();
        });
      }
    }
    return write(data, done);
  };
  return term.cols + 'x' + term.rows;
}`;

async function hookTerminal(page) {
  const proto = await page.send('Runtime.evaluate', { expression: 'window.Terminal.prototype' });
  const found = await page.send('Runtime.queryObjects', { prototypeObjectId: proto.result.objectId });
  const hooked = await page.send('Runtime.callFunctionOn', { objectId: found.objects.objectId, functionDeclaration: HOOK_TERM, returnByValue: true });
  return hooked.result.value;
}

async function key(page, ch) {
  const code = `Key${ch.toUpperCase()}`;
  const vk = ch.toUpperCase().charCodeAt(0);
  await page.send('Input.dispatchKeyEvent', { type: 'keyDown', key: ch, code, text: ch, unmodifiedText: ch, windowsVirtualKeyCode: vk });
  await page.send('Input.dispatchKeyEvent', { type: 'keyUp', key: ch, code, windowsVirtualKeyCode: vk });
}

let echoCount = 0;
async function echo(page) {
  echoCount += 1;
  const want = `<E${String(echoCount).padStart(4, '0')}>`;
  await page.eval(`window.__bench.want = ${JSON.stringify(want)}`);
  const sent = nowMs();
  await key(page, 'x');
  let mark = null;
  const deadline = sent + 15_000;
  while (nowMs() < deadline) {
    mark = await page.eval(`(() => { const m = window.__bench.marks.get(${JSON.stringify(want)}); return m && m.shown ? m : null; })()`);
    if (mark) break;
    await sleep(5);
  }
  const r = (x) => (typeof x === 'number' ? Math.round((x - sent) * 10) / 10 : null);
  return mark ? { net_ms: r(mark.net), parsed_ms: r(mark.parsed), shown_ms: r(mark.shown) } : { net_ms: null, parsed_ms: null, shown_ms: null };
}

async function metrics(page) {
  const { metrics: list } = await page.send('Performance.getMetrics');
  const m = Object.fromEntries(list.map((x) => [x.name, x.value]));
  return { task: m.TaskDuration, script: m.ScriptDuration, layout: m.LayoutDuration, style: m.RecalcStyleDuration, heap: m.JSHeapUsedSize, at: nowMs() };
}

function busy(a, b) {
  const wall = (b.at - a.at) / 1000;
  const pct = (x, y) => Math.round(((y - x) / wall) * 1000) / 10;
  return { main_thread_pct: pct(a.task, b.task), script_pct: pct(a.script, b.script), layout_pct: pct(a.layout, b.layout), style_pct: pct(a.style, b.style), heap_mb: Math.round(b.heap / 1e5) / 10 };
}

/* Bytes xterm holds that it has not parsed (its own count, the one its
 * 50 MB limit is on). */
const XTERM_PENDING = `(() => { const w = window.__bench.term._core && window.__bench.term._core._writeBuffer; return w ? w._pendingData || 0 : 0; })()`;

/* Waits until the socket has carried nothing for `quietMs` and xterm has
 * parsed everything it was given. */
async function settle(page, what, quietMs = 1500, ms = 180_000) {
  let last = -1;
  let since = nowMs();
  await until(what, async () => {
    const state = await page.eval(`(() => { const b = window.__bench; const w = b.term._core._writeBuffer; return { bytes: b.bytes, left: w._writeBuffer.length - w._bufferOffset, asked: (b.lastAsk || 0) > (b.lastSnap || 0) }; })()`);
    if (state.bytes !== last || state.left > 0 || state.asked) {
      if (state.bytes !== last) since = nowMs();
      last = state.bytes;
      return false;
    }
    return nowMs() - since >= quietMs;
  }, ms, 100);
}

/* The page's screen against the hub's: a second viewer on the same session
 * (the page's own URL and token; it states no size, so it moves nothing) is
 * sent the hub's snapshot, which a second, never-opened xterm of the page's
 * size parses. Row by row, trailing blanks trimmed. */
const COMPARE = `(async () => {
  const b = window.__bench;
  const term = b.term;
  let grid = null;
  const payload = await new Promise((resolve, reject) => {
    const ws = new b.Native(b.sessionUrl);
    ws.binaryType = 'arraybuffer';
    const timer = setTimeout(() => reject(new Error('no snapshot from the reference viewer')), 20000);
    ws.addEventListener('open', () => ws.send(JSON.stringify({ t: 'auth', token: b.token })));
    ws.addEventListener('message', (event) => {
      if (typeof event.data === 'string') {
        const frame = JSON.parse(event.data);
        if (frame.t === 'hello') grid = { cols: frame.session.cols, rows: frame.session.rows };
        return;
      }
      const bytes = new Uint8Array(event.data);
      if (bytes[0] !== 2) return;
      clearTimeout(timer);
      ws.close();
      resolve(bytes.subarray(9));
    });
    ws.addEventListener('error', () => reject(new Error('reference viewer socket failed')));
  });
  const ref = new window.Terminal({ cols: grid ? grid.cols : term.cols, rows: grid ? grid.rows : term.rows, allowProposedApi: true, scrollback: 0 });
  await new Promise((resolve) => ref.write(payload, resolve));
  const rowsOf = (t) => {
    const buffer = t.buffer.active;
    const out = [];
    for (let row = 0; row < t.rows; row++) {
      const line = buffer.getLine(buffer.baseY + row);
      // Trailing blanks trimmed: a snapshot writes the spaces a line ends in.
      out.push(line ? line.translateToString(true).trimEnd() : '');
    }
    return out;
  };
  const mine = rowsOf(term);
  const hub = rowsOf(ref);
  ref.dispose();
  const differ = [];
  for (let row = 0; row < mine.length; row++) if (mine[row] !== hub[row]) differ.push({ row, page: mine[row], hub: hub[row] });
  return { cols: term.cols, rows: term.rows, hub_grid: grid, equal: differ.length === 0, differing_rows: differ.length, first: differ.slice(0, 3), last_row: mine.filter((r) => r).slice(-1)[0] || '' };
})()`;

/* The history as a user scrolling up would find it: the lines in the normal
 * buffer (scrollback and screen); how many of them are the page's "output
 * skipped" marker (a dim line that starts with "··· "); and, for the flood,
 * whose every line starts with its own 8-digit number, how many lines carry
 * one and how many times that number jumps instead of counting up by one:
 * each jump is the edge of a fragment (output skipped there). */
const HISTORY = `(() => {
  const buffer = window.__bench.term.buffer.normal;
  let markers = 0;
  let numbered = 0;
  let breaks = 0;
  let previous = null;
  for (let i = 0; i < buffer.length; i++) {
    const line = buffer.getLine(i);
    if (!line) continue;
    const text = line.translateToString(true);
    if (text.startsWith('··· ')) markers += 1;
    if (line.isWrapped) continue;
    const head = text.slice(0, 9);
    if (head.length === 9 && head[8] === ' ' && /^[0-9]{8}$/.test(head.slice(0, 8))) {
      const n = Number(head.slice(0, 8));
      numbered += 1;
      if (previous !== null && n !== previous + 1) breaks += 1;
      previous = n;
    }
  }
  return { lines: buffer.length, markers, numbered, breaks };
})()`;

/* The burst's lines in the normal buffer, scrollback included. */
const SCROLLBACK = `(() => {
  const buffer = window.__bench.term.buffer.normal;
  let marker = -1;
  let end = -1;
  let next = 0;
  let inOrder = true;
  let count = 0;
  for (let i = 0; i < buffer.length; i++) {
    const line = buffer.getLine(i);
    if (!line || line.isWrapped) continue;
    const text = line.translateToString(true);
    if (text.includes('<MARK-EARLY>')) marker = i;
    else if (text.includes('<MARK-END>')) end = i;
    else if (text.startsWith('burst ')) {
      const n = Number(text.slice(6, 10));
      if (n !== next) inOrder = false;
      next = n + 1;
      count += 1;
    }
  }
  return { marker_line: marker, end_line: end, burst_lines: count, in_order: inOrder, buffer_lines: buffer.length, scrollback_setting: window.__bench.term.options.scrollback };
})()`;

async function scenario(page, other, name, dir) {
  const out = { name };
  // Each stub counts its own echoes.
  echoCount = 0;
  await page.eval('window.__bench.marks = new Map(); window.__bench.want = null');
  // Open the session from its row, as a person would.
  await page.eval(`(() => { for (const li of document.querySelectorAll('#sessions > li')) { const c = li.querySelector('.cwd'); if (c && c.title === ${JSON.stringify(dir)}) { li.querySelector('button.card').click(); return true; } } return false; })()`);
  await until(`${name}: the terminal`, () => page.eval(`document.body.dataset.pane === 'view' && !!document.querySelector('#terminal .xterm-rows')`), 30_000, 50);
  await sleep(1500);
  if (name === 'tui') {
    // The large-terminal case: the page holds the size, so the grid is the window's.
    await page.eval(`(() => { const t = document.getElementById('fitToggle'); if (!t.hidden && t.getAttribute('aria-pressed') !== 'true') t.click(); })()`);
    await sleep(2000);
  }
  out.grid = await hookTerminal(page);
  await page.eval(`window.__bench.term.focus()`);
  // quiet
  const quiet = [];
  for (let i = 0; i < 10; i++) {
    quiet.push(await echo(page));
    await sleep(150);
  }
  out.quiet = { echo_shown: stats(quiet.map((e) => e.shown_ms)), echo_net: stats(quiet.map((e) => e.net_ms)) };
  if (name === 'flood') {
    // burst: a moderate burst arrives whole, scrollback and all.
    const asks0 = await page.eval('window.__bench.asks');
    await key(page, 'm');
    await until('the burst', () => page.eval(`window.__bench.term.buffer.normal.length > 3000`), 60_000, 50);
    await settle(page, 'the burst to settle');
    out.burst = { ...(await page.eval(SCROLLBACK)), asks: (await page.eval('window.__bench.asks')) - asks0 };
    check(`${name}: burst intact`, out.burst.marker_line >= 0 && out.burst.end_line > out.burst.marker_line && out.burst.burst_lines === 3000 && out.burst.in_order && out.burst.asks === 0, out.burst);
  }
  // load
  await key(page, 'g');
  await sleep(1500);
  await page.eval(`(() => { const b = window.__bench; b.frames = []; b.longtasks = []; b.bytes0 = b.bytes; b.messages0 = b.messages; b.renders0 = b.renders; b.recording = true; })()`);
  const m0 = await metrics(page);
  const loadAsks0 = await page.eval('window.__bench.asks');
  const loadMarkers0 = await page.eval('window.__bench.markersWritten');
  const t0 = nowMs();
  const echoes = [];
  const gap = (seconds * 1000) / keys;
  for (let i = 0; i < keys; i++) {
    const at = nowMs();
    echoes.push(await echo(page));
    const rest = gap - (nowMs() - at);
    if (rest > 0) await sleep(rest);
  }
  while (nowMs() - t0 < seconds * 1000) await sleep(50);
  const m1 = await metrics(page);
  const rec = await page.eval(`(() => { const b = window.__bench; b.recording = false; return { frames: b.frames, longtasks: b.longtasks, bytes: b.bytes - b.bytes0, messages: b.messages - b.messages0, renders: b.renders - b.renders0 }; })()`);
  const wall = (m1.at - m0.at) / 1000;
  out.load = {
    seconds: Math.round(wall * 10) / 10,
    mb_per_s: Math.round((rec.bytes / wall / 1e6) * 100) / 100,
    messages_per_s: Math.round(rec.messages / wall),
    renders_per_s: Math.round((rec.renders / wall) * 10) / 10,
    frames: { ...stats(rec.frames), over_50ms: rec.frames.filter((f) => f > 50).length, fps: Math.round((rec.frames.length / wall) * 10) / 10 },
    longtasks: { count: rec.longtasks.length, total_ms: Math.round(rec.longtasks.reduce((a, b) => a + b, 0)), max_ms: Math.round(Math.max(0, ...rec.longtasks)) },
    ...busy(m0, m1),
    echo_net: stats(echoes.map((e) => e.net_ms)),
    echo_parsed: stats(echoes.map((e) => e.parsed_ms)),
    echo_shown: stats(echoes.map((e) => e.shown_ms)),
    echo_missing: echoes.filter((e) => e.shown_ms === null).length,
    asks: (await page.eval('window.__bench.asks')) - loadAsks0,
    // Markers written into the history during the load, and the history at
    // its end, the load still running.
    markers_written: (await page.eval('window.__bench.markersWritten')) - loadMarkers0,
    history: await page.eval(HISTORY),
  };
  // hidden: the load keeps running behind another tab
  await bench.cdp.send('Target.activateTarget', { targetId: other.targetId });
  await sleep(300);
  const state = await page.eval('document.visibilityState');
  const h0 = await metrics(page);
  const bytesHidden0 = await page.eval('window.__bench.bytes');
  const hiddenAsks0 = await page.eval('window.__bench.asks');
  // What xterm holds unparsed, every 200 ms while hidden.
  let pendingMax = 0;
  const hiddenUntil = nowMs() + hiddenSeconds * 1000;
  while (nowMs() < hiddenUntil) {
    pendingMax = Math.max(pendingMax, await page.eval(XTERM_PENDING));
    await sleep(200);
  }
  const h1 = await metrics(page);
  const pending = await page.eval(`(() => { const w = window.__bench.term._core && window.__bench.term._core._writeBuffer; if (!w) return null; let n = 0; for (const c of w._writeBuffer.slice(w._bufferOffset)) n += c.length; return n; })()`);
  const bytesHidden = (await page.eval('window.__bench.bytes')) - bytesHidden0;
  const hiddenAsks = (await page.eval('window.__bench.asks')) - hiddenAsks0;
  const rendersBefore = await page.eval('window.__bench.renders');
  const back = nowMs();
  await bench.cdp.send('Target.activateTarget', { targetId: page.targetId });
  // Current: everything that arrived before coming back has been parsed or
  // replaced by a screen asked for since - the first frame that arrived
  // after it has been parsed - and a render has followed. Not caught up
  // within a minute is a result, not a failure: a machine too slow to parse
  // the flood as fast as it comes never catches up.
  const parsedAt = await until('the screen after coming back', () => page.eval(`(() => { const b = window.__bench; return b.parsedArrival >= ${back} ? b.parsedWhen : null; })()`), 60_000, 5).catch(() => null);
  const caught = parsedAt
    ? await until('a render after it', () => page.eval(`(() => { const b = window.__bench; return b.renders > ${rendersBefore} && b.lastRender >= ${parsedAt} ? b.lastRender : null; })()`), 10_000, 5).catch(() => null)
    : null;
  out.hidden = {
    state,
    seconds: hiddenSeconds,
    received_mb: Math.round(bytesHidden / 1e4) / 100,
    ...busy(h0, h1),
    pending_bytes_at_return: pending,
    xterm_pending_max_mb: Math.round(pendingMax / 1e4) / 100,
    asks_while_hidden: hiddenAsks,
    current_after_ms: caught ? Math.round(caught - back) : null,
  };
  check(`${name}: xterm never near its discard limit while hidden`, pendingMax < XTERM_NEAR, { pending_max: pendingMax });
  // truth: the load stopped, and the page's screen against the hub's.
  await key(page, 'q');
  const settled = await settle(page, 'the screen after the load').then(() => true, () => false);
  out.truth = {
    settled,
    ...(await page.eval(COMPARE)),
    asks_total: await page.eval('window.__bench.asks'),
    snapshots_total: await page.eval('window.__bench.snapshots'),
    // After the load stopped and the page caught up; markers written since
    // this scenario's terminal was hooked.
    markers_written: await page.eval('window.__bench.markersWritten'),
    history: await page.eval(HISTORY),
  };
  check(`${name}: the page shows the hub's screen`, settled && out.truth.equal, out.truth);
  // A stretch of skipped output is one marker in the history, not one per
  // screen: a few at most (load, hidden phase, the stop) whatever the rate.
  check(`${name}: at most a few skipped-output markers in the history`, out.load.history.markers <= 3 && out.truth.history.markers <= 3, { load: out.load.history, truth: out.truth.history });
  await page.eval(`document.getElementById('back').click()`);
  await sleep(1000);
  console.log(JSON.stringify(out));
  return out;
}

try {
  bench = await PageBench.open({ alc, root, mode: 'flood', width, height });
  const dirs = { flood: path.join(root, 'work', 'flood'), tui: path.join(root, 'work', 'tui') };
  bench.share({ cwd: dirs.flood, mode: 'flood' });
  const hub = await bench.waitForHub();
  bench.share({ cwd: dirs.tui, mode: 'tui' });
  await until('two running sessions', async () => {
    const { body } = await bench.sessions();
    return body && body.filter((row) => row.state === 'running').length >= 2;
  });
  console.log(`hub ${hub.pid} port ${hub.port}`);
  await bench.startChrome();
  const page = await bench.tab();
  await page.send('Page.addScriptToEvaluateOnNewDocument', { source: INSTRUMENT });
  if (extraCss) {
    // The page's CSP allows no inline style; this is an experiment only.
    await page.send('Page.setBypassCSP', { enabled: true });
    await page.send('Page.addScriptToEvaluateOnNewDocument', {
      source: `document.addEventListener('DOMContentLoaded', () => { const s = document.createElement('style'); s.textContent = ${JSON.stringify(extraCss)}; document.head.append(s); });`,
    });
  }
  await page.send('Performance.enable');
  if (throttle > 1) await page.send('Emulation.setCPUThrottlingRate', { rate: throttle });
  await page.navigate(bench.pageUrl());
  await until('the rows', () => page.eval(`document.querySelectorAll('#sessions > li').length >= 2`), 60_000, 50);
  const other = await bench.tab();
  await bench.cdp.send('Target.activateTarget', { targetId: page.targetId });
  result.scenarios = [];
  for (const name of only) result.scenarios.push(await scenario(page, other, name, dirs[name]));
} catch (error) {
  failed = true;
  result.error = String(error.stack || error);
  console.error(`FAIL: ${error.stack || error}`);
} finally {
  if (bench) {
    const clean = await bench.close();
    Object.assign(result, bench.result);
    if (!clean) failed = true;
  }
  result.spawn_end = spawnBaseline();
  result.checks = checks;
  if (asserting && checks.some((c) => !c.ok)) failed = true;
  if (outFile) fs.writeFileSync(outFile, JSON.stringify(result, null, 2));
  console.log(JSON.stringify(result, null, 2));
  process.exitCode = failed ? 1 : 0;
}
