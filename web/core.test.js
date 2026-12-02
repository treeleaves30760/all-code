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
