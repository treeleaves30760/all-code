import {test} from 'node:test';
import assert from 'node:assert/strict';
import {setImmediate as turn} from 'node:timers/promises';
import {startPolling} from './poll.mjs';
import {PageBench} from './page-harness.mjs';

test('stop interrupts a pending sample and cleanup can call it again', {timeout: 1500}, async () => {
  let calls = 0;
  let aborted = 0;
  const stop = startPolling(10, signal => new Promise((_, reject) => {
    calls++;
    signal.addEventListener('abort', () => {
      aborted++;
      reject(signal.reason);
    }, {once: true});
  }));
  await turn();
  await Promise.all([stop(), stop()]);
  assert.equal(aborted, 1);
  assert.equal(calls, 1);
});

test('failed trial does not leave a timer running', {timeout: 1500}, async () => {
  let samples = 0;
  const stop = startPolling(10000, () => { samples++; });
  try {
    await turn();
    throw new Error('trial failed');
  } catch (error) {
    assert.equal(error.message, 'trial failed');
  } finally {
    await stop();
  }
  assert.equal(samples, 1);
});

test('a list sample preserves ETags and the next in-flight request can be stopped', {timeout: 1500}, async (t) => {
  const bench = Object.create(PageBench.prototype);
  bench.hub = {port: 0, operator: 'test'};
  let calls = 0;
  let observed;
  const started = new Promise(resolve => { observed = resolve; });
  t.mock.method(globalThis, 'fetch', async (_, {headers, signal}) => {
    calls++;
    assert.equal(headers['If-None-Match'], 'revision');
    if (calls === 1) return new Response(null, {status: 304, headers: {etag: 'revision'}});
    observed();
    return new Promise((_, reject) => {
      signal.addEventListener('abort', () => reject(signal.reason), {once: true});
    });
  });
  const stop = startPolling(1, async signal => {
    const result = await bench.sessions('revision', signal);
    assert.deepEqual(result, {status: 304, etag: 'revision', body: null});
  });
  await started;
  await stop();
  assert.equal(calls, 2);
});

test('a sample error remains observable on join', async () => {
  const stop = startPolling(10, async () => { throw new Error('unexpected sample failure'); });
  await turn();
  await assert.rejects(stop(), /unexpected sample failure/);
});
