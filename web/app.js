/* The remote-control page: DOM wiring only.
 *
 * No framework and no build step, for the same reason xterm.js is vendored:
 * this file is served out of the alc binary, and a toolchain between the
 * source and what ships is a toolchain someone has to keep working. What the
 * page *decides* lives in core.js, which has no DOM and is unit-tested.
 *
 * The rule this file follows: anything that is a state is drawn as a state -
 * the connection light, the row's dot, the read-only pill - and the toast is
 * kept for things that merely happen. A toast fades, so anything said only
 * by toast is information the user cannot get back.
 */

(() => {
  'use strict';

  const core = window.AlcCore;
  const LOCALE = core.pickLocale(navigator.languages || [navigator.language]);
  const T = core.strings(LOCALE);
  document.documentElement.lang = LOCALE;

  /* ---------------------------------------------------------------- dom */

  const el = {};
  for (const id of [
    'back', 'railToggle', 'subtitle', 'grade', 'link', 'linkLabel',
    'list', 'sessions', 'empty', 'emptyTitle', 'emptyHow', 'emptyCommand',
    'view', 'terminal', 'keys',
    'perm', 'permLabel', 'permChip', 'permPick', 'permCycle', 'permCycleText', 'permOrder', 'permNote', 'permFlags', 'permCommand',
    'composer', 'compose', 'send', 'toast',
    'usage', 'accountsTitle', 'nav', 'paletteToggle', 'toastText', 'toastAction',
    'settings', 'page', 'sizeNote', 'sizeNoteText', 'sizeNoteCommand', 'sizeNoteHide', 'accounts', 'usageNote',
    'usageEmpty', 'usageEmptyTitle', 'usageEmptyHow', 'usageEmptyCommand',
    'usageFresh', 'usageFreshText', 'usageFreshSay',
    'ledgerTitle', 'ledger', 'ledgerProvider', 'ledgerAgent', 'ledgerLaunches',
    'ledgerTurns', 'ledgerInput', 'ledgerCached', 'ledgerCacheShare', 'ledgerOutput', 'ledgerNote',
    'sessionsTitle', 'sessionsCount', 'filterBox', 'filter', 'noMatch',
    'filesToggle', 'files', 'filesUp', 'crumbs', 'filesHide', 'tree', 'treeNote',
    'viewer', 'viewerHead', 'viewerName', 'viewerSize', 'viewerReload', 'viewerClose',
    'viewerNote', 'code', 'gutter', 'source', 'viewerEmpty', 'viewerEmptyText',
    'stage', 'center', 'dockLeft', 'dockRight', 'viewTop', 'viewBottom', 'listTop', 'listBottom',
    'barSlot', 'winTray', 'windows', 'studio', 'backdrop', 'backdropArt', 'backdropDim',
    'fitToggle', 'sizeNoteFit', 'quick', 'dictate',
  ]) {
    el[id] = document.getElementById(id);
  }

  el.back.setAttribute('aria-label', T.back);
  // The panes are landmarks, and the rail's fold points at #list by name, so
  // a screen reader announces them in the page's language along with the
  // button that controls one of them.
  el.list.setAttribute('aria-label', T.sessionsRegion);
  el.usage.setAttribute('aria-label', T.usage);
  el.view.setAttribute('aria-label', T.terminalRegion);
  el.send.textContent = T.send;
  el.compose.placeholder = T.composerHint;
  el.emptyTitle.textContent = T.empty;
  el.emptyHow.textContent = T.emptyHow;
  commandText(el.emptyCommand, T.emptyCommand);
  el.accountsTitle.textContent = T.accounts;
  el.ledgerTitle.textContent = T.byAgent;
  el.usageEmptyTitle.textContent = T.usageEmpty;
  el.usageEmptyHow.textContent = T.usageEmptyHow;
  commandText(el.usageEmptyCommand, T.usageEmptyCommand);
  el.usageNote.textContent = '';
  el.ledgerProvider.textContent = T.provider;
  el.ledgerAgent.textContent = T.agent;
  el.ledgerLaunches.textContent = T.launches;
  el.ledgerTurns.textContent = T.turns;
  el.ledgerInput.textContent = T.input;
  el.ledgerCached.textContent = T.cached;
  el.ledgerCacheShare.textContent = T.cacheShare;
  el.ledgerOutput.textContent = T.output;
  el.sessionsTitle.textContent = T.sessionsRegion;
  el.filter.placeholder = T.filesFilter;
  el.filter.setAttribute('aria-label', T.filesFilter);
  el.noMatch.textContent = T.noMatch;
  el.files.setAttribute('aria-label', T.files);
  el.filesUp.setAttribute('aria-label', T.filesUp);
  el.filesUp.title = T.filesUp;
  el.filesHide.setAttribute('aria-label', T.hideFiles);
  el.filesHide.title = T.hideFiles;
  el.viewerReload.setAttribute('aria-label', T.filesReload);
  el.viewerReload.title = T.filesReload;
  el.viewerClose.setAttribute('aria-label', T.filesClose);
  el.viewerClose.title = T.filesClose;
  el.viewerEmptyText.textContent = T.filesPick;

  let toastTimer = 0;
  /* `action` is `{label, run}`: a toast that offers one thing to do, such as
   * reloading after a mod changed. It stays up longer, since it asks. */
  function toast(message, level, action) {
    el.toastText.textContent = message;
    el.toast.className = level || '';
    el.toast.hidden = false;
    el.toastAction.hidden = !action;
    el.toastAction.onclick = null;
    if (action) {
      el.toastAction.textContent = action.label;
      el.toastAction.onclick = () => {
        el.toast.hidden = true;
        action.run();
      };
    }
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => {
      el.toast.hidden = true;
    }, action ? 12000 : level === 'error' ? 8000 : 3200);
  }

  /* ------------------------------------------------------------- events */

  /* What shell.js and mods listen to. Kept to a name and one argument: the
   * page announces what happened, and anything that wants more asks. */
  const listeners = new Map();
  function on(name, fn) {
    if (!listeners.has(name)) listeners.set(name, new Set());
    listeners.get(name).add(fn);
    return () => listeners.get(name).delete(fn);
  }
  function emit(name, value) {
    for (const fn of [...(listeners.get(name) || [])]) {
      try {
        fn(value);
      } catch (error) {
        // A listener is usually a mod; its failure is its own, not the page's.
        console.error(error);
      }
    }
  }

  /* -------------------------------------------------------------- state */

  /* Web storage, or null when there is none to be had.
   *
   * With site data blocked, reading `window.sessionStorage` or
   * `window.localStorage` is itself what throws - before any getItem a
   * callee could have wrapped - and a throw here, at boot, took the whole
   * page down with it. core's storage helpers already read null as empty. */
  function storageArea(name) {
    try {
      return window[name];
    } catch {
      return null;
    }
  }

  const token = core.signal(
    core.loadToken(window.location, window.history, storageArea('sessionStorage')),
  );
  const rows = core.signal([]);
  /* idle | connecting | live | reconnecting | ended */
  const connection = core.signal('idle');
  const attached = core.signal(null);
  /* A viewer link cannot type. The server answers input, paste and resize
   * from one with "this link can watch but not type", so a page that sends
   * them anyway warns the user about itself on every window resize. */
  const operator = core.signal(true);
  /* Whether a hello has said what this link may do yet. Until then the mode
   * control is not drawn from a card: an operator's control on a viewer link
   * would offer buttons the server refuses. */
  let gradeKnown = false;
  /* Nothing has been fetched yet, so an empty list is "not loaded" rather
   * than "no sessions" - the empty state used to claim the latter for the
   * whole first round trip, and again after every failed poll. */
  let loaded = false;

  const usage = core.signal(null);
  let lastUsageError = '';
  /* How current the usage pane's figures are (`core.createUsageFreshness`):
   * the account report here, the history from dashboard.js. */
  const usageFresh = core.createUsageFreshness();
  /* Asked on the usage clock along with the report: the history. */
  const usageFollowers = [];

  const store = core.createSessionStore();

  /* ---------------------------------------------------------------- api */

  /* The last JSON answer to each GET, kept with its ETag. The hub tags every
   * JSON answer and says 304 when the tag still matches, so a poll that finds
   * nothing new moves no body; the page then reads the copy it holds, parsed
   * afresh exactly as if it had just arrived. */
  const answers = new Map();

  async function api(path, options) {
    const key = token.value;
    const headers = key ? { Authorization: `Bearer ${key}` } : {};
    const init = { headers, cache: 'no-store' };
    if (options && options.body !== undefined) {
      init.method = 'POST';
      headers['Content-Type'] = 'application/json';
      init.body = JSON.stringify(options.body);
    }
    const conditional = !init.method && !(options && options.text);
    const kept = conditional ? answers.get(path) : undefined;
    if (kept) headers['If-None-Match'] = kept.etag;
    const response = await fetch(path, init);
    /* `meta`: the answer with when it arrived and what the hub said about
     * its age (the usage routes' `x-alc-age`, `x-alc-refreshing`) - from a
     * 304 as from a 200, since both describe the answer the page holds. */
    if (options && options.meta) {
      const at = Date.now();
      const value = await readAnswer(response, path, conditional, kept, options);
      return {
        value,
        at,
        age: response.headers.get('x-alc-age'),
        refreshing: response.headers.get('x-alc-refreshing'),
      };
    }
    return readAnswer(response, path, conditional, kept, options);
  }

  /* The body of an answer to `api`: the kept copy for a 304, the refusals
   * turned into errors, a tagged answer kept for the next request. */
  async function readAnswer(response, path, conditional, kept, options) {
    if (response.status === 304 && kept) return JSON.parse(kept.text);
    if (options && options.text) {
      if (!response.ok) throw new Error(`http ${response.status}`);
      return response.text();
    }
    if (response.status === 403 && options && (options.body !== undefined || options.soft)) {
      // A viewer saving, or a mod asking for a route this link may not use,
      // is refused; that is not a dead token.
      throw new Error('forbidden');
    }
    if (response.status === 401 || response.status === 403) {
      // A token the server has stopped accepting is worse than none: it
      // would keep failing every poll for the life of the tab.
      core.forgetToken(storageArea('sessionStorage'));
      token.value = null;
      renderRows([]);
      throw new Error('denied');
    }
    if (!response.ok) throw new Error(`http ${response.status}`);
    const etag = conditional && response.headers.get('etag');
    if (!etag) return response.json();
    const text = await response.text();
    answers.set(path, { etag, text });
    return JSON.parse(text);
  }

  /* ------------------------------------------------------- session list */

  let listTimer = 0;
  /* The last payload the server sent, kept whole.
   *
   * Deliberately not the rendered rows: those have already had expired cards
   * filtered out, and feeding them back would tell the store the session had
   * gone away, which resets its exit clock. The next poll would then show it
   * again for another full grace period. */
  let lastCards = [];

  let expiryTimer = 0;
  let lastListError = '';

  /* Cards the hub pushed, numbered as they came, kept only while a list poll
   * asked before them is still in flight (`refresh`); and where each poll in
   * flight was in that count when it was asked. */
  let pushCount = 0;
  const pushedCards = [];
  const pollsSince = [];

  async function refresh() {
    if (!token.value) {
      rows.value = [];
      return;
    }
    let cards;
    const since = pushCount;
    const framesBefore = listFrames;
    pollsSince.push(since);
    try {
      cards = await api('/api/sessions');
      loaded = true;
      lastListError = '';
    } catch (error) {
      // One toast per distinct failure: a 5-second poll against a hub that
      // is down must not stack a notification every 5 seconds.
      const message = error.message === 'denied' ? T.denied : T.loadFailed;
      if (message !== lastListError) {
        lastListError = message;
        toast(message, 'error');
      }
      return;
    } finally {
      pollsSince.splice(pollsSince.indexOf(since), 1);
    }
    // The list socket said something while this poll was out: what it said
    // may be newer than this answer, and anything after this answer would
    // have been said too. Taking the poll could only put an older list back.
    if (listFrames !== framesBefore) return;
    // A card pushed while this poll was in flight is newer than the poll
    // may be - the hub could have answered it, or said 304 to the copy the
    // page keeps, just before the change. The push stands.
    cards = core.overlayPushedCards(
      cards,
      pushedCards.filter((entry) => entry.at > since).map((entry) => entry.card),
    );
    // A push every poll still in flight was asked after has been read by the
    // hub into the answer it gives, so it need not be kept for them.
    const oldest = pollsSince.length ? Math.min(...pollsSince) : pushCount;
    while (pushedCards.length && pushedCards[0].at <= oldest) pushedCards.shift();
    takeList(cards);
  }

  /* A list the hub gave, by poll or by push, on screen and to mods. */
  function takeList(cards) {
    lastCards = cards;
    rows.value = store.reconcile(cards, Date.now());
    scheduleExpiry();
    followSessionSize(cards);
    followSessionDetails(cards.find((row) => attached.value && row.id === attached.value.id));
    emit('sessions', cards);
  }

  /* ------------------------------------------------- session list socket */

  /* The list, pushed. The hub sends the whole list on this socket when it
   * opens and again whenever a session is created, renamed, switched model
   * or mode, resized, gains or loses a viewer, or ends (`listing.rs`), so a
   * change is on every open page within milliseconds instead of within the
   * next five-second poll. It is held on every pane, apart from a session's
   * own socket, which comes and goes with the session on screen.
   *
   * A page whose socket is not up polls as it always has (`core.listTick`),
   * and a reconnect converges by itself: the first frame on a new socket is
   * the whole list. */
  let listSocket = null;
  let listLive = false;
  let listAttempt = 0;
  let listGreeted = false;
  let listRetry = 0;
  let listHeardAt = 0;
  let listAskedAt = 0;
  /* List frames taken so far: a poll that saw one arrive while it was out
   * is dropped (`refresh`). */
  let listFrames = 0;
  /* `card` frames newer than the last list frame, per list connection
   * (`core.createListOrder`). */
  const listOrder = core.createListOrder();
  /* The page folder's revision as this socket last pushed it (`web`
   * frames), null while no socket has: shell.js follows the folder from it
   * (`core.createWebFollow`), and polls while it is null. Kept here as well
   * as handed on, because a frame can arrive before shell.js has loaded. */
  let webPushed = null;
  let webFollower = null;

  function connectList() {
    if (listSocket || !token.value || !window.WebSocket) return;
    const url = new URL('/ws', location.href);
    url.protocol = location.protocol === 'https:' ? 'wss:' : 'ws:';
    url.searchParams.set('list', '1');
    let ws;
    try {
      ws = new WebSocket(url);
    } catch {
      return;
    }
    listSocket = ws;
    // A new connection, perhaps to a restarted hub whose generations start
    // again at 0: nothing of the last one's ordering carries over.
    listOrder.connected();
    ws.addEventListener('open', () => {
      if (listSocket !== ws) return ws.close();
      ws.send(JSON.stringify({ t: 'auth', token: token.value || '' }));
    });
    ws.addEventListener('message', (event) => {
      if (listSocket !== ws || typeof event.data !== 'string') return;
      listHeardAt = Date.now();
      let frame;
      try {
        frame = JSON.parse(event.data);
      } catch {
        return;
      }
      if (frame.t === 'ping') {
        ws.send(JSON.stringify({ t: 'pong' }));
        return;
      }
      if (frame.t === 'web') {
        webPushed = typeof frame.rev === 'string' ? frame.rev : '';
        if (webFollower) webFollower.frame(webPushed);
        return;
      }
      if (frame.t !== 'sessions') return;
      listLive = true;
      listGreeted = true;
      listAttempt = 0;
      listFrames += 1;
      loaded = true;
      lastListError = '';
      takeList(listOrder.list(frame));
    });
    ws.addEventListener('close', () => {
      if (listSocket === ws) listLost();
    });
  }

  /* The socket is gone, or given up on: whatever changed meanwhile is
   * fetched now rather than at the next tick, and a new one is tried. */
  function listLost() {
    listSocket = null;
    listLive = false;
    listOrder.lost();
    if (webPushed !== null) {
      webPushed = null;
      if (webFollower) webFollower.lost();
    }
    refresh();
    listAttempt = Math.min(listAttempt + 1, 6);
    // A hub that has never answered on this route after a few tries is one
    // without it (or a link it refuses): the page polls, as before.
    if (!listGreeted && listAttempt > BLIND_RETRIES) return;
    clearTimeout(listRetry);
    listRetry = setTimeout(connectList, core.backoffDelay(listAttempt));
  }

  /* Given up on at once, not when its close completes: a socket to a peer
   * that has vanished can take minutes to finish closing. */
  function dropList() {
    const ws = listSocket;
    if (!ws) return;
    try {
      ws.close();
    } catch {
      // Already closing.
    }
    listLost();
  }

  /* The list now: asked of the socket when it is up, fetched when not. */
  function checkList() {
    if (listLive && listSocket && listSocket.readyState === WebSocket.OPEN) {
      listAskedAt = Date.now();
      listSocket.send(JSON.stringify({ t: 'list' }));
      return Promise.resolve();
    }
    return refresh();
  }

  function listTick() {
    const now = Date.now();
    const next = core.listTick(
      { live: listLive, heardAt: listHeardAt, askedAt: listAskedAt, hidden: document.hidden },
      now,
    );
    if (next.drop) dropList();
    if (next.poll) {
      refresh();
      return;
    }
    if (next.ask) checkList();
    if (next.ages) tickAges();
    // Mods get the list on every tick, as each poll gave it them - in a
    // hidden tab too, where the rows are not redrawn.
    else if (next.notify) emit('sessions', lastCards);
  }

  /* The rows' ages ("4m") and everything drawn per card, redrawn on the
   * list's clock as the poll used to, with no fetch behind it. */
  function tickAges() {
    rows.value = store.reconcile(lastCards, Date.now());
    emit('sessions', lastCards);
  }

  /* The open session's name, model, activity and permission mode, from a fresher copy
   * of its card: a `card` frame the hub pushed the moment one changed, or
   * the same session in a list poll. The poll is the backstop - a frame
   * missed across a reconnect, or a hub from before the frame existed -
   * so a missed change costs at most one poll. */
  function followSessionDetails(fresh) {
    const merged = core.mergeSessionCard(attached.value, fresh);
    if (merged.card === attached.value) return;
    attached.value = merged.card;
    if (merged.header) setSubtitle(merged.card);
    // Only once the hello has said what this link may do: the control drawn
    // for an operator is not the one a viewer gets.
    if (merged.permission && gradeKnown) renderPermissionKeepingNote(merged.card);
  }

  /* A card the hub pushed: its row, its palette entry and what mods read,
   * then the header if it is the open session. */
  function applyPushedCard(fresh, generation) {
    if (!fresh || typeof fresh !== 'object' || !fresh.id) return;
    // Kept for a list poll already in flight, which may have been answered
    // before this change (`refresh`). Nothing to keep it for otherwise.
    pushCount += 1;
    if (pollsSince.length) pushedCards.push({ at: pushCount, card: fresh });
    // And for a list frame built before it, which can still arrive after it
    // on the other socket (`core.createListOrder`).
    listOrder.card(fresh, generation);
    const patched = core.patchCards(lastCards, fresh);
    if (patched !== lastCards) {
      lastCards = patched;
      rows.value = store.reconcile(lastCards, Date.now());
      emit('sessions', lastCards);
    }
    followSessionDetails(fresh);
  }

  /* The accounts and the ledger, on the usage clock (`usageSchedule`).
   *
   * A minute, not the list's five seconds: behind this route the hub asks
   * providers what is left, and a poll per five seconds would be a vendor
   * call per five seconds. Only while the pane is on screen in a tab that is
   * seen.
   *
   * `catchup` (the pane opened, the tab seen again): the hub's kept report
   * is asked for at once beside the ordinary request (`peekUsage`), so the
   * pane shows the newest figures there are, marked as not current, while
   * the ordinary request waits for the rebuild that peek started. */
  async function refreshUsage(kind) {
    if (!token.value) {
      usage.value = null;
      usageFresh.reset();
      drawFresh();
      // The "this link has expired" state lives in the list pane, which is
      // hidden while usage is on screen, so go back to where it can be read.
      if (document.body.dataset.pane === 'usage') leaveUsage();
      return;
    }
    if (kind === 'catchup') peekUsage();
    usageFresh.asked('report');
    drawFresh();
    try {
      const answer = await api('/api/usage', { meta: true });
      const report = answer.value;
      const builtAt = core.usageBuiltAt(answer.age, report && report.generated_at, answer.at);
      if (usageFresh.answered('report', builtAt, true)) usage.value = core.normalizeUsage(report);
      lastUsageError = '';
      emit('usage', report);
    } catch (error) {
      usageFresh.failed('report');
      const message = error.message === 'denied' ? T.denied : T.usageFailed;
      if (message !== lastUsageError) {
        lastUsageError = message;
        toast(message, 'error');
      }
    }
    drawFresh();
  }

  /* The report the hub holds, however old, at once (`?stale=1`): drawn only
   * if newer than what is on screen, and current only if the hub says it is
   * its newest. Not given to mods: they are handed the ordinary answer, which
   * is never older than a minute, as before. */
  async function peekUsage() {
    usageFresh.asked('report');
    try {
      const answer = await api('/api/usage?stale=1', { meta: true });
      const report = answer.value;
      if (report && typeof report === 'object') {
        const builtAt = core.usageBuiltAt(answer.age, report.generated_at, answer.at);
        if (usageFresh.answered('report', builtAt, answer.refreshing === '0')) {
          usage.value = core.normalizeUsage(report);
        }
      } else {
        usageFresh.settled('report');
      }
    } catch {
      // The ordinary request beside this one says what is wrong.
      usageFresh.settled('report');
    }
    drawFresh();
  }

  /* The usage clock: hidden, nothing is asked; seen again or opened, asked at
   * once and the minute counted from then. */
  const usageSchedule = core.createUsageSchedule({
    setTimer: (fn, ms) => setTimeout(fn, ms),
    clearTimer: (id) => clearTimeout(id),
    hidden: () => document.hidden,
    run: (kind) => {
      refreshUsage(kind);
      for (const follow of usageFollowers) {
        try {
          follow(kind);
        } catch (error) {
          console.error(error);
        }
      }
    },
  });

  /* The marker under the usage heading: how old the figures are, and
   * whether they are current, in words (`core.describeFreshness`). The age
   * counts once a second while the pane is on screen and seen; the live
   * region beside it is told only when the state changes, so a screen reader
   * hears "not current, refreshing" and then "updated", not every second. */
  let freshTicker = 0;
  let freshSaid = '';
  function drawFresh() {
    const now = Date.now();
    const view = usageFresh.view(now);
    const text = core.describeFreshness(view, T, LOCALE);
    el.usageFresh.hidden = !text;
    el.usageFresh.dataset.state = view.state;
    el.usageFresh.dataset.refreshing = String(view.refreshing);
    if (el.usageFreshText.textContent !== text) el.usageFreshText.textContent = text;
    const said = `${view.state}/${view.refreshing}`;
    if (said !== freshSaid) {
      freshSaid = said;
      el.usageFreshSay.textContent = text;
    }
    drawCountdowns(now);
  }

  /* The account cards' "resets in" countdowns, on the marker's clock: every
   * second while the pane is on screen in a seen tab, and not otherwise,
   * since that clock runs only then (`syncFreshTicker`). Only the text that
   * changed is touched, so a minute-long countdown changes its node once a
   * minute. */
  function drawCountdowns(now) {
    if (document.body.dataset.pane !== 'usage' || document.hidden) return;
    const nowSeconds = Math.floor(now / 1000);
    for (const node of el.accounts.querySelectorAll('.meter-resets[data-resets-at]')) {
      const text = core.describeReset(node.dataset.resetsAt, nowSeconds, T);
      if (node.textContent !== text) node.textContent = text;
    }
  }
  function syncFreshTicker() {
    const want = document.body.dataset.pane === 'usage' && !document.hidden;
    if (want && !freshTicker) freshTicker = setInterval(drawFresh, 1000);
    if (!want && freshTicker) {
      clearInterval(freshTicker);
      freshTicker = 0;
    }
  }

  /* A session this page does not hold the size of changes size whenever
   * whoever does hold it - a terminal, another page - acts. The `size`
   * frame says so at once; this poll is the backstop for a frame missed
   * across a reconnect, and the grid is redrawn at the new shape. Five
   * seconds late is a redraw, not a wrong one: what is on screen in between
   * is the agent's real output, drawn at the ratio it had a moment ago.
   *
   * The condition is who is driving, not which mode the session is in. A
   * page that holds the size must not read it back off the card: it would
   * be fitting to a number it produced itself, and any disagreement - a
   * clamp the server applied - would return every five seconds as a fresh
   * resize. Every other page - a read-only link, or an operator a terminal
   * or another page took the size from - drives nothing and needs this,
   * because somebody else is moving the grid underneath it. */
  function followSessionSize(cards) {
    const card = attached.value;
    if (!card || browserOwnsSize(card)) return;
    const fresh = cards.find((row) => row.id === card.id);
    if (!fresh || (fresh.cols === card.cols && fresh.rows === card.rows)) return;
    // A fresh object rather than two fields written into the old one: every
    // other writer of this signal assigns a whole card, and a subscriber
    // that compared identities would never see an in-place edit.
    attached.value = { ...card, cols: fresh.cols, rows: fresh.rows };
    relayout();
  }

  /* An exited row leaves on its own schedule rather than on the poll's, so
   * it does not sit around for up to five extra seconds. */
  function scheduleExpiry() {
    clearTimeout(expiryTimer);
    const due = store.nextExpiry(Date.now());
    if (due === null) return;
    expiryTimer = setTimeout(() => {
      rows.value = store.reconcile(lastCards, Date.now());
      scheduleExpiry();
    }, Math.max(250, due + 50));
  }

  /* Keyed in place: the row a finger is on must not be replaced under it,
   * and a full replaceChildren() on every poll made the list flicker and
   * dropped focus. */
  const built = new Map();
  /* Functions a mod registered to add chips to a session row. */
  const chipDecorators = [];

  function renderRows(list) {
    const seen = new Set();
    let previous = null;
    const query = el.filter.value;
    const shown = list.filter((row) => core.matchesQuery(rowText(row.card), query));

    // The count and the filter are for a list long enough to need them.
    setText(el.sessionsCount, list.length ? String(list.length) : '');
    el.filterBox.hidden = list.length < 3 && !query;
    el.noMatch.hidden = !(list.length && !shown.length);

    for (const row of shown) {
      const id = row.card.id;
      seen.add(id);
      let node = built.get(id);
      if (!node) {
        node = buildRow();
        built.set(id, node);
      }
      updateRow(node, row);
      // Move into place only when it is not already there, so untouched
      // rows keep their DOM identity (and their focus).
      const expected = previous ? previous.li.nextSibling : el.sessions.firstChild;
      if (expected !== node.li) el.sessions.insertBefore(node.li, expected);
      previous = node;
    }

    for (const [id, node] of built) {
      if (seen.has(id)) continue;
      // A card widget's timers and listeners go with its card.
      if (node.slot._alcDown) node.slot._alcDown();
      node.li.remove();
      built.delete(id);
    }

    // A page with no token shows why, and what to run: it used to show
    // nothing at all, because the only mention of the refusal was a toast
    // that had already faded.
    const denied = !token.value;
    if (denied) {
      setText(el.emptyTitle, T.deniedTitle);
      setText(el.emptyHow, T.deniedHow);
      commandText(el.emptyCommand, T.deniedCommand);
    } else {
      setText(el.emptyTitle, T.empty);
      setText(el.emptyHow, T.emptyHow);
      commandText(el.emptyCommand, T.emptyCommand);
    }
    el.empty.hidden = !denied && (!loaded || list.length > 0);
  }

  /* What the filter searches: everything the row shows. */
  function rowText(card) {
    const activity = core.activityChip(card, T);
    return [card.name, card.cwd, ...core.describeSession(card), activity && activity.text].join(' ');
  }

  /* The agent's monogram, in a hue of its own so a list of five Claude Code
   * sessions and one Codex reads at a glance. Derived from the name rather
   * than kept in a table, so an agent alc adds later still gets one. */
  function agentHue(agent) {
    let hash = 0;
    for (const char of String(agent || '')) hash = (hash * 31 + char.charCodeAt(0)) >>> 0;
    return hash % 360;
  }

  function buildRow() {
    const li = document.createElement('li');
    const button = document.createElement('button');
    button.className = 'card';
    button.type = 'button';

    const avatar = document.createElement('span');
    avatar.className = 'avatar';
    avatar.setAttribute('aria-hidden', 'true');
    const dot = document.createElement('span');
    dot.className = 'dot';
    avatar.append(document.createElement('span'), dot);

    const main = document.createElement('span');
    main.className = 'card-main';

    const head = document.createElement('span');
    head.className = 'row';
    const name = document.createElement('span');
    name.className = 'name';
    const age = document.createElement('span');
    age.className = 'age';
    head.append(name, age);

    const meta = document.createElement('span');
    meta.className = 'meta';
    const cwd = document.createElement('span');
    cwd.className = 'cwd';
    const chips = document.createElement('span');
    chips.className = 'chips';

    // Widgets a layout put on every card. Inside the button, so what is
    // drawn here is something to read, not something to press.
    const slot = document.createElement('span');
    slot.className = 'card-slot';

    main.append(head, meta, cwd, chips, slot);
    button.append(avatar, main);
    li.append(button);
    return { li, button, avatar, dot, name, age, meta, chips, cwd, slot, id: null };
  }

  /* layout.js puts its renderer here. */
  const cardSlot = { render: null };

  function updateRow(node, row) {
    const card = row.card;
    node.id = card.id;
    node.button.classList.toggle('exited', row.exited);
    node.button.classList.toggle('fading', row.fading);
    node.dot.classList.toggle('exited', row.exited);

    const current = attached.value;
    node.button.setAttribute('aria-current', current && current.id === card.id ? 'true' : 'false');

    setText(node.name, card.name);
    setText(node.age, row.exited
      ? core.formatExit(card.exit, T)
      : core.formatAge(card.started_at, Date.now()));

    const described = core.describeSession(card);
    setText(node.avatar.firstChild, String(card.agent || '?').slice(0, 2));
    node.avatar.style.setProperty('--hue', agentHue(card.agent));
    // The agent is the monogram; the line says what it is running on.
    setText(node.meta, described.slice(1).filter((bit) => bit !== 'pairmux').join(' · ') || card.agent);
    const chips = [];
    if (card.mux) chips.push('pairmux');
    const activity = core.activityChip(card, T);
    if (activity) chips.push(activity);
    if (card.viewers > 0) chips.push(`${card.viewers} ${T.viewers}`);
    for (const decorate of chipDecorators) {
      try {
        const chip = core.normalizeChip(decorate(card));
        if (chip) chips.push(chip);
      } catch (error) {
        console.error(error);
      }
    }
    renderChips(node.chips, chips, card.unsandboxed);
    setText(node.cwd, core.elidePath(card.cwd));
    if (node.cwd.title !== card.cwd) node.cwd.title = card.cwd;
    if (cardSlot.render) {
      try {
        cardSlot.render(node.slot, card);
      } catch (error) {
        console.error(error);
      }
    }

    node.button.onclick = () => attach(card);
  }

  function renderChips(host, labels, unsandboxed) {
    const wanted = unsandboxed ? [...labels, T.unsandboxed] : labels;
    while (host.childElementCount > wanted.length) host.lastElementChild.remove();
    while (host.childElementCount < wanted.length) {
      host.append(document.createElement('span'));
    }
    wanted.forEach((label, index) => {
      const chip = host.children[index];
      const warn = unsandboxed && index === wanted.length - 1;
      // Activity and mod chips carry a tone alongside their text.
      const tone = typeof label === 'object' && label.tone ? ` ${label.tone}` : '';
      chip.className = warn ? 'chip warn' : `chip${tone}`;
      setText(chip, typeof label === 'object' ? label.text : label);
    });
  }

  /* textContent assignment forces a layout even when nothing changed, and
   * this runs for every row on every poll. */
  function setText(node, text) {
    const value = text == null ? '' : String(text);
    if (node.textContent !== value) node.textContent = value;
  }

  rows.subscribe(renderRows);
  el.filter.addEventListener('input', () => renderRows(rows.value));

  /* A command button holds an icon as well as its command now, so the text
   * goes into its own span rather than over the whole button. The command is
   * also the button's accessible name, which on its own announced as "alc
   * share claude, button" and left what the button does to be guessed. */
  function commandText(button, command) {
    const slot = button.querySelector('.command-text');
    setText(slot || button, command);
    button.setAttribute('aria-label', `${T.copy}: ${command}`);
  }

  /* Every empty state offers the command that fills it, and every one of
   * them copies. */
  function wireCopy(button) {
    button.addEventListener('click', async () => {
      const slot = button.querySelector('.command-text');
      try {
        await navigator.clipboard.writeText((slot || button).textContent);
        toast(T.copied);
      } catch {
        // No clipboard permission, or an http:// origin, which a LAN hub
        // normally is: the command is on screen to be read either way, so
        // there is nothing to recover from.
      }
    });
  }

  wireCopy(el.emptyCommand);
  wireCopy(el.usageEmptyCommand);
  wireCopy(el.permCommand);
  wireCopy(el.sizeNoteCommand);

  /* --------------------------------------------------------- permission */

  let CAPS = null;
  let pendingTicket = null;

  async function loadCaps() {
    try {
      CAPS = await api('/api/caps');
    } catch {
      CAPS = null;
    }
  }

  /* The open session's name, and the facts about it small beside it. */
  function setSubtitle(card) {
    if (!card) {
      el.subtitle.replaceChildren();
      el.subtitle.removeAttribute('title');
      return;
    }
    const facts = core.describeSession(card).join(' · ');
    const name = document.createElement('span');
    name.className = 'sub-name';
    name.textContent = card.name;
    const meta = document.createElement('span');
    meta.className = 'sub-facts';
    meta.textContent = facts;
    el.subtitle.replaceChildren(name, meta);
    el.subtitle.title = `${card.name} · ${facts}`;
  }

  function capsFor(agent) {
    return CAPS && CAPS.agents ? CAPS.agents.find((row) => row.agent === agent) : null;
  }

  /* One message at a time, and only what merely happened.
   *
   * The bar's three channels are separate on purpose: `flags()` draws what the
   * agent IS and stays for the session, `note()` explains, and `command()`
   * offers something to run. Before this they were one span, so a click's
   * outcome erased a standing warning about the agent - which is why the
   * resync had to save the note and put it back afterwards. */
  function note(text, level) {
    const body = text || '';
    setText(el.permNote, body);
    el.permNote.hidden = !body;
    el.permNote.className = `perm-note${level ? ` ${level}` : ''}`;
  }

  /* A command the user has to run somewhere else. It is a button rather than
   * a sentence because the ticket in it is unguessable and the device reading
   * it is not the device that must run it. */
  function command(text) {
    el.permCommand.hidden = !text;
    if (text) commandText(el.permCommand, text);
  }

  function flag(icon, label) {
    const chip = document.createElement('span');
    chip.className = 'perm-flag';
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    svg.setAttribute('class', 'glyph');
    svg.setAttribute('aria-hidden', 'true');
    const use = document.createElementNS('http://www.w3.org/2000/svg', 'use');
    use.setAttribute('href', `#${icon}`);
    svg.append(use);
    const word = document.createElement('span');
    word.textContent = label;
    // Icon beside word, never instead of it: this chip is the only carrier of
    // a safety fact, and the border it sits in is a colour.
    chip.append(svg, word);
    return chip;
  }

  /* The control is a pure function of the agent's capabilities, and core.js
   * owns that function. An agent that can only be cycled gets a relative
   * button and never a dropdown, because a dropdown would promise alc can
   * land on a chosen mode - and from Claude Code's `auto` the first press
   * goes somewhere else. An agent whose mode is fixed until it is relaunched
   * gets no live control at all: it used to offer the choice, let the POST
   * round-trip, and only then write a sentence saying it was never on offer.
   */
  function renderPermission(card) {
    const view = core.permissionView(capsFor(card.agent), card);
    el.perm.hidden = false;
    el.perm.classList.toggle('unsandboxed', view.ungated);
    el.permCycle.hidden = true;
    el.permChip.hidden = true;
    el.permOrder.hidden = true;
    el.permChip.setAttribute('aria-expanded', 'false');
    el.permPick.hidden = false;
    el.permPick.disabled = false;
    el.permPick.replaceChildren();
    command('');

    const shown = view.rung
      ? `${view.rung}${view.native ? ` · ${view.native}` : ''}${view.assumed ? ' ?' : ''}`
      : T.permUnknown;
    setText(el.permLabel, T.permission);
    setText(el.permChip, shown);

    /* An agent that gates nothing is the one fact here that is about safety
     * rather than about what a control can do, so it is a chip that stays put
     * rather than a sentence that the next outcome overwrites. It lives in
     * this bar and not only in the session row, because the row is off screen
     * for as long as the terminal is on it. */
    el.permFlags.replaceChildren();
    if (view.ungated) el.permFlags.append(flag('i-ungated', T.unsandboxed));
    /* Beside the mode in every form the bar takes - chip, cycle, dropdown,
     * read-only - because each of them would otherwise read as the mode now. */
    if (view.atLaunch) {
      const atLaunch = flag('i-help', T.permAtLaunchShort);
      atLaunch.title = T.permAtLaunch;
      el.permFlags.append(atLaunch);
    }

    // A viewer sees the mode and nothing to press: the same chip, still.
    if (!operator.value) {
      el.permPick.hidden = true;
      el.permChip.hidden = false;
      el.permChip.disabled = true;
      el.permChip.title = '';
      note('');
      return;
    }

    if (view.control === 'dead') {
      // No control at all: the mode as a chip, and why it cannot move.
      el.permPick.hidden = true;
      el.permChip.hidden = false;
      el.permChip.disabled = true;
      if (view.deadKind === 'relaunch-only') {
        const fixed = flag('i-lock', T.permFixedShort);
        fixed.title = T.permFixed;
        el.permFlags.append(fixed);
        note('');
      } else {
        // Server-authored and shown verbatim: the only account of why.
        note(view.reason ? `${T.permUnsupported} ${view.reason}` : '', 'danger');
      }
      return;
    }

    if (view.control === 'cycle') {
      // The mode as a chip and one button that moves it on. The order lives
      // behind the chip: a tap opens it, since a phone cannot hover.
      el.permPick.hidden = true;
      el.permChip.hidden = false;
      el.permChip.disabled = !view.order;
      el.permChip.title = view.order ? T.permOrderShow : '';
      setText(el.permOrder, view.order ? core.fill(T.permOrder, { o: view.order }) : '');
      el.permCycle.hidden = false;
      el.permCycle.title = T.permCycleTip;
      setText(el.permCycleText, T.permCycle);
      note('');
      return;
    }

    const placeholder = document.createElement('option');
    placeholder.textContent = '…';
    placeholder.value = '';
    el.permPick.append(placeholder);
    for (const option of view.options) {
      const node = document.createElement('option');
      node.value = option.value;
      node.textContent = option.label;
      if (option.selected) node.selected = true;
      el.permPick.append(node);
    }
    if (view.unverified) {
      const unverified = flag('i-help', T.permUnverifiedShort);
      unverified.title = T.permUnverified;
      el.permFlags.append(unverified);
    }
    note('');
  }

  el.permChip.addEventListener('click', () => {
    const open = el.permOrder.hidden;
    el.permOrder.hidden = !open;
    el.permChip.setAttribute('aria-expanded', String(open));
  });

  async function setPermission(rung, ticket) {
    const card = attached.value;
    if (!card) return;
    let response;
    try {
      response = await fetch(`/api/sessions/${encodeURIComponent(card.id)}/permission`, {
        method: 'POST',
        headers: {
          Authorization: `Bearer ${token.value || ''}`,
          'Content-Type': 'application/json',
        },
        body: JSON.stringify(ticket ? { rung, ticket } : { rung }),
      });
    } catch {
      note(T.loadFailed, 'danger');
      return;
    }
    let body = null;
    try {
      body = await response.json();
    } catch {
      // The server refuses a viewer in text/plain, so parsing it as JSON threw
      // and the user was shown the literal string `HTTP 403`. A status code is
      // not a sentence; say which of the two things went wrong instead.
      note(response.status === 403 ? T.permDenied : T.loadFailed, 'danger');
      return;
    }
    switch (body.outcome) {
      case 'done':
        note(`${T.permSent}: ${body.rung}`);
        resyncPermission();
        break;
      case 'sent':
        note(`${T.permSent}`, 'warn');
        resyncPermission();
        break;
      case 'picker-open':
        // A state, not an event: the picker stays open in the terminal until
        // a human finishes it, so this must not be a toast that fades out
        // from under them.
        note(T.permPicker, 'warn');
        if (term) term.focus();
        resyncPermission();
        break;
      case 'needs-relaunch':
        // Reachable only from a hub that reports capabilities this page did
        // not have when it drew the control; a relaunch-only agent is given a
        // dead one up front and never gets this far.
        note(`${T.permRelaunch} ${(body.cli || []).join(' ')}`, 'warn');
        break;
      case 'needs-confirmation':
        note(T.permConfirm, 'danger');
        command(`alc confirm ${body.ticket}`);
        pendingTicket = { ticket: body.ticket, rung: body.rung };
        break;
      case 'unsupported':
        note(`${T.permUnsupported} ${body.reason}`, 'danger');
        break;
      default:
        note('');
    }
  }

  /* The dropdown shows what the agent reports, never what was asked for.
   * Without this it displayed the chosen rung the instant it was picked,
   * including for the agents that ignore the request entirely. */
  async function resyncPermission() {
    const card = attached.value;
    if (!card) return;
    // The agent needs a moment to act on what it was sent before the probe
    // can see the result.
    await new Promise((resolve) => setTimeout(resolve, 600));
    const still = attached.value;
    if (!still || still.id !== card.id) return;
    let fresh;
    try {
      fresh = await api(`/api/sessions/${encodeURIComponent(card.id)}`);
    } catch {
      return;
    }
    if (!attached.value || attached.value.id !== fresh.id) return;
    /* The note is still one slot, and re-rendering would put the agent's
     * standing caveat back over the outcome of the change the user just made,
     * which is the more useful of the two. What no longer has to be rescued
     * is everything else: the ungated chip and the confirm command are drawn
     * from their own state and survive the re-render on their own. */
    attached.value = fresh;
    renderPermissionKeepingNote(fresh);
  }

  /* Redraws the mode control without losing what the bar was saying: the
   * outcome of a change the user just made, or the `alc confirm` command
   * they still have to run. */
  function renderPermissionKeepingNote(card) {
    const keptNote = el.permNote.textContent;
    const keptLevel = el.permNote.className;
    const keptCommand = el.permCommand.hidden
      ? ''
      : el.permCommand.querySelector('.command-text').textContent;
    renderPermission(card);
    if (keptNote) {
      el.permNote.textContent = keptNote;
      el.permNote.className = keptLevel;
      el.permNote.hidden = false;
    }
    if (keptCommand) command(keptCommand);
  }

  el.permPick.addEventListener('change', () => {
    const rung = el.permPick.value;
    if (!rung) return;
    // A ticket is spent on the change it was minted for, and only that one.
    const ticket = pendingTicket && pendingTicket.rung === rung ? pendingTicket.ticket : undefined;
    pendingTicket = null;
    setPermission(rung, ticket);
  });

  el.permCycle.addEventListener('click', () => {
    // Relative movement: the agent ignores the rung and just takes the
    // keystroke, so ask for the tightest one it has. Sending the current
    // rung instead made the server demand `alc confirm` for a press that
    // loosens nothing.
    const card = attached.value;
    setPermission(core.cycleRung(card ? capsFor(card.agent) : null));
  });

  /* ----------------------------------------------------------- terminal */

  let term = null;
  let fit = null;
  /* The base font size, kept because the framed mode moves the live one and
   * every step of that fit is measured against where it started. */
  let baseFontSize = 13;
  let socket = null;
  let attempt = 0;
  let retryTimer = 0;
  /* Whether this attachment has ever completed a handshake. The server
   * accepts the WebSocket upgrade before it checks the token or the session
   * id, so a bad token and a dead session both look exactly like a dropped
   * connection - and retrying one forever is a loop that never succeeds. */
  let everGreeted = false;
  const BLIND_RETRIES = 3;
  /* Bumped on every attach and detach. A socket or timer from an older
   * generation is ignored outright, which is what stops a reconnect for the
   * session you just left from reviving it over the one you are on. */
  let generation = 0;

  /* Between the session's socket and xterm (`core.createFlow`): what keeps
   * the screen true when output arrives faster than xterm parses it. It also
   * holds the sequence a reconnect resumes from. */
  const flow = core.createFlow({
    write: (bytes, done) => term.write(bytes, done),
    reset: () => term.reset(),
    resync: drawScreen,
    request: askForScreen,
    reconnect: reopenSession,
    schedule: (fn, ms) => {
      const timer = setTimeout(fn, ms);
      return () => clearTimeout(timer);
    },
    now: () => performance.now(),
  });
  flow.hidden(document.hidden);

  /* What puts the terminal back to a plain state before a stretch's screen
   * is drawn (`drawScreen`): the normal buffer, no mouse
   * or focus reporting, and DECSTR (modes, margins, pen, charsets). The
   * screen's own prelude then turns on what the agent has on now; a full
   * reset, which a connection's first screen gets, would also clear the
   * scrollback this exists to keep. */
  const PLAIN = '\x1b[?1049l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1004l\x1b[!p';

  /* Draws one screen of a stretch the page fell behind for (`flow` decides
   * which kind; this only draws). Called with nothing else queued in xterm
   * after it.
   * - 'first': what xterm had parsed stays. The lines on its screen go up
   *   into the scrollback, and the screen is drawn below them.
   * - 'replace': the screen is drawn over the previous one, in place: the
   *   scrollback is not touched.
   * - 'last': the same, with one dim line just above it, already in the
   *   scrollback, giving how much output the whole stretch skipped. */
  function drawScreen(bytes, kind, skipped, done) {
    const rows = term.rows;
    if (kind !== 'first') {
      let out = `${PLAIN}\x1b[2J\x1b[H`;
      if (kind === 'last') {
        const note = fitColumns(T.outputSkipped.replace('{size}', core.formatBytes(skipped)), term.cols - 1);
        // On the cleared screen's top row, then scrolled up into the history
        // by one line feed at the bottom.
        out += `\x1b[2m${note}\x1b[0m\x1b[${rows};1H\n\x1b[H`;
      }
      term.write(out);
      term.write(bytes, done);
      return;
    }
    term.write(PLAIN, () => {
      const buffer = term.buffer.active;
      let last = -1;
      for (let row = rows - 1; row >= 0; row--) {
        const line = buffer.getLine(buffer.baseY + row);
        if (line && line.translateToString(true).length) {
          last = row;
          break;
        }
      }
      // Every line down to the last one written scrolls off the top into the
      // history, which leaves a blank screen with the cursor home.
      term.write(`\x1b[${rows};1H${'\n'.repeat(last + 1)}\x1b[H`);
      term.write(bytes, done);
    });
  }

  /* `text` cut to `columns` cells, counting wide (CJK) characters as two. */
  function fitColumns(text, columns) {
    let width = 0;
    let out = '';
    for (const ch of text) {
      const w = ch.codePointAt(0) >= 0x2e80 ? 2 : 1;
      if (width + w > columns) break;
      width += w;
      out += ch;
    }
    return out;
  }

  function askForScreen() {
    if (send({ t: 'screen' })) return;
    // The socket is down: its reconnect names no sequence, so it brings a
    // screen anyway - unless the session ended, when nothing reconnects.
    if (connection.value === 'ended') reopenSession();
  }

  /* The screen asked for never came (a hub from before `screen`), or the
   * session ended while this page was behind: a fresh connection, which
   * names no sequence and so is sent the screen. */
  function reopenSession() {
    const card = attached.value;
    if (!card) return;
    generation += 1;
    const mine = generation;
    clearTimeout(retryTimer);
    if (socket) {
      try {
        socket.close();
      } catch {
        // Already closing.
      }
    }
    socket = null;
    connect(card, mine);
  }

  /* The terminal stays dark in both page themes: it is the agent's own
   * screen, and agents draw for a dark background.
   *
   * Neutral on purpose. The ramp this replaced was tinted to match a warm
   * page - a cream foreground, an amber cursor, a pinkish red - and an agent
   * that draws mostly in the default colour and the basic eight came out
   * looking as though it had been printed on yellowed paper. Every hue here
   * holds 4.5:1 against the background, and the default foreground is a
   * plain light grey, so what the agent asked for is what is shown. */
  const DARK = {
    background: '#0c0d10',
    foreground: '#e4e5e9',
    cursor: '#e4e5e9',
    cursorAccent: '#0c0d10',
    selectionBackground: 'rgba(129,140,248,0.35)',
    selectionInactiveBackground: 'rgba(129,140,248,0.22)',
    black: '#3b3f48',
    red: '#f87171',
    green: '#4ade80',
    yellow: '#facc15',
    blue: '#60a5fa',
    magenta: '#c084fc',
    cyan: '#22d3ee',
    white: '#d4d6dc',
    brightBlack: '#7c818d',
    brightRed: '#fca5a5',
    brightGreen: '#86efac',
    brightYellow: '#fde047',
    brightBlue: '#93c5fd',
    brightMagenta: '#d8b4fe',
    brightCyan: '#67e8f9',
    brightWhite: '#ffffff',
  };

  const MONO = 'ui-monospace, "SF Mono", SFMono-Regular, Menlo, Consolas, "Noto Sans Mono CJK TC", monospace';

  /* What settings.json says about the terminal, and the theme's colours.
   * shell.js sets both; null means the page's own defaults. */
  let terminalSettings = null;
  let terminalColours = {};
  /* How opaque the terminal is over a background, 0.3-1. Below 1 the
   * terminal's own background is drawn translucent so a layout's
   * background shows through it. */
  let terminalOpacity = 1;

  function withOpacity(theme, opacity) {
    if (opacity >= 1) return theme;
    const rgba = core.hexToRgba(theme.background, opacity);
    return rgba ? { ...theme, background: rgba } : theme;
  }

  function terminalOptions() {
    const t = terminalSettings || {};
    const autoSize = window.matchMedia('(min-width: 900px)').matches ? 13 : 12;
    return {
      fontSize: t.fontSize || autoSize,
      fontFamily: t.fontFamily ? `${t.fontFamily}, ${MONO}` : MONO,
      lineHeight: t.lineHeight || 1,
      cursorStyle: t.cursorStyle || 'block',
      cursorBlink: t.cursorBlink !== false,
      scrollback: t.scrollback || 5000,
      theme: withOpacity({ ...DARK, ...terminalColours }, terminalOpacity),
    };
  }

  /* Applied to a terminal that is already open, then refitted: a font change
   * changes how many cells fit. */
  function setTerminalLook(settings, colours, opacity) {
    terminalSettings = settings;
    terminalColours = colours || {};
    terminalOpacity = Number.isFinite(opacity) ? Math.min(1, Math.max(0.3, opacity)) : 1;
    const wanted = wantsFit(attached.value);
    fitPlainDefault = !!(settings && settings.fitPlain);
    // The default turned off under a session this page was holding: give
    // the size back rather than keep the terminal drawing for this page.
    if (wanted && !wantsFit(attached.value)) {
      send({ t: 'release' });
      renderFitToggle();
    }
    if (!term) return;
    const options = terminalOptions();
    baseFontSize = options.fontSize;
    for (const [key, value] of Object.entries(options)) term.options[key] = value;
    scheduleRelayout();
  }

  /* The font sizes a framed fit has measured to fit and to overflow in its
   * frame (core.fitStep, frameGrid). */
  let fitSeen = {};

  /* xterm measures a cell when its font option changes, not when the font
   * behind an unchanged name finishes loading; nudging the option makes it
   * measure again with the real glyphs. */
  function remeasureTerminal() {
    if (!term) return;
    const family = term.options.fontFamily;
    fitSeen = {};
    term.options.fontFamily = 'monospace';
    term.options.fontFamily = family;
    scheduleRelayout();
  }

  function ensureTerminal() {
    if (term) return;
    const options = terminalOptions();
    baseFontSize = options.fontSize;
    term = new window.Terminal({
      allowProposedApi: true,
      // Lets the theme's background carry an alpha, for a background drawn
      // behind the page. Costs nothing visible when it is opaque.
      allowTransparency: true,
      convertEol: false,
      drawBoldTextInBrightColors: false,
      ...options,
    });
    fit = new window.FitAddon.FitAddon();
    term.loadAddon(fit);
    term.attachCustomKeyEventHandler((event) => {
      if (event.type !== 'keydown' || !ctrlHeld) return true;
      if (event.key.length !== 1) return true;
      const code = event.key.toUpperCase().charCodeAt(0);
      if (code < 64 || code > 95) return true;
      send({ t: 'input', data: String.fromCharCode(code - 64) });
      releaseCtrl();
      // False stops xterm handling it, so the plain character is not sent
      // alongside the control code we just sent.
      return false;
    });
    term.open(el.terminal);
    term.onData((data) => send({ t: 'input', data }));
    // No term.onBinary: the only client->server channel is a JSON text
    // frame, and xterm's binary payload is a byte-per-char string. Encoding
    // that as JSON turns every byte above 0x7F into two, so the pty would
    // receive something other than what was sent. Dropping it loses mouse
    // reporting, which this page does not enable, rather than corrupting
    // input that it does.
  }

  /* Whether this page is the side that decides how large the session is.
   *
   * When it holds the size: "Fit to this page", which a `--mux` page does
   * as it opens and a plain one when asked (`core.wantsFit`). Otherwise the
   * size is a terminal's, or another page's, and this page draws the real
   * grid framed rather than sending sizes that would take it back on every
   * resize. A read-only link never decides anything either way - the server
   * drops its resize frames, so acting as though it had one would only
   * render the screen at a shape the agent is not using. */
  function browserOwnsSize(card) {
    if (!card || !operator.value) return false;
    return wantsFit(card);
  }

  /* "Fit to this page": the page asks the hub for the session's size, and
   * holds it until a terminal on the session is resized or attached (which
   * takes it straight back), another page takes it, or the page lets go.
   * A plain page disconnecting also hands it back; a `--mux` one leaves
   * the size as it was. Remembered per session for this visit; for a
   * plain session the settings switch is the default, and a `--mux`
   * session is fitted unless this page gave the size back. */
  let fitPlainDefault = false;
  const fitChoice = new Map();
  /* Sessions whose size a terminal or another page took while this page
   * held it: not taken again until asked, or the two would fight on every
   * resize. */
  const fitYielded = new Set();
  /* This connection's id, from its hello, and whether the hub last said
   * this page holds the open session's size. */
  let myViewer = null;
  let holdingSize = false;

  function wantsFit(card) {
    if (!card) return false;
    return core.wantsFit(card, {
      choice: fitChoice.get(card.id),
      yielded: fitYielded.has(card.id),
      plainDefault: fitPlainDefault,
    });
  }

  function setFit(card, on) {
    if (!card) return;
    fitChoice.set(card.id, !!on);
    fitYielded.delete(card.id);
    // The toast that said the size was taken offers this same action; once
    // it has been done from the header or the size note, a toast still
    // offering it for twelve seconds is describing a state that is over.
    if (!el.toast.hidden && !el.toastAction.hidden && el.toastAction.textContent === T.fitTake) el.toast.hidden = true;
    if (!on) send({ t: 'release' });
    renderFitToggle();
    relayout();
  }

  function renderFitToggle() {
    const card = attached.value;
    const show = document.body.dataset.pane === 'view' && !!card && !card.exit && operator.value;
    el.fitToggle.hidden = !show;
    if (!show) return;
    const on = wantsFit(card);
    const label = on ? T.fitRelease : T.fitTake;
    el.fitToggle.setAttribute('aria-pressed', String(on));
    el.fitToggle.setAttribute('aria-label', label);
    el.fitToggle.title = label;
    el.fitToggle.classList.toggle('on', on);
  }

  el.fitToggle.addEventListener('mousedown', (event) => event.preventDefault());
  el.fitToggle.addEventListener('click', () => {
    const card = attached.value;
    if (card) setFit(card, !wantsFit(card));
  });
  el.sizeNoteFit.textContent = T.fitTake;
  el.sizeNoteFit.addEventListener('click', () => {
    const card = attached.value;
    if (card) setFit(card, true);
  });

  function relayout() {
    if (!term) return;
    // Measuring a pane that is display:none measures nothing, and the fit
    // addon clamps to its own minimum rather than bailing - which would then
    // resize the real agent's pty down to a couple of columns.
    if (document.body.dataset.pane !== 'view') return;

    const card = attached.value;
    const drives = browserOwnsSize(card);
    // Set before anything is measured: the two modes give #terminal
    // different padding and a different background, so which box is being
    // measured depends on this attribute.
    document.body.dataset.sizing = drives ? 'browser' : 'session';
    if (drives) driveSize();
    else frameGrid(card, 0);
  }

  /* The page's window is the size, so the agent is told what fits in it. */
  function driveSize() {
    if (!fit) return;
    if (!el.sizeNote.hidden) el.sizeNote.hidden = true;
    // The framed mode leaves a font size and a transform behind, and there
    // is one terminal for every session on the page: attaching to a plain
    // session and then to a `--mux` one would otherwise fit this window
    // while still drawing it shrunk.
    term.element.style.transform = '';
    if (term.options.fontSize !== baseFontSize) {
      term.options.fontSize = baseFontSize;
      // The fit divides this box by a cell, and the cell is what the new
      // font size measures to only once the renderer has re-measured it.
      // Fitting now would divide by the old cell and tell the agent a width
      // it does not have, which is the bug this whole mode exists to avoid.
      requestAnimationFrame(() => {
        if (document.body.dataset.sizing === 'browser') driveSize();
      });
      return;
    }
    try {
      fit.fit();
    } catch {
      // The pane is not laid out yet (display:none, or a zero-height
      // parent). The next resize or attach will fit it.
      return;
    }
    // Always a take: this page drives only while it means to hold the size
    // (`browserOwnsSize`), and a frame without one is ignored by the hub
    // unless this page already holds it.
    send({ t: 'resize', cols: term.cols, rows: term.rows, take: true });
  }

  /* The session's own grid, drawn as large as the frame allows.
   *
   * `core.fitGrid` decides; this measures for it and applies the answer. The
   * loop is because a cell's pixel size is not perfectly linear in the font
   * size - a renderer rounds to device pixels - so each pass is given the
   * cell the previous font size actually produced. Passes are separated by a
   * frame, because that is when the renderer has re-measured and re-laid out
   * the grid, rather than assuming it did so on assignment. */
  const FIT_PASSES = 6;
  /* What the vendored fit addon reserves for the overview ruler when there is
   * scrollback, which is where this number comes from. */
  const SCROLLBAR_RESERVE = 14;

  function frameGrid(card, pass) {
    // xterm clamps `resize` to its own 2x1 minimum, so a card with no size
    // yet would land there and stay.
    if (card && card.cols && card.rows) term.resize(card.cols, card.rows);
    const cell = cellPixels();
    if (!cell) return;
    // The same reservation the fit addon makes for the other mode, and for
    // the same reason: this xterm draws its own overlay scrollbar inside
    // `.xterm`, over the grid's last column. Measuring it is not an option -
    // an overlay scrollbar takes no layout width on any platform, so
    // `offsetWidth - clientWidth` is zero everywhere and would reserve
    // nothing.
    const box = {
      width: el.terminal.clientWidth - SCROLLBAR_RESERVE,
      height: el.terminal.clientHeight,
    };

    // What earlier passes measured is kept for as long as the frame, the
    // grid, the font and the pixel ratio are the same (core.fitStep says why
    // a cell needs that), so a refit of an unchanged frame does not step
    // through an overflowing size again.
    const placed = core.fitStep(
      {
        fontSize: term.options.fontSize,
        cell,
        cols: term.cols,
        rows: term.rows,
        look: `${term.options.fontFamily}|${term.options.lineHeight}|${window.devicePixelRatio}`,
      },
      box,
      fitSeen
    );
    if (placed.fontSize !== term.options.fontSize && pass < FIT_PASSES) {
      // Another pass. The transform is left as it is rather than guessed at
      // for a grid that is about to change size - the settled pass below is
      // what puts it right.
      term.options.fontSize = placed.fontSize;
      requestAnimationFrame(() => {
        // The mode or the session can change inside a frame, and this pass
        // would then be measuring the wrong one.
        if (document.body.dataset.sizing !== 'session') return;
        // The same session, not the same object: the card is replaced by a
        // fresh copy whenever anything on it changes (the list push, a
        // viewer joining, a model reading). Comparing objects dropped the
        // pass, which left the new font size drawn under the old pass's
        // transform - a grid taller than its frame, the bottom row cut.
        const now = attached.value;
        if (!core.sameSession(now, card)) return;
        frameGrid(now, pass + 1);
      });
      return;
    }

    // Settled, or out of passes. Either way `scale` describes the grid that
    // is actually on screen, so applying it here is what guarantees the
    // agent's screen is never cropped - a fit that did not converge ends up
    // transformed instead, which costs xterm's hit-testing the same factor
    // and is the lesser of the two. In the ordinary case it is 1.
    term.element.style.transform = placed.scale < 1 ? `scale(${placed.scale})` : '';
    showSizeNote(card, core.framedTooSmall(placed.fontSize, baseFontSize, placed.scale));
  }

  /* Sessions whose size note was dismissed, for this visit. */
  const sizeNoteHidden = new Set();

  function showSizeNote(card, small) {
    const show = !!card && small && !sizeNoteHidden.has(card.id);
    if (show) {
      const note = core.sizeNote(card, operator.value);
      el.sizeNoteFit.hidden = !note.fit;
      el.sizeNoteCommand.hidden = !note.command;
      // Spelled out rather than `T[note.text]`, so every string read here
      // is one a search for it finds.
      const text = { sizeFramed: T.sizeFramed, sizeFramedFit: T.sizeFramedFit, sizeFramedPage: T.sizeFramedPage }[note.text];
      setText(el.sizeNoteText, core.fill(text, { c: card.cols, r: card.rows }));
      commandText(el.sizeNoteCommand, core.muxCommand(card));
    }
    if (el.sizeNote.hidden === !show) return;
    el.sizeNote.hidden = !show;
    // The note takes height from the terminal's box; fit again around it.
    scheduleRelayout();
  }

  el.sizeNoteHide.setAttribute('aria-label', T.sizeHide);
  el.sizeNoteHide.title = T.sizeHide;
  el.sizeNoteHide.addEventListener('click', () => {
    const card = attached.value;
    if (card) sizeNoteHidden.add(card.id);
    el.sizeNote.hidden = true;
    scheduleRelayout();
  });

  /* One character's box, in CSS pixels.
   *
   * The cell rather than the grid, because the renderer defers writing the
   * grid's pixel size onto `.xterm-screen` while the element is off-screen,
   * and the first layout after an attach runs a frame too early to see it.
   * The cell does not depend on cols or rows, so it survives that.
   *
   * `_renderService.dimensions` is not public API. It is the same path the
   * vendored fit addon takes for the other mode, so it is a dependency this
   * page already ships; the DOM measurement below is the fallback for the
   * build where it stops being true. */
  function cellPixels() {
    const dimensions =
      term._core && term._core._renderService && term._core._renderService.dimensions;
    const cell = dimensions && dimensions.css && dimensions.css.cell;
    if (cell && cell.width > 0 && cell.height > 0) return cell;
    const screen = el.terminal.querySelector('.xterm-screen');
    if (!screen || !screen.offsetWidth || !term.cols || !term.rows) return null;
    return { width: screen.offsetWidth / term.cols, height: screen.offsetHeight / term.rows };
  }

  const NEEDS_OPERATOR = new Set(['input', 'paste', 'resize']);

  /* Returns whether the frame actually went. A caller that is about to
   * throw away what the user typed needs to know it did not. */
  function send(frame) {
    if (NEEDS_OPERATOR.has(frame.t) && !operator.value) return false;
    if (!socket || socket.readyState !== WebSocket.OPEN) return false;
    socket.send(JSON.stringify(frame));
    return true;
  }

  function setConnection(state) {
    connection.value = state;
  }

  connection.subscribe((state) => {
    if (state === 'idle') {
      el.link.hidden = true;
      return;
    }
    el.link.hidden = false;
    el.link.dataset.state = state;
    setText(el.linkLabel, T[state] || state);
  });

  function connect(card, mine) {
    const url = new URL('/ws', location.href);
    url.protocol = location.protocol === 'https:' ? 'wss:' : 'ws:';
    url.searchParams.set('session', card.id);

    const ws = new WebSocket(url);
    ws.binaryType = 'arraybuffer';
    socket = ws;

    ws.addEventListener('open', () => {
      if (mine !== generation) return ws.close();
      // A size is stated only by a page that means to hold it. The server
      // resizes the session from this frame before it answers, so sending
      // this window's columns for a session a terminal holds is exactly how
      // a shared `alc claude` ended up at a phone's width - on every
      // reconnect, too. Omitted, both fields default to zero and the server
      // skips the resize.
      const frame = { t: 'auth', token: token.value || '', since: flow.seq };
      if (browserOwnsSize(card)) {
        frame.cols = term ? term.cols : 80;
        frame.rows = term ? term.rows : 24;
        frame.take = true;
      }
      send(frame);
    });

    ws.addEventListener('message', (event) => {
      if (mine !== generation) return;
      if (typeof event.data === 'string') return onControl(JSON.parse(event.data));
      onBinary(new Uint8Array(event.data));
    });

    ws.addEventListener('close', () => {
      if (mine !== generation) return;
      if (connection.value === 'ended') return;
      attempt = Math.min(attempt + 1, 6);
      if (!everGreeted && attempt > BLIND_RETRIES) {
        // Never greeted, and out of tries: this is a refusal, not a blip.
        setConnection('ended');
        toast(T.denied, 'error');
        return;
      }
      setConnection('reconnecting');
      clearTimeout(retryTimer);
      retryTimer = setTimeout(() => {
        if (mine !== generation) return;
        const still = attached.value;
        if (still) connect(still, mine);
      }, core.backoffDelay(attempt));
    });
  }

  function onBinary(bytes) {
    const frame = core.decodeFrame(bytes);
    if (!frame) return;
    flow.frame(frame);
    // Data flowing is the definition of connected, and it is the only
    // signal that survives a reconnect the socket itself did not notice.
    if (connection.value !== 'ended') setConnection('live');
    attempt = 0;
  }

  function onControl(frame) {
    switch (frame.t) {
      case 'hello': {
        attached.value = frame.session;
        everGreeted = true;
        flow.hello();
        myViewer = typeof frame.viewer === 'number' ? frame.viewer : null;
        holdingSize = false;
        // Deliberately not taking `frame.seq` as drawn: that claims bytes the
        // terminal has not written, so a drop before the catch-up frame
        // would resume past them and lose that output for good. Leaving it
        // null asks for a snapshot instead, which is always safe.
        setGrade(frame.grade);
        renderFilesSwitch();
        renderFitToggle();
        if (filesOpen.value && filesAvailable() && !el.tree.childElementCount) loadFolder(folder);
        setSubtitle(frame.session);
        renderPermission(frame.session);
        setConnection('live');
        attempt = 0;
        relayout();
        break;
      }
      case 'notice':
        toast(frame.message, frame.level);
        break;
      case 'exit': {
        // An exit is a state, not an event: the light stays red until the
        // user leaves, rather than fading with a toast they may not see.
        setConnection('ended');
        // The agent is gone: the controls that would talk to it go too,
        // rather than staying live and erroring on every keystroke.
        setTypingAllowed(false);
        toast(core.formatExit({ code: frame.code, signal: frame.signal }, T), 'warn');
        checkList();
        break;
      }
      case 'size': {
        // The grid moved. Applied now, ahead of the bytes drawn for it, which
        // the server queued behind this frame; waiting for the next poll to
        // notice wrote a redraw for the new width into a grid of the old
        // one. A page that drives the size already knows it.
        const card = attached.value;
        if (!card) break;
        const fitted = !!frame.fitted;
        const mine = myViewer !== null && frame.holder === myViewer;
        // This page held the session's size and now does not: a terminal
        // was resized or attached, or another page took it. Either way this
        // page stops asking, or the two would take turns for ever - and
        // draws the grid framed until the person takes it back.
        if (holdingSize && !mine && wantsFit(card)) {
          fitYielded.add(card.id);
          toast(fitted ? T.fitTakenPage : T.fitTaken, 'info', { label: T.fitTake, run: () => setFit(attached.value, true) });
        }
        holdingSize = mine;
        const next = { ...card, cols: frame.cols, rows: frame.rows, fitted };
        if (browserOwnsSize(card) && browserOwnsSize(next)) {
          attached.value = next;
          break;
        }
        if (card.cols === frame.cols && card.rows === frame.rows && card.fitted === fitted && !fitYielded.has(card.id)) break;
        attached.value = next;
        renderFitToggle();
        relayout();
        break;
      }
      case 'card':
        // The card changed while this page watched: the agent switched
        // model, the session was renamed, or its mode moved. Sent by hubs
        // after 3.2.0; an older page ignores it below.
        applyPushedCard(frame.session, frame.gen);
        break;
      case 'ping':
        send({ t: 'pong' });
        break;
      default:
        break;
    }
  }

  function setGrade(grade) {
    gradeKnown = true;
    const canType = grade === 'operator';
    operator.value = canType;
    el.grade.hidden = false;
    el.grade.textContent = canType ? T.operator : T.viewer;
    el.grade.className = canType ? 'pill operator' : 'pill';
    setTypingAllowed(canType);
  }

  function setTypingAllowed(allowed) {
    document.body.classList.toggle('viewer', !allowed);
    if (term) term.options.disableStdin = !allowed;
    el.compose.disabled = !allowed;
    el.send.disabled = !allowed;
    for (const button of el.keys.children) button.disabled = !allowed;
    // The server refuses a viewer's input anyway; these are taken away so
    // a read-only link never shows a button that looks like it would work.
    for (const button of el.quick.children) button.disabled = !allowed;
    el.dictate.disabled = !allowed;
    if (!allowed) stopDictation();
  }

  function attach(card) {
    // Everything belonging to the previous session goes first, or its
    // scrollback, its sequence and its socket all leak into this one.
    teardown();
    generation += 1;
    const mine = generation;

    attached.value = card;
    flow.reset();
    attempt = 0;
    everGreeted = false;
    // Drawn now from the list's card, not when the hello arrives: on a slow
    // link the header otherwise names the session being left for as long
    // as the socket takes to open. The hello redraws it with the hub's
    // current card.
    setSubtitle(card);
    if (gradeKnown) renderPermission(card);
    else el.perm.hidden = true;
    document.body.dataset.pane = 'view';
    coverRail();
    el.back.hidden = false;
    stopUsageClock();

    ensureTerminal();
    term.reset();
    buildKeys();
    setTypingAllowed(true);
    setConnection('connecting');
    connect(card, mine);

    resetFiles();
    renderFilesSwitch();
    renderFitToggle();

    requestAnimationFrame(() => {
      relayout();
      if (!document.body.classList.contains('viewer')) term.focus();
    });
    renderRows(rows.value);
    emit('attach', card);
    emit('page', 'session');
  }

  function teardown() {
    generation += 1;
    clearTimeout(retryTimer);
    if (socket) {
      // `generation` was bumped above, so this socket's own close handler
      // will see it is stale and return without scheduling a reconnect.
      // (Nulling `onclose` would not help: the handlers are registered with
      // addEventListener, which that property does not touch.)
      try {
        socket.close();
      } catch {
        // Already closing; nothing to do.
      }
    }
    socket = null;
    flow.reset();
    attempt = 0;
  }

  function detach() {
    teardown();
    // A sticky Ctrl and a half-written prompt belong to the session they
    // were made for: carrying either into the next one sends it somewhere
    // the user never meant.
    releaseCtrl();
    // Dictation would otherwise keep writing into the next session's box.
    stopDictation();
    quickGate.reset();
    el.compose.value = '';
    autoGrow();
    attached.value = null;
    document.body.dataset.pane = 'list';
    // The list is the whole page now, and an inert one could not be used.
    coverRail();
    // The next session decides this for itself, and a stale value would
    // paint the list pane's frame for a mode it is not in.
    delete document.body.dataset.sizing;
    el.back.hidden = true;
    el.grade.hidden = true;
    el.perm.hidden = true;
    el.sizeNote.hidden = true;
    el.fitToggle.hidden = true;
    // A ticket is minted for one change on one session. Leaving it here meant
    // the next session attached to could spend it.
    pendingTicket = null;
    document.body.classList.remove('viewer');
    resetFiles();
    renderFilesSwitch();
    setSubtitle(null);
    setConnection('idle');
    checkList();
    renderRows(rows.value);
    emit('detach');
    emit('page', 'sessions');
  }

  /* ---------------------------------------------------------- file panel */

  /* The session's folder, read-only, beside the terminal.
   *
   * A folder list over a reader. Picking a file swaps what the reader shows;
   * picking a folder walks into it. The open file is reloaded while the panel
   * is on screen, because the reason to look is usually that the agent just
   * changed it, and a reader that went stale silently would be worse than
   * none. Operator links only: the server refuses a viewer, and the switch is
   * not drawn for one. */
  const preferencesForFiles = storageArea('localStorage');
  const filesOpen = core.signal(core.loadFilesOpen(preferencesForFiles));
  let folder = '';
  let openFile = null;
  let fileText = null;
  /* Bumped when the session changes, so nothing from the last one lands. */
  let filesGeneration = 0;
  /* Bumped per folder load, so only the latest walk draws the list. */
  let folderGeneration = 0;
  let fileTimer = 0;
  /* `{key, etag}` of the open file as last drawn: its session and path, and
   * the hub's tag for it (`files::stamp`). */
  let fileTag = null;

  /* Its own fetch rather than `api`: that one forgets the token on a 403,
   * and a viewer link being refused files is not a dead link. */
  async function filesApi(kind, path, tagged) {
    const card = attached.value;
    if (!card) throw new Error('detached');
    const url = `/api/sessions/${encodeURIComponent(card.id)}/${kind}?path=${encodeURIComponent(path)}`;
    const headers = { Authorization: `Bearer ${token.value || ''}` };
    // The open file's look again: the hub answers 304, with no body and
    // without reading the file, when its size and time are as they were.
    if (tagged && tagged.etag) headers['If-None-Match'] = tagged.etag;
    const response = await fetch(url, { headers, cache: 'no-store' });
    if (tagged) tagged.etag = response.headers.get('etag') || '';
    if (response.status === 304 && tagged) return null;
    if (response.status === 403) throw new Error(T.filesDenied);
    let body = null;
    try {
      body = await response.json();
    } catch {
      throw new Error(T.filesFailed);
    }
    if (!response.ok) throw new Error(body && body.error ? body.error : T.filesFailed);
    return body;
  }

  function filesAvailable() {
    return document.body.dataset.pane === 'view' && operator.value && !!attached.value;
  }

  function renderFilesSwitch() {
    const available = filesAvailable();
    el.filesToggle.hidden = !available;
    const open = available && filesOpen.value;
    document.body.dataset.files = open ? 'open' : 'closed';
    el.files.inert = !open;
    const label = open ? T.hideFiles : T.showFiles;
    el.filesToggle.setAttribute('aria-expanded', String(open));
    el.filesToggle.setAttribute('aria-label', label);
    el.filesToggle.title = label;
    el.filesToggle.classList.toggle('on', open);
    // No relayout from here: the panel takes its width from #terminal's
    // box, and the ResizeObserver on that box is what refits.
  }

  filesOpen.subscribe(() => {
    renderFilesSwitch();
    if (filesOpen.value && filesAvailable() && !el.tree.childElementCount) loadFolder(folder);
    scheduleFileReload();
  });
  operator.subscribe(renderFilesSwitch);

  el.filesToggle.addEventListener('mousedown', (event) => event.preventDefault());
  el.filesToggle.addEventListener('click', () => {
    filesOpen.value = !filesOpen.value;
    core.saveFilesOpen(preferencesForFiles, filesOpen.value);
  });
  el.filesHide.addEventListener('click', () => {
    filesOpen.value = false;
    core.saveFilesOpen(preferencesForFiles, false);
    el.filesToggle.focus();
  });

  function svgIcon(id) {
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    svg.setAttribute('class', 'glyph');
    svg.setAttribute('aria-hidden', 'true');
    const use = document.createElementNS('http://www.w3.org/2000/svg', 'use');
    use.setAttribute('href', `#${id}`);
    svg.append(use);
    return svg;
  }

  function treeNote(text) {
    setText(el.treeNote, text || '');
    el.treeNote.hidden = !text;
  }

  async function loadFolder(path) {
    const session = filesGeneration;
    const mine = ++folderGeneration;
    const stale = () => mine !== folderGeneration || session !== filesGeneration;
    let listing;
    try {
      listing = await filesApi('files', path);
    } catch (error) {
      if (stale()) return;
      treeNote(error.message);
      return;
    }
    if (stale()) return;
    folder = listing.path;
    renderCrumbs();
    el.tree.replaceChildren();
    for (const entry of listing.entries) el.tree.append(treeRow(entry));
    treeNote(listing.entries.length ? (listing.truncated ? T.filesCut : '') : T.filesEmpty);
    el.filesUp.disabled = !folder;
    el.tree.scrollTop = 0;
  }

  function treeRow(entry) {
    const li = document.createElement('li');
    const button = document.createElement('button');
    button.type = 'button';
    button.className = `entry ${entry.kind}`;
    const path = core.joinPath(folder, entry.name);
    button.dataset.path = path;
    const icon = entry.kind === 'dir' ? 'i-folder' : entry.kind === 'link' ? 'i-link' : 'i-file';
    const name = document.createElement('span');
    name.className = 'entry-name';
    name.textContent = entry.name;
    const size = document.createElement('span');
    size.className = 'entry-size';
    size.textContent = entry.kind === 'file' ? core.formatBytes(entry.size) : '';
    button.append(svgIcon(icon), name, size);
    if (entry.kind === 'link') button.disabled = true;
    if (openFile === path) button.setAttribute('aria-current', 'true');
    button.addEventListener('click', () => {
      if (entry.kind === 'dir') loadFolder(path);
      else if (entry.kind === 'file') showFile(path);
    });
    li.append(button);
    return li;
  }

  function renderCrumbs() {
    const card = attached.value;
    el.crumbs.replaceChildren();
    const trail = core.crumbs(card ? card.cwd : '', folder);
    trail.forEach((crumb, index) => {
      if (index) {
        const sep = document.createElement('span');
        sep.className = 'crumb-sep';
        sep.textContent = '/';
        el.crumbs.append(sep);
      }
      const button = document.createElement('button');
      button.type = 'button';
      button.className = 'crumb';
      button.textContent = crumb.label;
      if (index === trail.length - 1) button.setAttribute('aria-current', 'location');
      button.addEventListener('click', () => loadFolder(crumb.path));
      el.crumbs.append(button);
    });
    el.crumbs.scrollLeft = el.crumbs.scrollWidth;
  }

  el.filesUp.addEventListener('click', () => {
    if (folder) loadFolder(core.parentPath(folder));
  });

  function markCurrent() {
    for (const button of el.tree.querySelectorAll('.entry')) {
      if (button.dataset.path === openFile) button.setAttribute('aria-current', 'true');
      else button.removeAttribute('aria-current');
    }
  }

  function viewerNote(text, level) {
    setText(el.viewerNote, text || '');
    el.viewerNote.hidden = !text;
    el.viewerNote.className = `note viewer-note${level ? ` ${level}` : ''}`;
  }

  /* `quiet` is a background reload: it keeps the scroll position and says
   * nothing when nothing changed. */
  async function showFile(path, quiet) {
    const mine = filesGeneration;
    if (!quiet) {
      openFile = path;
      fileText = null;
      markCurrent();
    }
    // The tag of what is on screen, sent back by a quiet look at the same
    // file in the same session; a new look at a file starts without one.
    const key = `${attached.value ? attached.value.id : ''}\n${path}`;
    const tagged = { etag: quiet && fileTag && fileTag.key === key ? fileTag.etag : '' };
    let view;
    try {
      view = await filesApi('file', path, tagged);
    } catch (error) {
      fileTag = null;
      if (mine !== filesGeneration || openFile !== path) return;
      if (!quiet) {
        el.code.hidden = true;
        el.viewerEmpty.hidden = true;
        el.viewerHead.hidden = false;
        setText(el.viewerName, path);
        setText(el.viewerSize, '');
        viewerNote(error.message, 'danger');
      }
      return;
    }
    if (mine !== filesGeneration || openFile !== path) return;
    // Unchanged since the last look: nothing moved, nothing to redraw.
    if (view === null) return;
    fileTag = tagged.etag ? { key, etag: tagged.etag } : null;
    el.viewerEmpty.hidden = true;
    el.viewerHead.hidden = false;
    setText(el.viewerName, view.path);
    el.viewerName.title = view.path;
    setText(el.viewerSize, core.formatBytes(view.size));
    if (view.binary) {
      el.code.hidden = true;
      fileText = null;
      viewerNote(T.filesBinary);
      return;
    }
    viewerNote(view.truncated ? T.filesTruncated.replace('{s}', core.formatBytes(512 * 1024)) : '', 'warn');
    if (quiet && view.text === fileText) return;
    const keep = quiet ? el.code.scrollTop : 0;
    fileText = view.text;
    const lines = view.text.split('\n');
    if (lines.length > 1 && lines[lines.length - 1] === '') lines.pop();
    el.gutter.textContent = lines.map((_, index) => index + 1).join('\n');
    el.source.textContent = lines.join('\n');
    el.code.style.setProperty('--gutter', `${String(lines.length).length + 1}ch`);
    el.code.hidden = false;
    el.code.scrollTop = keep;
    if (!quiet) el.code.scrollLeft = 0;
  }

  function closeFile() {
    openFile = null;
    fileText = null;
    fileTag = null;
    el.code.hidden = true;
    el.viewerHead.hidden = true;
    viewerNote('');
    el.viewerEmpty.hidden = false;
    el.gutter.textContent = '';
    el.source.textContent = '';
    markCurrent();
  }

  el.viewerClose.addEventListener('click', closeFile);
  el.viewerReload.addEventListener('click', () => {
    if (openFile) showFile(openFile, true);
    loadFolder(folder);
  });

  /* Every four seconds while the panel is open and the tab is visible. */
  function scheduleFileReload() {
    clearInterval(fileTimer);
    fileTimer = 0;
    if (!filesOpen.value) return;
    fileTimer = setInterval(() => {
      if (document.hidden || !filesAvailable() || !filesOpen.value || !openFile) return;
      showFile(openFile, true);
    }, 4000);
  }

  /* A fresh session is a fresh folder. */
  function resetFiles() {
    filesGeneration += 1;
    folder = '';
    el.tree.replaceChildren();
    el.crumbs.replaceChildren();
    treeNote('');
    closeFile();
  }

  /* ---------------------------------------------------------- usage pane */

  /* Rebuilt rather than reconciled in place: there are a handful of accounts,
   * they change once a minute, and none of them holds focus or selection the
   * way a session card does. */
  function renderUsage(model) {
    el.accounts.textContent = '';
    const nowSeconds = Math.floor(Date.now() / 1000);

    for (const account of model.accounts) {
      const li = document.createElement('li');
      const card = document.createElement('div');
      card.className = 'account';

      const head = document.createElement('div');
      head.className = 'row';
      const name = document.createElement('span');
      name.className = 'name';
      name.textContent = account.profile;
      const label = document.createElement('span');
      label.className = 'age';
      label.textContent = account.label || '';
      head.append(name, label);

      const chips = document.createElement('div');
      chips.className = 'chips';
      for (const text of core.describeAccount(account)) {
        const chip = document.createElement('span');
        chip.className = 'chip';
        chip.textContent = text;
        chips.append(chip);
      }

      card.append(head, chips);

      const windows = core.accountWindows(account);
      if (windows.length) {
        const meters = document.createElement('div');
        meters.className = 'meters';
        for (const window of windows) {
          const described = core.describeWindow(window, nowSeconds, T);
          const row = document.createElement('div');
          row.className = 'meter-row';

          /* Label and countdown are what the number is about; the number is
           * the answer. It used to carry `.age` - the 12px muted class a
           * session's timestamp uses - so the one figure this pane exists to
           * report was set lighter than the text around it, and the eye fell
           * back to reading the sentence instead. */
          const head = document.createElement('div');
          head.className = 'meter-head';

          const label = document.createElement('span');
          label.className = 'meter-label';
          label.textContent = described.label;

          const resets = document.createElement('span');
          resets.className = 'meter-resets';
          resets.textContent = described.resets;
          // Counted down on the pane's one-second clock (`drawCountdowns`).
          if (described.resets) resets.dataset.resetsAt = String(window.resets_at);

          /* The whole phrase, not the bare figure. `{p}% left` and `剩 {p}%`
           * put the number in different places, and a percentage on its own
           * beside a bar reads as easily as "63% spent". */
          const value = document.createElement('span');
          value.className = 'quota';
          value.textContent = described.left;

          head.append(label, resets, value);

          const track = document.createElement('div');
          track.className = 'meter';
          track.setAttribute('role', 'meter');
          track.setAttribute('aria-valuemin', '0');
          track.setAttribute('aria-valuemax', '100');
          track.setAttribute('aria-valuenow', String(described.leftPercent));
          track.setAttribute('aria-label', `${described.label} ${described.left}`);
          const fill = document.createElement('span');
          fill.className = `meter-fill ${described.level}`;
          fill.style.width = `${described.leftPercent}%`;
          track.append(fill);

          row.append(head, track);
          meters.append(row);
        }
        card.append(meters);
      }

      const note = core.accountNote(account);
      if (note) {
        const line = document.createElement('p');
        line.className = 'note';
        line.textContent = note;
        card.append(line);
      }

      li.append(card);
      el.accounts.append(li);
    }

    el.usageEmpty.hidden = model.accounts.length > 0;
    el.usageNote.hidden = true;
    // Where the accounts came from matters only to someone asking.
    if (model.hubEnv) el.accountsTitle.title = T.hubNote;
    else el.accountsTitle.removeAttribute('title');

    const body = el.ledger.tBodies[0];
    const ledgerHeads = el.ledger.tHead.rows[0].cells;
    body.textContent = '';
    for (const row of model.rows) {
      const tr = document.createElement('tr');
      core.ledgerCells(row).forEach((cell, index) => {
        const td = document.createElement('td');
        td.textContent = cell;
        // The phone layout turns a row into a card and names each figure.
        td.dataset.label = ledgerHeads[index] ? ledgerHeads[index].textContent : '';
        tr.append(td);
      });
      body.append(tr);
    }
    el.ledger.hidden = model.rows.length === 0;
    /* The caveat explains a dash, so it appears when there is one. A footnote
     * is the right control for a measurement caveat - `—` says "no value" and
     * no glyph can say "because alc did not carry this traffic" - but under a
     * table whose figures are all real it reads as a doubt about them. */
    const caveat = core.ledgerNeedsCaveat(model.rows) ? T.directOnly : '';
    if (caveat) el.ledgerTitle.title = caveat;
    else el.ledgerTitle.removeAttribute('title');
    const ledgerNote = model.rows.length ? '' : T.ledgerEmpty;
    el.ledgerNote.textContent = ledgerNote;
    el.ledgerNote.hidden = !ledgerNote;
  }

  /* Null is drawn rather than skipped: a pane that has never loaded, or whose
   * link has just expired, must say so instead of leaving the last good
   * numbers on screen or showing a bare table header. */
  usage.subscribe((model) =>
    renderUsage(model || { accounts: [], rows: [], hubEnv: false }),
  );

  /* Every top-level place is one value of body[data-pane]: `list`,
   * `usage`, `settings`, or `page` (a mod's tab). A session open in `view`
   * is left first - its socket is closed rather than kept running behind a
   * pane that hides it, because a hidden terminal measures as zero and
   * would tell a `--mux` session to shrink to nothing. */
  function showPane(pane, pageId) {
    if (attached.value) detach();
    document.body.dataset.pane = pane;
    stopUsageClock();
    el.back.hidden = true;
    if (pane === 'usage') {
      usageSchedule.show();
      syncFreshTicker();
      drawFresh();
    }
    if (pane === 'list') checkList();
    emit('page', pane === 'list' ? 'sessions' : pane === 'page' ? pageId : pane);
  }

  function leaveUsage() {
    showPane('list');
  }

  /* The usage pane left (another pane, a session opened): nothing more is
   * asked, and what it shows stops counting as current - it will be marked
   * stale when the pane is opened again, until the catch-up lands. */
  function stopUsageClock() {
    if (usageSchedule.shown) {
      usageSchedule.leave();
      usageFresh.paused();
    }
    syncFreshTicker();
  }

  el.back.addEventListener('click', () => detach());

  /* ------------------------------------------------------- mobile input */

  /* A touch keyboard has no Esc, no Tab, no Ctrl and no arrows, and those
   * are most of how a terminal agent is actually driven: Esc to cancel,
   * Shift+Tab to cycle Claude Code's permission mode, Ctrl-C to interrupt.
   * Ctrl is sticky - press it, then a letter - because a phone cannot hold
   * two keys at once. */

  const KEYS = [
    { label: 'Esc', data: '\x1b' },
    { label: 'Tab', data: '\t' },
    { label: '⇧Tab', data: '\x1b[Z' },
    { label: 'Ctrl', sticky: true },
    { label: '↑', data: '\x1b[A' },
    { label: '↓', data: '\x1b[B' },
    { label: '←', data: '\x1b[D' },
    { label: '→', data: '\x1b[C' },
    { label: '⏎', data: '\r' },
  ];

  let ctrlHeld = false;

  function releaseCtrl() {
    ctrlHeld = false;
    for (const button of el.keys.children) button.classList.remove('held');
  }

  /* Keys a mod added, after the page's own. */
  const extraKeys = [];

  function buildKeys() {
    if (el.keys.childElementCount) return;
    for (const key of [...KEYS, ...extraKeys]) {
      const button = document.createElement('button');
      button.type = 'button';
      button.textContent = key.label;
      button.addEventListener('click', (event) => {
        event.preventDefault();
        if (key.sticky) {
          ctrlHeld = !ctrlHeld;
          button.classList.toggle('held', ctrlHeld);
          return;
        }
        if (key.run) {
          try {
            key.run();
          } catch (error) {
            console.error(error);
          }
        } else {
          send({ t: 'input', data: key.data });
        }
        term.focus();
      });
      if (key.mod) button.classList.add('mod-key');
      button.disabled = document.body.classList.contains('viewer');
      el.keys.append(button);
    }
  }

  function rebuildKeys() {
    // The held Ctrl button is about to be replaced; a Ctrl still armed with
    // no button showing it would turn the next key into a control code.
    releaseCtrl();
    el.keys.replaceChildren();
    if (term) buildKeys();
  }

  /* Sticky Ctrl folds the next printable character to its control code.
   *
   * The terminal is handled by xterm's own key hook above, which can stop
   * the plain character being sent as well; this covers a press made while
   * focus is elsewhere on the page. The composer is excluded outright: a
   * sticky Ctrl left on must not silently eat what is typed into it. */
  document.addEventListener('keydown', (event) => {
    if (!ctrlHeld || !attached.value) return;
    if (event.target === el.compose) return;
    if (el.terminal.contains(event.target)) return;
    if (event.key.length !== 1) return;
    const code = event.key.toUpperCase().charCodeAt(0);
    if (code < 64 || code > 95) return;
    event.preventDefault();
    send({ t: 'input', data: String.fromCharCode(code - 64) });
    releaseCtrl();
  });

  el.composer.addEventListener('submit', (event) => {
    event.preventDefault();
    // A recognizer still listening would write its last words back into
    // the box this is about to clear.
    stopDictation();
    // The text and then Enter: the button submits the prompt
    // (core.promptFrame says why the hub, not the page, presses the Enter).
    const frame = core.promptFrame(el.compose.value, true);
    if (!frame) return;
    if (!send(frame)) {
      // Keep what was written: silently clearing the box loses a prompt the
      // user may have spent a minute on.
      toast(connection.value === 'ended' ? T.ended : T.reconnecting, 'warn');
      return;
    }
    el.compose.value = '';
    autoGrow();
    el.compose.focus();
  });

  function autoGrow() {
    el.compose.style.height = 'auto';
    el.compose.style.height = `${el.compose.scrollHeight}px`;
  }

  el.compose.addEventListener('input', autoGrow);

  el.compose.addEventListener('keydown', (event) => {
    if (event.key === 'Enter' && (event.metaKey || event.ctrlKey)) {
      event.preventDefault();
      el.composer.requestSubmit();
    }
  });

  /* ------------------------------------------------------ quick answers */

  /* The three presses a phone makes most while the agent works, as buttons
   * a thumb can hit without looking for them on the key row. The stylesheet
   * lays the row out only on a narrow or touch screen, so a desktop keeps
   * every terminal row. core.createQuickGate drops a double tap. */
  const QUICK_LABELS = {
    confirm: T.quickConfirm,
    cancel: T.quickCancel,
    interrupt: T.quickInterrupt,
  };
  const quickGate = core.createQuickGate(core.QUICK_ACTIONS);

  el.quick.setAttribute('aria-label', T.quickRegion);
  for (const action of core.QUICK_ACTIONS) {
    const button = document.createElement('button');
    button.type = 'button';
    button.className = `quick-${action.id}`;
    const word = document.createElement('span');
    word.className = 'quick-word';
    word.textContent = QUICK_LABELS[action.id];
    const key = document.createElement('span');
    key.className = 'quick-key';
    key.textContent = action.key;
    button.append(word, key);
    button.setAttribute('aria-label', `${QUICK_LABELS[action.id]} (${action.key})`);
    // A press must not take focus from wherever it was: on a phone that is
    // the on-screen keyboard closing and the terminal jumping.
    button.addEventListener('mousedown', (event) => event.preventDefault());
    button.addEventListener('click', () => {
      if (!quickGate.allow(action.id, Date.now())) return;
      if (!send({ t: 'input', data: action.data })) {
        toast(connection.value === 'ended' ? T.ended : T.reconnecting, 'warn');
      }
    });
    el.quick.append(button);
  }

  /* ----------------------------------------------------------- dictation */

  /* Speech into the composer, never straight into the agent: what was heard
   * lands in the box to be read and sent, because a misheard word sent as a
   * prompt is a wrong instruction to something that edits files. The
   * browser's own recognizer does the listening - nothing is vendored - and
   * browsers allow the microphone only in a secure context, so the plain-HTTP
   * LAN link gets an explanation instead (see core.dictationSupport). */
  const dictation = core.dictationSupport(window);
  let recognition = null;

  el.dictate.hidden = !dictation.show;
  setDictating(false);

  function setDictating(on) {
    el.dictate.classList.toggle('listening', on);
    el.dictate.setAttribute('aria-pressed', String(on));
    const label = on ? T.dictateStop : T.dictate;
    el.dictate.setAttribute('aria-label', label);
    el.dictate.title = label;
  }

  function stopDictation() {
    if (!recognition) return;
    const ending = recognition;
    recognition = null;
    try {
      ending.abort();
    } catch {
      // Already stopped.
    }
    setDictating(false);
  }

  el.dictate.addEventListener('click', () => {
    if (recognition) {
      // Stop, not abort: what has been said so far is still delivered.
      try {
        recognition.stop();
      } catch {
        stopDictation();
      }
      return;
    }
    if (!dictation.usable) {
      toast(T.dictateInsecure, 'warn');
      return;
    }
    let listener;
    try {
      listener = new dictation.ctor();
    } catch (error) {
      toast(T.dictateFailed.replace('{e}', String(error && error.message ? error.message : error)), 'warn');
      return;
    }
    listener.lang = core.dictationLang(navigator.languages || [navigator.language]);
    listener.interimResults = true;
    listener.continuous = false;
    const before = el.compose.value;
    listener.addEventListener('result', (event) => {
      if (recognition !== listener) return;
      el.compose.value = core.mergeDictation(before, core.transcriptOf(event.results));
      autoGrow();
    });
    listener.addEventListener('error', (event) => {
      if (recognition !== listener) return;
      const code = event && event.error;
      if (code === 'aborted') return;
      if (code === 'not-allowed' || code === 'service-not-allowed') toast(T.dictateDenied, 'warn');
      else if (code === 'no-speech') toast(T.dictateNoSpeech);
      else toast(T.dictateFailed.replace('{e}', String(code || 'error')), 'warn');
    });
    listener.addEventListener('end', () => {
      if (recognition !== listener) return;
      recognition = null;
      setDictating(false);
    });
    recognition = listener;
    try {
      listener.start();
      setDictating(true);
    } catch (error) {
      recognition = null;
      toast(T.dictateFailed.replace('{e}', String(error && error.message ? error.message : error)), 'warn');
    }
  });

  /* -------------------------------------------------------------- layout */

  let resizeTimer = 0;
  function scheduleRelayout() {
    clearTimeout(resizeTimer);
    resizeTimer = setTimeout(relayout, 120);
  }

  /* The box, not the window, is what both modes measure against, and this
   * list of everything that moves it kept growing: the rail appears at
   * 900px and folds away, the composer and the key bar leave with a
   * read-only link or an exit, the permission bar is the agent's business.
   * Watching the element is one subscription instead. Nothing loops back:
   * #terminal is a flex item with `flex: 1 1 0%` and `min-width/height: 0`,
   * so its size comes from the pane around it and never from the grid inside
   * it - and a transform changes no layout at all. */
  if (window.ResizeObserver) new window.ResizeObserver(scheduleRelayout).observe(el.terminal);
  else window.addEventListener('resize', scheduleRelayout);
  window.addEventListener('orientationchange', scheduleRelayout);
  if (window.visualViewport) {
    // The on-screen keyboard resizes the visual viewport, not the layout, so
    // no element changes size and the observer above never fires.
    window.visualViewport.addEventListener('resize', scheduleRelayout);
  }
  // Which mode this is depends on the grade, and the grade arrives with the
  // hello - after the first attach has already laid the terminal out.
  operator.subscribe(scheduleRelayout);
  operator.subscribe(() => renderFitToggle());

  /* The session rail, folded away on a wide screen.
   *
   * The fold exists to give the terminal the rail's width, which for a
   * `--mux` session is the agent's width too, so the terminal is fitted
   * once, where it comes to rest: a fit partway through the slide would tell
   * pairmux a width it keeps for a fifth of a second, and the agent would
   * redraw twice. With a ResizeObserver every frame of the slide restarts the
   * debounce anyway. Without one, nothing is scheduled until the slide says
   * it is over - a timer started at the press would go off halfway through
   * it. With no slide to wait for, under reduced motion, the fit is
   * scheduled at once.
   *
   * Remembered per viewer, and written only when pressed, never at boot. No
   * keyboard shortcut: every chord on this page belongs to the terminal, and
   * Ctrl+B is pairmux's own prefix. */
  const preferences = storageArea('localStorage');
  const railFolded = core.signal(core.loadRailFolded(preferences));

  /* Covered means gone: out of the tab order and away from a screen reader
   * from the moment of the press, not from when the slide ends and the
   * stylesheet hides it. Tab straight after folding otherwise landed on a
   * card that went invisible under the focus a moment later, and focus fell
   * to the page. Asked again on attach and detach, since a rail is only
   * covered beside a terminal; on a phone it is display:none there already,
   * and this merely agrees. */
  function coverRail() {
    el.list.inert = railFolded.value && document.body.dataset.pane === 'view';
  }

  railFolded.subscribe((folded) => {
    document.body.dataset.rail = folded ? 'folded' : 'open';
    const label = folded ? T.showSessions : T.hideSessions;
    el.railToggle.setAttribute('aria-expanded', String(!folded));
    el.railToggle.setAttribute('aria-label', label);
    el.railToggle.title = label;
    coverRail();
  });

  /* The press is answered: the attribute that lets the terminal slide goes,
   * so a later window resize or attach cannot set the slide off, and the
   * terminal is fitted where it stopped. */
  let railSlideTimer = 0;
  function railSettled() {
    clearTimeout(railSlideTimer);
    delete document.body.dataset.railMoving;
    scheduleRelayout();
  }

  el.view.addEventListener('transitionend', (event) => {
    if (event.target === el.view && event.propertyName === 'margin-left') railSettled();
  });

  // A pointer press leaves focus where it was, which is usually the
  // terminal: folding is something done mid-sentence, and a focused button
  // would take the next space typed as a second press.
  el.railToggle.addEventListener('mousedown', (event) => event.preventDefault());

  el.railToggle.addEventListener('click', () => {
    // Asked before the fold, which makes the rail inert and can take the
    // focus out of it before this handler looks.
    const focusInRail = el.list.contains(document.activeElement);
    clearTimeout(railSlideTimer);
    // Set in the same change as the fold: a transition is taken from the
    // style after the change, so this is what lets this one change animate.
    document.body.dataset.railMoving = '';
    railFolded.value = !railFolded.value;
    core.saveRailFolded(preferences, railFolded.value);
    // A card that had focus has just gone inert, and focus would fall to the
    // page with it. The button has not moved, so it is where a keyboard can
    // press again from.
    if (railFolded.value && focusInRail) el.railToggle.focus();
    // The stylesheet decides whether this slides - reduced motion says no -
    // so it is asked rather than second-guessed. The timer is for a slide
    // that never reports back: cut short by leaving the session, say.
    if (parseFloat(getComputedStyle(el.view).transitionDuration) > 0) {
      railSlideTimer = setTimeout(railSettled, 500);
    } else {
      railSettled();
    }
  });

  /* ---------------------------------------------------------------- boot */

  if (!token.value) toast(T.denied, 'error');

  document.body.dataset.pane = 'list';
  loadCaps().then(refresh);
  connectList();
  // A link the hub stops accepting closes the list socket too, and nothing
  // reopens it without a token.
  token.subscribe((value) => {
    if (!value) dropList();
  });

  listTimer = setInterval(listTick, core.LIST_TICK_MS);
  window.addEventListener('beforeunload', () => {
    clearInterval(listTimer);
    clearTimeout(listRetry);
    usageSchedule.leave();
    clearInterval(freshTicker);
    clearTimeout(expiryTimer);
  });

  // Coming back to a backgrounded tab should show the truth immediately
  // rather than up to five seconds of stale list.
  document.addEventListener('visibilitychange', () => {
    // Usage first, so its request is the first out: hidden, the clock stops
    // and what is on screen stops counting as current; seen again, it is
    // marked stale and asked for at once (`core.createUsageSchedule`).
    if (document.hidden && usageSchedule.shown) usageFresh.paused();
    usageSchedule.visibility();
    syncFreshTicker();
    if (document.body.dataset.pane === 'usage') drawFresh();
    // The terminal stops parsing a backlog while hidden and asks for the
    // screen when seen again (`core.createFlow`).
    flow.hidden(document.hidden);
    if (document.hidden) return;
    // With the list socket up the fetch would only repeat what the check
    // below asks for over the socket. The usage pane does not show the list.
    if (document.body.dataset.pane !== 'usage' && !listLive) refresh();
    // The list socket kept the list current while hidden; this confirms it
    // (or, if the socket turns out not to be open, fetches the list after
    // all), and the ages, which only move while seen, catch up.
    if (listLive) {
      checkList();
      tickAges();
    }
    // The open file's reload skips a hidden tab: catch up now rather than
    // at its next four-second turn.
    if (filesOpen.value && filesAvailable() && openFile) showFile(openFile, true);
  });

  /* ------------------------------------------------------------- shell */

  /* What dashboard.js, shell.js and - through shell.js's `alc` - mods may
   * reach. Everything else in this file stays private to it. */
  window.AlcShell = {
    core,
    T,
    LOCALE,
    el,
    api,
    toast,
    on,
    emit,
    token,
    operator,
    rows,
    attached,
    usage,
    connection,
    refresh,
    refreshUsage,
    /* dashboard.js: the history is asked for on the usage clock (`kind` is
     * `catchup` or `tick`), and says how fresh it is in `usageFresh`. */
    followUsage: (fn) => usageFollowers.push(fn),
    usageFresh,
    drawFresh,
    showPane,
    attach,
    detach,
    send,
    setTerminalLook,
    remeasureTerminal,
    scheduleRelayout,
    chipDecorators,
    extraKeys,
    rebuildKeys,
    rerenderRows: () => renderRows(rows.value),
    toggleFiles: () => {
      if (!el.filesToggle.hidden) el.filesToggle.click();
    },
    toggleRail: () => {
      if (document.body.dataset.pane === 'view') el.railToggle.click();
    },
    lastCards: () => lastCards,
    /* shell.js: told of each `web` frame on the list socket and of the
     * socket's loss. Not part of `alc`: mods see the folder through the
     * `settings` and `web` events, as before. */
    followWeb: (follower) => {
      webFollower = follower;
      if (webPushed !== null) follower.frame(webPushed);
    },
    cardSlot,
    fit: {
      wants: () => wantsFit(attached.value),
      set: (on) => setFit(attached.value, on),
      available: () => !el.fitToggle.hidden,
    },
  };
})();
