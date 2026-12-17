/* Tests for the page's decisions. `node --test web/` runs them.
 *
 * No dependencies and no DOM: everything asserted here is a pure function or
 * a store fed an explicit clock, which is the reason core.js exists apart
 * from app.js at all.
 */

'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');

const core = require('./core.js');

function savesWithClock(write) {
  const timers = new Map();
  let id = 0;
  const saves = core.createWebSaves(write, (callback, ms) => {
    timers.set(++id, {callback, ms});
    return id;
  }, (key) => timers.delete(key));
  function fire(ms) {
    assert.equal(timers.size, 1);
    const [key, timer] = timers.entries().next().value;
    assert.equal(timer.ms, ms);
    timers.delete(key);
    timer.callback();
  }
  return { saves, timers, fire };
}

test('draining before a layout cancels the timer of an edit queued mid-write', async () => {
  const writes = [];
  const { saves, timers, fire } = savesWithClock(() => new Promise(resolve => writes.push(resolve)));
  const first = saves.enqueue(true);
  fire(0);
  await Promise.resolve();
  assert.equal(writes.length, 1);
  const drained = Promise.all([saves.settle(), saves.settle()]);
  const second = saves.enqueue(false);
  const third = saves.enqueue(false);
  assert.equal(saves.queued, true);
  assert.equal(saves.busy, true);
  writes[0](true);
  await first;
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(writes.length, 2);
  assert.equal(timers.size, 0);
  assert.equal(saves.queued, false);
  writes[1](false);
  await drained;
  assert.deepEqual(await Promise.all([first, second, third]), [true, false, false]);
  assert.equal(saves.busy, false);
  await saves.settle();
  assert.equal(writes.length, 2);
});

test('normal edits retain their debounce and a failed write does not strand the next batch', async () => {
  let rejectFirst;
  let count = 0;
  const { saves, fire, timers } = savesWithClock(() => {
    if (++count > 1) return true;
    return new Promise((_, reject) => { rejectFirst = reject; });
  });
  const a = saves.enqueue(false);
  fire(450);
  await Promise.resolve();
  const b = saves.enqueue(false);
  fire(450);
  rejectFirst(new Error('write failed'));
  assert.equal(await a, false);
  assert.equal(count, 1);
  fire(200);
  assert.equal(await b, true);
  assert.equal(count, 2);
  assert.equal(timers.size, 0);
});

/* ----------------------------------------------------------- reactive */

test('a signal notifies on change and not on a repeat', () => {
  const seen = [];
  const count = core.signal(0);
  count.subscribe((value) => seen.push(value));

  count.value = 1;
  count.value = 1;
  count.value = 2;

  // The first entry is the immediate call on subscribe: a subscriber that
  // has to be told the current value separately is one that can be wired up
  // out of date.
  assert.deepEqual(seen, [0, 1, 2]);
});

test('a subscriber may unsubscribe itself while being notified', () => {
  const value = core.signal('a');
  let calls = 0;
  let stop = null;
  // `subscribe` runs the callback before it returns, so the handle does not
  // exist yet on that first call - hence the guard rather than a bare stop().
  stop = value.subscribe(() => {
    calls += 1;
    if (stop) stop();
  });

  value.value = 'b';
  value.value = 'c';

  assert.equal(calls, 2, 'the immediate call plus one change, then never again');
  assert.equal(value.size, 0, 'unsubscribing mid-notification must not be skipped');
});

/* --------------------------------------------------------------- i18n */

test('every Chinese tag lands on Traditional Chinese', () => {
  for (const tag of ['zh', 'zh-TW', 'zh-CN', 'zh-Hans-CN', 'ZH-HK']) {
    assert.equal(core.pickLocale([tag]), 'zh-TW', tag);
  }
});

test('locale falls back through the list and then to English', () => {
  assert.equal(core.pickLocale(['fr-CA', 'en-GB']), 'en');
  assert.equal(core.pickLocale([]), 'en');
  assert.equal(core.pickLocale(undefined), 'en');
  assert.equal(core.pickLocale(['klingon']), 'en');
});

test('the locales carry the same keys, so no string can be missing', () => {
  const en = Object.keys(core.STRINGS.en).sort();
  const zh = Object.keys(core.STRINGS['zh-TW']).sort();
  assert.deepEqual(zh, en);
});

/* -------------------------------------------------------------- token */

function fakeStorage(initial) {
  const map = new Map(Object.entries(initial || {}));
  return {
    getItem: (key) => (map.has(key) ? map.get(key) : null),
    setItem: (key, value) => map.set(key, String(value)),
    removeItem: (key) => map.delete(key),
    get size() {
      return map.size;
    },
  };
}

function fakeLocation(hash) {
  return { hash, pathname: '/', search: '' };
}

test('a token in the fragment is kept and stripped from the address bar', () => {
  const storage = fakeStorage();
  const replaced = [];
  const history = { replaceState: (_a, _b, url) => replaced.push(url) };

  const token = core.loadToken(fakeLocation('#k=abc123'), history, storage);

  assert.equal(token, 'abc123');
  assert.equal(storage.getItem(core.TOKEN_KEY), 'abc123');
  assert.deepEqual(replaced, ['/'], 'the fragment must not survive in history');
});

/* This is the bug where refreshing the page emptied the session list: the
 * token lived only in a closure, so F5 left the page unauthenticated. */
test('a refresh with no fragment recovers the token from the tab', () => {
  const storage = fakeStorage({ 'alc.token': 'abc123' });
  const history = { replaceState: () => assert.fail('nothing to strip') };

  assert.equal(core.loadToken(fakeLocation(''), history, storage), 'abc123');
});

test('storage that throws never breaks the page load', () => {
  const hostile = {
    getItem() {
      throw new Error('denied');
    },
    setItem() {
      throw new Error('denied');
    },
    removeItem() {
      throw new Error('denied');
    },
  };
  const history = { replaceState: () => {} };

  assert.equal(core.loadToken(fakeLocation('#k=xyz'), history, hostile), 'xyz');
  assert.equal(core.loadToken(fakeLocation(''), history, hostile), null);
  assert.doesNotThrow(() => core.forgetToken(hostile));

  // app.js hands over null when reading the storage property itself threw.
  assert.equal(core.loadToken(fakeLocation('#k=xyz'), history, null), 'xyz');
  assert.equal(core.loadToken(fakeLocation(''), history, null), null);
  assert.doesNotThrow(() => core.forgetToken(null));
});

test('a fragment without a token is not mistaken for one', () => {
  const storage = fakeStorage();
  const history = { replaceState: () => {} };
  assert.equal(core.parseToken('#other=1'), null);
  assert.equal(core.loadToken(fakeLocation('#other=1'), history, storage), null);
});

test('a token later in the fragment is still found', () => {
  assert.equal(core.parseToken('#a=1&k=tok_en-9'), 'tok_en-9');
});

/* --------------------------------------------------------------- rail */

test('the rail is shown unless this viewer folded it away', () => {
  const storage = fakeStorage();
  assert.equal(core.loadRailFolded(storage), false, 'a first visit gets the page as it was');

  core.saveRailFolded(storage, true);
  assert.equal(storage.getItem(core.RAIL_KEY), 'folded');
  assert.equal(core.loadRailFolded(storage), true);

  core.saveRailFolded(storage, false);
  assert.equal(core.loadRailFolded(storage), false);
  assert.equal(storage.size, 0, 'unfolding leaves nothing behind');
});

/* Blocked site data throws on the property read itself, which app.js turns
 * into null, and a private window can throw on every call. Neither may cost
 * the page anything but the memory of a fold. */
test('a fold that cannot be read or written never breaks the page', () => {
  const hostile = {
    getItem() {
      throw new Error('denied');
    },
    setItem() {
      throw new Error('denied');
    },
    removeItem() {
      throw new Error('denied');
    },
  };
  for (const storage of [hostile, null, undefined]) {
    assert.equal(core.loadRailFolded(storage), false);
    assert.doesNotThrow(() => core.saveRailFolded(storage, true));
    assert.doesNotThrow(() => core.saveRailFolded(storage, false));
  }
  assert.equal(
    core.loadRailFolded(fakeStorage({ 'alc.rail': 'yes' })),
    false,
    'only the exact value folds it',
  );
});

/* ----------------------------------------------------------- sessions */

function card(id, state, startedAt, extra) {
  return Object.assign(
    {
      id,
      name: id,
      agent: 'claude',
      provider: 'codex',
      provider_kind: 'codex',
      model: null,
      effort: null,
      cwd: '/tmp',
      pid: 1,
      state,
      exit: state === 'exited' ? { code: 0, signal: null } : null,
      cols: 80,
      rows: 24,
      viewers: 0,
      started_at: startedAt || 1000,
      unsandboxed: false,
      permission: {},
    },
    extra || {},
  );
}

test('running sessions come first, newest first', () => {
  const store = core.createSessionStore();
  const rows = store.reconcile(
    [card('old', 'running', 100), card('dead', 'exited', 900), card('new', 'running', 500)],
    0,
  );
  assert.deepEqual(
    rows.map((row) => row.card.id),
    ['new', 'old', 'dead'],
  );
});

/* The reported bug: closed sessions stayed on the list. The hub keeps their
 * cards for 15 minutes, so the page has to decide this for itself. */
test('an exited session is shown briefly, then drops off the list', () => {
  const store = core.createSessionStore({ graceMs: 1000 });
  const cards = [card('a', 'exited', 10)];

  assert.equal(store.reconcile(cards, 0).length, 1, 'visible when it first exits');
  assert.equal(store.reconcile(cards, 500)[0].fading, false);
  assert.equal(store.reconcile(cards, 900)[0].fading, true, 'warns before it goes');
  assert.equal(store.reconcile(cards, 1001).length, 0, 'gone once the grace is up');
});

test('the exit clock starts when the page first sees it, not when it exits', () => {
  const store = core.createSessionStore({ graceMs: 1000 });
  // A page opened long after the session ended still gets its full grace.
  assert.equal(store.reconcile([card('a', 'exited', 10)], 60_000).length, 1);
  assert.equal(store.reconcile([card('a', 'exited', 10)], 60_500).length, 1);
  assert.equal(store.reconcile([card('a', 'exited', 10)], 61_001).length, 0);
});

test('a session that comes back to life is shown again', () => {
  const store = core.createSessionStore({ graceMs: 1000 });
  store.reconcile([card('a', 'exited', 10)], 0);
  store.reconcile([card('a', 'exited', 10)], 900);
  const rows = store.reconcile([card('a', 'running', 10)], 950);
  assert.equal(rows.length, 1);
  assert.equal(rows[0].exited, false);
  assert.equal(rows[0].fading, false, 'the old exit clock must not still be running');
});

test('the exit clock is forgotten once the server reaps the card', () => {
  const store = core.createSessionStore({ graceMs: 1000 });
  store.reconcile([card('a', 'exited', 10)], 0);
  store.reconcile([], 100);
  // Same id, reused: it gets a fresh grace rather than inheriting the old one.
  assert.equal(store.reconcile([card('a', 'exited', 10)], 2000).length, 1);
});

test('nextExpiry reports when the list will next need redrawing', () => {
  const store = core.createSessionStore({ graceMs: 1000 });
  assert.equal(store.nextExpiry(0), null, 'nothing exited, nothing to wait for');
  store.reconcile([card('a', 'exited', 10)], 0);
  assert.equal(store.nextExpiry(400), 600);
  store.reconcile([card('a', 'exited', 10), card('b', 'exited', 20)], 500);
  assert.equal(store.nextExpiry(500), 500, 'the soonest of the two');
});

test('a malformed payload is treated as an empty list', () => {
  const store = core.createSessionStore();
  assert.deepEqual(store.reconcile(null, 0), []);
  assert.deepEqual(store.reconcile(undefined, 0), []);
});

/* ------------------------------------------------------------ display */

test('a session is described by what it is, without repeating itself', () => {
  // agent and provider_kind differ in the fixture, so both are shown.
  assert.deepEqual(core.describeSession(card('a', 'running')), ['claude', 'codex']);
  // ...and a provider that merely repeats the agent's name is not shown twice.
  assert.deepEqual(
    core.describeSession(card('a', 'running', 1, { provider_kind: 'claude' })),
    ['claude'],
  );
  assert.deepEqual(
    core.describeSession(
      card('a', 'running', 1, { provider_kind: 'openrouter', model: 'sonnet', effort: 'high' }),
    ),
    ['claude', 'openrouter', 'sonnet', 'high'],
  );
});

test('the activity chip names only known turns and calls out approval', () => {
  const chip = (activity, locale = 'en', state = 'running') =>
    core.activityChip({ state, activity }, core.strings(locale));
  assert.deepEqual(chip('working'), { text: 'working', tone: '' });
  assert.deepEqual(chip('idle'), { text: 'idle', tone: '' });
  assert.deepEqual(chip('blocked'), { text: 'needs approval', tone: 'warn' });
  assert.deepEqual(chip('blocked', 'zh-TW'), { text: '等待核准', tone: 'warn' });
  assert.equal(chip(undefined), null);
  assert.equal(chip('new-state'), null);
  assert.equal(chip('working', 'en', 'exited'), null);
});

test('age reads coarsely at every scale', () => {
  const now = 1_000_000_000_000;
  const ago = (seconds) => core.formatAge(now / 1000 - seconds, now);
  assert.equal(ago(5), '5s');
  assert.equal(ago(90), '1m');
  assert.equal(ago(3600), '1h 0m');
  assert.equal(ago(3600 * 25), '1d 1h');
  assert.equal(core.formatAge(0, now), '', 'no start time, no guess');
});

test('age never runs backwards on a skewed clock', () => {
  const now = 1_000_000;
  assert.equal(core.formatAge(now / 1000 + 60, now), '0s');
});

test('an exit says how it ended', () => {
  const t = core.strings('en');
  assert.equal(core.formatExit({ code: 0, signal: null }, t), 'exited 0');
  assert.equal(core.formatExit({ code: 1, signal: null }, t), 'exited 1');
  assert.equal(core.formatExit({ code: null, signal: 'SIGKILL' }, t), 'killed by SIGKILL');
  assert.equal(core.formatExit(null, t), 'exited');
});

/* -------------------------------------------------------------- usage */

/** An account row shaped the way `alc usage --json` writes one. */
function account(overrides) {
  return Object.assign(
    {
      profile: 'codex',
      kind: 'codex',
      label: 'me@example.com',
      plan: 'plus',
      source: 'profile',
      state: 'ok',
      windows: [{ name: '5h', scope: null, used_percent: 37, resets_at: 8800 }],
      balance: null,
      error: null,
      fetched_at: 1000,
    },
    overrides,
  );
}

test('a quota level follows the same threshold the terminal report uses', () => {
  assert.equal(core.WARN_PERCENT, 75);
  assert.equal(core.quotaLevel(74), 'ok');
  assert.equal(core.quotaLevel(75), 'warn');
  assert.equal(core.quotaLevel(100), 'danger');
  assert.equal(core.quotaLevel(140), 'danger');
});

test('a percentage outside its range is clamped and anything unreadable is zero', () => {
  assert.equal(core.clampPercent(-5), 0);
  assert.equal(core.clampPercent(140), 100);
  assert.equal(core.clampPercent('nonsense'), 0);
  assert.equal(core.clampPercent(undefined), 0);
});

test('a countdown is coarse and never negative', () => {
  assert.equal(core.formatCountdown(-5), '0s');
  assert.equal(core.formatCountdown(45), '45s');
  assert.equal(core.formatCountdown(130), '2m');
  assert.equal(core.formatCountdown(7800), '2h 10m');
  assert.equal(core.formatCountdown(3 * 86400 + 3600), '3d 1h');
});

test('a token count is shown by its magnitude', () => {
  assert.equal(core.compactCount(999), '999');
  assert.equal(core.compactCount(1500), '1.5K');
  assert.equal(core.compactCount(88000), '88K');
  assert.equal(core.compactCount(1200000), '1.2M');
});

test('a window says how much is left, not how much is gone', () => {
  const t = core.strings('en');
  const described = core.describeWindow(
    { name: '5h', scope: null, used_percent: 37, resets_at: 8800 },
    1000,
    t,
  );
  assert.equal(described.leftPercent, 63);
  assert.equal(described.left, '63% left');
  assert.equal(described.resets, 'resets in 2h 10m');
  assert.equal(described.level, 'ok');
});

test('a scoped window is labelled by the model it covers', () => {
  const t = core.strings('en');
  const described = core.describeWindow(
    { name: 'week', scope: 'Fable', used_percent: 90, resets_at: 0 },
    1000,
    t,
  );
  assert.equal(described.label, 'Fable week');
  assert.equal(described.level, 'warn', 'red is reserved for a window that is actually gone');
  assert.equal(described.resets, '', 'no reset time means no countdown at all');
});

test('a per-model window nobody has touched is left out', () => {
  const windows = core.accountWindows(
    account({
      windows: [
        { name: '5h', scope: null, used_percent: 0, resets_at: 0 },
        { name: 'week', scope: 'Spark', used_percent: 0, resets_at: 0 },
        { name: 'week', scope: 'Astra', used_percent: 4, resets_at: 0 },
      ],
    }),
  );
  assert.deepEqual(
    windows.map((window) => window.scope),
    [null, 'Astra'],
  );
});

test('an account note shows a balance, or the sentence that replaces it', () => {
  assert.equal(
    core.accountNote(account({ balance: { remaining: 37.6, limit: 50, unit: 'USD' } })),
    '$37.60 / $50.00',
  );
  assert.equal(
    core.accountNote(account({ windows: [], error: 'no quota API' })),
    'no quota API',
  );
  assert.equal(core.accountNote(account({})), '');
});

test('a report that is missing or malformed yields nothing rather than throwing', () => {
  for (const payload of [null, undefined, 'nope', {}, { accounts: 'no' }]) {
    const model = core.normalizeUsage(payload);
    assert.deepEqual(model.accounts, []);
    assert.deepEqual(model.rows, []);
    assert.equal(model.hubEnv, false);
  }
});

test('the environment note appears only for accounts the hub resolved for itself', () => {
  const pinned = { resolved_by: 'hub', accounts: [account({ source: 'profile' })] };
  const ambient = { resolved_by: 'hub', accounts: [account({ source: 'env' })] };
  const local = { resolved_by: 'cli', accounts: [account({ source: 'env' })] };
  assert.equal(core.normalizeUsage(pinned).hubEnv, false);
  assert.equal(core.normalizeUsage(ambient).hubEnv, true);
  assert.equal(core.normalizeUsage(local).hubEnv, false, 'your own shell is not the hub');
});

test('cache reads use gross input while unknown traffic and old hubs show dashes', () => {
  assert.deepEqual(
    core.ledgerCells({
      provider: 'codex',
      agent: 'claude',
      launches: 14,
      turns: 231,
      input_tokens: 1200000,
      cached_tokens: 900000,
      output_tokens: 88000,
    }),
    ['codex', 'claude', '14', '231', '1.2M', '900K', '75%', '88K'],
  );
  assert.deepEqual(
    core.ledgerCells({ provider: 'ollama', agent: 'claude', launches: 1, turns: 0 }),
    ['ollama', 'claude', '1', '—', '—', '—', '—', '—'],
  );
  assert.deepEqual(
    core.ledgerCells({
      provider: 'codex', agent: 'claude', launches: 1, turns: 1,
      input_tokens: 100, output_tokens: 10,
    }),
    ['codex', 'claude', '1', '1', '100', '—', '—', '10'],
    'a report from an older hub must not claim zero cache reads',
  );
  assert.deepEqual(
    core.ledgerCells({
      provider: 'codex', agent: 'claude', launches: 1, turns: 1,
      input_tokens: 3, cached_tokens: 2, output_tokens: 1,
    }),
    ['codex', 'claude', '1', '1', '3', '2', '67%', '1'],
  );
  assert.deepEqual(
    core.ledgerCells({
      provider: 'codex', agent: 'claude', launches: 1, turns: 1,
      input_tokens: 0, cached_tokens: 0, output_tokens: 1,
    }),
    ['codex', 'claude', '1', '1', '0', '0', '—', '1'],
  );
  for (const cached_tokens of [null, -1, 101, Number.NaN, Number.POSITIVE_INFINITY, '50']) {
    assert.deepEqual(
      core.ledgerCells({
        provider: 'codex', agent: 'claude', launches: 1, turns: 1,
        input_tokens: 100, cached_tokens, output_tokens: 10,
      }),
      ['codex', 'claude', '1', '1', '100', '—', '—', '10'],
      `invalid cache counter ${String(cached_tokens)} must stay unknown`,
    );
  }
});

/* The caveat under the table exists to explain a dash. A table with no dash
 * in it has nothing to explain, and a standing sentence under numbers that
 * are all real reads as a doubt about them. */
test('the token caveat is shown only when a row actually holds a dash', () => {
  const carried = {
    provider: 'codex',
    agent: 'claude',
    launches: 3,
    turns: 40,
    input_tokens: 10,
    cached_tokens: 5,
    output_tokens: 5,
  };
  const oldHub = { ...carried };
  delete oldHub.cached_tokens;
  const direct = { provider: 'ollama', agent: 'goose', launches: 1, turns: 0 };
  assert.equal(core.ledgerNeedsCaveat([carried]), false);
  assert.equal(core.ledgerNeedsCaveat([oldHub]), true, 'an unknown cache value also needs explaining');
  assert.equal(core.ledgerNeedsCaveat([carried, direct]), true);
  assert.equal(core.ledgerNeedsCaveat([]), false, 'an empty table explains nothing either');
  assert.equal(core.ledgerNeedsCaveat(null), false);
});

/* `impl Default for Config` seeds every starter profile with a name identical
 * to its kind, so the card's heading and its first chip were the same word on
 * adjacent lines for anyone who never renamed a profile. */
test('an account does not repeat its own name as a chip', () => {
  assert.deepEqual(core.describeAccount(account({ profile: 'codex', kind: 'codex' })), ['plus']);
  assert.deepEqual(
    core.describeAccount(account({ profile: 'work', kind: 'codex' })),
    ['codex', 'plus'],
    'a renamed profile still says what kind it is',
  );
  assert.deepEqual(core.describeAccount(account({ profile: 'codex', kind: 'codex', plan: null })), []);
});

test('a string template fills what it is given and blanks what it is not', () => {
  assert.equal(core.fill('{p}% left', { p: 63 }), '63% left');
  assert.equal(core.fill('resets in {t}', {}), 'resets in ');
  assert.equal(core.fill('nothing to fill', { p: 1 }), 'nothing to fill');
});

/* ----------------------------------------------------------- protocol */

function frame(opcode, seq, payload) {
  const body = Buffer.from(payload || '');
  const bytes = new Uint8Array(9 + body.length);
  bytes[0] = opcode;
  new DataView(bytes.buffer).setBigUint64(1, BigInt(seq));
  bytes.set(body, 9);
  return bytes;
}

test('a binary frame decodes its opcode, big-endian sequence and payload', () => {
  const decoded = core.decodeFrame(frame(core.OP_OUTPUT, 0x0102030405, 'hi'));
  assert.equal(decoded.opcode, core.OP_OUTPUT);
  assert.equal(decoded.seq, 0x0102030405);
  assert.equal(decoded.snapshot, false);
  assert.equal(Buffer.from(decoded.payload).toString(), 'hi');
});

test('a snapshot is flagged so the terminal knows to reset first', () => {
  assert.equal(core.decodeFrame(frame(core.OP_SNAPSHOT, 7, 'x')).snapshot, true);
});

test('a frame decodes correctly when it does not start at offset zero', () => {
  // Browsers hand over an ArrayBuffer that may be a slice of a larger one.
  const outer = new Uint8Array(20);
  outer.set(frame(core.OP_OUTPUT, 9, 'ok'), 5);
  const decoded = core.decodeFrame(outer.subarray(5, 16));
  assert.equal(decoded.seq, 9);
  assert.equal(Buffer.from(decoded.payload).toString(), 'ok');
});

test('short and unknown frames are dropped, never written to the terminal', () => {
  assert.equal(core.decodeFrame(new Uint8Array(8)), null);
  assert.equal(core.decodeFrame(frame(0x7f, 1, 'x')), null);
  assert.equal(core.decodeFrame(null), null);
});

test('backoff grows and then stops growing', () => {
  assert.equal(core.backoffDelay(0), 0);
  assert.equal(core.backoffDelay(1), 250);
  assert.equal(core.backoffDelay(2), 500);
  assert.equal(core.backoffDelay(6), 8000);
  assert.equal(core.backoffDelay(99), 8000, 'a long outage must not overflow into a huge wait');
});

/* `direction: rtl` was doing this in CSS and rendered `/Users/me` as
 * `Users/me/` — the leading slash is a neutral character and got reordered. */
test('a path is shortened from the left, keeping what identifies it', () => {
  assert.equal(core.elidePath('/Users/me/Self/Github_Local/all-code'), '…/Self/Github_Local/all-code');
  assert.equal(core.elidePath('/tmp'), '/tmp', 'short paths are left alone');
  assert.equal(core.elidePath('/a/b/c'), '/a/b/c');
  assert.equal(core.elidePath('/a/b/c/d'), '…/b/c/d');
  assert.equal(core.elidePath(''), '');
  assert.equal(core.elidePath(null), '');
});

test('the elided path keeps the number of segments asked for', () => {
  assert.equal(core.elidePath('/a/b/c/d/e', 2), '…/d/e');
  assert.equal(core.elidePath('/a/b/c/d/e', 1), '…/e');
});

/* A cycling agent ignores the rung it is sent, but the server still gates on
 * it — so sending the session's current rung demanded a typed confirmation
 * whenever the session already sat above the permission ceiling. */
test('the cycle button asks for the tightest mode the agent offers', () => {
  const caps = { modes: [{ rung: 'auto' }, { rung: 'ask' }, { rung: 'plan' }] };
  assert.equal(core.cycleRung(caps), 'plan');
  assert.equal(core.cycleRung({ modes: [{ rung: 'full' }, { rung: 'auto-edit' }] }), 'auto-edit');
  assert.equal(core.cycleRung({ modes: [] }), 'plan', 'a safe default, never a loose one');
  assert.equal(core.cycleRung(null), 'plan');
});

test('the rung order runs tightest to loosest', () => {
  assert.deepEqual(core.RUNGS, ['plan', 'ask', 'auto-edit', 'auto', 'full']);
});

/* The permission bar had one span, and nine different messages took turns in
 * it - persistent facts about the agent and one-off outcomes of a click
 * overwriting each other, which is why app.js grew a save-and-restore around
 * it. This decides each class of fact separately so the renderer can give
 * every one its own place instead of its own turn. */
test('an agent alc cannot move gets a dead control and the reason it reported', () => {
  const view = core.permissionView(
    {
      modes: [],
      flags_verified: true,
      set: { kind: 'unsupported', reason: 'Pi has no permission modes, by design.' },
    },
    { unsandboxed: true, permission: {} },
  );
  assert.equal(view.control, 'dead');
  assert.equal(view.reason, 'Pi has no permission modes, by design.');
  assert.equal(view.ungated, true);
});

/* This mode could be chosen, the POST round-tripped, and only then did a
 * sentence appear saying it was never selectable. RelaunchOnly is a property
 * of the whole agent, so the control is dead from the start instead. */
test('an agent that can only be relaunched is dead before the pick, not after', () => {
  const view = core.permissionView(
    { modes: [{ rung: 'plan', label: 'plan' }], flags_verified: true, set: { kind: 'relaunch-only' } },
    { unsandboxed: false, permission: { rung: 'plan' } },
  );
  assert.equal(view.control, 'dead');
  assert.equal(view.deadKind, 'relaunch-only');
  assert.deepEqual(view.options, [], 'nothing to choose from, so nothing is offered');
});

test('an agent that can only be cycled is never offered a dropdown', () => {
  const view = core.permissionView(
    {
      modes: [{ rung: 'plan', label: 'plan' }],
      flags_verified: true,
      set: { kind: 'cycle', order: 'plan → auto → full' },
    },
    { unsandboxed: false, permission: { rung: 'plan' } },
  );
  assert.equal(view.control, 'cycle');
  assert.equal(view.order, 'plan → auto → full');
});

test('a settable agent lists its modes with the reported one selected', () => {
  const view = core.permissionView(
    {
      modes: [
        { rung: 'plan', label: 'plan mode' },
        { rung: 'auto', label: 'auto' },
      ],
      flags_verified: true,
      set: { kind: 'absolute', template: '/mode {}' },
    },
    { unsandboxed: false, permission: { rung: 'auto', native: 'auto' } },
  );
  assert.equal(view.control, 'pick');
  assert.deepEqual(view.options.map((option) => option.value), ['plan', 'auto']);
  assert.deepEqual(view.options.map((option) => option.selected), [false, true]);
  assert.equal(
    view.options[0].label,
    'plan · plan mode',
    "alc's rung and the agent's own word, together, always",
  );
});

/* Two different doubts, and one marker for both would say neither. `assumed`
 * is about this session's current mode; `flags_verified` is about whether alc
 * ever checked this agent against an installed copy, and it decides whether
 * alc injects a flag at launch at all. */
/* The chip is a safety indicator. A mode alc passed at launch is what the
 * agent started in, not what it is in now - a person can change it where alc
 * cannot see - so the view must say "at launch" and never present it as the
 * current mode. A mode read off the screen is current; a guess is marked as
 * one; a mode fixed at launch has its own flag and needs no second one. */
test('a launch mode is marked as the launch mode, never as the current one', () => {
  const caps = {
    modes: [
      { rung: 'ask', label: 'manual' },
      { rung: 'auto-edit', label: 'Accept edits' },
    ],
    flags_verified: true,
    set: { kind: 'cycle', order: 'plan → accept edits → ask' },
  };
  const card = (permission) => ({ unsandboxed: false, permission });

  const launched = core.permissionView(caps, card({ rung: 'ask', native: 'manual', confidence: 'launched' }));
  assert.equal(launched.atLaunch, true);
  assert.equal(launched.assumed, false);
  assert.equal(launched.rung, 'ask');

  const read = core.permissionView(caps, card({ rung: 'auto-edit', confidence: 'reported' }));
  assert.equal(read.atLaunch, false);
  assert.equal(read.assumed, false);

  // A mode name that left the screen: the last mode seen, as a doubt.
  const lost = core.permissionView(caps, card({ rung: 'plan', confidence: 'assumed' }));
  assert.equal(lost.atLaunch, false);
  assert.equal(lost.assumed, true);

  // Nothing set by alc: nothing to call a launch mode.
  assert.equal(core.permissionView(caps, card({ confidence: 'launched' })).atLaunch, false);

  // Fixed at launch is already said by the agent's own flag.
  const fixed = core.permissionView(
    Object.assign({}, caps, { set: { kind: 'relaunch-only' } }),
    card({ rung: 'ask', confidence: 'launched' }),
  );
  assert.equal(fixed.deadKind, 'relaunch-only');
  assert.equal(fixed.atLaunch, false);

  for (const locale of Object.keys(core.STRINGS)) {
    assert.ok(core.STRINGS[locale].permAtLaunchShort, locale);
    assert.ok(core.STRINGS[locale].permAtLaunch, locale);
  }
});

test('an unchecked agent and an unconfirmed mode are two separate doubts', () => {
  const caps = {
    modes: [{ rung: 'plan', label: 'plan' }],
    flags_verified: false,
    set: { kind: 'absolute', template: '/mode {}' },
  };
  const guessing = core.permissionView(caps, {
    unsandboxed: false,
    permission: { rung: 'plan', confidence: 'assumed' },
  });
  assert.equal(guessing.unverified, true);
  assert.equal(guessing.assumed, true);

  const checked = core.permissionView(
    Object.assign({}, caps, { flags_verified: true }),
    { unsandboxed: false, permission: { rung: 'plan', confidence: 'reported' } },
  );
  assert.equal(checked.unverified, false);
  assert.equal(checked.assumed, false);
});

/* /api/caps can be a request that failed, or a hub one version behind that
 * has never heard of this agent. Neither may leave the bar half-drawn. */
test('a session whose capabilities never loaded still gets a control', () => {
  const view = core.permissionView(null, { unsandboxed: false, permission: {} });
  assert.equal(view.control, 'dead');
  assert.equal(view.reason, '');
  assert.deepEqual(view.options, []);
});

/* The row says why a session is gone; the header light says why the page is.
 * zh-TW had both as 已結束, so a dropped connection read exactly like an
 * agent that had finished - and the send-failure toast at app.js told a zh
 * reader their session had ended when only the socket had. */
test('a finished session and a dropped connection never read the same', () => {
  for (const locale of Object.keys(core.STRINGS)) {
    const t = core.strings(locale);
    assert.notEqual(t.exited, t.ended, locale);
  }
});

/* Nothing else fails when a key is added to one locale and forgotten in the
 * other: the page renders `undefined` in the language nobody on the team
 * reads. Key sets and non-emptiness only - a "every key is referenced" check
 * would be brittle against the dynamic `T[state]` lookup. */
test('every locale carries the same keys, and none of them are blank', () => {
  const reference = Object.keys(core.STRINGS.en).sort();
  for (const locale of Object.keys(core.STRINGS)) {
    assert.deepEqual(Object.keys(core.STRINGS[locale]).sort(), reference, locale);
    for (const [key, value] of Object.entries(core.STRINGS[locale])) {
      assert.ok(typeof value === 'string' && value.trim(), `${locale}.${key} is blank`);
    }
  }
});

/* The header light is the only place these four are shown, so two of them
 * reading identically makes the light unreadable. zh-TW had 'connecting' and
 * 'live' both as 連線中. */
test('the connection states are distinguishable in every locale', () => {
  for (const locale of Object.keys(core.STRINGS)) {
    const t = core.strings(locale);
    const labels = ['connecting', 'live', 'reconnecting', 'ended'].map((k) => t[k]);
    assert.equal(new Set(labels).size, labels.length, `${locale}: ${labels.join(' / ')}`);
  }
});

/* The page must keep feeding the store the server's whole payload. Feeding
 * back the *rendered* rows hid the expired card from the store, which then
 * forgot its exit time — and the next poll showed it again for another full
 * grace period. Exited sessions came back from the dead. */
test('a card stays expired while the server keeps reporting it', () => {
  const store = core.createSessionStore({ graceMs: 1000 });
  const cards = [card('a', 'exited', 10)];

  assert.equal(store.reconcile(cards, 0).length, 1);
  assert.equal(store.reconcile(cards, 1500).length, 0, 'gone once the grace is up');
  assert.equal(store.reconcile(cards, 2000).length, 0, 'and it stays gone');
  assert.equal(store.reconcile(cards, 9000).length, 0);
});

/* ----------------------------------------------------------- geometry */

/* A grid whose size the page does not own has to be drawn as it is, as large
 * as it fits. `fitGrid` returns two things: the next font size to try, and
 * the scale that makes the grid AS IT IS NOW fit the frame. app.js applies
 * the font size and re-measures, and applies the scale once the size has
 * settled - so the scale is the safety net, not the mechanism. */

const CELL = { width: 8, height: 17 };
const view = (over) => ({ fontSize: 13, cell: CELL, cols: 80, rows: 24, ...over });
/* What a renderer reports back after the proposed font size is applied: a
 * cell measured from the font and rounded to whole device pixels, which is
 * the whole reason the fit is a loop and not one division. Measured from the
 * base font every time, the way a renderer does - compounding the rounding
 * of the previous pass would model a renderer that cannot shrink. */
const stepped = (from, placed) =>
  view({
    fontSize: placed.fontSize,
    cols: from.cols,
    rows: from.rows,
    cell: {
      width: Math.round(CELL.width * (placed.fontSize / 13)),
      height: Math.round(CELL.height * (placed.fontSize / 13)),
    },
  });
const fits = (v, box) =>
  v.cell.width * v.cols <= box.width + 0.5 && v.cell.height * v.rows <= box.height + 0.5;

test('a grid smaller than its frame is grown until one axis fills it', () => {
  // 640x408 into 1280x816: room for twice the font on both axes.
  const box = { width: 1280, height: 816 };
  const placed = core.fitGrid(view(), box);
  assert.equal(placed.fontSize, 26);
  assert.equal(placed.scale, 1, 'it already fits, so there is nothing to scale');
  assert.ok(fits(stepped(view(), placed), box), 'and the proposed size fits too');
});

test('the tighter axis decides, so the grid is never cropped', () => {
  // Twice the width but only a tenth more height: the height decides, and
  // 449/408 x 13 is 14.3 where the width alone would have said 26.
  const box = { width: 1280, height: 449 };
  const placed = core.fitGrid(view(), box);
  assert.equal(placed.fontSize, 14.3);

  // One step does not have to land inside the frame, and here it does not:
  // a cell that rounds to whole device pixels overshoots 17 -> 19, which is
  // 456 rows-deep in a 449 frame. What must be true is that iterating pulls
  // it back rather than leaving it there - and that at every step the scale
  // covers whatever is still hanging out.
  let current = view();
  let overshot = false;
  for (let pass = 0; pass < 5; pass += 1) {
    const step = core.fitGrid(current, box);
    if (!fits(current, box)) {
      overshot = true;
      assert.ok(step.scale < 1, `pass ${pass}: an overshoot must be covered`);
    }
    if (step.fontSize === current.fontSize) break;
    current = stepped(current, step);
  }
  assert.ok(overshot, 'this shape is here because rounding overshoots it');
  assert.ok(fits(current, box), 'and it settles inside the frame');
});

test('a grid larger than its frame is shrunk rather than clipped', () => {
  const box = { width: 400, height: 800 };
  const wide = view({ cols: 200 });
  const placed = core.fitGrid(wide, box);
  assert.equal(placed.fontSize, core.FIT_MIN_FONT, '200 cols in 400px wants 3.25px');
  // The frame is a quarter of the grid's width right now, so that is the
  // scale that makes what is on screen fit while the font catches up.
  assert.equal(placed.scale, 0.25);
  // And at the floor it does fit, so the transform falls away.
  const next = core.fitGrid(stepped(wide, placed), box);
  assert.equal(next.scale, 1);
});

test('the font size is capped, so a tiny session does not fill a monitor with one letter', () => {
  const placed = core.fitGrid(view({ cols: 4, rows: 2 }), { width: 3000, height: 2000 });
  assert.equal(placed.fontSize, core.FIT_MAX_FONT);
  assert.equal(placed.scale, 1, 'a cap is not a shortfall; the frame centres the rest');
});

test('the limits can be pinned, since the caps are a judgement and not arithmetic', () => {
  const placed = core.fitGrid(view(), { width: 1280, height: 816 }, { min: 6, max: 20 });
  assert.equal(placed.fontSize, 20);
});

/* Every one of these is reachable: a pane that is display:none measures
 * zero, and the renderer answers with a zero cell until it has laid the grid
 * out once. Returning the size it was given leaves the terminal exactly as
 * it is, which is the only safe answer - every ratio here is 0, Infinity or
 * NaN. */
test('a frame or a grid that has not been laid out yet is left alone', () => {
  for (const [what, placed] of [
    ['no frame', core.fitGrid(view(), { width: 0, height: 0 })],
    ['no height', core.fitGrid(view(), { width: 800, height: 0 })],
    ['no cell', core.fitGrid(view({ cell: { width: 0, height: 0 } }), { width: 800, height: 600 })],
    ['no rows', core.fitGrid(view({ rows: 0 }), { width: 800, height: 600 })],
    ['no font', core.fitGrid(view({ fontSize: 0 }), { width: 800, height: 600 })],
    ['nothing at all', core.fitGrid(null, null)],
  ]) {
    assert.equal(placed.scale, 1, what);
    assert.ok(Number.isFinite(placed.fontSize), `${what}: ${placed.fontSize}`);
  }
});

/* The loop in app.js re-measures after each step, so a step that landed a
 * hair over the frame would be undone on the next pass and redone on the one
 * after. Flooring every step to the step size is what stops that. */
test('a converged fit asks for no further change', () => {
  const box = { width: 1280, height: 816 };
  let current = view();
  for (let pass = 0; pass < 4; pass += 1) {
    const placed = core.fitGrid(current, box);
    if (placed.fontSize === current.fontSize) {
      assert.ok(pass > 0, 'it should take at least one step to get there');
      assert.equal(placed.scale, 1, 'and settle with nothing left to scale');
      return;
    }
    current = stepped(current, placed);
  }
  assert.fail('the fit never settled');
});

/* The property the whole thing rests on, over a spread of shapes: whatever
 * the caller does with the font size - applies it, runs out of passes, or
 * never converges - applying `scale` to the grid it was measured from always
 * fits the frame. That is what makes app.js's pass limit safe rather than a
 * silent crop of the agent's top and bottom rows. */
/* Cell heights as Chrome drew them at a device pixel ratio of 1.5 with the
 * page's font (measured 2026-12-05): no 35 px cell exists, a font of 29.8
 * gives 34 and 29.9 or more gives 36. A 120x30 grid in a 1052 px frame. */
function steppedCell(fontSize) {
  return { width: fontSize * 0.6, height: fontSize < 29.85 ? 34 : 36 };
}

function runFit(step, seen, passes) {
  const box = { width: 2400, height: 1052 };
  let fontSize = 13;
  const tried = [];
  for (let pass = 0; pass <= passes; pass++) {
    const cell = fontSize === 13 ? { width: 7.8, height: 15.33 } : steppedCell(fontSize);
    const placed = step({ fontSize, cell, cols: 120, rows: 30 }, box, seen);
    tried.push({ fontSize, high: cell.height * 30, next: placed.fontSize, scale: placed.scale });
    if (placed.fontSize === fontSize) return { settled: true, fontSize, scale: placed.scale, tried };
    fontSize = placed.fontSize;
  }
  return { settled: false, fontSize, tried };
}

test('a framed fit settles on a size that fits when cells come in whole device pixels', () => {
  // The defect: fitGrid alone steps between a size that fits and one that
  // does not and never settles.
  const alone = runFit((view, box) => core.fitGrid(view, box), null, 6);
  assert.equal(alone.settled, false, JSON.stringify(alone.tried));

  assert.equal(typeof core.fitStep, 'function');
  const seen = {};
  const fitted = runFit(core.fitStep, seen, 6);
  assert.equal(fitted.settled, true, JSON.stringify(fitted.tried));
  assert.equal(fitted.scale, 1, JSON.stringify(fitted.tried));
  assert.ok(steppedCell(fitted.fontSize).height * 30 <= 1052, JSON.stringify(fitted.tried));
  // A refit of the same frame starts where it ended and stays there.
  const again = core.fitStep({ fontSize: fitted.fontSize, cell: steppedCell(fitted.fontSize), cols: 120, rows: 30 }, { width: 2400, height: 1052 }, seen);
  assert.equal(again.fontSize, fitted.fontSize);
});

test('a fit memory is dropped for another frame or when a measurement contradicts it', () => {
  const seen = {};
  runFit(core.fitStep, seen, 6);
  // A smaller frame: what fitted before is not taken for granted.
  const smaller = core.fitStep({ fontSize: 29.8, cell: steppedCell(29.8), cols: 120, rows: 30 }, { width: 2400, height: 1004 }, seen);
  assert.ok(smaller.fontSize < 29.8 && smaller.scale < 1, JSON.stringify(smaller));
  // The same frame, but the font finished loading and its cells grew.
  const loaded = {};
  runFit(core.fitStep, loaded, 6);
  const grown = core.fitStep({ fontSize: 29.8, cell: { width: 18, height: 37 }, cols: 120, rows: 30 }, { width: 2400, height: 1052 }, loaded);
  assert.ok(grown.fontSize < 29.8, JSON.stringify(grown));
});

/* A fit's later passes go on while the card is replaced by a fresh copy of
 * the same session (the list push, a viewer joining, a model reading), and
 * stop only for another session. Comparing card objects dropped the pass and
 * left the grid drawn taller than its frame, the last row cut in half. */
test('a fit pass carries on through a fresh copy of the same card', () => {
  assert.equal(typeof core.sameSession, 'function');
  const card = { id: 'codex-A6429DKEXC', cols: 120, rows: 30, viewers: 1 };
  assert.equal(core.sameSession({ ...card, viewers: 2, model: 'gpt-6.2-sol' }, card), true);
  assert.equal(core.sameSession({ ...card, id: 'codex-9T0J0F5YVC' }, card), false);
  assert.equal(core.sameSession(null, card), false);
  assert.equal(core.sameSession(card, undefined), false);
});

test('the scale always makes the measured grid fit, converged or not', () => {
  for (const cols of [2, 40, 80, 137, 300]) {
    for (const rows of [2, 24, 60, 200]) {
      for (const box of [
        { width: 320, height: 480 },
        { width: 1280, height: 800 },
        { width: 90, height: 2000 },
      ]) {
        const v = view({ cols, rows });
        const placed = core.fitGrid(v, box);
        const wide = v.cell.width * cols * placed.scale;
        const high = v.cell.height * rows * placed.scale;
        const where = `${cols}x${rows} in ${box.width}x${box.height}`;
        assert.ok(wide <= box.width + 0.5, `${where}: ${wide} wide`);
        assert.ok(high <= box.height + 0.5, `${where}: ${high} high`);
        assert.ok(placed.scale > 0 && placed.scale <= 1, `${where}: scale ${placed.scale}`);
        assert.ok(
          placed.fontSize >= core.FIT_MIN_FONT && placed.fontSize <= core.FIT_MAX_FONT,
          `${where}: font ${placed.fontSize}`,
        );
      }
    }
  }
});

/* ---------------------------------------------------------- file panel */

test('file sizes read the way a person reads them', () => {
  assert.equal(core.formatBytes(0), '0 B');
  assert.equal(core.formatBytes(1023), '1023 B');
  assert.equal(core.formatBytes(1536), '1.5 KB');
  assert.equal(core.formatBytes(200 * 1024), '200 KB');
  assert.equal(core.formatBytes(3 * 1024 * 1024), '3.0 MB');
  assert.equal(core.formatBytes(undefined), '');
});

test('panel paths join and climb without a leading slash', () => {
  assert.equal(core.joinPath('', 'src'), 'src');
  assert.equal(core.joinPath('src/', 'main.rs'), 'src/main.rs');
  assert.equal(core.parentPath('src/remote/files.rs'), 'src/remote');
  assert.equal(core.parentPath('src'), '');
  assert.equal(core.parentPath(''), '');
});

test('the breadcrumb starts at the session folder and names each step', () => {
  assert.deepEqual(core.crumbs('/Users/me/proj', 'src/remote'), [
    { label: 'proj', path: '' },
    { label: 'src', path: 'src' },
    { label: 'remote', path: 'src/remote' },
  ]);
  assert.deepEqual(core.crumbs('/', ''), [{ label: '/', path: '' }]);
});

test('a filter needs every word, in any case', () => {
  assert.ok(core.matchesQuery('claude anthropic sonnet', 'Son claude'));
  assert.ok(!core.matchesQuery('claude anthropic', 'codex'));
  assert.ok(core.matchesQuery('anything', '  '));
});

test('the file panel preference survives storage that throws', () => {
  const throwing = { getItem() { throw new Error('no'); }, setItem() { throw new Error('no'); }, removeItem() { throw new Error('no'); } };
  assert.equal(core.loadFilesOpen(throwing), false);
  core.saveFilesOpen(throwing, true);
  const map = new Map();
  const memory = { getItem: (k) => map.get(k) ?? null, setItem: (k, v) => map.set(k, v), removeItem: (k) => map.delete(k) };
  core.saveFilesOpen(memory, true);
  assert.equal(core.loadFilesOpen(memory), true);
  core.saveFilesOpen(memory, false);
  assert.equal(core.loadFilesOpen(memory), false);
});

/* ------------------------------------------------------ settings, themes */

test('web settings fill every field and clamp the terminal', () => {
  const empty = core.normalizeWebSettings(null);
  assert.equal(empty.theme, 'system');
  assert.equal(empty.accent, null);
  assert.equal(empty.density, 'comfortable');
  assert.equal(empty.terminal.fontSize, null);
  assert.equal(empty.terminal.scrollback, 5000);
  assert.deepEqual(empty.disabledMods, []);

  const odd = core.normalizeWebSettings({
    accent: 'red',
    density: 'tiny',
    terminal: { fontSize: 99, lineHeight: 0.2, cursorStyle: 'beam', cursorBlink: false, scrollback: 3 },
    disabledMods: ['a', 4],
  });
  assert.equal(odd.accent, null);
  assert.equal(odd.density, 'comfortable');
  assert.equal(odd.terminal.fontSize, 28);
  assert.equal(odd.terminal.lineHeight, 1);
  assert.equal(odd.terminal.cursorStyle, 'block');
  assert.equal(odd.terminal.cursorBlink, false);
  assert.equal(odd.terminal.scrollback, 500);
  assert.deepEqual(odd.disabledMods, ['a']);
});

test('the active layout is read from activeLayout or the 2.8 package key', () => {
  assert.equal(core.normalizeWebSettings({}).activeLayout, null);
  assert.equal(core.normalizeWebSettings({ package: 'cockpit' }).activeLayout, 'cockpit');
  assert.equal(core.normalizeWebSettings({ activeLayout: 'retro98', package: 'old' }).activeLayout, 'retro98');
  assert.equal(core.normalizeWebSettings({ activeLayout: '../x' }).activeLayout, null);
  const s = core.normalizeWebSettings({ layoutMods: ['a', '../b', 3], layoutRestore: { theme: 'ember' } });
  assert.deepEqual(s.layoutMods, ['a']);
  assert.deepEqual(s.layoutRestore, { theme: 'ember' }, 'carried so a save keeps it');
});

test('a layout\'s terminal settings lie over the person\'s own', () => {
  assert.equal(core.normalizeTerminalOverride({}), null);
  assert.equal(core.normalizeTerminalOverride({ fontSize: 'big' }), null);
  assert.deepEqual(core.normalizeTerminalOverride({ fontSize: 99, cursorStyle: 'beam', cursorBlink: false }), { fontSize: 28, cursorBlink: false });
  const s = core.normalizeWebSettings({
    terminal: { fontSize: 13, fontFamily: 'Menlo', cursorStyle: 'bar' },
    layoutTerminal: { fontFamily: '"Pixel", monospace', lineHeight: 1.2 },
  });
  const t = core.effectiveTerminal(s);
  assert.equal(t.fontFamily, '"Pixel", monospace');
  assert.equal(t.lineHeight, 1.2);
  assert.equal(t.fontSize, 13, 'what the layout leaves alone stays the person\'s');
  assert.equal(t.cursorStyle, 'bar');
  assert.deepEqual(core.terminalOverrides(s).sort(), ['fontFamily', 'lineHeight']);
  // Leaving the layout: nothing over the person's settings.
  const home = core.effectiveTerminal({ ...s, layoutTerminal: null });
  assert.equal(home.fontFamily, 'Menlo');
  assert.deepEqual(core.terminalOverrides({ ...s, layoutTerminal: null }), []);
});

test('the layout gallery lists each layout once, installed first', () => {
  const installed = [{ id: 'cockpit', name: 'Mine', mods: ['clock'], official: false }, { id: 'retro98', name: 'Retro 98', mods: [] }];
  const catalog = [{ id: 'cockpit', name: 'Cockpit' }, { id: 'workbench', name: 'Workbench' }];
  const cards = core.layoutGallery(installed, catalog, 'retro98');
  assert.deepEqual(cards.map((card) => card.id), ['cockpit', 'retro98', 'workbench']);
  assert.equal(cards[0].official, false, 'a cockpit.json from a repo is not alc\'s because of its id');
  assert.equal(core.layoutGallery([{ id: 'cockpit', official: true }], catalog, null)[0].official, true);
  assert.equal(cards[1].official, false);
  assert.equal(cards[2].official, true, 'not installed yet: it comes from the catalog');
  assert.equal(cards[0].name, 'Mine', 'the installed copy wins');
  assert.equal(cards[1].active, true);
  assert.equal(cards[2].installed, false);
  assert.deepEqual(cards[2].mods, []);
});

test('a mod source is shortened to fit a row', () => {
  assert.equal(core.shortSource('treeleaves30760/alc-layouts'), 'treeleaves30760/alc-layouts');
  assert.equal(core.shortSource('owner/repo/mods/x@v1'), 'owner/repo/mods/x@v1');
  assert.equal(core.shortSource('/home/someone/src/alc-layouts'), '…/alc-layouts');
  assert.equal(core.shortSource('/home/someone/src/alc-layouts/'), '…/alc-layouts');
  assert.equal(core.shortSource('C:\\Users\\someone\\alc-layouts'), '…/alc-layouts');
  assert.equal(core.shortSource('~/alc-layouts\n'), '…/alc-layouts');
  assert.equal(core.shortSource(''), '');
  assert.equal(core.shortSource(null), '');
});

test('a layout thumbnail follows its theme, rail and docks', () => {
  const thumb = core.layoutThumb({
    theme: 'paper',
    layout: { railSide: 'right', slots: { 'view.left': [{ widget: 'a/b' }], bar: [{ widget: 'c/d' }] } },
    background: { kind: 'preset', value: 'aurora' },
  }, [], true);
  assert.equal(thumb.mode, 'light');
  assert.equal(thumb.railSide, 'right');
  assert.equal(thumb.docks.left, true);
  assert.equal(thumb.docks.right, false);
  assert.equal(thumb.docks.bar, true);
  assert.equal(thumb.background, 'preset');
  assert.match(thumb.bg, /^#/);
  const custom = core.layoutThumb({ theme: 'sea' }, [{ id: 'sea', mode: 'dark', tokens: { '--bg': '#012345', '--accent': 'color-mix(in srgb, red, blue)' } }], false);
  assert.equal(custom.bg, '#012345');
  assert.equal(custom.accent, '#818cf8', 'an expression falls back to the base palette');
});

test('system follows the device; light and dark force a mode', () => {
  const s = core.normalizeWebSettings({});
  assert.equal(core.resolveTheme(s, [], true).mode, 'dark');
  assert.equal(core.resolveTheme(s, [], false).mode, 'light');
  assert.equal(core.resolveTheme({ ...s, theme: 'dark' }, [], false).mode, 'dark');
  assert.equal(core.resolveTheme({ ...s, theme: 'paper' }, [], true).mode, 'light');
});

test('a custom theme is used unless it failed to load, and accent wins', () => {
  const custom = [
    { id: 'sea', name: 'Sea', mode: 'light', tokens: { '--bg': '#eef' }, terminal: { background: '#001' } },
    { id: 'broken', name: 'Broken', mode: 'dark', tokens: {}, terminal: {}, error: 'bad json' },
  ];
  const base = core.normalizeWebSettings({ theme: 'sea', accent: '#facc15' });
  const theme = core.resolveTheme(base, custom, true);
  assert.equal(theme.id, 'sea');
  assert.equal(theme.mode, 'light');
  assert.equal(theme.tokens['--bg'], '#eef');
  assert.equal(theme.tokens['--accent'], '#facc15');
  assert.equal(theme.tokens['--accent-ink'], '#0b0c10');
  assert.equal(theme.terminal.background, '#001');
  assert.equal(core.resolveTheme({ ...base, theme: 'broken' }, custom, true).id, 'system');
  assert.equal(core.resolveTheme({ ...base, theme: 'nowhere' }, custom, true).id, 'system');
});

test('ink is white on dark accents and dark on light ones', () => {
  assert.equal(core.inkFor('#4f46e5'), '#ffffff');
  assert.equal(core.inkFor('#fde047'), '#0b0c10');
  assert.equal(core.inkFor('nope'), '#ffffff');
});

/* ----------------------------------------------------------- dashboard */

test('days are filled across month ends, oldest first', () => {
  assert.equal(core.shiftDate('2026-03-01', -1), '2026-02-28');
  assert.equal(core.shiftDate('2024-12-31', 1), '2025-01-01');
  const days = core.fillDays([{ date: '2026-11-17', output: 5, uncached: 1, usd: 0.5 }], 3, '2026-11-18');
  assert.deepEqual(days.map((d) => d.date), ['2026-11-16', '2026-11-17', '2026-11-18']);
  assert.equal(days[1].total, 6);
  assert.equal(days[1].usd, 0.5);
  assert.equal(days[0].total, 0);
});

test('today is computed in the requested zone', () => {
  const instant = new Date('2026-11-18T20:00:00Z');
  assert.equal(core.todayIn('Asia/Taipei', instant), '2026-11-19');
  assert.equal(core.todayIn('UTC', instant), '2026-11-18');
  assert.equal(core.todayIn('Not/AZone', instant), '2026-11-18');
});

test('scales land on round numbers and cover the maximum', () => {
  assert.deepEqual(core.niceScale(0), { max: 1, ticks: [0, 1] });
  const scale = core.niceScale(1234567, 4);
  assert.equal(scale.max, 1500000);
  assert.deepEqual(scale.ticks, [0, 500000, 1000000, 1500000]);
  const small = core.niceScale(0.37, 4);
  assert.ok(small.max >= 0.37);
  assert.equal(small.ticks[0], 0);
});

test('money and token figures are compact', () => {
  assert.equal(core.formatUsd(0), '$0');
  assert.equal(core.formatUsd(0.004), '<$0.01');
  assert.equal(core.formatUsd(12.345), '$12.35');
  assert.equal(core.formatUsd(4321), '$4.3K');
  assert.equal(core.compactTokens(2_500_000_000), '2.5B');
  assert.equal(core.compactTokens(12_000), '12K');
});

test('cache share is a percent of input, or null with no input', () => {
  assert.equal(core.cacheShare({ uncached: 10, cacheRead: 80, cacheWrite: 10 }), 80);
  assert.equal(core.cacheShare({}), null);
});

test('share bars are relative to the largest entry', () => {
  const bars = core.shareBars([{ tokens: 50 }, { tokens: 100 }, { tokens: 0 }]);
  assert.deepEqual(bars.map((b) => b.share), [0.5, 1, 0]);
  assert.deepEqual(core.shareBars([]), []);
});

/* ------------------------------------------------------------- palette */

test('commands rank prefix matches first and keep order otherwise', () => {
  const list = [
    { title: 'Go to: Usage' },
    { title: 'Theme: Ember' },
    { title: 'Open session: theme-work' },
    { title: 'Toggle file panel', hint: 'files' },
  ];
  assert.equal(core.rankCommands(list, '').length, 4);
  assert.deepEqual(core.rankCommands(list, 'the').map((c) => c.title), ['Theme: Ember', 'Open session: theme-work']);
  assert.deepEqual(core.rankCommands(list, 'files').map((c) => c.title), ['Toggle file panel']);
  assert.deepEqual(core.rankCommands(list, 'zzz'), []);
});

/* ----------------------------------------------------------------- mods */

test('a mod chip is text with an allowed tone, or nothing', () => {
  assert.equal(core.normalizeChip(null), null);
  assert.equal(core.normalizeChip(''), null);
  assert.deepEqual(core.normalizeChip('2h'), { text: '2h', tone: '' });
  assert.deepEqual(core.normalizeChip({ text: 'hot', tone: 'warn' }), { text: 'hot', tone: 'warn' });
  assert.deepEqual(core.normalizeChip({ text: 'x', tone: 'neon' }), { text: 'x', tone: '' });
  assert.equal(core.normalizeChip({ tone: 'ok' }), null);
});

test('changed scripts are the enabled ones whose hash moved, came or went', () => {
  const before = [
    { id: 'a', enabled: true, hasJs: true, scriptHash: '1' },
    { id: 'b', enabled: true, hasJs: true, scriptHash: '2' },
    { id: 'c', enabled: true, hasJs: false },
  ];
  const after = [
    { id: 'a', enabled: true, hasJs: true, scriptHash: '1' },
    { id: 'b', enabled: true, hasJs: true, scriptHash: '3' },
    { id: 'd', enabled: true, hasJs: true, scriptHash: '4' },
  ];
  assert.deepEqual(core.changedScripts(before, after), ['b', 'd']);
  assert.deepEqual(core.changedScripts(before, before), []);
});

test('every new string exists in both languages', () => {
  const en = Object.keys(core.STRINGS.en).sort();
  const zh = Object.keys(core.STRINGS['zh-TW']).sort();
  assert.deepEqual(zh, en);
});

test('a framed grid is too small once shrunk or under 9px', () => {
  assert.equal(core.framedTooSmall(13, 13, 1), false);
  assert.equal(core.framedTooSmall(12, 13, 1), false);
  assert.equal(core.framedTooSmall(8.5, 13, 1), true);
  assert.equal(core.framedTooSmall(13, 13, 0.8), true);
  assert.equal(core.muxCommand({ agent: 'codex' }), 'alc share --mux codex');
});

test('a --mux page holds the size by default, a plain one when asked', () => {
  const plain = { id: 'p', mux: null };
  const mux = { id: 't', mux: { socket: 'alc-x', terminal: 'agent' } };
  // The default per mode.
  assert.equal(core.wantsFit(mux, {}), true);
  assert.equal(core.wantsFit(plain, {}), false);
  assert.equal(core.wantsFit(plain, { plainDefault: true }), true);
  assert.equal(core.wantsFit(mux, { plainDefault: false }), true);
  // A choice made on this page wins over either default.
  assert.equal(core.wantsFit(mux, { choice: false }), false);
  assert.equal(core.wantsFit(plain, { choice: true }), true);
  assert.equal(core.wantsFit(plain, { choice: false, plainDefault: true }), false);
  // A terminal or another page took it: not taken again until asked.
  assert.equal(core.wantsFit(mux, { yielded: true }), false);
  assert.equal(core.wantsFit(plain, { yielded: true, choice: true }), false);
  // Nothing to hold for a session that ended, or none at all.
  assert.equal(core.wantsFit({ ...mux, exit: { code: 0 } }, {}), false);
  assert.equal(core.wantsFit(null, {}), false);
  assert.equal(core.wantsFit(mux), true);
});

test('the size note names who holds the size and offers what helps', () => {
  const plain = { id: 'p', mux: null, fitted: false };
  const mux = { id: 't', mux: { socket: 'alc-x', terminal: 'agent' }, fitted: false };
  // A plain session's terminal holds it: an operator can fit it, a viewer
  // is pointed at --mux.
  assert.deepEqual(core.sizeNote(plain, true), { text: 'sizeFramedFit', fit: true, command: true });
  assert.deepEqual(core.sizeNote(plain, false), { text: 'sizeFramed', fit: false, command: true });
  // A --mux session never offers the command that would start one.
  assert.deepEqual(core.sizeNote(mux, true), { text: 'sizeFramedFit', fit: true, command: false });
  assert.deepEqual(core.sizeNote(mux, false), { text: 'sizeFramedFit', fit: false, command: false });
  // Another page holds it.
  assert.equal(core.sizeNote({ ...mux, fitted: true }, true).text, 'sizeFramedPage');
  assert.equal(core.sizeNote({ ...plain, fitted: true }, false).text, 'sizeFramedPage');
  for (const key of ['sizeFramed', 'sizeFramedFit', 'sizeFramedPage']) {
    assert.ok(core.STRINGS.en[key] && core.STRINGS['zh-TW'][key], key);
  }
});

/* ------------------------------------------------------------- layout */

test('a widget the layout does not name is drawn in the slot its mod suggests', () => {
  const widgets = {
    'clock/clock': { slots: ['bar', 'float'], defaultSlot: 'bar', options: [{ key: 'seconds', default: false }] },
    'notes/note': { slots: ['view.right', 'float'], defaultSlot: 'view.right', options: [] },
    'quiet/w': { slots: ['bar'], defaultSlot: null, options: [] },
  };
  const empty = core.normalizeLayout({});
  assert.deepEqual(core.placementsFor(empty, 'bar', widgets), [{ widget: 'clock/clock', options: { seconds: false } }]);
  assert.equal(core.placementsFor(empty, 'view.right', widgets).length, 1);

  // Moved to a window: gone from the bar, there with its options kept.
  const moved = core.placeWidget(empty, 'clock/clock', 'float', undefined, { seconds: true });
  assert.deepEqual(core.placementsFor(moved, 'bar', widgets), []);
  assert.deepEqual(core.placementsFor(moved, 'float', widgets), [{ widget: 'clock/clock', options: { seconds: true } }]);

  // Hidden: nowhere, even though its mod suggests a slot.
  const hidden = core.placeWidget(moved, 'notes/note', null);
  assert.deepEqual(hidden.hidden, ['notes/note']);
  assert.deepEqual(core.placementsFor(hidden, 'view.right', widgets), []);

  // A slot the widget does not allow, or a widget not loaded, is skipped.
  const wrong = core.normalizeLayout({ slots: { card: [{ widget: 'clock/clock' }, { widget: 'gone/x' }] } });
  assert.deepEqual(core.placementsFor(wrong, 'card', widgets), []);
});

test('placing reorders within a slot and never duplicates', () => {
  let layout = core.normalizeLayout({});
  layout = core.placeWidget(layout, 'a/a', 'view.right');
  layout = core.placeWidget(layout, 'b/b', 'view.right');
  layout = core.placeWidget(layout, 'b/b', 'view.right', 0);
  assert.deepEqual(layout.slots['view.right'].map((entry) => entry.widget), ['b/b', 'a/a']);
  layout = core.placeWidget(layout, 'a/a', 'bar');
  assert.deepEqual(layout.slots['view.right'].map((entry) => entry.widget), ['b/b']);
  assert.deepEqual(layout.slots.bar.map((entry) => entry.widget), ['a/a']);
});

test('the layout and background are held to the hub’s limits', () => {
  const layout = core.normalizeLayout({
    slots: { bar: [{ widget: 'x/y' }, { widget: '../z' }], nowhere: [{ widget: 'a/b' }] },
    sizes: { rail: 1, files: 1e9, other: 3 },
    filesSide: 'up',
  });
  assert.deepEqual(Object.keys(layout.slots), ['bar']);
  assert.deepEqual(layout.sizes, { rail: 220, files: 1200 });
  assert.equal(layout.filesSide, 'right');
  const bg = core.normalizeBackground({ kind: 'image', value: '../x.png', dim: 500 });
  assert.equal(bg.kind, 'none');
  assert.equal(bg.dim, 95);
  assert.equal(core.normalizeBackground({ kind: 'mod', value: 'ambient/stars' }).kind, 'mod');
});

test('a window stays reachable however the viewport shrank', () => {
  const placed = core.clampWindow({ x: 3000, y: -50, width: 5000, height: 90 }, { width: 1280, height: 800 });
  assert.ok(placed.x <= 1280 - 48);
  assert.equal(placed.y, 0);
  assert.equal(placed.width, 1264);
  assert.equal(placed.height, 120);
  assert.equal(core.hexToRgba('#0c0d10', 0.5), 'rgba(12,13,16,0.5)');
  assert.equal(core.hexToRgba('red', 0.5), null);
});

test('an explicit layout draws only what it places, and a saved one reproduces the page', () => {
  const widgets = {
    'clock/clock': { slots: ['bar'], defaultSlot: 'bar', options: [] },
    'notes/note': { slots: ['view.right'], defaultSlot: 'view.right', options: [] },
  };
  const explicit = core.normalizeLayout({ explicit: true, slots: { bar: [{ widget: 'clock/clock' }] } });
  assert.equal(core.placementsFor(explicit, 'view.right', widgets).length, 0);
  assert.equal(core.placementsFor(explicit, 'bar', widgets).length, 1);
  const saved = core.materializeLayout(core.normalizeLayout({}), widgets);
  assert.equal(saved.explicit, true);
  assert.deepEqual(Object.keys(saved.slots).sort(), ['bar', 'view.right']);
  // Hiding in an explicit layout is taking it out, not listing it.
  const hidden = core.placeWidget(explicit, 'clock/clock', null);
  assert.deepEqual(hidden.slots, {});
  assert.deepEqual(hidden.hidden, []);
});

test('every string the page uses exists, and every string is used', () => {
  const fs = require('node:fs');
  const path = require('node:path');
  const read = (name) => fs.readFileSync(path.join(__dirname, name), 'utf8');
  const used = new Set();
  for (const name of ['app.js', 'shell.js', 'studio.js', 'dashboard.js', 'layout.js']) {
    for (const match of read(name).matchAll(/\bT\.([A-Za-z0-9_]+)/g)) used.add(match[1]);
  }
  // core.js reads its own strings through a `t` it was handed; `t` is other
  // things there too, so those count as uses but are not checked as keys.
  const inCore = new Set([...read('core.js').matchAll(/\bt\.([A-Za-z0-9_]+)/g)].map((match) => match[1]));
  // Keys built at run time: T[`bg_${name}`], T[`slot_…`], T[`panel_…`], T[`range${days}`].
  // And the connection light's word, T[state].
  const dynamic = /^(bg_|slot_|panel_|range\d|live$|connecting$|reconnecting$|ended$)/;
  const defined = Object.keys(core.STRINGS.en);
  const missing = [...used].filter((key) => !defined.includes(key));
  const unused = defined.filter((key) => !used.has(key) && !inCore.has(key) && !dynamic.test(key));
  assert.deepEqual(missing, [], 'used but not defined');
  assert.deepEqual(unused, [], 'defined but never used');
});

/* ------------------------------------------------------------- composer */

/* The send button submits: the frame asks the hub to press Enter after the
 * text, rather than carrying an '\r' of its own (Codex takes an Enter that
 * close behind a paste for a line break in it), and the text goes as typed. */
test('the send button asks the hub to submit the text it pastes', () => {
  assert.equal(typeof core.promptFrame, 'function');
  assert.deepEqual(core.promptFrame('Reply with ALPHA', true), { t: 'paste', data: 'Reply with ALPHA', submit: true });
  assert.deepEqual(core.promptFrame('two\nlines\n', true), { t: 'paste', data: 'two\nlines\n', submit: true });
  // `alc.type`: a paste and nothing more.
  assert.deepEqual(core.promptFrame('just paste', false), { t: 'paste', data: 'just paste' });
  for (const empty of ['', null, undefined]) assert.equal(core.promptFrame(empty, true), null);
  assert.ok(!JSON.stringify(core.promptFrame('x', true)).includes('\\r'));
});

/* ------------------------------------------------------ away from desk */

/* The quick actions are key presses, and exactly these three: a phone
 * answering an agent needs to accept, back out and interrupt, and nothing
 * here may guess at a particular agent's prompt. */
test('the quick actions send Enter, Esc and Ctrl-C and nothing else', () => {
  const bytes = Object.fromEntries(core.QUICK_ACTIONS.map((action) => [action.id, action.data]));
  assert.deepEqual(bytes, { confirm: '\r', cancel: '\x1b', interrupt: '\x03' });
});

/* A double tap on Confirm would answer the agent's next prompt unread, and
 * a double tap on Interrupt exits Claude Code. */
test('a quick action double-tapped inside its cooldown goes through once', () => {
  const gate = core.createQuickGate();
  assert.equal(gate.allow('confirm', 1000), true);
  assert.equal(gate.allow('confirm', 1200), false);
  // The dropped press did not restart the clock.
  assert.equal(gate.allow('confirm', 1700), true);
  // Each action has its own clock.
  assert.equal(gate.allow('cancel', 1710), true);
  assert.equal(gate.allow('interrupt', 2000), true);
  assert.equal(gate.allow('interrupt', 3000), false);
  assert.equal(gate.allow('interrupt', 3500), true);
  gate.reset();
  assert.equal(gate.allow('interrupt', 3501), true);
});

test('dictation shows only where there is a recognizer, and works only over HTTPS', () => {
  function Recognizer() {}
  assert.deepEqual(core.dictationSupport({}), { show: false, usable: false, ctor: null });
  assert.deepEqual(core.dictationSupport(null), { show: false, usable: false, ctor: null });
  // The plain-HTTP LAN link: shown, so it can say why it cannot listen.
  const lan = core.dictationSupport({ webkitSpeechRecognition: Recognizer, isSecureContext: false });
  assert.equal(lan.show, true);
  assert.equal(lan.usable, false);
  assert.equal(lan.ctor, null);
  // A tunnel's HTTPS link, or localhost.
  const tunnel = core.dictationSupport({ SpeechRecognition: Recognizer, isSecureContext: true });
  assert.equal(tunnel.usable, true);
  assert.equal(tunnel.ctor, Recognizer);
});

test('dictation listens in the browser’s first language', () => {
  assert.equal(core.dictationLang(['zh-TW', 'en-US']), 'zh-TW');
  assert.equal(core.dictationLang(['', 'en-GB']), 'en-GB');
  assert.equal(core.dictationLang([]), 'en-US');
  assert.equal(core.dictationLang(undefined), 'en-US');
});

test('dictated words join the prompt with a space only where one belongs', () => {
  assert.equal(core.mergeDictation('', ' run the tests '), 'run the tests');
  assert.equal(core.mergeDictation('please', 'run the tests'), 'please run the tests');
  assert.equal(core.mergeDictation('please ', 'run'), 'please run');
  assert.equal(core.mergeDictation('請幫我', '跑測試'), '請幫我跑測試');
  assert.equal(core.mergeDictation('fix', '測試'), 'fix測試');
  assert.equal(core.mergeDictation('keep this', ''), 'keep this');
});

test('a recognition result list reads as one transcript', () => {
  const results = [[{ transcript: 'run the ' }], [{ transcript: 'tests' }], [], null];
  assert.equal(core.transcriptOf(results), 'run the tests');
  assert.equal(core.transcriptOf(undefined), '');
});

/* ------------------------------------------------- live card changes */

function liveCard(extra) {
  return {
    id: 'claude-ABCDEFGHJK',
    name: 'claude@work',
    agent: 'claude',
    provider: 'anthropic',
    provider_kind: 'anthropic',
    model: 'Opus 4.1',
    effort: null,
    cols: 120,
    rows: 40,
    fitted: true,
    permission: { rung: 'ask', native: 'Ask every time', confidence: 'launched' },
    ...extra,
  };
}

test('a card that says nothing new leaves the held card as it is', () => {
  const held = liveCard();
  const merged = core.mergeSessionCard(held, liveCard({ viewers: 3 }));
  assert.equal(merged.card, held, 'the same object, so a signal holding it does not fire');
  assert.equal(merged.header, false);
  assert.equal(merged.permission, false);
});

test('a new model redraws the header and nothing else', () => {
  const held = liveCard();
  const merged = core.mergeSessionCard(held, liveCard({ model: 'Sonnet 4.5', effort: 'high' }));
  assert.notEqual(merged.card, held);
  assert.equal(merged.card.model, 'Sonnet 4.5');
  assert.equal(merged.card.effort, 'high');
  assert.equal(merged.header, true);
  assert.equal(merged.permission, false);
  assert.equal(held.model, 'Opus 4.1', 'the held card is not edited in place');
});

test('a newer activity push wins over an older list even when it clears the chip', () => {
  const held = liveCard({ activity: 'working' });
  const blocked = liveCard({ activity: 'blocked' });
  const merged = core.mergeSessionCard(held, blocked);
  assert.equal(merged.card.activity, 'blocked');
  assert.equal(merged.header, false);
  assert.equal(merged.permission, false);
  const older = { gen: 1, sessions: [held] };
  const pushed = [{ gen: 2, card: blocked }];
  assert.equal(core.cardsFromListFrame(older, pushed).cards[0].activity, 'blocked');
  pushed.push({ gen: 3, card: liveCard() });
  assert.equal('activity' in core.cardsFromListFrame(older, pushed).cards[0], false);
  assert.equal(held.activity, 'working');
});

test('a rename redraws the header', () => {
  const merged = core.mergeSessionCard(liveCard(), liveCard({ name: 'reviewer' }));
  assert.equal(merged.card.name, 'reviewer');
  assert.equal(merged.header, true);
});

test('a permission change redraws the chip and keeps the size the page holds', () => {
  const held = liveCard({ cols: 132, rows: 50 });
  const fresh = liveCard({
    cols: 80,
    rows: 24,
    fitted: false,
    permission: { rung: 'auto-edit', native: 'Accept edits', confidence: 'reported' },
  });
  const merged = core.mergeSessionCard(held, fresh);
  assert.equal(merged.permission, true);
  assert.equal(merged.header, false);
  assert.deepEqual(merged.card.permission, fresh.permission);
  // Size has its own frame; a card copy may be older than the last one.
  assert.equal(merged.card.cols, 132);
  assert.equal(merged.card.rows, 50);
  assert.equal(merged.card.fitted, true);
});

test('a card for another session, or none, changes nothing', () => {
  const held = liveCard();
  assert.equal(core.mergeSessionCard(held, liveCard({ id: 'codex-OTHER00000', model: 'o3' })).card, held);
  assert.equal(core.mergeSessionCard(held, null).card, held);
  assert.equal(core.mergeSessionCard(null, liveCard()).card, null);
});

test('a card from an older hub without a field leaves that field alone', () => {
  const fresh = liveCard({ model: 'Opus 4.5' });
  delete fresh.permission;
  const merged = core.mergeSessionCard(liveCard(), fresh);
  assert.equal(merged.card.model, 'Opus 4.5');
  assert.equal(merged.permission, false);
  assert.deepEqual(merged.card.permission, liveCard().permission);
});

test('a pushed card replaces its row in the list, and only when it differs', () => {
  const other = liveCard({ id: 'codex-OTHER00000', agent: 'codex' });
  const cards = [other, liveCard()];
  const fresh = liveCard({ model: 'Haiku 4.5' });
  const patched = core.patchCards(cards, fresh);
  assert.notEqual(patched, cards);
  assert.equal(patched[0], other);
  assert.equal(patched[1], fresh);
  assert.equal(cards[1].model, 'Opus 4.1', 'the old list is not edited');
  assert.equal(core.patchCards(patched, liveCard({ model: 'Haiku 4.5' })), patched);
  assert.equal(core.patchCards(cards, liveCard({ id: 'pi-NOTLISTED00' })), cards);
  assert.deepEqual(core.patchCards(undefined, fresh), []);
});

test('a list frame is the whole list, with card frames newer than it laid over it', () => {
  const other = liveCard({ id: 'codex-OTHER00000', agent: 'codex' });
  // The session's own socket delivered a model change that took generation 8;
  // the list socket then delivers a frame built at generation 7.
  const pushed = [{ gen: 8, card: liveCard({ model: 'Sonnet 4.5', viewers: 1 }) }];
  const older = core.cardsFromListFrame({ t: 'sessions', gen: 7, sessions: [other, liveCard({ viewers: 2 })] }, pushed);
  assert.equal(older.generation, 7);
  assert.equal(older.cards[1].model, 'Sonnet 4.5', 'the newer push stands over the older list');
  assert.equal(older.cards[1].viewers, 2, 'what the push is not about comes from the list');
  assert.equal(older.pushed.length, 1, 'kept until a list as new as it arrives');
  // The frame that follows the change has reached generation 8: it is taken
  // as it is, and the push is no longer needed.
  const newer = core.cardsFromListFrame({ t: 'sessions', gen: 9, sessions: [liveCard({ model: 'Sonnet 4.5' })] }, older.pushed);
  assert.equal(newer.cards[0].model, 'Sonnet 4.5');
  assert.deepEqual(newer.pushed, []);
  // A session created or ended is simply in the list or not.
  const created = core.cardsFromListFrame({ gen: 10, sessions: [liveCard(), other] }, []);
  assert.deepEqual(created.cards.map((card) => card.id), ['claude-ABCDEFGHJK', 'codex-OTHER00000']);
  const empty = core.cardsFromListFrame({ gen: 11, sessions: [] }, newer.pushed);
  assert.deepEqual(empty.cards, []);
  // Nothing usable: an empty list, never a throw.
  assert.deepEqual(core.cardsFromListFrame(null, null).cards, []);
});

test('the list clock polls without a pushing hub and only checks with one', () => {
  const t0 = 1_000_000;
  // No socket up: poll every tick, hidden or not - a mod may be notifying
  // from a background tab, as it could with the five-second poll.
  for (const hidden of [false, true]) {
    assert.deepEqual(core.listTick({ live: false, hidden }, t0), { poll: true, ask: false, drop: false, ages: false, notify: false });
  }
  // Pushing: nothing fetched; ages drawn only where they can be seen.
  const live = { live: true, heardAt: t0, askedAt: t0, hidden: false };
  assert.deepEqual(core.listTick(live, t0 + core.LIST_TICK_MS), { poll: false, ask: false, drop: false, ages: true, notify: true });
  assert.equal(core.listTick({ ...live, hidden: true }, t0 + core.LIST_TICK_MS).ages, false);
  // The safety check every LIST_CHECK_MS, visible or hidden.
  assert.equal(core.listTick({ ...live, heardAt: t0 + 29_000 }, t0 + core.LIST_CHECK_MS).ask, true);
  assert.equal(core.listTick({ ...live, heardAt: t0 + 29_000, hidden: true }, t0 + core.LIST_CHECK_MS).ask, true);
  assert.equal(core.listTick(live, t0 + core.LIST_CHECK_MS - 1).ask, false);
  // A socket silent past two keepalives is dropped, and the page polls.
  assert.deepEqual(core.listTick(live, t0 + core.LIST_SILENCE_MS + 1), { poll: true, ask: false, drop: true, ages: false, notify: false });
  assert.ok(core.LIST_SILENCE_MS > 2 * 20_000, 'longer than two of the hub\'s 20 s pings');
  assert.ok(core.LIST_CHECK_MS > core.LIST_TICK_MS);
});

test('mods are given the list on every tick, visible or hidden, as each poll gave it them', () => {
  const t0 = 1_000_000;
  // Every tick hands mods the list exactly once: by the poll's answer when
  // polling (`notify` false, the poll emits), from the list held otherwise.
  for (const hidden of [false, true]) {
    const polled = core.listTick({ live: false, hidden }, t0);
    assert.equal(polled.poll && !polled.notify, true);
    const pushed = core.listTick({ live: true, heardAt: t0, askedAt: t0, hidden }, t0 + core.LIST_TICK_MS);
    assert.equal(pushed.poll, false);
    assert.equal(pushed.notify, true, hidden ? 'hidden' : 'visible');
  }
});

test("list ordering is per list connection: a restarted hub's small generations are taken", () => {
  const order = core.createListOrder();
  order.connected();
  order.list({ t: 'sessions', gen: 500, sessions: [liveCard()] });
  assert.equal(order.generation, 500);
  // The hub restarts: the socket closes, a new one opens, its first frame is
  // at generation 0.
  order.lost();
  order.connected();
  const first = order.list({ t: 'sessions', gen: 0, sessions: [liveCard()] });
  assert.equal(order.generation, 0);
  assert.equal(first[0].model, 'Opus 4.1');
  // A card frame at generation 1 from the new hub is kept for a list frame
  // built before it.
  assert.equal(order.card(liveCard({ model: 'Sonnet 4.5' }), 1), true);
  const older = order.list({ t: 'sessions', gen: 0, sessions: [liveCard()] });
  assert.equal(older[0].model, 'Sonnet 4.5');
  assert.equal(order.list({ t: 'sessions', gen: 1, sessions: [liveCard({ model: 'Sonnet 4.5' })] })[0].model, 'Sonnet 4.5');
  assert.equal(order.kept, 0);
});

test("list ordering: an old connection's pushed cards are not laid over a new one's lists", () => {
  const order = core.createListOrder();
  order.connected();
  order.list({ t: 'sessions', gen: 500, sessions: [liveCard()] });
  assert.equal(order.card(liveCard({ model: 'Old Hub Model' }), 600), true);
  order.lost();
  order.connected();
  const cards = order.list({ t: 'sessions', gen: 0, sessions: [liveCard()] });
  assert.equal(cards[0].model, 'Opus 4.1');
});

test('list ordering: what is kept is bounded, and nothing is kept without a list socket', () => {
  const order = core.createListOrder();
  // No list socket: there is no list frame to keep a card for.
  for (let gen = 1; gen <= 1000; gen++) assert.equal(order.card(liveCard({ model: `m${gen}` }), gen), false);
  assert.equal(order.kept, 0);
  order.connected();
  order.list({ t: 'sessions', gen: 0, sessions: [liveCard()] });
  // One session pushing over and over: only its newest card is kept.
  for (let gen = 1; gen <= 1000; gen++) order.card(liveCard({ model: `m${gen}` }), gen);
  assert.equal(order.kept, 1);
  assert.equal(order.list({ t: 'sessions', gen: 0, sessions: [liveCard()] })[0].model, 'm1000');
  // Many sessions: at most LIST_PUSHED_MAX.
  for (let i = 0; i < core.LIST_PUSHED_MAX * 2; i++) {
    order.card(liveCard({ id: `codex-${String(i).padStart(10, '0')}` }), 2000 + i);
  }
  assert.equal(order.kept, core.LIST_PUSHED_MAX);
  // Lost: nothing kept.
  order.lost();
  assert.equal(order.kept, 0);
});

test('a poll answered before a pushed change does not put the old card back', () => {
  // The poll left before the model changed; the hub answered it with the old
  // list (or a 304, sending the page to the copy it keeps). The `card` frame
  // for the change arrived first.
  const other = liveCard({ id: 'codex-OTHER00000', agent: 'codex' });
  const polled = [other, liveCard({ viewers: 2 })];
  const pushed = [liveCard({ model: 'Sonnet 4.5', viewers: 1 })];
  const laid = core.overlayPushedCards(polled, pushed);
  assert.notEqual(laid, polled);
  assert.equal(laid[0], other);
  assert.equal(laid[1].model, 'Sonnet 4.5', 'the push stands');
  assert.equal(laid[1].viewers, 2, 'what a push is not about comes from the poll');
  assert.equal(polled[1].model, 'Opus 4.1', 'the polled list is not edited');
});

test('pushes laid over a poll apply oldest first, so the newest wins', () => {
  const polled = [liveCard()];
  const laid = core.overlayPushedCards(polled, [
    liveCard({ model: 'Sonnet 4.5' }),
    liveCard({ model: 'Haiku 4.5', name: 'reviewer' }),
  ]);
  assert.equal(laid[0].model, 'Haiku 4.5');
  assert.equal(laid[0].name, 'reviewer');
});

test('a poll with nothing pushed meanwhile, or that already agrees, is kept as it is', () => {
  const polled = [liveCard({ model: 'Sonnet 4.5' })];
  assert.equal(core.overlayPushedCards(polled, []), polled);
  assert.equal(core.overlayPushedCards(polled, undefined), polled);
  assert.equal(core.overlayPushedCards(polled, [liveCard({ model: 'Sonnet 4.5' })]), polled);
  assert.equal(core.overlayPushedCards(polled, [liveCard({ id: 'pi-NOTLISTED00', model: 'x' })]), polled);
  assert.equal(core.overlayPushedCards(polled, [null, {}]), polled);
  assert.deepEqual(core.overlayPushedCards(undefined, [liveCard()]), []);
});

/* ------------------------------------------------------------- flow control */

/* A fake xterm and hub for `createFlow`: xterm parses only when told to,
 * and the clock moves only when told to. */
function flowRig(limits, start) {
  const rig = { now: start || 0, xterm: [], requests: 0, reconnects: 0, resets: 0, screens: [], timers: [] };
  rig.flow = core.createFlow(
    {
      write: (bytes, done) => rig.xterm.push({ text: Buffer.from(bytes).toString(), done }),
      reset: () => {
        rig.resets += 1;
      },
      resync: (bytes, kind, skipped, done) => rig.screens.push({ text: Buffer.from(bytes).toString(), kind, skipped, done }),
      request: () => {
        rig.requests += 1;
      },
      reconnect: () => {
        rig.reconnects += 1;
      },
      schedule: (fn, ms) => {
        const timer = { fn, at: rig.now + ms, live: true };
        rig.timers.push(timer);
        return () => {
          timer.live = false;
        };
      },
      now: () => rig.now,
    },
    limits,
  );
  rig.output = (seq, text) => rig.flow.frame({ seq, payload: Buffer.from(text), snapshot: false });
  rig.snapshot = (seq, text) => rig.flow.frame({ seq, payload: Buffer.from(text), snapshot: true });
  // A connection: its hello, then its first frame.
  rig.connect = (seq, text) => {
    rig.flow.hello();
    rig.snapshot(seq, text);
  };
  // xterm parses everything it holds, oldest first, running each callback.
  rig.parse = (count = Infinity) => {
    const parsed = [];
    while (count-- > 0 && rig.xterm.length) {
      const next = rig.xterm.shift();
      parsed.push(next.text);
      if (next.done) next.done();
    }
    return parsed;
  };
  // The newest screen drawn, finished.
  rig.drawn = () => {
    const screen = rig.screens[rig.screens.length - 1];
    screen.done();
    return screen;
  };
  rig.advance = (ms) => {
    const until = rig.now + ms;
    for (;;) {
      const due = rig.timers.filter((t) => t.live && t.at <= until).sort((a, b) => a.at - b.at)[0];
      if (!due) break;
      rig.now = Math.max(rig.now, due.at);
      due.live = false;
      due.fn();
    }
    rig.now = until;
  };
  return rig;
}

const SMALL = { inflight: 10, soft: 30, hard: 60, lagMs: 1000, askMs: 10000, screenMs: 150, keepUp: 0.75, sampleBytes: 10, sampleMs: 500 };

test('flow: at a rate xterm keeps up with, every frame reaches it whole and in order', () => {
  const rig = flowRig(SMALL);
  rig.connect(5, 'screen');
  assert.equal(rig.resets, 1);
  const drawn = rig.parse();
  for (let i = 1; i <= 50; i++) {
    rig.output(5 + i * 4, `f${String(i).padStart(2, '0')}`);
    drawn.push(...rig.parse());
    rig.advance(100);
  }
  assert.equal(drawn.join(''), 'screen' + Array.from({ length: 50 }, (_, i) => `f${String(i + 1).padStart(2, '0')}`).join(''));
  assert.equal(rig.requests, 0);
  assert.equal(rig.screens.length, 0);
  assert.equal(rig.flow.seq, 205);
  assert.equal(rig.flow.mode, 'live');
});

test('flow: a burst xterm gets through within the lag allowance is parsed in full', () => {
  const rig = flowRig(SMALL);
  rig.connect(0, '');
  rig.parse();
  // 50 bytes at once: past soft, under hard; xterm holds only `inflight`.
  for (let i = 1; i <= 10; i++) rig.output(i * 5, `b${String(i).padStart(4, '0')}`);
  assert.equal(rig.xterm.length, 2, 'xterm is handed at most the in-flight bound');
  assert.equal(rig.flow.queued, 50);
  rig.advance(500);
  // Each parse hands over the next frame, so xterm never runs dry.
  assert.equal(rig.parse().join(''), Array.from({ length: 10 }, (_, i) => `b${String(i + 1).padStart(4, '0')}`).join(''));
  assert.equal(rig.requests, 0);
  assert.equal(rig.flow.queued, 0);
});

test('flow: a visible backlog past the lag allowance starts a stretch; a quiet one ends at its second screen with one marker', () => {
  const rig = flowRig(SMALL);
  rig.connect(0, '');
  rig.parse();
  for (let i = 1; i <= 8; i++) rig.output(i * 5, 'xxxxx');
  rig.advance(1000);
  rig.output(45, 'yyyyy');
  assert.equal(rig.flow.mode, 'behind');
  assert.equal(rig.requests, 1, 'asked for the screen at once');
  assert.equal(rig.flow.seq, null, 'a reconnect now asks for a screen');
  // Output arriving before the answer is dropped.
  rig.output(50, 'zzzzz');
  rig.snapshot(50, 'A');
  assert.equal(rig.screens[0].kind, 'first', 'drawn below the history');
  assert.equal(rig.resets, 1, 'the history is not cleared');
  // What xterm already held is parsed first; nothing is written after the
  // screen until it is drawn.
  assert.deepEqual(rig.parse(), ['xxxxx', 'xxxxx']);
  rig.drawn();
  // The next screen comes no sooner than screenMs after the last ask.
  assert.equal(rig.requests, 1);
  rig.advance(149);
  assert.equal(rig.requests, 1);
  rig.advance(1);
  assert.equal(rig.requests, 2);
  // Nothing arrived meanwhile: the stretch ends here.
  rig.snapshot(50, 'B');
  assert.equal(rig.screens[1].kind, 'last');
  assert.equal(rig.screens[1].skipped, 40, 'every byte never drawn, from 10 to 50');
  assert.equal(rig.flow.mode, 'live');
  rig.output(50, 'held');
  rig.output(55, 'after');
  assert.equal(rig.xterm.length, 0, 'nothing is written while the last screen is drawn');
  rig.drawn();
  assert.deepEqual(rig.parse(), ['after']);
  assert.equal(rig.flow.seq, 55);
  assert.equal(rig.flow.stats.markers, 1);
});

test('flow: a sustained flood is one stretch: screens replace each other at a bounded rate, and one marker carries the total', () => {
  const rig = flowRig(SMALL);
  rig.connect(0, '');
  for (let i = 1; i <= 4; i++) rig.output(i * 5, 'xxxxx');
  // xterm parses 20 bytes over 10 ms: 2 bytes per ms.
  rig.advance(10);
  rig.parse();
  assert.ok(rig.flow.capacity > 1.9 && rig.flow.capacity < 2.1, `capacity ${rig.flow.capacity}`);
  // The hub's queue overflowed: it sends its screen unasked.
  rig.snapshot(1000, 'S1');
  assert.equal(rig.flow.mode, 'behind');
  assert.equal(rig.requests, 0, 'a screen sent unasked is the stretch\'s first; nothing more is asked yet');
  rig.drawn();
  let seq = 1000;
  // Ten seconds of flood at 10 bytes per ms, far above what xterm parses.
  for (let t = 0; t < 10000; t += 10) {
    seq += 100;
    rig.output(seq, 'f'.repeat(100));
    rig.advance(10);
    if (rig.requests > rig.screens.length - 1) {
      rig.snapshot(seq, `S${rig.screens.length + 1}`);
      rig.drawn();
    }
  }
  assert.equal(rig.xterm.length, 0, 'no output is parsed during the stretch');
  const kinds = rig.screens.map((s) => s.kind);
  assert.equal(kinds[0], 'first');
  assert.ok(kinds.slice(1).every((k) => k === 'replace'), kinds.join(','));
  // Bounded: one ask per screenMs at most.
  assert.ok(rig.requests <= 10000 / 150 + 1, `asked ${rig.requests} times`);
  assert.ok(rig.requests >= 10000 / 150 - 2, `asked ${rig.requests} times`);
  // The flood stops. The screen whose interval still saw some of it stays a
  // replacement; the first after a quiet interval ends the stretch.
  for (let i = 0; i < 2 && rig.flow.mode === 'behind'; i++) {
    rig.advance(150);
    rig.snapshot(seq, 'END');
    rig.drawn();
  }
  const last = rig.screens[rig.screens.length - 1];
  assert.equal(last.kind, 'last');
  assert.equal(last.skipped, seq - 20, 'all of it, from the last byte drawn');
  assert.equal(rig.flow.stats.markers, 1);
  assert.equal(rig.flow.stats.stretches, 1);
});

test('flow: output slower than xterm parses ends the stretch even while it continues', () => {
  const rig = flowRig(SMALL);
  rig.connect(0, '');
  for (let i = 1; i <= 4; i++) rig.output(i * 5, 'xxxxx');
  rig.advance(10);
  rig.parse(); // 2 bytes per ms
  rig.snapshot(100, 'S1');
  rig.drawn();
  // 1 byte per ms: under 0.75 of 2.
  for (let t = 0; t < 150; t += 10) {
    rig.output(100 + t + 10, 'x'.repeat(10));
    rig.advance(10);
  }
  rig.snapshot(250, 'S2');
  assert.equal(rig.screens[1].kind, 'last');
});

test('flow: a hidden tab parses as usual until the hard bound, then nothing and asks nothing until it is seen', () => {
  const rig = flowRig(SMALL);
  rig.connect(0, '');
  rig.parse();
  rig.flow.hidden(true);
  // Past soft and the lag allowance: hidden, that alone changes nothing.
  for (let i = 1; i <= 8; i++) rig.output(i * 5, 'xxxxx');
  rig.advance(5000);
  rig.output(45, 'xxxxx');
  assert.equal(rig.flow.mode, 'live');
  for (let i = 10; i <= 12; i++) rig.output(i * 5, 'xxxxx');
  assert.equal(rig.flow.mode, 'behind');
  for (let i = 13; i <= 100; i++) rig.output(i * 5, 'xxxxx');
  rig.advance(5000);
  assert.equal(rig.requests, 0, 'nothing is asked for while nobody looks');
  assert.equal(rig.flow.queued, 10, 'only what xterm already held');
  rig.parse();
  rig.flow.hidden(false);
  assert.equal(rig.requests, 1, 'asked for the screen on coming back');
  rig.snapshot(500, 'NOW');
  assert.equal(rig.screens[0].kind, 'first');
  rig.drawn();
  rig.advance(150);
  rig.snapshot(500, 'NOW');
  assert.equal(rig.screens[1].kind, 'last');
  assert.equal(rig.screens[1].skipped, 500 - 10);
});

test('flow: in a stretch, frames a screen already holds are not counted as new output', () => {
  const rig = flowRig(SMALL);
  rig.connect(0, '');
  for (let i = 1; i <= 4; i++) rig.output(i * 5, 'xxxxx');
  rig.advance(10);
  rig.parse(); // 2 bytes per ms
  // The hub's queue overflowed: its screen, at 1000, comes unasked.
  rig.snapshot(1000, 'S1');
  assert.equal(rig.flow.mode, 'behind');
  rig.drawn();
  // Frames the hub had queued before that screen arrive after it: it holds
  // them already. Counted, they would be 110 bytes in 10 ms - far more than
  // xterm parses - and the stretch would go on.
  const droppedBefore = rig.flow.stats.dropped;
  for (let s = 900; s <= 1000; s += 10) rig.output(s, 'o'.repeat(10));
  assert.equal(rig.flow.stats.dropped, droppedBefore + 11);
  rig.advance(10);
  rig.snapshot(1000, 'S2');
  assert.equal(rig.screens[1].kind, 'last');
  assert.equal(rig.screens[1].skipped, 1000 - 20);
  assert.equal(rig.flow.mode, 'live');
});

test('flow: frames a connection snapshot already holds are not drawn twice', () => {
  const rig = flowRig(SMALL);
  rig.connect(100, 'screen');
  rig.output(90, 'old');
  rig.output(100, 'old');
  rig.output(104, 'new!');
  assert.deepEqual(rig.parse(), ['screen', 'new!']);
});

test('flow: an answer that never comes reconnects, and the new connection\'s screen continues the stretch', () => {
  const rig = flowRig(SMALL);
  rig.connect(0, '');
  rig.parse();
  for (let i = 1; i <= 12; i++) rig.output(i * 5, 'xxxxx');
  assert.equal(rig.flow.mode, 'behind');
  rig.advance(9999);
  assert.equal(rig.reconnects, 0);
  rig.advance(1);
  assert.equal(rig.reconnects, 1);
  rig.connect(500, 'NOW');
  assert.equal(rig.resets, 1, 'not cleared: it is the stretch\'s first screen');
  assert.equal(rig.screens[0].kind, 'first');
  rig.drawn();
  // The stretch asks once more, is answered, and ends.
  assert.equal(rig.requests, 2);
  rig.snapshot(500, 'NOW');
  assert.equal(rig.screens[1].kind, 'last');
  rig.drawn();
  rig.advance(20000);
  assert.equal(rig.reconnects, 1, 'an answered request is not chased');
});

test('flow: a new attachment forgets the last one, late callbacks and timers included', () => {
  const rig = flowRig(SMALL);
  rig.connect(0, '');
  for (let i = 1; i <= 12; i++) rig.output(i * 5, 'xxxxx');
  rig.flow.reset();
  assert.equal(rig.flow.seq, null);
  assert.equal(rig.flow.queued, 0);
  assert.equal(rig.flow.mode, 'live');
  rig.parse();
  rig.advance(20000);
  assert.equal(rig.reconnects, 0);
  assert.equal(rig.flow.queued, 0, 'the old session\'s parses do not count against the new one');
  rig.connect(3, 'abc');
  assert.deepEqual(rig.parse(), ['abc']);
});

test('flow: a reconnect\'s first screen outside a stretch still starts the terminal again', () => {
  const rig = flowRig(SMALL);
  rig.connect(100, 'screen');
  rig.parse();
  rig.connect(2000, 'again');
  assert.equal(rig.resets, 2);
  assert.equal(rig.screens.length, 0);
});

test('flow: a screen that comes while one is being drawn waits for it, and what it holds is not drawn', () => {
  const rig = flowRig(SMALL);
  rig.connect(0, '');
  rig.parse();
  rig.snapshot(50, 'A');
  rig.output(80, 'dropped');
  rig.snapshot(80, 'B');
  assert.equal(rig.screens.length, 1, 'B waits until A is drawn');
  rig.screens[0].done();
  assert.equal(rig.screens.length, 2);
  assert.equal(rig.screens[1].text, 'B');
  assert.equal(rig.xterm.length, 0);
});

test('flow: the bounds are a few MB, well under the 50 MB at which xterm discards output', () => {
  assert.ok(core.FLOW_INFLIGHT < core.FLOW_SOFT && core.FLOW_SOFT < core.FLOW_HARD);
  assert.ok(core.FLOW_HARD + core.FLOW_INFLIGHT < 50e6 / 4);
  assert.ok(core.FLOW_SCREEN_MS >= 100 && core.FLOW_SCREEN_MS <= 200);
});

/* ------------------------------------------------------ usage freshness */

/* A clock a test moves by hand, with timers on it. */
function fakeTimers() {
  let now = 0;
  let next = 1;
  const timers = new Map();
  return {
    setTimer(fn, ms) {
      const id = next++;
      timers.set(id, { at: now + ms, fn });
      return id;
    },
    clearTimer(id) {
      timers.delete(id);
    },
    advance(ms) {
      const end = now + ms;
      for (;;) {
        const due = [...timers.entries()].filter(([, timer]) => timer.at <= end).sort((a, b) => a[1].at - b[1].at)[0];
        if (!due) break;
        timers.delete(due[0]);
        now = due[1].at;
        due[1].fn();
      }
      now = end;
    },
    get pending() {
      return timers.size;
    },
    get now() {
      return now;
    },
  };
}

function usageRig() {
  const clock = fakeTimers();
  let hidden = false;
  const runs = [];
  const schedule = core.createUsageSchedule({
    setTimer: clock.setTimer,
    clearTimer: clock.clearTimer,
    hidden: () => hidden,
    run: (kind) => runs.push({ kind, at: clock.now }),
  });
  return {
    clock,
    runs,
    schedule,
    hide(value) {
      hidden = value;
      schedule.visibility();
    },
  };
}

test('usage: on screen and seen, asked at once and then once a minute', () => {
  const rig = usageRig();
  rig.schedule.show();
  assert.deepEqual(rig.runs, [{ kind: 'catchup', at: 0 }]);
  rig.clock.advance(core.USAGE_EVERY_MS * 3);
  assert.deepEqual(rig.runs.map((run) => run.at), [0, 60000, 120000, 180000]);
  assert.deepEqual(rig.runs.slice(1).map((run) => run.kind), ['tick', 'tick', 'tick']);
  assert.equal(core.USAGE_EVERY_MS, 60000);
});

test('usage: a hidden tab asks for nothing, however long it stays hidden', () => {
  const rig = usageRig();
  rig.schedule.show();
  rig.clock.advance(10000);
  rig.hide(true);
  assert.equal(rig.schedule.armed, false, 'the clock is stopped, not just ignored');
  assert.equal(rig.clock.pending, 0);
  rig.clock.advance(core.USAGE_EVERY_MS * 30);
  assert.equal(rig.runs.length, 1, 'only the first ask, before it was hidden');
  // A pane opened while hidden (a mod's alc.open) asks nothing either.
  const other = usageRig();
  other.hide(true);
  other.schedule.show();
  other.clock.advance(core.USAGE_EVERY_MS * 5);
  assert.deepEqual(other.runs, []);
});

test('usage: seen again, asked at once - not at the next tick - and the clock restarts from then', () => {
  const rig = usageRig();
  rig.schedule.show();
  rig.clock.advance(45000);
  rig.hide(true);
  rig.clock.advance(300000);
  const back = rig.clock.now; // 345 s
  rig.hide(false);
  assert.equal(rig.runs.length, 2);
  assert.deepEqual(rig.runs[1], { kind: 'catchup', at: back }, 'one request, at the moment it is seen');
  // The next is a full minute from the return, not from the old schedule.
  rig.clock.advance(core.USAGE_EVERY_MS - 1);
  assert.equal(rig.runs.length, 2);
  rig.clock.advance(1);
  assert.deepEqual(rig.runs[2], { kind: 'tick', at: back + core.USAGE_EVERY_MS });
  // Seen again twice in a row (focus juggling) is two catch-ups, never a pile
  // of clocks: one timer at a time.
  rig.hide(false);
  rig.hide(false);
  assert.equal(rig.clock.pending, 1);
});

test('usage: leaving the pane stops the clock; a tick that fires hidden asks nothing', () => {
  const rig = usageRig();
  rig.schedule.show();
  rig.schedule.leave();
  rig.clock.advance(core.USAGE_EVERY_MS * 3);
  assert.equal(rig.runs.length, 1);
  // Seen again on another pane: nothing to catch up on.
  rig.hide(true);
  rig.hide(false);
  assert.equal(rig.runs.length, 1);

  // A browser that thawed the page before saying it was visible.
  const clock = fakeTimers();
  let hidden = false;
  const runs = [];
  const schedule = core.createUsageSchedule({
    setTimer: clock.setTimer,
    clearTimer: clock.clearTimer,
    hidden: () => hidden,
    run: (kind) => runs.push(kind),
  });
  schedule.show();
  hidden = true; // no visibilitychange yet
  clock.advance(core.USAGE_EVERY_MS);
  assert.deepEqual(runs, ['catchup']);
  assert.equal(schedule.armed, false);
  hidden = false;
  schedule.visibility();
  assert.deepEqual(runs, ['catchup', 'catchup']);
});

test('usage: an answer is dated by the hub\'s own clock', () => {
  const at = 1_700_000_000_000;
  assert.equal(core.usageBuiltAt('12000', 1, at), at - 12000);
  assert.equal(core.usageBuiltAt('0', 1, at), at);
  // An older hub sends no age: its generated_at, never later than arrival.
  assert.equal(core.usageBuiltAt(null, (at - 5000) / 1000, at), at - 5000);
  assert.equal(core.usageBuiltAt(null, (at + 90000) / 1000, at), at);
  assert.equal(core.usageBuiltAt('', undefined, at), at);
  assert.equal(core.usageBuiltAt('nonsense', undefined, at), at);
});

test('usage freshness: current, stale, refreshing and failed, in words', () => {
  const T = core.strings('en');
  const fresh = core.createUsageFreshness();
  const say = (now) => core.describeFreshness(fresh.view(now), T, 'en');
  const t0 = 1_700_000_000_000;

  // Nothing yet: loading, then the first answer.
  assert.equal(say(t0), '');
  fresh.asked('report');
  assert.equal(fresh.view(t0).state, 'none');
  assert.equal(say(t0), 'Loading…');
  assert.equal(fresh.answered('report', t0 - 2000, true), true);
  assert.equal(fresh.view(t0).state, 'current');
  assert.equal(say(t0), 'Updated 2 s ago');
  // The age keeps counting.
  assert.equal(say(t0 + 10000), 'Updated 12 s ago');
  assert.equal(say(t0 + 125000), 'Updated 2 min ago');
  // Refreshing on the clock: still current while asked.
  fresh.asked('report');
  assert.deepEqual([fresh.view(t0 + 58000).state, fresh.view(t0 + 58000).refreshing], ['current', true]);
  assert.equal(say(t0 + 58000), 'Updated 1 min ago · refreshing…');
  fresh.answered('report', t0 + 58000, true);
  assert.equal(say(t0 + 58000), 'Updated 0 s ago');

  // Hidden: what is on screen stops being current at once.
  fresh.paused();
  assert.equal(fresh.view(t0 + 60000).state, 'stale');
  // Back: the stale answer comes first, then the fresh one.
  const back = t0 + 400000;
  fresh.asked('report'); // stale=1
  fresh.asked('report'); // the ordinary request
  assert.equal(say(back), 'Not current · updated 5 min ago · refreshing…');
  assert.equal(fresh.answered('report', t0 + 58000, false), true);
  assert.equal(fresh.view(back).state, 'stale');
  assert.equal(fresh.answered('report', back - 300, true), true);
  assert.equal(say(back), 'Updated 0 s ago');
  // A stale answer landing after the fresh one does not put old figures
  // back, nor the marker back to stale.
  fresh.asked('report');
  assert.equal(fresh.answered('report', t0 + 58000, false), false);
  assert.equal(fresh.view(back).state, 'current');

  // Past the bound, stale with no event at all (a laptop that slept).
  assert.equal(fresh.view(back - 300 + core.USAGE_STALE_AFTER_MS + 1).state, 'stale');
  assert.ok(core.USAGE_STALE_AFTER_MS >= 2 * core.USAGE_EVERY_MS, 'never stale in the ordinary cycle');

  // A failed refresh, with figures on screen: said, and with their age.
  fresh.asked('report');
  fresh.failed('report');
  assert.equal(fresh.view(back + 60000).state, 'failed');
  assert.equal(say(back + 60000), 'Could not refresh · updated 1 min ago');
  fresh.asked('report');
  assert.equal(say(back + 60000), 'Could not refresh · updated 1 min ago · refreshing…');
  fresh.answered('report', back + 61000, true);
  assert.equal(fresh.view(back + 61000).state, 'current');

  // Nothing ever loaded, and the hub unreachable.
  const none = core.createUsageFreshness();
  none.asked('report');
  none.failed('report');
  assert.equal(core.describeFreshness(none.view(t0), T, 'en'), T.usageFailed);
  // A stale=1 answer with nothing in it settles without a state of its own.
  const empty = core.createUsageFreshness();
  empty.asked('report');
  empty.settled('report');
  assert.deepEqual(empty.view(t0), { state: 'none', refreshing: false, builtAt: null, age: null });
});

test('usage freshness: the oldest figures on screen are what the marker is about', () => {
  const fresh = core.createUsageFreshness();
  const t0 = 1_700_000_000_000;
  fresh.asked('report');
  fresh.asked('history');
  fresh.answered('report', t0, true);
  // The history is still loading: current figures, and refreshing.
  assert.deepEqual([fresh.view(t0).state, fresh.view(t0).refreshing], ['current', true]);
  fresh.answered('history', t0 - 50000, true);
  assert.equal(fresh.view(t0).age, 50000);
  // One stale source makes the pane stale.
  fresh.asked('history');
  fresh.answered('history', t0 - 400000, false);
  assert.equal(fresh.view(t0).state, 'current', 'older than shown: not taken');
  fresh.paused();
  fresh.asked('report');
  fresh.answered('report', t0 + 1000, true);
  assert.equal(fresh.view(t0 + 1000).state, 'stale', 'the history has not been asked again yet');
  // Another range: the next history is taken whatever its age, and a
  // request already out still counts as out.
  fresh.asked('history');
  fresh.discard('history');
  assert.equal(fresh.view(t0 + 1000).refreshing, true);
  assert.equal(fresh.answered('history', t0 - 900000, true), true);
  assert.equal(fresh.view(t0 + 1000).age, 901000);
  fresh.reset();
  assert.equal(fresh.view(t0).state, 'none');
});

test('usage freshness: past an hour the time is given, in both languages', () => {
  const built = Date.UTC(2026, 11, 5, 6, 7);
  const view = { state: 'stale', refreshing: true, builtAt: built, age: 2 * 3600 * 1000 };
  const en = core.describeFreshness(view, core.strings('en'), 'en');
  assert.match(en, /^Not current · updated at \d{2}:\d{2}( [AP]M)? · refreshing…$/);
  const zh = core.describeFreshness(view, core.strings('zh-TW'), 'zh-TW');
  assert.match(zh, /^非最新 · .*\d{2}:\d{2} 更新 · 更新中…$/);
  const current = core.describeFreshness({ state: 'current', refreshing: false, builtAt: built, age: 12000 }, core.strings('zh-TW'), 'zh-TW');
  assert.equal(current, '12 秒前更新');
});

/* The page's own wiring, read from its source: no usage clock of its own
 * that a hidden tab would keep running, and the visibility change handed to
 * the schedule. */
test('usage: the page asks for usage only through the schedule', () => {
  const fs = require('node:fs');
  const path = require('node:path');
  const app = fs.readFileSync(path.join(__dirname, 'app.js'), 'utf8');
  const dashboard = fs.readFileSync(path.join(__dirname, 'dashboard.js'), 'utf8');
  assert.doesNotMatch(app, /setInterval\(\s*refreshUsage/);
  assert.match(app, /core\.createUsageSchedule\(/);
  const handler = app.slice(app.indexOf("addEventListener('visibilitychange'"));
  assert.match(handler.slice(0, 2000), /usageSchedule\.visibility\(\)/);
  // The history follows the same clock, not the report's answer.
  assert.doesNotMatch(dashboard, /shell\.on\('usage'/);
  assert.match(dashboard, /shell\.followUsage\(/);
});

/* ------------------------------------------------------ the page's folder */

/* A follower over a fake page: `pull` records each fetch and resolves when
 * the test says, setting what the page then holds. */
function webFollower({ hidden = false } = {}) {
  const page = { held: '', hidden, pulls: [], pending: [] };
  page.follow = core.createWebFollow({
    pull: (first) =>
      new Promise((resolve) => {
        page.pulls.push(first);
        page.pending.push((revision) => {
          page.held = revision;
          resolve();
        });
      }),
    held: () => page.held,
    hidden: () => page.hidden,
  });
  // Answers the oldest fetch still out with `revision`, then lets the
  // follower's own continuation run.
  page.answer = async (revision) => {
    page.pending.shift()(revision);
    for (let i = 0; i < 5; i++) await Promise.resolve();
  };
  return page;
}

test('the folder: fetched at boot, then only when a pushed revision is not the one held', async () => {
  const page = webFollower();
  page.follow.boot();
  assert.deepEqual(page.pulls, [true]);
  await page.answer('r1');
  // Live: the poll's turn fetches nothing; the same revision fetches nothing.
  page.follow.frame('r1');
  assert.equal(page.follow.live, true);
  page.follow.tick();
  assert.equal(page.pulls.length, 1);
  // A new revision: one fetch.
  page.follow.frame('r2');
  assert.deepEqual(page.pulls, [true, false]);
  await page.answer('r2');
  page.follow.frame('r2');
  assert.equal(page.pulls.length, 2);
});

test('the folder: without a push the page polls while seen, as it always did', async () => {
  const page = webFollower();
  page.follow.boot();
  await page.answer('r1');
  assert.equal(page.follow.live, false);
  page.follow.tick();
  assert.equal(page.pulls.length, 2);
  await page.answer('r1');
  // Hidden: the poll asks nothing.
  page.hidden = true;
  page.follow.tick();
  assert.equal(page.pulls.length, 2);
  // A socket that pushed and then dropped: back to polling.
  page.hidden = false;
  page.follow.frame('r1');
  page.follow.tick();
  assert.equal(page.pulls.length, 2);
  page.follow.lost();
  assert.equal(page.follow.live, false);
  page.follow.tick();
  assert.equal(page.pulls.length, 3);
  assert.ok(core.WEB_POLL_MS === 4000, 'the fallback is the four seconds the page always polled at');
});

test('the folder: a hidden page asks nothing for a push, and catches up when seen', async () => {
  const page = webFollower();
  page.follow.boot();
  await page.answer('r1');
  page.hidden = true;
  page.follow.frame('r2');
  page.follow.frame('r3');
  assert.equal(page.pulls.length, 1);
  page.follow.visible(); // still hidden: nothing
  assert.equal(page.pulls.length, 1);
  page.hidden = false;
  page.follow.visible();
  assert.equal(page.pulls.length, 2);
  await page.answer('r3');
});

test('the folder: fetches never overlap, and a frame sets off at most one more', async () => {
  const page = webFollower();
  // A frame before the first fetch has even started waits for it.
  page.follow.frame('r1');
  assert.equal(page.pulls.length, 0);
  page.follow.boot();
  page.follow.frame('r2'); // while the boot fetch is out
  page.follow.frame('r3');
  assert.equal(page.pulls.length, 1);
  await page.answer('r2'); // the boot fetch saw r2; r3 was pushed since
  assert.deepEqual(page.pulls, [true, false]);
  await page.answer('r3');
  assert.equal(page.pulls.length, 2);
  // The hub's watch lags what the route answers (a pushed revision older
  // than the one fetched): one more fetch at most, never a loop.
  page.follow.frame('r4');
  assert.equal(page.pulls.length, 3);
  page.follow.frame('r5'); // pushed while that fetch is out
  await page.answer('r6'); // the route already shows a later state
  assert.equal(page.pulls.length, 4, 'one more, for the frame that came while it was out');
  await page.answer('r6');
  assert.equal(page.pulls.length, 4, 'and no more: nothing new was pushed');
});

test('the folder: a failed fetch does not wedge the follower', async () => {
  let fail = true;
  let pulls = 0;
  const follow = core.createWebFollow({
    pull: async () => {
      pulls += 1;
      if (fail) throw new Error('offline');
    },
    held: () => '',
    hidden: () => false,
  });
  await follow.boot();
  fail = false;
  await follow.tick();
  assert.equal(pulls, 2);
});

test('the folder is followed through the follower, with no timer of its own while pushed', () => {
  const fs = require('node:fs');
  const path = require('node:path');
  const shell = fs.readFileSync(path.join(__dirname, 'shell.js'), 'utf8');
  const app = fs.readFileSync(path.join(__dirname, 'app.js'), 'utf8');
  // No unconditional four-second poll: the only interval is the follower's
  // fallback, started and stopped by whether a push is coming.
  assert.doesNotMatch(shell, /setInterval\(\(\) => \{\s*if \(!document\.hidden\) pull/);
  assert.match(shell, /core\.createWebFollow\(/);
  assert.match(shell, /setInterval\(\(\) => follow\.tick\(\), core\.WEB_POLL_MS\)/);
  assert.match(shell, /shell\.followWeb\(/);
  // The list socket hands `web` frames on, and says when it is lost.
  assert.match(app, /frame\.t === 'web'/);
  assert.match(app.slice(app.indexOf('function listLost()'), app.indexOf('function listLost()') + 400), /webFollower\.lost\(\)/);
});

/* ---------------------------------------------------- the open file, again */

test("the open file's look again sends the hub's tag and draws nothing on a 304", () => {
  const fs = require('node:fs');
  const path = require('node:path');
  const app = fs.readFileSync(path.join(__dirname, 'app.js'), 'utf8');
  const api = app.slice(app.indexOf('async function filesApi('), app.indexOf('function filesAvailable('));
  assert.match(api, /If-None-Match/);
  assert.match(api, /response\.status === 304 && tagged\) return null/);
  const show = app.slice(app.indexOf('async function showFile('), app.indexOf('function closeFile('));
  assert.match(show, /if \(view === null\) return;/);
  // Still the four-second look, while seen: no push for it.
  assert.match(app, /fileTimer = setInterval\(/);
});

/* ------------------------------------------------- account card countdowns */

test('a reset countdown is drawn from the time alone, in both languages', () => {
  const en = core.strings('en');
  assert.equal(core.describeReset(1000 + 3 * 3600 + 5 * 60, 1000, en), 'resets in 3h 5m');
  assert.equal(core.describeReset(1000 + 59, 1000, en), 'resets in 59s');
  assert.equal(core.describeReset(1000 + 58, 1001, en), 'resets in 57s');
  assert.equal(core.describeReset(900, 1000, en), 'resets in 0s', 'never negative');
  assert.equal(core.describeReset('1060', 1000, en), 'resets in 1m', 'read from a data attribute');
  assert.equal(core.describeReset(0, 1000, en), '');
  assert.equal(core.describeReset(undefined, 1000, en), '');
  assert.equal(core.describeReset(1000 + 120, 1000, core.strings('zh-TW')), '2m 後重置');
  const window = { name: '5h', scope: null, used_percent: 10, resets_at: 1000 + 600 };
  assert.equal(core.describeWindow(window, 1000, en).resets, core.describeReset(1600, 1000, en));
});

test("account countdowns tick on the usage marker's clock and no other", () => {
  const fs = require('node:fs');
  const path = require('node:path');
  const app = fs.readFileSync(path.join(__dirname, 'app.js'), 'utf8');
  const draw = app.slice(app.indexOf('function drawFresh()'), app.indexOf('function syncFreshTicker()'));
  assert.match(draw, /drawCountdowns\(now\)/);
  assert.match(draw, /document\.body\.dataset\.pane !== 'usage' \|\| document\.hidden/);
  // No new timer: the three the page had (the list's clock, the marker's
  // second, the open file's look) are all there are.
  assert.equal((app.match(/setInterval\(/g) || []).length, 3);
  assert.match(app, /resets\.dataset\.resetsAt = /);
});
