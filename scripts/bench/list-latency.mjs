#!/usr/bin/env node
/* How long the page takes to show a session that was created, renamed or
 * ended, measured in a real Chrome (headless, its own profile under --root),
 * and what the page asks the hub for while it sits idle, visible and hidden.
 *
 *   node scripts/bench/list-latency.mjs --alc <alc.exe> --root <fresh dir>
 *        [--trials 20] [--wait-ms 15000] [--poll-ms 10] [--idle-seconds 30]
 *        [--chrome <chrome.exe>] [--out <file.json>]
 *
 * The sandbox and the clean-up are page-harness.mjs's (model-latency.mjs's
 * rules): every agent a stub (StubAgent.cs, "model" mode: an interactive
 * session that stays up), a throwaway home and config dir, the hub on port 0.
 *
 * Per trial k, three events, each timed from the moment the hub knew it to
 * the moment the page's DOM showed it:
 *   new      a share client started in <root>\work\wKK; the row whose path
 *            is that folder appears
 *   renamed  `alc rename <id> bench-k`; that row's name reads bench-k
 *   ended    DELETE /api/sessions/<id> (the page's own stop); that row is
 *            drawn exited
 * "The hub knew it" is the first answer to a GET /api/sessions this script
 * sends every --poll-ms that carries the change; `hub_ms` is that answer's
 * arrival, and the hub learned it no earlier than the send of the poll
 * before (`hub_lo_ms`). The DOM moment is taken in the page by a
 * MutationObserver installed before the page's own scripts run
 * (performance.timeOrigin + now: the system clock, as this process's), and
 * `dom_ms - hub_ms` is reported (a lower bound; at most one poll interval plus
 * a round trip below the truth), with `dom_ms - hub_lo_ms` as the upper bound.
 *
 * Then a dropped connection: every WebSocket the page holds is closed from
 * the page's side (found with Runtime.queryObjects, no page change needed), a
 * session is renamed while the page is reconnecting, and the time until the
 * page shows it - with no reload - is recorded.
 *
 * Then idle: the requests the page makes in --idle-seconds while visible, and
 * in as many while hidden (another tab brought to the front; the script
 * checks document.visibilityState really is "hidden" and says so if not).
 */
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { PageBench, arg, nowMs, sleep, spawnBaseline, stats, until } from './page-harness.mjs';

const alc = arg('--alc', '');
const root = path.resolve(arg('--root', ''));
const trials = Number(arg('--trials', '20'));
const waitMs = Number(arg('--wait-ms', '15000'));
const pollMs = Number(arg('--poll-ms', '10'));
const idleSeconds = Number(arg('--idle-seconds', '30'));
const outFile = arg('--out', '');

const result = { alc: path.resolve(alc), trials, poll_ms: pollMs, when: new Date().toISOString() };
result.spawn_start = spawnBaseline();
let failed = false;
let bench = null;
let polling = false;
let poller = null;

/* The page-side probe: rows by their folder (the `.cwd` title), what each
 * row shows, and when each state was first seen. */
const PROBE = `(() => {
  const probe = { seen: new Map(), requests: [] };
  window.__probe = probe;
  const now = () => performance.timeOrigin + performance.now();
  function scan() {
    const at = now();
    for (const li of document.querySelectorAll('#sessions > li')) {
      const cwd = li.querySelector('.cwd');
      const name = li.querySelector('.name');
      const button = li.querySelector('button.card');
      if (!cwd || !cwd.title) continue;
      const keys = ['new:' + cwd.title, 'name:' + cwd.title + '=' + (name ? name.textContent : '')];
      if (button && button.classList.contains('exited')) keys.push('exited:' + cwd.title);
      for (const key of keys) if (!probe.seen.has(key)) probe.seen.set(key, at);
    }
  }
  probe.get = (key) => probe.seen.get(key) || null;
  document.addEventListener('DOMContentLoaded', () => {
    const list = document.getElementById('sessions');
    new MutationObserver(scan).observe(list, { subtree: true, childList: true, characterData: true, attributes: true });
    scan();
  });
})();`;

function runAsync(args) {
  return new Promise((resolve) => {
    const child = spawn(bench.alc, ['--config-dir', bench.config, ...args], { env: bench.env, cwd: root, windowsHide: true });
    let out = '';
    child.stdout.on('data', (d) => (out += d));
    child.stderr.on('data', (d) => (out += d));
    child.on('close', (code) => resolve({ code, out }));
  });
}

try {
  bench = await PageBench.open({ alc, root, mode: 'model' });
  const work = (k) => path.join(root, 'work', `w${String(k).padStart(2, '0')}`);
  bench.share({ cwd: work(0) });
  const hub = await bench.waitForHub();
  const first = await until('a running session', async () => {
    try {
      const { body } = await bench.sessions();
      return body && body.find((row) => row.state === 'running');
    } catch {
      return null;
    }
  });
  console.log(`hub ${hub.pid} port ${hub.port}; first session ${first.id} in ${first.cwd}`);

  // What the hub knows, every pollMs: key -> { at, sentBefore }.
  const known = new Map();
  let etag = null;
  let lastSent = nowMs();
  polling = true;
  poller = (async () => {
    while (polling) {
      const sent = nowMs();
      try {
        const answer = await bench.sessions(etag);
        const at = nowMs();
        if (answer.status === 200) {
          etag = answer.etag;
          for (const row of answer.body || []) {
            const keys = [`new:${row.cwd}`, `name:${row.cwd}=${row.name}`];
            if (row.state === 'exited') keys.push(`exited:${row.cwd}`);
            for (const key of keys) if (!known.has(key)) known.set(key, { at, lo: lastSent, id: row.id });
          }
        }
      } catch {
        // A refused poll is retried.
      }
      lastSent = sent;
      await sleep(pollMs);
    }
  })();

  await bench.startChrome();
  const page = await bench.tab();
  await page.send('Page.addScriptToEvaluateOnNewDocument', { source: PROBE });
  await page.send('Network.enable');
  const requests = [];
  page.on('Network.requestWillBeSent', (event) => {
    const url = new URL(event.request.url);
    requests.push({ at: nowMs(), path: url.pathname, type: event.type });
  });
  await page.navigate(bench.pageUrl());
  await until('the first row on the page', () => page.eval(`!!window.__probe && !!window.__probe.get(${JSON.stringify(`new:${first.cwd}`)})`), 60_000, 50);
  await sleep(1000);

  async function measure(kind, key, act) {
    const started = nowMs();
    await act();
    const deadline = started + waitMs;
    let hubAt = null;
    let domAt = null;
    while (nowMs() < deadline && (hubAt === null || domAt === null)) {
      if (hubAt === null && known.has(key)) hubAt = known.get(key);
      if (domAt === null) domAt = await page.eval(`window.__probe.get(${JSON.stringify(key)})`);
      if (hubAt === null || domAt === null) await sleep(5);
    }
    const r = (x) => Math.round(x * 10) / 10;
    const row = {
      kind,
      key,
      hub_ms: hubAt ? r(hubAt.at - started) : null,
      dom_ms: domAt ? r(domAt - started) : null,
      latency_ms: hubAt && domAt ? r(domAt - hubAt.at) : null,
      latency_hi_ms: hubAt && domAt ? r(domAt - hubAt.lo) : null,
    };
    console.log(JSON.stringify(row));
    return { row, id: hubAt && hubAt.id };
  }

  const rows = [];
  for (let k = 1; k <= trials; k++) {
    const dir = work(k);
    const created = await measure('new', `new:${dir}`, async () => bench.share({ cwd: dir }));
    rows.push(created.row);
    const id = created.id;
    if (!id) continue;
    // A running session, so the rename and the stop act on a live agent.
    await until(`session ${k} running`, async () => {
      const { body } = await bench.sessions();
      const card = body && body.find((c) => c.id === id);
      return card && card.state === 'running' && card.pid;
    }, 60_000);
    await sleep(200);
    rows.push((await measure('renamed', `name:${dir}=bench-${k}`, () => runAsync(['rename', id, `bench-${k}`]))).row);
    await sleep(200);
    rows.push((await measure('ended', `exited:${dir}`, () => bench.http('DELETE', `/api/sessions/${encodeURIComponent(id)}`))).row);
    await sleep(300);
  }
  result.rows = rows;
  for (const kind of ['new', 'renamed', 'ended']) {
    const mine = rows.filter((r) => r.kind === kind);
    result[kind] = { latency: stats(mine.map((r) => r.latency_ms)), latency_hi: stats(mine.map((r) => r.latency_hi_ms)), missing: mine.filter((r) => r.latency_ms === null).length };
  }
  result.all = { latency: stats(rows.map((r) => r.latency_ms)), latency_hi: stats(rows.map((r) => r.latency_hi_ms)) };

  // A dropped connection: the page's sockets closed under it, a change made
  // while it reconnects, and the page left to find it on its own.
  {
    const dir = work(99);
    bench.share({ cwd: dir });
    const id = await until('the reconnect session', () => known.has(`new:${dir}`) && known.get(`new:${dir}`).id, 60_000);
    await until('the reconnect session on the page', () => page.eval(`!!window.__probe.get(${JSON.stringify(`new:${dir}`)})`), 30_000, 20);
    const proto = await page.send('Runtime.evaluate', { expression: 'WebSocket.prototype' });
    const found = await page.send('Runtime.queryObjects', { prototypeObjectId: proto.result.objectId });
    const closed = await page.send('Runtime.callFunctionOn', {
      objectId: found.objects.objectId,
      functionDeclaration: 'function () { let n = 0; for (const ws of this) { if (ws.readyState <= 1) { ws.close(); n++; } } return n; }',
      returnByValue: true,
    });
    const dropped = nowMs();
    const renamed = await runAsync(['rename', id, 'after-drop']);
    const key = `name:${dir}=after-drop`;
    let domAt = null;
    const deadline = dropped + 30_000;
    while (nowMs() < deadline && !domAt) {
      domAt = await page.eval(`window.__probe.get(${JSON.stringify(key)})`);
      if (!domAt) await sleep(10);
    }
    result.reconnect = {
      sockets_closed: closed.result.value,
      rename_exit: renamed.code,
      hub_knew_ms: known.has(key) ? Math.round(known.get(key).at - dropped) : null,
      page_showed_ms: domAt ? Math.round(domAt - dropped) : null,
    };
    console.log(`reconnect: ${JSON.stringify(result.reconnect)}`);
  }

  // Idle: what the page asks for while nothing happens.
  polling = false;
  await poller;
  const count = (from, to) => {
    const inWindow = requests.filter((r) => r.at >= from && r.at < to && r.path.startsWith('/api/'));
    const byPath = {};
    for (const r of inWindow) byPath[r.path] = (byPath[r.path] || 0) + 1;
    return { total: inWindow.length, by_path: byPath };
  };
  await sleep(2000);
  let from = nowMs();
  await sleep(idleSeconds * 1000);
  result.idle_visible = { seconds: idleSeconds, state: await page.eval('document.visibilityState'), ...count(from, nowMs()) };
  const other = await bench.tab();
  await bench.cdp.send('Target.activateTarget', { targetId: other.targetId });
  await sleep(1000);
  const hiddenState = await page.eval('document.visibilityState');
  from = nowMs();
  await sleep(idleSeconds * 1000);
  result.idle_hidden = { seconds: idleSeconds, state: hiddenState, ...count(from, nowMs()) };
  // Back to the front: the page must catch up at once.
  await bench.cdp.send('Target.activateTarget', { targetId: page.targetId });
  const back = nowMs();
  await sleep(1500);
  result.idle_back = { state: await page.eval('document.visibilityState'), ...count(back, nowMs()) };
  console.log(`idle visible ${JSON.stringify(result.idle_visible)}\nidle hidden ${JSON.stringify(result.idle_hidden)}\nback ${JSON.stringify(result.idle_back)}`);
} catch (error) {
  failed = true;
  result.error = String(error.stack || error);
  console.error(`FAIL: ${error.stack || error}`);
} finally {
  polling = false;
  if (poller) await poller.catch(() => {});
  if (bench) {
    const clean = await bench.close();
    Object.assign(result, bench.result);
    if (!clean) failed = true;
  }
  result.spawn_end = spawnBaseline();
  if (outFile) fs.writeFileSync(outFile, JSON.stringify(result, null, 2));
  const { rows, ...summary } = result;
  console.log(JSON.stringify(summary, null, 2));
  process.exitCode = failed ? 1 : 0;
}
