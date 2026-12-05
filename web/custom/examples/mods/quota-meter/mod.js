// Quota meter: reads /api/usage (the same report as `alc usage`) once a
// minute while it is on screen in a tab that is seen, and at once when the
// tab is seen again. Says how old the figures are, and that they are not
// current until that first read after a return lands.
alc.define('quota-meter', (mod) => {
  const zh = alc.locale === 'zh-TW';
  const L = {
    loading: zh ? '讀取中…' : 'Loading…',
    none: zh ? '沒有可顯示的配額。' : 'No quota windows to show.',
    failed: zh ? '無法讀取用量。' : 'Could not read usage.',
    resets: zh ? '重置' : 'resets',
    updated: zh ? (a) => `${a}更新` : (a) => `updated ${a}`,
    stale: zh ? '非最新' : 'not current',
    ago: zh ? (n, unit) => `${n} ${unit === 's' ? '秒' : '分鐘'}前` : (n, unit) => `${n} ${unit === 's' ? 's' : 'min'} ago`,
  };

  // `generated_at` is the hub's clock in seconds; a page whose clock is off
  // reads a wrong age, which is why the page itself uses `x-alc-age`.
  function age(report) {
    const seconds = Math.max(0, Math.floor(Date.now() / 1000 - Number(report && report.generated_at)));
    if (!Number.isFinite(seconds)) return '';
    return seconds < 60 ? L.ago(seconds, 's') : L.ago(Math.floor(seconds / 60), 'm');
  }

  function until(epoch) {
    const seconds = Math.max(0, epoch - Date.now() / 1000);
    const d = Math.floor(seconds / 86400);
    const h = Math.floor((seconds % 86400) / 3600);
    const m = Math.floor((seconds % 3600) / 60);
    return d ? `${d}d ${h}h` : h ? `${h}h ${m}m` : `${m}m`;
  }

  function windows(report) {
    const out = [];
    for (const account of (report && report.accounts) || []) {
      for (const win of account.windows || []) {
        if (typeof win.used_percent !== 'number') continue;
        out.push({
          label: `${account.profile} · ${win.name}${win.scope ? ` ${win.scope}` : ''}`,
          used: Math.max(0, Math.min(100, win.used_percent)),
          resets: win.resets_at,
        });
      }
    }
    return out;
  }

  mod.addWidget({
    id: 'meter',
    title: zh ? '配額' : 'Quota',
    description: zh ? '每個登入的 5 小時與每週配額。' : "Each login's 5-hour and weekly windows.",
    icon: 'usage',
    defaultSlot: 'view.right',
    slots: ['bar', 'list.top', 'list.bottom', 'view.left', 'view.right', 'view.top', 'float'],
    size: { width: 320, height: 260 },
    options: [
      { key: 'warn', type: 'number', label: zh ? '警示門檻（%）' : 'Warn at (%)', default: 80, min: 10, max: 100 },
    ],
    render(root, ctx) {
      root.append(alc.h('p', { class: 'muted' }, L.loading));
      const warn = Number(ctx.options.warn) || 80;
      let report = null;
      let stale = false;
      // The figures and their age; `stale` while hidden and until the read
      // after the return lands.
      const paint = () => {
        if (!ctx.active() || !report) return;
        const list = windows(report);
        const when = `${stale ? `${L.stale} · ` : ''}${L.updated(age(report))}`;
        if (ctx.slot === 'bar') {
          const worst = list.sort((a, b) => b.used - a.used)[0];
          root.replaceChildren(worst
            ? alc.h('span', { class: `qm-inline${worst.used >= warn ? ' hot' : ''}${stale ? ' stale' : ''}`, title: [...list.map((w) => `${w.label}: ${Math.round(w.used)}%`), when].join('\n') }, `${worst.label} ${Math.round(worst.used)}%`)
            : '');
          return;
        }
        if (!list.length) {
          root.replaceChildren(alc.h('p', { class: 'muted' }, L.none));
          return;
        }
        root.replaceChildren(alc.h('ul', { class: 'w-list qm-list' }, list.map((win) => {
          const tone = win.used >= 95 ? ' danger' : win.used >= warn ? ' warn' : '';
          return alc.h('li', {},
            alc.h('div', { class: 'w-row' }, alc.h('span', {}, win.label), alc.h('strong', {}, `${Math.round(win.used)}%`)),
            alc.h('div', { class: `w-meter${tone}` }, alc.h('span', { style: { width: `${win.used}%` } })),
            win.resets ? alc.h('div', { class: 'qm-reset' }, `${L.resets} ${until(win.resets)}`) : null);
        })), alc.h('p', { class: `qm-age${stale ? ' stale' : ''}` }, when));
      };
      const draw = async () => {
        try {
          report = await alc.api('/api/usage');
          stale = false;
        } catch {
          stale = true;
          if (!report) root.replaceChildren(alc.h('p', { class: 'muted' }, L.failed));
        }
        paint();
      };
      // Hidden: nothing is read (`ctx.every` skips a hidden tab) and what is
      // shown stops being current. Seen again: marked so, and read at once
      // rather than at the next minute.
      const seen = () => {
        stale = true;
        paint();
        if (!document.hidden) draw();
      };
      document.addEventListener('visibilitychange', seen);
      ctx.onCleanup(() => document.removeEventListener('visibilitychange', seen));
      draw();
      ctx.every(60000, draw);
      // The age keeps counting (a hidden tab skips this too).
      ctx.every(10000, paint);
    },
  });
});
