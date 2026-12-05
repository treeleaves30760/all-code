#!/usr/bin/env node
/* The usage pane after a tab comes back: how long until the figures it had
 * are on screen marked as not current (a), and until fresh figures are on
 * screen (b), with the hub's usage cache cold (the tab was hidden past the
 * hub's one-minute TTL) and warm (hidden a few seconds). Also counts what the
 * page asked for usage while hidden. Work package 13.
 *
 *   node scripts/bench/usage-return.mjs --alc <alc.exe, a debug build> --root <fresh dir>
 *        [--samples 5] [--vendor-ms 800] [--cold-hidden-s 65] [--warm-hidden-s 5]
 *        [--chrome <chrome.exe>] [--out <file.json>]
 *
 * A debug build because the vendors are a stand-in served by this process
 * (`ALC_USAGE_API_BASE`, compiled out of release builds): one Codex login
 * whose usage endpoint answers after --vendor-ms, as a real vendor takes
 * hundreds of milliseconds, with a used_percent that moves on every answer,
 * so new figures differ from old ones. Its auth.json is a fixture with an
 * unsigned token: nothing leaves this machine. Claude has no login in the
 * sandbox and is a "not signed in" row (no vendor call). The history reads
 * the sandbox home's (empty) agent histories: its build is cheap here, so
 * the history's share of (b) is a floor (see usage-hub-history.ps1 for a
 * real-sized one).
 *
 * The sandbox and the clean-up are page-harness.mjs's: every agent a stub,
 * a throwaway home and config dir, the hub on port 0 started by one stub
 * `alc claude --share`, Chrome headless with its own profile under --root,
 * everything this run started stopped only with proof that it started it.
 *
 * Hidden is simulated inside the page: `document.hidden` and
 * `document.visibilityState` are redefined and a `visibilitychange` event
 * is dispatched, which is what the page's scripts read (headless Chrome has
 * no window to minimise). t0 is taken just before that dispatch; (a) and (b)
 * are the first moments, by the page's performance clock, at which the DOM
 * showed them (a MutationObserver), and the next animation frame after
 * each (`*_frame_ms`, when it was painted). For a page from before the
 * marker, (a) does not exist - the old figures are shown unmarked - and (b)
 * is the end of the first ordinary /api/usage (and /api/usage/history)
 * response after t0 (Resource Timing), after which the page draws at once.
 */
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { PageBench, arg, sleep, spawnBaseline, stats, until } from './page-harness.mjs';

const alc = arg('--alc');
const root = arg('--root');
if (!alc || !root) {
  console.error('usage: node usage-return.mjs --alc <alc.exe> --root <fresh dir> [--samples 5] [--vendor-ms 800]');
  process.exit(2);
}
const samples = Number(arg('--samples', '5'));
const vendorMs = Number(arg('--vendor-ms', '800'));
const coldHiddenS = Number(arg('--cold-hidden-s', '65'));
const warmHiddenS = Number(arg('--warm-hidden-s', '5'));
const out = arg('--out');

/* ------------------------------------------------------------ the vendor */

let vendorCalls = 0;
const vendor = http.createServer((request, response) => {
  vendorCalls += 1;
  const used = 10 + (vendorCalls % 80);
  setTimeout(() => {
    if (!request.url.startsWith('/backend-api/wham/usage')) {
      response.writeHead(404, { 'content-type': 'application/json' });
      response.end('{"error":"not found"}');
      return;
    }
    response.writeHead(200, { 'content-type': 'application/json' });
    response.end(JSON.stringify({
      plan_type: 'plus',
      rate_limit: {
        allowed: true,
        limit_reached: false,
        primary_window: { used_percent: used, limit_window_seconds: 18000, reset_after_seconds: 7800 },
        secondary_window: { used_percent: 12, limit_window_seconds: 604800, reset_after_seconds: 350000 },
      },
      credits: { has_credits: false, unlimited: false },
    }));
  }, vendorMs);
});
await new Promise((resolve) => vendor.listen(0, '127.0.0.1', resolve));
const vendorBase = `http://127.0.0.1:${vendor.address().port}`;

function codexHome(dir) {
  const encode = (value) => Buffer.from(JSON.stringify(value)).toString('base64url');
  const token = `${encode({ alg: 'none', typ: 'JWT' })}.${encode({
    exp: 4_000_000_000,
    email: 'bench@example.com',
    chatgpt_account_id: 'acct_bench',
    'https://api.openai.com/auth': { chatgpt_plan_type: 'plus' },
  })}.signature`;
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(path.join(dir, 'auth.json'), JSON.stringify({
    tokens: { access_token: token, refresh_token: 'refresh', id_token: token, account_id: 'acct_bench' },
  }));
}

/* ------------------------------------------------------------- the page */

/* Installed in the page: hide and show it, and time what follows. */
const PROBE = `(() => {
  if (window.__probe) return;
  let hidden = false;
  Object.defineProperty(document, 'hidden', { configurable: true, get: () => hidden });
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => (hidden ? 'hidden' : 'visible') });
  const fresh = () => document.getElementById('usageFresh');
  const accounts = () => (document.getElementById('accounts') || {}).textContent || '';
  window.__probe = {
    set(value) {
      hidden = value;
      const t0 = performance.now();
      const before = accounts();
      const marks = { t0 };
      const look = () => {
        const now = performance.now();
        const f = fresh();
        const shown = accounts().length > 0;
        if (f && !f.hidden && shown && marks.a === undefined && /stale|failed/.test(f.dataset.state)) {
          marks.a = now;
          requestAnimationFrame(() => { marks.a_frame = performance.now(); });
        }
        if (f && f.dataset.state === 'current' && f.dataset.refreshing === 'false' && marks.b === undefined && marks.a !== undefined) {
          marks.b = now;
          requestAnimationFrame(() => { marks.b_frame = performance.now(); });
        }
        if (marks.changed === undefined && accounts() !== before) marks.changed = now;
      };
      const observer = new MutationObserver(look);
      observer.observe(document.body, { subtree: true, childList: true, characterData: true, attributes: true });
      window.__marks = marks;
      window.__observer = observer;
      document.dispatchEvent(new Event('visibilitychange'));
      look();
      return t0;
    },
    stop() {
      if (window.__observer) window.__observer.disconnect();
      return window.__marks;
    },
    requests(since) {
      return performance.getEntriesByType('resource')
        .filter((e) => e.name.includes('/api/usage') && e.startTime >= since)
        .map((e) => ({ path: new URL(e.name).pathname + new URL(e.name).search, start: e.startTime, end: e.responseEnd }));
    },
  };
})()`;

const bench = await PageBench.open({ alc, root });
const result = {
  alc,
  vendor_ms: vendorMs,
  samples,
  cold_hidden_s: coldHiddenS,
  warm_hidden_s: warmHiddenS,
  spawn_baseline_ms: spawnBaseline(),
  cold: [],
  warm: [],
};
let ok = false;
try {
  const home = path.join(root, 'codex-login');
  codexHome(home);
  const upsert = bench.run(['config', 'upsert', 'codex', '--kind', 'codex', '--codex-home', home]);
  if (upsert.status !== 0) throw new Error(`config upsert failed: ${upsert.stderr || upsert.stdout}`);
  bench.env.ALC_USAGE_API_BASE = vendorBase;
  bench.share();
  await bench.waitForHub();
  await bench.startChrome();
  const tab = await bench.tab(bench.pageUrl());
  await until('the page', () => tab.eval('Boolean(window.AlcShell)'), 60_000);
  await tab.eval(PROBE);
  await tab.eval("window.AlcShell.showPane('usage')");
  await until('usage on screen', () => tab.eval("document.getElementById('accounts').textContent.length > 0"), 60_000);
  result.marker = await tab.eval("Boolean(document.getElementById('usageFresh'))");
  await sleep(2000);

  async function sample(hiddenS) {
    await tab.eval('window.__probe.set(true)');
    const hiddenAt = await tab.eval('performance.now()');
    await sleep(hiddenS * 1000);
    const asked = await tab.eval(`window.__probe.requests(${hiddenAt})`);
    const t0 = await tab.eval('window.__probe.set(false)');
    // Long enough for a cold build behind a slow vendor, and a history.
    await until('fresh figures', async () => {
      const marks = await tab.eval('window.__marks');
      const done = await tab.eval(`window.__probe.requests(${t0}).filter((r) => !r.path.includes('stale=1') && r.end > 0)`);
      const history = done.some((r) => r.path.startsWith('/api/usage/history'));
      const report = done.some((r) => r.path === '/api/usage');
      return result.marker ? marks.b !== undefined && marks.b_frame !== undefined : history && report;
    }, 60_000, 20);
    await sleep(300);
    const marks = await tab.eval('window.__probe.stop()');
    const requests = await tab.eval(`window.__probe.requests(${t0})`);
    const ordinary = (prefix) => requests.find((r) => !r.path.includes('stale=1') && (prefix === '/api/usage' ? r.path === '/api/usage' : r.path.startsWith(prefix)));
    const report = ordinary('/api/usage');
    const history = ordinary('/api/usage/history');
    const rel = (x) => (x === undefined || x === null ? null : Math.round((x - t0) * 10) / 10);
    return {
      hidden_s: hiddenS,
      asked_while_hidden: asked.length,
      a_ms: rel(marks.a),
      a_frame_ms: rel(marks.a_frame),
      b_ms: rel(marks.b),
      b_frame_ms: rel(marks.b_frame),
      figures_changed_ms: rel(marks.changed),
      report_first_request_ms: report ? rel(report.start) : null,
      report_response_ms: report ? rel(report.end) : null,
      history_first_request_ms: history ? rel(history.start) : null,
      history_response_ms: history ? rel(history.end) : null,
      requests: requests.map((r) => ({ path: r.path, start: rel(r.start), end: rel(r.end) })),
    };
  }

  for (let i = 0; i < samples; i++) {
    result.warm.push(await sample(warmHiddenS));
    console.log('warm', JSON.stringify(result.warm.at(-1)));
    result.cold.push(await sample(coldHiddenS));
    console.log('cold', JSON.stringify(result.cold.at(-1)));
  }
  const summary = (list) => Object.fromEntries(
    ['a_ms', 'a_frame_ms', 'b_ms', 'b_frame_ms', 'report_response_ms', 'history_response_ms', 'asked_while_hidden'].map((key) => [key, stats(list.map((s) => s[key]))]),
  );
  result.summary = { warm: summary(result.warm), cold: summary(result.cold) };
  result.vendor_calls = vendorCalls;
  ok = true;
} finally {
  const clean = await bench.close();
  vendor.close();
  result.hub_pid = bench.result.hub_pid;
  result.started = bench.started.map((entry) => ({ pid: entry.id, label: entry.label }));
  result.left_after_stop = bench.result.left_after_stop;
  result.stops = bench.result.stops;
  result.clean = clean;
  const text = JSON.stringify(result, null, 2);
  if (out) fs.writeFileSync(out, text);
  console.log(JSON.stringify({ summary: result.summary, spawn_baseline_ms: result.spawn_baseline_ms, clean, ok, started: result.started, left_after_stop: result.left_after_stop }, null, 2));
}
