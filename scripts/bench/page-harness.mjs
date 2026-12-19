/* What the page benchmarks share: a sandboxed hub with stub sessions, and a
 * headless Chrome driven over the DevTools protocol with nothing but Node's
 * own WebSocket (no puppeteer, no new dependency).
 *
 *   const bench = await PageBench.open({ alc, root, chrome, width, height })
 *   bench.share({ cwd, mode })     one `alc claude --share` client, its agent the
 *                                  stub of StubAgent.cs in ALC_BENCH_STUB_MODE=mode
 *   bench.sessions(etag)           GET /api/sessions with the operator token
 *   bench.tab()                    a new Chrome tab: { send, on, eval, close }
 *   bench.close()                  stops everything this run started (below)
 *
 * The safety rules are model-latency.mjs's, through owned.mjs: every ALC_*_BIN
 * and ALC_PAIRMUX a stub under --root, a throwaway home, APPDATA and config
 * dir, the hub on port 0, the run refused if any of that is not so. Chrome
 * runs with --user-data-dir under --root, headless, so it never touches the
 * owner's browser profile or windows.
 *
 * Clean-up: the hub with `hub stop --drain`, Chrome with Browser.close, then
 * every process that started after this run and runs from under --root or
 * names a directory inside it (config, stubs, home, chrome) is waited for and,
 * if still there, stopped only through owned.mjs (PID plus recorded start
 * time, re-read just before the stop). Never a bare PID.
 */
import { spawnSync, execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { adopt, safetyProblems, sandboxEnv, stopOwned, sweep, ticksNow } from './owned.mjs';

export const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
export const nowMs = () => performance.timeOrigin + performance.now();

export function arg(name, fallback) {
  const at = process.argv.indexOf(name);
  return at > 0 && process.argv[at + 1] !== undefined && !process.argv[at + 1].startsWith('--') ? process.argv[at + 1] : fallback;
}

export async function until(what, test, ms = 180_000, step = 100) {
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    const value = await test();
    if (value) return value;
    await sleep(step);
  }
  throw new Error(`timed out waiting for ${what}`);
}

export function stats(xs) {
  const s = xs.filter((x) => typeof x === 'number' && Number.isFinite(x)).sort((a, b) => a - b);
  if (!s.length) return null;
  const pick = (q) => s[Math.min(s.length - 1, Math.max(0, Math.ceil(q * s.length) - 1))];
  const median = s.length % 2 ? s[(s.length - 1) / 2] : (s[s.length / 2 - 1] + s[s.length / 2]) / 2;
  const r = (x) => Math.round(x * 10) / 10;
  return { n: s.length, min: r(s[0]), median: r(median), p90: r(pick(0.9)), p95: r(pick(0.95)), max: r(s[s.length - 1]) };
}

/* The machine's process-start cost, recorded beside every number. */
export function spawnBaseline(runs = 15) {
  const times = [];
  for (let i = 0; i < runs; i++) {
    const t = performance.now();
    spawnSync('cmd.exe', ['/c', 'exit'], { windowsHide: true });
    times.push(performance.now() - t);
  }
  return { command: 'cmd.exe /c exit (node spawnSync)', ...stats(times) };
}

export function findChrome() {
  for (const candidate of [
    path.join(process.env.ProgramFiles || 'C:\\Program Files', 'Google\\Chrome\\Application\\chrome.exe'),
    path.join(process.env['ProgramFiles(x86)'] || 'C:\\Program Files (x86)', 'Google\\Chrome\\Application\\chrome.exe'),
  ]) {
    if (fs.existsSync(candidate)) return candidate;
  }
  return null;
}

/* Starts a program hidden and returns { id, startTicks } of the process
 * Start-Process handed back: the proof that this run started it. */
function startHidden(file, args, env, cwd) {
  const quoted = args.map((a) => `'${String(a).replace(/'/g, "''")}'`).join(', ');
  const launcher =
    '$p = Start-Process -FilePath $env:BENCH_FILE -WindowStyle Hidden -PassThru -WorkingDirectory $env:BENCH_CWD ' +
    `-ArgumentList @(${quoted}); '{0} {1}' -f $p.Id, $p.StartTime.ToUniversalTime().Ticks`;
  const out = execFileSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', launcher], {
    env: { ...env, BENCH_FILE: file, BENCH_CWD: cwd },
    encoding: 'utf8',
  }).trim();
  const [id, startTicks] = out.split(/\s+/);
  return { id: Number(id), startTicks };
}

/* A DevTools protocol connection over Node's built-in WebSocket. */
class Cdp {
  constructor(url) {
    this.url = url;
    this.next = 1;
    this.pending = new Map();
    this.handlers = new Map();
  }

  async open() {
    this.ws = new WebSocket(this.url);
    await new Promise((resolve, reject) => {
      this.ws.addEventListener('open', resolve, { once: true });
      this.ws.addEventListener('error', reject, { once: true });
    });
    this.ws.addEventListener('message', (event) => {
      const message = JSON.parse(event.data);
      if (message.id && this.pending.has(message.id)) {
        const { resolve, reject } = this.pending.get(message.id);
        this.pending.delete(message.id);
        if (message.error) reject(new Error(`${message.error.message} ${message.error.data || ''}`));
        else resolve(message.result);
        return;
      }
      const key = `${message.sessionId || ''}:${message.method}`;
      for (const fn of this.handlers.get(key) || []) fn(message.params);
    });
    return this;
  }

  send(method, params = {}, sessionId) {
    const id = this.next++;
    const frame = { id, method, params };
    if (sessionId) frame.sessionId = sessionId;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify(frame));
    });
  }

  on(method, fn, sessionId) {
    const key = `${sessionId || ''}:${method}`;
    if (!this.handlers.has(key)) this.handlers.set(key, []);
    this.handlers.get(key).push(fn);
  }

  close() {
    try {
      this.ws.close();
    } catch {
      // Already closed.
    }
  }
}

export class PageBench {
  static async open(options) {
    const bench = new PageBench(options);
    await bench.start();
    return bench;
  }

  constructor({ alc, root, chrome, width = 1600, height = 1000, mode = 'model', log = console.log }) {
    this.alc = path.resolve(alc);
    this.root = path.resolve(root);
    this.chromeExe = chrome || findChrome();
    this.width = width;
    this.height = height;
    this.mode = mode;
    this.log = log;
    this.started = []; // { id, startTicks, label, root? }
    this.hub = null;
    this.cdp = null;
    this.result = {};
  }

  run(args, extraEnv = {}) {
    return spawnSync(this.alc, ['--config-dir', this.config, ...args], {
      env: { ...this.env, ...extraEnv },
      cwd: this.root,
      encoding: 'utf8',
      timeout: 300_000,
    });
  }

  async start() {
    const root = this.root;
    fs.mkdirSync(root, { recursive: true });
    if (fs.readdirSync(root).length) throw new Error(`${root} is not empty`);
    // Nothing this run starts can have started before this.
    this.since = ticksNow(1000);
    this.config = path.join(root, 'config');
    this.chromeDir = path.join(root, 'chrome');
    fs.mkdirSync(this.config, { recursive: true });
    fs.mkdirSync(this.chromeDir, { recursive: true });

    const env = sandboxEnv(root);
    env.ALC_BENCH_STUB_MODE = this.mode;
    const overrides = ['CLAUDE', 'CODEX', 'OPENCODE', 'PI', 'COPILOT', 'GOOSE', 'QWEN', 'KIMI', 'AGY'].map((a) => `ALC_${a}_BIN`);
    for (const name of [...overrides, 'ALC_PAIRMUX']) {
      const value = env[name];
      if (!value || !path.isAbsolute(value) || !fs.existsSync(value) || !path.resolve(value).toLowerCase().startsWith(root.toLowerCase() + path.sep)) {
        throw new Error(`refusing to run: ${name}=${value} is not a stub under ${root}`);
      }
    }
    for (const name of ['USERPROFILE', 'HOME', 'CLAUDE_CONFIG_DIR', 'CODEX_HOME', 'APPDATA', 'LOCALAPPDATA']) {
      if (!env[name] || !path.resolve(env[name]).toLowerCase().startsWith(root.toLowerCase() + path.sep)) {
        throw new Error(`refusing to run: ${name}=${env[name]} is not under ${root}`);
      }
    }
    const unsafe = safetyProblems(env);
    if (unsafe.length) throw new Error(`refusing to run: ${unsafe.join('; ')}`);
    this.env = env;
    if (!this.chromeExe) throw new Error('no chrome.exe found; pass --chrome');

    this.result.version = this.run(['--version']).stdout.trim();
    const init = this.run(['config', 'init']);
    if (init.status !== 0) throw new Error(`config init failed: ${init.stderr || init.stdout}`);
    fs.writeFileSync(path.join(this.config, 'remote.toml'), 'port = 0\n');
  }

  /* One more session: a share client in `cwd` (made under the root). */
  share({ cwd, mode } = {}) {
    const dir = cwd || this.root;
    fs.mkdirSync(dir, { recursive: true });
    const env = mode ? { ...this.env, ALC_BENCH_STUB_MODE: mode } : this.env;
    const record = startHidden(this.alc, ['--config-dir', this.config, 'claude', '--share'], env, dir);
    this.started.push({ ...record, label: 'share client' });
    return record;
  }

  findHubRecord() {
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
    const runDir = path.join(this.config, 'run');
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

  /* Waits for the hub the first share client started, and adopts it. */
  async waitForHub() {
    const hub = await until('the hub', () => this.findHubRecord());
    const [record] = adopt(this.since, [{ id: hub.pid, root: this.config, label: 'hub' }]);
    if (record.refused) throw new Error(`hub.json names pid ${hub.pid}, which is not this run's hub: ${record.refused}`);
    this.started.push({ id: hub.pid, startTicks: record.startTicks, label: 'hub', root: this.config });
    this.hub = hub;
    this.result.hub_pid = hub.pid;
    return hub;
  }

  async sessions(etag, signal) {
    const headers = { Authorization: `Bearer ${this.hub.operator}` };
    if (etag) headers['If-None-Match'] = etag;
    const response = await fetch(`http://127.0.0.1:${this.hub.port}/api/sessions`, { headers, signal });
    const text = await response.text();
    return { status: response.status, etag: response.headers.get('etag'), body: text ? JSON.parse(text) : null };
  }

  async http(method, route) {
    const response = await fetch(`http://127.0.0.1:${this.hub.port}${route}`, {
      method,
      headers: { Authorization: `Bearer ${this.hub.operator}` },
    });
    return { status: response.status, text: await response.text() };
  }

  pageUrl() {
    return `http://127.0.0.1:${this.hub.port}/#k=${this.hub.operator}`;
  }

  async startChrome(extraArgs = []) {
    const args = [
      '--headless=new',
      '--remote-debugging-port=0',
      `--user-data-dir=${this.chromeDir}`,
      '--no-first-run',
      '--no-default-browser-check',
      '--disable-extensions',
      '--disable-background-networking',
      '--disable-component-update',
      '--disable-sync',
      '--disable-default-apps',
      `--window-size=${this.width},${this.height}`,
      ...extraArgs,
      'about:blank',
    ];
    const record = startHidden(this.chromeExe, args, process.env, this.root);
    this.started.push({ ...record, label: 'chrome' });
    const portFile = path.join(this.chromeDir, 'DevToolsActivePort');
    const [port, browserPath] = await until('chrome', () => {
      if (!fs.existsSync(portFile)) return null;
      const lines = fs.readFileSync(portFile, 'utf8').split(/\r?\n/);
      return lines.length >= 2 && lines[1] ? lines : null;
    }, 60_000);
    this.cdp = await new Cdp(`ws://127.0.0.1:${port}${browserPath}`).open();
    const version = await this.cdp.send('Browser.getVersion');
    this.result.chrome = version.product;
    return this.cdp;
  }

  /* A new tab, attached in flat mode. */
  async tab(url = 'about:blank') {
    const cdp = this.cdp;
    const { targetId } = await cdp.send('Target.createTarget', { url: 'about:blank' });
    const { sessionId } = await cdp.send('Target.attachToTarget', { targetId, flatten: true });
    const tab = {
      targetId,
      sessionId,
      send: (method, params) => cdp.send(method, params, sessionId),
      on: (method, fn) => cdp.on(method, fn, sessionId),
      async eval(expression, awaitPromise = true) {
        const answer = await cdp.send('Runtime.evaluate', { expression, awaitPromise, returnByValue: true }, sessionId);
        if (answer.exceptionDetails) throw new Error(`page threw: ${JSON.stringify(answer.exceptionDetails).slice(0, 800)}`);
        return answer.result.value;
      },
      async navigate(to) {
        const loaded = new Promise((resolve) => cdp.on('Page.loadEventFired', resolve, sessionId));
        await cdp.send('Page.navigate', { url: to }, sessionId);
        await loaded;
      },
      close: () => cdp.send('Target.closeTarget', { targetId }),
    };
    await tab.send('Page.enable');
    await tab.send('Runtime.enable');
    if (url !== 'about:blank') await tab.navigate(url);
    return tab;
  }

  /* Stops the hub and Chrome, waits for what this run started to end, and
   * stops what is left only through proof it is this run's. */
  async close({ waitSeconds = 30 } = {}) {
    const inside = ['config', 'stubs', 'home', 'chrome'].map((name) => path.join(this.root, name));
    const listed = (stop = false) =>
      sweep({ since: this.since, root: this.root, inside, stop }).map((entry) => ({ pid: entry.id, name: entry.label, outcome: entry.outcome }));
    if (this.cdp) {
      try {
        await Promise.race([this.cdp.send('Browser.close'), sleep(5000)]);
      } catch {
        // Gone already.
      }
      this.cdp.close();
    }
    if (this.hub) {
      const stop = this.run(['hub', 'stop', '--drain']);
      this.result.hub_stop = `exit ${stop.status} ${(stop.stdout || '').trim()} ${(stop.stderr || '').trim()}`.trim();
      await sleep(3000);
    }
    let left = listed();
    for (let i = 0; i < waitSeconds && left.length; i++) {
      await sleep(1000);
      left = listed();
    }
    this.result.left = left;
    this.result.stops = [...stopOwned(this.started), ...listed(true).map((e) => ({ id: e.pid, label: e.name, outcome: e.outcome }))].filter(
      (entry) => entry.outcome !== 'exited',
    );
    this.result.left_after_stop = listed();
    return this.result.left_after_stop.length === 0;
  }
}
