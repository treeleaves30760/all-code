#!/usr/bin/env node
/* What an idle page asks the hub for, how soon it learns that the page's
 * folder changed, and what the hub spends meanwhile - measured in a real
 * Chrome (headless, its own profile under --root).
 *
 *   node scripts/bench/web-push.mjs --alc <alc.exe> --root <fresh dir>
 *        [--idle-seconds 60] [--trials 10] [--wait-ms 8000]
 *        [--chrome <chrome.exe>] [--out <file.json>]
 *
 * The sandbox and the clean-up are page-harness.mjs's: every agent a stub
 * (StubAgent.cs, "model" mode), a throwaway home, APPDATA, LOCALAPPDATA and
 * config dir (ALC_CONFIG_DIR too), the hub on port 0, every process stopped
 * by proof, never by PID alone. One stub session is shared, one page opened.
 *
 * Phases, in order:
 *   idle_visible   requests the page sends while seen and idle, per path,
 *                  over --idle-seconds; the hub's CPU time and I/O operation
 *                  counts over the same window (Win32_Process: kernel + user
 *                  time, read/write/other operation counts), scaled to a minute
 *   idle_hidden    the same with the page's tab behind another (the script
 *                  checks document.visibilityState really is "hidden")
 *   api            --trials changes through the hub (POST /api/web/settings,
 *                  alternating two themes) made by this script, as another page
 *                  would; for each, the time from sending it to the page's
 *                  `web` event carrying a new revision (the event mods get)
 *   disk           --trials changes made on disk (a mod stylesheet under the
 *                  config dir's web/mods/, rewritten), timed the same way from
 *                  the write; a random 0-4 s pause before each, so a poll's
 *                  phase is not always the same
 *   no_page        the page's tab closed (its sockets with it), the hub's cost
 *                  over --idle-seconds with no page at all
 *
 * The page's clock and this script's are both the system clock
 * (performance.timeOrigin + now), as in list-latency.mjs.
 */
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { PageBench, arg, nowMs, sleep, spawnBaseline, stats, until } from './page-harness.mjs';

const alc = arg('--alc', '');
const root = path.resolve(arg('--root', ''));
const idleSeconds = Number(arg('--idle-seconds', '60'));
const trials = Number(arg('--trials', '10'));
const waitMs = Number(arg('--wait-ms', '8000'));
const outFile = arg('--out', '');

const result = { alc: path.resolve(alc), idle_seconds: idleSeconds, trials, when: new Date().toISOString() };
result.spawn_start = spawnBaseline();
let failed = false;
let bench = null;

/* The page-side probe: every `web` event (what mods get when the folder's
 * revision moves) with its time. */
const PROBE = `(() => {
  const probe = { web: [] };
  window.__probe = probe;
  const now = () => performance.timeOrigin + performance.now();
  const hook = () => {
    if (!window.AlcShell || !window.AlcShell.on) return setTimeout(hook, 5);
    window.AlcShell.on('web', (web) => probe.web.push({ at: now(), rev: web && web.revision }));
  };
  document.addEventListener('DOMContentLoaded', hook);
})();`;

/* The hub's CPU use and I/O operation counts now. Kernel + user time is
 * kept by Windows in clock ticks (15.6 ms), too coarse for a hub that idles,
 * so the CPU cycles the process's threads ran (QueryProcessCycleTime, exact)
 * are read too; `cpu_ms_at_ghz` converts them at the processor's base
 * clock (Win32_Processor.MaxClockSpeed), an estimate of time. */
const CYCLES = `Add-Type -Namespace B -Name C -MemberDefinition '[DllImport("kernel32.dll")] public static extern System.IntPtr OpenProcess(uint a, bool i, int p); [DllImport("kernel32.dll")] public static extern bool QueryProcessCycleTime(System.IntPtr h, out ulong c); [DllImport("kernel32.dll")] public static extern bool CloseHandle(System.IntPtr h);'`;
let clockGhz = null;
function hubCounters(pid) {
  const id = Number(pid);
  const out = execFileSync(
    'powershell.exe',
    [
      '-NoProfile',
      '-NonInteractive',
      '-Command',
      `${CYCLES}; $h = [B.C]::OpenProcess(0x1000, $false, ${id}); $c = [uint64]0; [void][B.C]::QueryProcessCycleTime($h, [ref]$c); [void][B.C]::CloseHandle($h); ` +
        `$p = Get-CimInstance Win32_Process -Filter "ProcessId=${id}"; $mhz = (Get-CimInstance Win32_Processor | Select-Object -First 1).MaxClockSpeed; ` +
        `'{0} {1} {2} {3} {4} {5} {6}' -f $p.KernelModeTime, $p.UserModeTime, $p.ReadOperationCount, $p.WriteOperationCount, $p.OtherOperationCount, $c, $mhz`,
    ],
    { encoding: 'utf8' },
  ).trim();
  const [kernel, user, reads, writes, other, cycles, mhz] = out.split(/\s+/).map(Number);
  clockGhz = mhz / 1000;
  return { at: nowMs(), cpu_ms: (kernel + user) / 10_000, reads, writes, other, cycles };
}

function perMinute(before, after) {
  const minutes = (after.at - before.at) / 60_000;
  const r = (x) => Math.round((x / minutes) * 10) / 10;
  const cycles = after.cycles - before.cycles;
  return {
    seconds: Math.round((after.at - before.at) / 100) / 10,
    cpu_ms_per_min_ticks: r(after.cpu_ms - before.cpu_ms),
    megacycles_per_min: r(cycles / 1e6),
    cpu_ms_per_min_at_ghz: clockGhz ? r(cycles / (clockGhz * 1e6)) : null,
    clock_ghz: clockGhz,
    reads_per_min: r(after.reads - before.reads),
    writes_per_min: r(after.writes - before.writes),
    other_ops_per_min: r(after.other - before.other),
  };
}

try {
  bench = await PageBench.open({ alc, root, mode: 'model' });
  bench.env.ALC_CONFIG_DIR = bench.config;
  bench.share({ cwd: path.join(root, 'work') });
  const hub = await bench.waitForHub();
  await until('a running session', async () => {
    try {
      const { body } = await bench.sessions();
      return body && body.find((row) => row.state === 'running');
    } catch {
      return null;
    }
  });
  console.log(`hub ${hub.pid} port ${hub.port}`);
  const web = path.join(bench.config, 'web');

  const post = async (route, body) => {
    const response = await fetch(`http://127.0.0.1:${hub.port}${route}`, {
      method: 'POST',
      headers: { Authorization: `Bearer ${hub.operator}`, 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    });
    await response.text();
    return response.status;
  };
  const revision = async () => {
    const response = await fetch(`http://127.0.0.1:${hub.port}/api/web`, { headers: { Authorization: `Bearer ${hub.operator}` } });
    return (await response.json()).revision;
  };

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
  await until('the page to apply the folder', () => page.eval('window.__probe && window.__probe.web.length > 0'), 60_000, 50);
  await sleep(3000);

  const count = (from, to) => {
    const inWindow = requests.filter((r) => r.at >= from && r.at < to && r.path.startsWith('/api/'));
    const byPath = {};
    for (const r of inWindow) byPath[r.path] = (byPath[r.path] || 0) + 1;
    const minutes = (to - from) / 60_000;
    return { total: inWindow.length, per_min: Math.round((inWindow.length / minutes) * 10) / 10, by_path: byPath };
  };

  // Idle, seen.
  let from = nowMs();
  let before = hubCounters(hub.pid);
  await sleep(idleSeconds * 1000);
  let after = hubCounters(hub.pid);
  result.idle_visible = { state: await page.eval('document.visibilityState'), requests: count(from, nowMs()), hub: perMinute(before, after) };
  console.log(`idle visible ${JSON.stringify(result.idle_visible)}`);

  // Idle, hidden.
  const other = await bench.tab();
  await bench.cdp.send('Target.activateTarget', { targetId: other.targetId });
  await sleep(1000);
  const hiddenState = await page.eval('document.visibilityState');
  from = nowMs();
  before = hubCounters(hub.pid);
  await sleep(idleSeconds * 1000);
  after = hubCounters(hub.pid);
  result.idle_hidden = { state: hiddenState, requests: count(from, nowMs()), hub: perMinute(before, after) };
  console.log(`idle hidden ${JSON.stringify(result.idle_hidden)}`);
  await bench.cdp.send('Target.activateTarget', { targetId: page.targetId });
  const back = nowMs();
  await sleep(2000);
  result.back = { state: await page.eval('document.visibilityState'), requests: count(back, nowMs()) };
  await other.close();
  await sleep(1000);

  // A change, timed to the page's `web` event with a revision it did not have.
  async function timed(kind, act) {
    const seen = await page.eval('window.__probe.web.length');
    const known = await revision();
    const started = nowMs();
    await act();
    const deadline = started + waitMs;
    let event = null;
    while (nowMs() < deadline && !event) {
      event = await page.eval(`window.__probe.web.slice(${seen}).find((e) => e.rev !== ${JSON.stringify(known)}) || null`);
      if (!event) await sleep(2);
    }
    const row = { kind, page_ms: event ? Math.round((event.at - started) * 10) / 10 : null };
    console.log(JSON.stringify(row));
    return row;
  }

  const rows = [];
  for (let k = 0; k < trials; k++) {
    await sleep(500 + Math.random() * 4000);
    rows.push(await timed('api', async () => {
      const status = await post('/api/web/settings', { theme: k % 2 ? 'fjord' : 'paper' });
      if (status !== 200) throw new Error(`settings save answered ${status}`);
    }));
  }
  fs.mkdirSync(path.join(web, 'mods', 'bench'), { recursive: true });
  for (let k = 0; k < trials; k++) {
    await sleep(500 + Math.random() * 4000);
    rows.push(await timed('disk', async () => fs.writeFileSync(path.join(web, 'mods', 'bench', 'mod.css'), `/* ${k} */ body { --bench: ${k}; }\n`)));
  }
  result.rows = rows;
  for (const kind of ['api', 'disk']) {
    const mine = rows.filter((r) => r.kind === kind);
    result[kind] = { page_ms: stats(mine.map((r) => r.page_ms)), missing: mine.filter((r) => r.page_ms === null).length };
  }

  // No page at all.
  await page.close();
  await sleep(5000);
  before = hubCounters(hub.pid);
  await sleep(idleSeconds * 1000);
  after = hubCounters(hub.pid);
  result.no_page = { hub: perMinute(before, after) };
  console.log(`no page ${JSON.stringify(result.no_page)}`);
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
  if (outFile) fs.writeFileSync(outFile, JSON.stringify(result, null, 2));
  const { rows, ...summary } = result;
  console.log(JSON.stringify(summary, null, 2));
  process.exitCode = failed ? 1 : 0;
}
