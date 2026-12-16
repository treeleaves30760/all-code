import { setTimeout as delay } from 'node:timers/promises';

// One outstanding sample at a time. Both the fetch and the delay have to
// stop on failure, otherwise the benchmark can keep Node alive indefinitely.
export function startPolling(ms, sample) {
  const controller = new AbortController();
  const { signal } = controller;
  const done = (async () => {
    try {
      while (!signal.aborted) {
        await sample(signal);
        await delay(ms, undefined, { signal });
      }
    } catch (error) {
      if (!signal.aborted || error.name !== 'AbortError') throw error;
    }
  })();
  // The benchmark observes failures when joining; it may be busy measuring
  // another operation when the sample rejects.
  done.catch(() => {});
  return function stop() {
    controller.abort();
    return done;
  };
}
