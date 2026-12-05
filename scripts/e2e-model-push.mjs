#!/usr/bin/env node
/* End-to-end check that a running session's model reaches an open page
 * without a reconnect.
 *
 * What it does, all of it against a throwaway config directory:
 *
 *   1. writes a stand-in `claude` (ALC_CLAUDE_BIN) that prints Claude Code's
 *      model-change confirmation each time it is sent a line;
 *   2. `alc --config-dir <tmp> config init`, then `alc claude --share` in a
 *      console of its own (sharing needs a real terminal), which starts a hub;
 *   3. connects to the hub's WebSocket as a page does, sends a line, and
 *      times how long the `card` frame with the new model takes to arrive;
 *   4. checks `/api/sessions` agrees, then renames the session with
 *      `alc rename` and checks the rename is pushed too;
 *   5. stops the hub with `--drain` and confirms every process it started is
 *      gone. Anything still running is stopped only through proof that this
 *      check started it (bench/owned.mjs, the rule of BenchSafety.ps1): the
 *      PID and the start time recorded when it was adopted - the share client
 *      from the launcher's own process object, the hub from hub.json (started
 *      after this check, running from under the throwaway config), the agent
 *      from its card - re-read immediately before the stop. Never a bare PID.
 *
 * No real agent runs and nothing under the user's own config is touched: the
 * environment is the benchmarks' sandbox (New-BenchSandbox): every ALC_*_BIN
 * and ALC_PAIRMUX a stub under the root (ALC_CLAUDE_BIN the stand-in below),
 * USERPROFILE/HOME/CLAUDE_CONFIG_DIR/CODEX_HOME a throwaway home, APPDATA and
 * LOCALAPPDATA throwaway too; the check refuses to start if
 * Get-BenchSafetyProblems finds anything that could reach a real tool or home.
 *
 * Windows only for now: a shared session needs a terminal, and the console
 * is opened with PowerShell's Start-Process. Not part of CI for that reason.
 *
 *   node scripts/e2e-model-push.mjs --alc target/debug/alc.exe --root <empty dir>
 */

import { spawnSync, execFileSync } from 'node:child_process';
import fs from 'node:fs';
import { adopt, safetyProblems, sandboxEnv, stopOwned, sweep, ticksNow } from './bench/owned.mjs';
import net from 'node:net';
import path from 'node:path';
import crypto from 'node:crypto';

function arg(name, fallback) {
  const at = process.argv.indexOf(name);
  return at > 0 && process.argv[at + 1] ? process.argv[at + 1] : fallback;
}

const alc = path.resolve(arg('--alc', 'target/debug/alc.exe'));
const root = path.resolve(arg('--root', ''));
if (!arg('--root', '')) {
  console.error('pass --root <an empty throwaway directory>');
  process.exit(2);
}
if (process.platform !== 'win32') {
  console.error('this script opens a console with Start-Process and runs on Windows only');
  process.exit(2);
}
fs.mkdirSync(root, { recursive: true });
if (fs.readdirSync(root).length) {
  console.error(`${root} is not empty; pass a fresh directory`);
  process.exit(2);
}

// Nothing this check starts can have started before this (less a second for
// clock granularity).
const since = ticksNow(1000);
const config = path.join(root, 'config');
const stubDir = path.join(root, 'stub');
fs.mkdirSync(config);
fs.mkdirSync(stubDir);

const NEW_MODEL = 'Sonnet 4.5';
const stub = path.join(stubDir, 'claude.cmd');
fs.writeFileSync(
  stub,
  [
    '@echo off',
    'echo stub claude ready',
    ':loop',
    'set "line="',
    'set /p "line="',
    `echo Set model to ${NEW_MODEL} for this session only`,
    'goto loop',
    '',
  ].join('\r\n'),
);

const env = sandboxEnv(root);
env.ALC_CLAUDE_BIN = stub;
const unsafe = safetyProblems(env);
if (unsafe.length) {
  console.error(`refusing to run: this environment could start a real tool or reach a real home: ${unsafe.join('; ')}`);
  process.exit(3);
}

function run(args, options = {}) {
  const result = spawnSync(alc, ['--config-dir', config, ...args], {
    env,
    cwd: root,
    encoding: 'utf8',
    timeout: 120_000,
    ...options,
  });
  return result;
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function until(what, test, ms = 90_000) {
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
    let found = null;
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) found = found || walk(full);
      else if (entry.name === 'hub.json') found = full;
    }
    return found;
  };
  const runDir = path.join(config, 'run');
  if (!fs.existsSync(runDir)) return null;
  const record = walk(runDir);
  if (!record) return null;
  const operatorFile = path.join(path.dirname(record), 'operator.token');
  if (!fs.existsSync(operatorFile)) return null;
  try {
    const hub = JSON.parse(fs.readFileSync(record, 'utf8'));
    return { ...hub, operator: fs.readFileSync(operatorFile, 'utf8').trim() };
  } catch {
    return null;
  }
}

async function getJson(hub, route) {
  const response = await fetch(`http://127.0.0.1:${hub.port}${route}`, {
    headers: { Authorization: `Bearer ${hub.operator}` },
  });
  if (!response.ok) throw new Error(`${route}: http ${response.status}`);
  return response.json();
}

/* A minimal WebSocket client: the page's handshake (Host and Origin as a
 * browser on the page would send them), masked text frames out, and text
 * frames in. Enough for this check and nothing else. */
function connect(hub, session) {
  return new Promise((resolve, reject) => {
    const socket = net.connect(hub.port, '127.0.0.1');
    const key = crypto.randomBytes(16).toString('base64');
    const frames = [];
    const waiters = [];
    let buffer = Buffer.alloc(0);
    let upgraded = false;

    const deliver = (frame) => {
      frames.push(frame);
      for (const waiter of [...waiters]) waiter();
    };

    socket.on('connect', () => {
      socket.write(
        `GET /ws?session=${encodeURIComponent(session)} HTTP/1.1\r\n` +
          `Host: 127.0.0.1:${hub.port}\r\n` +
          `Origin: http://127.0.0.1:${hub.port}\r\n` +
          'Upgrade: websocket\r\nConnection: Upgrade\r\n' +
          `Sec-WebSocket-Key: ${key}\r\nSec-WebSocket-Version: 13\r\n\r\n`,
      );
    });
    socket.on('error', reject);
    socket.on('data', (chunk) => {
      buffer = Buffer.concat([buffer, chunk]);
      if (!upgraded) {
        const end = buffer.indexOf('\r\n\r\n');
        if (end < 0) return;
        const head = buffer.subarray(0, end).toString();
        if (!head.startsWith('HTTP/1.1 101')) {
          reject(new Error(`handshake refused: ${head.split('\r\n')[0]}`));
          return;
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
        if (opcode === 1) deliver({ at: performance.now(), value: JSON.parse(payload.toString()) });
        if (opcode === 2 && payload.length > 9) client.output += payload.subarray(9).toString();
        if (opcode === 8) deliver({ at: performance.now(), value: { t: 'closed' } });
      }
    });

    const client = {
      frames,
      // What the agent printed, for a failure report.
      output: '',
      send(value) {
        const payload = Buffer.from(JSON.stringify(value));
        const mask = crypto.randomBytes(4);
        const head =
          payload.length < 126
            ? Buffer.from([0x81, 0x80 | payload.length])
            : Buffer.from([0x81, 0x80 | 126, payload.length >> 8, payload.length & 0xff]);
        const body = Buffer.from(payload.map((byte, at) => byte ^ mask[at % 4]));
        socket.write(Buffer.concat([head, mask, body]));
      },
      next(test, ms = 30_000) {
        return new Promise((done, fail) => {
          const check = () => {
            const at = frames.findIndex((frame) => test(frame.value));
            if (at < 0) return false;
            const [frame] = frames.splice(at, 1);
            waiters.splice(waiters.indexOf(check), 1);
            clearTimeout(timer);
            done(frame);
            return true;
          };
          const timer = setTimeout(() => {
            waiters.splice(waiters.indexOf(check), 1);
            const seen = frames.map((frame) => frame.value.t || 'binary').join(', ');
            const tail = JSON.stringify(client.output.slice(-600));
            fail(new Error(`timed out waiting for a frame; text frames held: ${seen || 'none'}; output tail: ${tail}`));
          }, ms);
          waiters.push(check);
          check();
        });
      },
      close() {
        socket.destroy();
      },
    };
  });
}

// Records of what this check started: { id, startTicks, label, root? }.
const started = [];
let hub = null;
let failed = false;

try {
  const init = run(['config', 'init']);
  if (init.status !== 0) throw new Error(`config init failed: ${init.stderr || init.stdout}`);
  fs.writeFileSync(path.join(config, 'remote.toml'), 'port = 0\n');

  // A console of its own, hidden: `--share` needs a terminal.
  const launcher = [
    '$p = Start-Process -FilePath $env:E2E_ALC -WindowStyle Hidden -PassThru',
    "-WorkingDirectory $env:E2E_ROOT -ArgumentList @('--config-dir', $env:E2E_CONFIG, 'claude', '--share');",
    "'{0} {1}' -f $p.Id, $p.StartTime.ToUniversalTime().Ticks",
  ].join(' ');
  const shareLauncher = execFileSync('powershell.exe', ['-NoProfile', '-Command', launcher], {
    env: { ...env, E2E_ALC: alc, E2E_ROOT: root, E2E_CONFIG: config },
    encoding: 'utf8',
  });
  const [sharePid, shareTicks] = shareLauncher.trim().split(/\s+/);
  started.push({ id: Number(sharePid), startTicks: shareTicks, label: 'share client' });
  console.log(`share client pid ${sharePid}`);

  hub = await until('the hub', () => findHubRecord());
  // Adopted at once: started after this check did, and running alc's copy
  // under the throwaway config.
  const [hubRecord] = adopt(since, [{ id: hub.pid, root: config, label: 'hub' }]);
  if (hubRecord.refused) throw new Error(`hub.json names pid ${hub.pid}, which is not this check's hub: ${hubRecord.refused}`);
  started.push({ id: hub.pid, startTicks: hubRecord.startTicks, label: 'hub', root: config });
  console.log(`hub pid ${hub.pid}, page port ${hub.port}`);

  const card = await until('the session', async () => {
    try {
      const cards = await getJson(hub, '/api/sessions');
      return cards.find((row) => row.state === 'running');
    } catch {
      return null;
    }
  });
  if (card.pid) {
    const [agent] = adopt(since, [{ id: card.pid, label: 'agent' }]);
    if (agent.refused) console.error(`not tracking the agent pid ${card.pid}: ${agent.refused}`);
    else started.push({ id: card.pid, startTicks: agent.startTicks, label: 'agent' });
  }
  console.log(`session ${card.id}, agent pid ${card.pid}, launch model ${JSON.stringify(card.model)}`);

  const page = await connect(hub, card.id);
  page.send({ t: 'auth', token: hub.operator });
  const hello = await page.next((frame) => frame.t === 'hello');
  console.log(`hello: model ${JSON.stringify(hello.value.session.model)}, grade ${hello.value.grade}`);
  if (hello.value.session.model === NEW_MODEL) throw new Error('the model changed before anything was sent');

  // Let the stand-in reach its first prompt; a line sent sooner is read the
  // same, but the time measured would include its start-up.
  await sleep(1500);
  if (page.frames.some((frame) => frame.value.t === 'card')) {
    throw new Error(`a card was pushed before any input: ${JSON.stringify(page.frames)}`);
  }

  const sent = performance.now();
  page.send({ t: 'input', data: 'go\r' });
  const pushed = await page.next(
    (frame) => frame.t === 'card' && frame.session && frame.session.model === NEW_MODEL,
  );
  const latency = pushed.at - sent;
  console.log(`card frame with model ${JSON.stringify(NEW_MODEL)} arrived ${latency.toFixed(0)} ms after the input was sent`);

  const listed = (await getJson(hub, '/api/sessions')).find((row) => row.id === card.id);
  if (!listed || listed.model !== NEW_MODEL) {
    throw new Error(`/api/sessions disagrees: ${JSON.stringify(listed && listed.model)}`);
  }
  console.log(`/api/sessions agrees: model ${JSON.stringify(listed.model)}`);

  // The same line again is the same model: nothing more is pushed for it.
  page.send({ t: 'input', data: 'again\r' });
  await sleep(1500);
  const extra = page.frames.filter((frame) => frame.value.t === 'card');
  if (extra.length) throw new Error(`a repeat of the same model was pushed: ${JSON.stringify(extra)}`);
  console.log('a repeat of the same model pushed nothing');

  const renamedAt = performance.now();
  const rename = run(['rename', card.id, 'e2e-renamed']);
  if (rename.status !== 0) throw new Error(`rename failed: ${rename.stderr || rename.stdout}`);
  const renamed = await page.next((frame) => frame.t === 'card' && frame.session && frame.session.name === 'e2e-renamed');
  console.log(`rename pushed ${(renamed.at - renamedAt).toFixed(0)} ms after \`alc rename\` started (includes its process start)`);
  page.close();
  console.log('PASS');
} catch (error) {
  failed = true;
  console.error(`FAIL: ${error.stack || error}`);
} finally {
  // `hub stop --drain` against the throwaway config only.
  if (hub) {
    const stop = run(['hub', 'stop', '--drain']);
    console.log(`hub stop --drain: exit ${stop.status} ${(stop.stdout || '').trim()} ${(stop.stderr || '').trim()}`);
  }
  // Every process naming this check's directories that started after it did.
  const inside = [config, stubDir, path.join(root, 'stubs'), path.join(root, 'home')];
  try {
    await until('every process this check started to end', () => sweep({ since, root, inside }).length === 0, 30_000);
  } catch {
    failed = true;
    console.error(`still running after the hub stopped: ${JSON.stringify(sweep({ since, root, inside }))}`);
  }
  // Stopped only if the PID still names the process recorded (start time
  // re-read just before); a PID that has changed hands is left alone.
  const stops = [...stopOwned(started), ...sweep({ since, root, inside, stop: true })].filter((entry) => entry.outcome !== 'exited');
  if (stops.length) {
    failed = true;
    console.error(`stopped what was left: ${JSON.stringify(stops)}`);
  }
  const left = sweep({ since, root, inside });
  if (left.length) {
    failed = true;
    console.error(`processes still naming ${root}: ${JSON.stringify(left)}`);
  } else {
    console.log(`no process left that names ${root}; started: ${started.map((p) => `${p.label} ${p.id}`).join(', ')}`);
  }
  process.exitCode = failed ? 1 : 0;
}
