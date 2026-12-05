#!/usr/bin/env node
/* A throwaway hub with stub sessions, for operating the page by hand.
 *
 *   node scripts/bench/page-sandbox.mjs --alc <alc.exe> --root <fresh dir>
 *        [--sessions model,flood,tui]
 *
 * Starts, under --root and with the rules of page-harness.mjs (every agent the
 * stub of StubAgent.cs, a throwaway home and config dir, the hub on port 0),
 * one `alc claude --share` per name in --sessions, each in its own folder
 * <root>\work\<n>-<mode>, and prints the page's link. Open it in any browser.
 *
 * What the stubs do (StubAgent.cs): `model` prints "Set model to Bench <n>"
 * for every line typed (the card's model follows); `flood` and `tui` load the
 * terminal between the keys g and q and echo any other key as <E####>.
 *
 * More sessions, a rename or a stop while it runs, from another shell:
 *   <alc.exe> --config-dir <root>\config rename <id> <name>
 *   <alc.exe> --config-dir <root>\config kill <id>
 * (the stubs are only on PATH for this script's own children: start more
 * sessions with --sessions, or set the ALC_*_BIN variables it prints.)
 *
 * Press Enter (or Ctrl-C) to stop: the hub with `hub stop --drain`, then
 * whatever this run started that is still there, only through proof that it
 * started it (owned.mjs). It prints what it found left, which must be nothing.
 */
import path from 'node:path';
import readline from 'node:readline';
import { PageBench, arg, until } from './page-harness.mjs';

const alc = arg('--alc', '');
const root = path.resolve(arg('--root', ''));
const modes = arg('--sessions', 'model,flood,tui').split(',').filter(Boolean);

const bench = new PageBench({ alc, root, mode: 'model' });
let closing = null;
const close = () => {
  closing ??= (async () => {
    console.log('stopping...');
    const clean = await bench.close();
    console.log(JSON.stringify({ hub_stop: bench.result.hub_stop, stops: bench.result.stops, left_after_stop: bench.result.left_after_stop }, null, 2));
    process.exit(clean ? 0 : 1);
  })();
  return closing;
};
process.on('SIGINT', close);

try {
  await bench.start();
  // The first client starts the hub; the rest join it.
  const share = (index) => bench.share({ cwd: path.join(root, 'work', `${index}-${modes[index]}`), mode: modes[index] });
  share(0);
  const hub = await bench.waitForHub();
  for (let index = 1; index < modes.length; index++) share(index);
  await until('the sessions', async () => {
    const { body } = await bench.sessions();
    return body && body.filter((row) => row.state === 'running').length >= modes.length;
  });
  console.log(`hub pid ${hub.pid}, port ${hub.port}, config ${bench.config}`);
  console.log(`page: ${bench.pageUrl()}`);
  for (const name of Object.keys(bench.env).filter((n) => /^ALC_.*_BIN$/.test(n))) console.log(`  ${name}=${bench.env[name]}`);
  console.log('press Enter to stop everything this started');
  readline.createInterface({ input: process.stdin }).once('line', close);
} catch (error) {
  console.error(`FAIL: ${error.stack || error}`);
  await close();
}
