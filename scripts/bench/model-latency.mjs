#!/usr/bin/env node
/* How long a page waits to learn a session's new model (the bug that started
 * the 20x work: "the page's model does not update right after switching").
 *
 *   node scripts/bench/model-latency.mjs --alc <alc.exe> --root <fresh dir> [--mux <pairmux.exe>]
 *        [--trials 20] [--wait-ms 15000] [--poll-ms 10] [--out <file.json>]
 *
 * Everything lives under --root: a throwaway --config-dir, a throwaway home
 * (USERPROFILE, HOME, CLAUDE_CONFIG_DIR, CODEX_HOME), and the stubs of
 * StubAgent.cs, made by BenchSafety.ps1's New-BenchSandbox. ALC_CLAUDE_BIN is
 * the stub in its "model" mode: for every line typed it prints
 * `Set model to Bench <n> for this session only` (Claude Code's own wording)
 * and then `S<unix us>E`, the precise wall clock taken just before it wrote
 * that line. Every other ALC_*_BIN and ALC_PAIRMUX (unless --mux) is the
 * refusing stub; no real agent can start, and the script refuses to run if an
 * override is missing or outside --root.
 *
 * One session (`alc claude --share`, plus `--mux` with --mux), one page
 * client on its WebSocket, and one poller asking GET /api/sessions, waiting
 * --poll-ms after each response (using ETags when available). Per trial the
 * client types a line and records, against the stub's clock stamp:
 *   output_ms  the binary frame carrying the stamp reached the client
 *   card_ms    a pushed `card` frame carried the new model (none: no push)
 *   poll_ms    the first /api/sessions answer carrying the new model; includes
 *              request time (none within --wait-ms: not observed in time)
 * The stub's stamp is the system's precise wall clock
 * (GetSystemTimePreciseAsFileTime); this process stamps arrivals on
 * performance.timeOrigin + performance.now(), a monotonic clock anchored to
 * the wall clock once, when node started. The two drift and step apart while
 * Windows disciplines its wall clock (a 15 ms step mid-run, and constant
 * offsets of -0.6 to +0.1 ms, are in the WP10 files: the negative output_ms).
 * So before every trial the offset between them is read off a second copy of
 * the stub, in the same mode, over pipes (the reading with the shortest round
 * trip of five; its error is under half that round trip, ~0.05 ms), and every
 * arrival is put on the stub's clock with it (`clock_offset_ms` in each row).
 * card_minus_output_ms is on this process's clock alone.
 *
 * With --mux, pairmux's runtime directory is a short one this script creates
 * under the system's temporary folder and removes at the end (TMP, TEMP and
 * PAIRMUX_TMPDIR): a socket path over 100 bytes keeps pairmux from starting,
 * and alc's own fallback for a deep config dir (`%TEMP%\alc-mux`) would put
 * the benchmark's sockets beside those of every other alc on the machine.
 *
 * Stops the hub with --drain and checks that no process naming --root is left.
 * Whatever is left is stopped - on Ctrl-C too - only through proof that this
 * run started it (owned.mjs, the rule of BenchSafety.ps1): a PID with the
 * start time recorded when it was adopted (share client, hub) or listed
 * (started after this run, running from under --root or naming a directory
 * inside it), re-read immediately before the stop. Never a bare PID.
 */
import { spawn, spawnSync, execFileSync } from 'node:child_process';
import fs from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import crypto from 'node:crypto';
import { startPolling } from './poll.mjs';
import { adopt, safetyProblems, sandboxEnv, stopOwned, sweep, ticksNow } from './owned.mjs';

const arg = (name, fallback) => {
  const at = process.argv.indexOf(name);
  return at > 0 && process.argv[at + 1] !== undefined && !process.argv[at + 1].startsWith('--') ? process.argv[at + 1] : fallback;
};
const alc = path.resolve(arg('--alc', ''));
const root = path.resolve(arg('--root', ''));
const pairmux = arg('--mux', '');
const trials = Number(arg('--trials', '20'));
const waitMs = Number(arg('--wait-ms', '15000'));
const pollMs = Number(arg('--poll-ms', '10'));
const outFile = arg('--out', '');
fs.mkdirSync(root, { recursive: true });
if (fs.readdirSync(root).length) {
  console.error(`${root} is not empty`);
  process.exit(2);
}
// Nothing this run starts can have started before this (less a second for
// clock granularity).
const since = ticksNow(1000);
const config = path.join(root, 'config');
fs.mkdirSync(config, { recursive: true });

// The sandbox, from the same PowerShell helper the other benchmarks use.
const env = sandboxEnv(root);
env.ALC_BENCH_STUB_MODE = 'model';
if (pairmux) env.ALC_PAIRMUX = path.resolve(pairmux);
const overrides = ['CLAUDE', 'CODEX', 'OPENCODE', 'PI', 'COPILOT', 'GOOSE', 'QWEN', 'KIMI', 'AGY'].map((a) => `ALC_${a}_BIN`);
for (const name of [...overrides, ...(pairmux ? [] : ['ALC_PAIRMUX'])]) {
  const value = env[name];
  if (!value || !path.isAbsolute(value) || !fs.existsSync(value) || !path.resolve(value).toLowerCase().startsWith(root.toLowerCase() + path.sep)) {
    console.error(`refusing to run: ${name}=${value} is not a stub under ${root}`);
    process.exit(3);
  }
}
for (const name of ['USERPROFILE', 'HOME', 'CLAUDE_CONFIG_DIR', 'CODEX_HOME', 'APPDATA', 'LOCALAPPDATA']) {
  if (!env[name] || !path.resolve(env[name]).toLowerCase().startsWith(root.toLowerCase() + path.sep)) {
    console.error(`refusing to run: ${name}=${env[name]} is not under ${root}`);
    process.exit(3);
  }
}
// And the shared check every PowerShell benchmark makes.
const unsafe = safetyProblems(env, pairmux ? ['ALC_PAIRMUX'] : []);
if (unsafe.length) {
  console.error(`refusing to run: ${unsafe.join('; ')}`);
  process.exit(3);
}
// --mux: a short runtime directory of this run's own (see the note above),
// removed in cleanUp once nothing this run started is left.
const muxTmp = pairmux ? fs.mkdtempSync(path.join(os.tmpdir(), 'alcb-')) : null;
if (muxTmp) {
  for (const name of ['TMP', 'TEMP', 'PAIRMUX_TMPDIR']) {
    for (const other of Object.keys(env)) if (other.toLowerCase() === name.toLowerCase()) delete env[other];
    env[name] = muxTmp;
  }
}

const run = (args) => spawnSync(alc, ['--config-dir', config, ...args], { env, cwd: root, encoding: 'utf8', timeout: 300_000 });
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const nowMs = () => performance.timeOrigin + performance.now(); // epoch ms, sub-ms precision
async function until(what, test, ms = 180_000) {
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    const value = await test();
    if (value) return value;
    await sleep(100);
  }
  throw new Error(`timed out waiting for ${what}`);
}

function findHubRecord() {
  const walk = (dir) => {
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        const found = walk(full);
        if (found) return found;
      } else if (entry.name === 'hub.json') return full;
    }
    return null;
  };
  const runDir = path.join(config, 'run');
  if (!fs.existsSync(runDir)) return null;
  const record = walk(runDir);
  if (!record) return null;
  const operatorFile = path.join(path.dirname(record), 'operator.token');
  if (!fs.existsSync(operatorFile)) return null;
  try {
    return { ...JSON.parse(fs.readFileSync(record, 'utf8')), operator: fs.readFileSync(operatorFile, 'utf8').trim() };
  } catch {
    return null;
  }
}

async function getSessions(hub, etag, signal) {
  const headers = { Authorization: `Bearer ${hub.operator}` };
  if (etag) headers['If-None-Match'] = etag;
  const response = await fetch(`http://127.0.0.1:${hub.port}/api/sessions`, { headers, signal });
  const text = await response.text();
  return { status: response.status, etag: response.headers.get('etag'), body: text ? JSON.parse(text) : null };
}

function connect(hub, session) {
  return new Promise((resolve, reject) => {
    const socket = net.connect(hub.port, '127.0.0.1');
    socket.setNoDelay(true);
    const key = crypto.randomBytes(16).toString('base64');
    let buffer = Buffer.alloc(0);
    let upgraded = false;
    const client = {
      output: '',
      cards: [], // { at, model }
      stamps: [], // { at, us }
      send(value) {
        const payload = Buffer.from(JSON.stringify(value));
        const mask = crypto.randomBytes(4);
        const head = payload.length < 126
          ? Buffer.from([0x81, 0x80 | payload.length])
          : Buffer.from([0x81, 0x80 | 126, payload.length >> 8, payload.length & 0xff]);
        socket.write(Buffer.concat([head, mask, Buffer.from(payload.map((byte, at) => byte ^ mask[at % 4]))]));
      },
      close() { socket.destroy(); },
    };
    let scan = '';
    socket.on('connect', () => {
      socket.write(
        `GET /ws?session=${encodeURIComponent(session)} HTTP/1.1\r\nHost: 127.0.0.1:${hub.port}\r\n` +
          `Origin: http://127.0.0.1:${hub.port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n` +
          `Sec-WebSocket-Key: ${key}\r\nSec-WebSocket-Version: 13\r\n\r\n`,
      );
    });
    socket.on('error', reject);
    socket.once('close', () => {
      if (!upgraded) reject(new Error('connection closed before handshake'));
    });
    socket.on('data', (chunk) => {
      const at = nowMs();
      buffer = Buffer.concat([buffer, chunk]);
      if (!upgraded) {
        const end = buffer.indexOf('\r\n\r\n');
        if (end < 0) return;
        const head = buffer.subarray(0, end).toString();
        if (!head.startsWith('HTTP/1.1 101')) {
          socket.destroy();
          return reject(new Error(`handshake refused: ${head.split('\r\n')[0]}`));
        }
        upgraded = true;
        buffer = buffer.subarray(end + 4);
        resolve(client);
      }
      for (;;) {
        if (buffer.length < 2) return;
        const opcode = buffer[0] & 0x0f;
        let length = buffer[1] & 0x7f;
        let offset = 2;
        if (length === 126) {
          if (buffer.length < 4) return;
          length = buffer.readUInt16BE(2);
          offset = 4;
        } else if (length === 127) {
          if (buffer.length < 10) return;
          length = Number(buffer.readBigUInt64BE(2));
          offset = 10;
        }
        if (buffer.length < offset + length) return;
        const payload = buffer.subarray(offset, offset + length);
        buffer = buffer.subarray(offset + length);
        if (opcode === 1) {
          const value = JSON.parse(payload.toString());
          if (value.t === 'card' && value.session) client.cards.push({ at, model: value.session.model });
        }
        if (opcode === 2 && payload.length > 9) {
          const text = payload.subarray(9).toString();
          client.output += text;
          scan = (scan + text).slice(-4096);
          for (const match of scan.matchAll(/S(\d{13,})E/g)) {
            const us = Number(match[1]);
            if (!client.stamps.some((s) => s.us === us)) client.stamps.push({ at, us });
          }
        }
      }
    });
  });
}

/* The stub's clock, read through a copy of the stub of this run's own (model
 * mode, on pipes: each line typed is answered with its clock, `S<us>E`).
 * `offset()` is this process's clock minus the stub's, from the reading with
 * the shortest round trip. Closed through its own handle. */
function clockReference(stub) {
  const child = spawn(stub, [], { env: { ...env, ALC_BENCH_STUB_MODE: 'model' }, stdio: ['pipe', 'pipe', 'ignore'], windowsHide: true });
  let text = '';
  let waiting = null;
  child.stdout.on('data', (chunk) => {
    const at = nowMs();
    text += chunk.toString();
    const match = /S(\d{13,})E/.exec(text);
    if (!match) return;
    text = text.slice(match.index + match[0].length);
    if (waiting) {
      const answer = waiting;
      waiting = null;
      answer({ at, us: Number(match[1]) });
    }
  });
  return {
    async offset(samples = 5) {
      let best = null;
      for (let i = 0; i < samples; i++) {
        text = '';
        const got = new Promise((resolve) => {
          waiting = resolve;
        });
        const sent = nowMs();
        child.stdin.write('x\n');
        const reading = await Promise.race([got, sleep(5000).then(() => null)]);
        waiting = null;
        if (!reading) continue;
        const trip = reading.at - sent;
        if (!best || trip < best.trip) best = { trip, offset: (sent + reading.at) / 2 - reading.us / 1000 };
      }
      return best;
    },
    close() {
      child.stdin.end();
      child.kill();
    },
  };
}

// Every process running from under the root or naming a directory inside it
// (config, stubs, home), that started after this run did, except this one and
// its ancestors: the shell that started this script names the root too, but
// not a directory inside it. With `stop`, each is stopped by the rule above.
const inside = [...['config', 'stubs', 'home'].map((name) => path.join(root, name)), ...(muxTmp ? [muxTmp] : [])];
const processesUnder = (stop = false) =>
  sweep({ since, root, inside, stop }).map((entry) => ({ pid: entry.id, name: entry.label, outcome: entry.outcome }));

// Records of what this run started and adopted: { id, startTicks, label, root? }.
const started = [];

const stats = (xs) => {
  const s = xs.filter((x) => typeof x === 'number').sort((a, b) => a - b);
  if (!s.length) return null;
  const pick = (q) => s[Math.min(s.length - 1, Math.max(0, Math.ceil(q * s.length) - 1))];
  const median = s.length % 2 ? s[(s.length - 1) / 2] : (s[s.length / 2 - 1] + s[s.length / 2]) / 2;
  const r = (x) => Math.round(x * 10) / 10;
  return { n: s.length, min: r(s[0]), median: r(median), p90: r(pick(0.9)), max: r(s[s.length - 1]) };
};

let hub = null;
let failed = false;
const result = { alc, version: '', mux: pairmux ? path.resolve(pairmux) : null, trials, wait_ms: waitMs, poll_ms: pollMs, when: new Date().toISOString() };
let stopPolling = null;
let page = null;
let cleaning = null;
let clock = null;
process.on('SIGINT', interrupted);
try {
  result.version = run(['--version']).stdout.trim();
  const init = run(['config', 'init']);
  if (init.status !== 0) throw new Error(`config init failed: ${init.stderr || init.stdout}`);
  fs.writeFileSync(path.join(config, 'remote.toml'), 'port = 0\n');

  const shareArgs = ['--config-dir', config, 'claude', '--share', ...(pairmux ? ['--mux'] : [])];
  const launcher =
    '$p = Start-Process -FilePath $env:BENCH_ALC -WindowStyle Hidden -PassThru -WorkingDirectory $env:BENCH_ROOT ' +
    `-ArgumentList @(${shareArgs.map((a) => `'${a.replace(/'/g, "''")}'`).join(', ')}); '{0} {1}' -f $p.Id, $p.StartTime.ToUniversalTime().Ticks`;
  const [sharePid, shareTicks] = execFileSync('powershell.exe', ['-NoProfile', '-Command', launcher], { env: { ...env, BENCH_ALC: alc, BENCH_ROOT: root }, encoding: 'utf8' }).trim().split(/\s+/);
  result.share_pid = Number(sharePid);
  started.push({ id: Number(sharePid), startTicks: shareTicks, label: 'share client' });
  hub = await until('the hub', () => findHubRecord());
  result.hub_pid = hub.pid;
  // Adopted at once: started after this run did, running alc's copy under
  // the throwaway config.
  const [hubRecord] = adopt(since, [{ id: hub.pid, root: config, label: 'hub' }]);
  if (hubRecord.refused) throw new Error(`hub.json names pid ${hub.pid}, which is not this run's hub: ${hubRecord.refused}`);
  started.push({ id: hub.pid, startTicks: hubRecord.startTicks, label: 'hub', root: config });
  const card = await until('a running session', async () => {
    try {
      const { body } = await getSessions(hub);
      return body && body.find((row) => row.state === 'running');
    } catch {
      return null;
    }
  });
  result.launch_model = card.model;
  // Where pairmux's sockets went (the short directory, with --mux).
  result.mux_card = card.mux || null;
  console.log(`hub ${hub.pid} port ${hub.port}; session ${card.id}; launch model ${JSON.stringify(card.model)}; mux ${JSON.stringify(card.mux || null)}`);

  page = await connect(hub, card.id);
  page.send({ t: 'auth', token: hub.operator });
  await until('the stub banner', () => page.output.includes('alc bench stub ready'), 60_000);
  await sleep(1000);

  // The poller records only model changes and reuses the hub's ETag.
  const seen = []; // { sent, at, model }
  let etag = null;
  let lastModel = card.model;
  let polls = 0;
  let notModified = 0;
  stopPolling = startPolling(pollMs, async (signal) => {
    const sent = nowMs();
    try {
      const answer = await getSessions(hub, etag, signal);
      polls++;
      if (answer.status === 304) notModified++;
      else if (answer.status === 200) {
        etag = answer.etag;
        const row = answer.body && answer.body.find((r) => r.id === card.id);
        if (row && row.model !== lastModel) {
          lastModel = row.model;
          seen.push({ sent, at: nowMs(), model: row.model });
        }
      }
    } catch { /* a refused poll is retried */ }
  });

  const rows = [];
  clock = clockReference(env.ALC_CLAUDE_BIN);
  for (let k = 1; k <= trials; k++) {
    const model = `Bench ${k}`;
    const reading = await clock.offset();
    if (!reading) throw new Error('the reference stub did not answer: no clock to measure against');
    const typed = nowMs();
    page.send({ t: 'input', data: 'x\r' });
    const stamp = await until(`stamp ${k}`, () => page.stamps[k - 1], 30_000);
    const deadline = typed + waitMs;
    let cardAt = null;
    let pollAt = null;
    while (nowMs() < deadline && (cardAt === null || pollAt === null)) {
      const c = page.cards.find((x) => x.model === model);
      if (c) cardAt = c.at;
      const p = seen.find((x) => x.model === model);
      if (p) pollAt = p.at;
      await sleep(2);
    }
    // The stub's stamp, on this process's clock.
    const printed = stamp.us / 1000 + reading.offset;
    const row = {
      trial: k,
      model,
      output_ms: Math.round((stamp.at - printed) * 10) / 10,
      card_ms: cardAt === null ? null : Math.round((cardAt - printed) * 10) / 10,
      poll_ms: pollAt === null ? null : Math.round((pollAt - printed) * 10) / 10,
      card_minus_output_ms: cardAt === null ? null : Math.round((cardAt - stamp.at) * 10) / 10,
      clock_offset_ms: Math.round(reading.offset * 100) / 100,
      clock_trip_ms: Math.round(reading.trip * 100) / 100,
    };
    rows.push(row);
    console.log(JSON.stringify(row));
    await sleep(300);
  }
  // After the last trial, is the launch model still what the server says?
  const final = await getSessions(hub);
  const finalRow = final.body && final.body.find((r) => r.id === card.id);
  await stopPolling();
  result.final_model = finalRow ? finalRow.model : null;
  result.polls = polls;
  result.polls_not_modified = notModified;
  result.etag = Boolean(etag);
  result.output = stats(rows.map((r) => r.output_ms));
  result.card = stats(rows.map((r) => r.card_ms));
  result.card_missing = rows.filter((r) => r.card_ms === null).length;
  result.poll = stats(rows.map((r) => r.poll_ms));
  result.poll_missing = rows.filter((r) => r.poll_ms === null).length;
  result.card_minus_output = stats(rows.map((r) => r.card_minus_output_ms));
  result.clock_offset = stats(rows.map((r) => r.clock_offset_ms));
  result.rows = rows;
} catch (error) {
  failed = true;
  result.error = String(error.stack || error);
  console.error(`FAIL: ${error.stack || error}`);
} finally {
  process.removeListener('SIGINT', interrupted);
  if (clock) clock.close();
  await cleanUp();
}

/* Stops the hub, waits for everything this run started to end, and stops
 * what is left by the rule above. Run once: at the end, or on Ctrl-C. */
function cleanUp({ waitSeconds = 30 } = {}) {
  cleaning ??= (async () => {
    if (stopPolling) await stopPolling().catch(() => {});
    if (page) page.close();
    if (hub) {
      const stop = run(['hub', 'stop', '--drain']);
      result.hub_stop = `exit ${stop.status} ${(stop.stdout || '').trim()} ${(stop.stderr || '').trim()}`.trim();
      await sleep(3000);
    }
    let left = processesUnder();
    for (let i = 0; i < waitSeconds && left.length; i++) {
      await sleep(1000);
      left = processesUnder();
    }
    result.left = left;
    if (left.length) {
      failed = true;
      console.error(`processes still naming ${root}: ${JSON.stringify(left)}`);
    }
    // Stopped only if each PID still names the process recorded or listed.
    result.stops = [...stopOwned(started), ...processesUnder(true).map((entry) => ({ id: entry.pid, label: entry.name, outcome: entry.outcome }))]
      .filter((entry) => entry.outcome !== 'exited');
    if (result.stops.length) console.error(`stopped what was left: ${JSON.stringify(result.stops)}`);
    result.left_after_stop = processesUnder();
    if (result.left_after_stop.length) failed = true;
    // The short runtime directory, once nothing that could hold a socket in
    // it is left.
    if (muxTmp && !result.left_after_stop.length) {
      try {
        fs.rmSync(muxTmp, { recursive: true, force: true });
        result.mux_tmp_removed = !fs.existsSync(muxTmp);
      } catch (error) {
        result.mux_tmp_removed = false;
        console.error(`could not remove ${muxTmp}: ${error.message}`);
      }
    }
    if (outFile) fs.writeFileSync(outFile, JSON.stringify(result, null, 2));
    const { rows, ...summary } = result;
    console.log(JSON.stringify(summary, null, 2));
    process.exitCode = failed ? 1 : 0;
  })();
  return cleaning;
}

/* Ctrl-C: the same clean-up, without waiting the half-minute for a hub that
 * was not stopped to end by itself. */
function interrupted() {
  console.error('interrupted: stopping what this run started');
  failed = true;
  result.error = result.error || 'interrupted';
  if (clock) clock.close();
  cleanUp({ waitSeconds: 0 }).finally(() => process.exit(130));
}
