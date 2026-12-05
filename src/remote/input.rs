//! A `--mux` session's keystrokes, on their way to `pairmux send`.
//!
//! # Why a queue
//!
//! pairmux 1.10.0 has no long-lived input channel that keeps `send --hex`'s
//! promise of exact bytes: the stream mirror forwards what is written to its
//! pty, but through that pty's line discipline and, on Windows, ConPTY's input
//! translation (see the module note in `mux`), and `mcp serve` runs the CLI
//! once per tool call. So every delivery is still one `pairmux send` process,
//! and a process start costs anything from a millisecond to whole seconds on a
//! loaded machine.
//!
//! Spending one per keystroke, on the WebSocket connection's own thread, is
//! what this replaces. Input is queued, a worker of the session's own delivers
//! it, and everything typed while one `send` is in flight goes out together in
//! the next one. The page's connection never waits for pairmux, so it keeps
//! writing output; and however slow a process start is, a burst of typing
//! costs a handful of them rather than one per key.
//!
//! # What it promises
//!
//! * **Exact bytes, in order.** Entries are delivered whole and first in,
//!   first out, and a batch is the plain concatenation of the entries in it.
//!   Nothing is dropped, reordered, or split between two batches except an
//!   entry larger than a batch, which is delivered on its own (`Mux::send`
//!   splits it, in order).
//! * **Bounded, by waiting.** At most `capacity` bytes wait to be delivered.
//!   A `push` that would go past that waits for room, so a page pasting faster
//!   than pairmux can deliver is slowed down rather than having its input
//!   thrown away. An entry larger than the whole capacity is admitted once the
//!   queue is empty, so no single paste can wait for ever.
//! * **Failures reach somebody.** Each entry says who hears about a failed
//!   delivery (`Ack`): the session's viewers, as the notice a failed `send`
//!   always produced, or a caller waiting for the outcome.
//! * **Ends with the session.** `close` fails whatever is still waiting, wakes
//!   every pusher and the worker, and the worker returns.

use std::collections::VecDeque;
use std::sync::mpsc;
use std::sync::{Condvar, Mutex};

/// How many bytes may wait for delivery before `push` waits for room.
///
/// Generous for typing - a person cannot type a megabyte - and big enough
/// that an ordinary paste never waits at all.
pub(crate) const CAPACITY: usize = 1024 * 1024;

/// Who hears how one entry's delivery went.
pub(crate) enum Ack {
    /// The session's viewers, if it failed: the notice a page has always
    /// been shown when its input could not be delivered.
    Notify,
    /// A caller waiting for the outcome, either way.
    Wait(mpsc::SyncSender<Result<(), String>>),
}

/// What the worker delivers in one go: one or more whole entries, joined.
pub(crate) struct Batch {
    pub bytes: Vec<u8>,
    acks: Vec<Ack>,
}

impl Batch {
    /// Tells every entry in the batch how it went. Returns whether the
    /// session's viewers should be told it failed - once per batch, however
    /// many entries asked for it.
    pub(crate) fn finish(self, outcome: &Result<(), String>) -> bool {
        let mut notify = false;
        for ack in self.acks {
            match ack {
                Ack::Notify => notify |= outcome.is_err(),
                Ack::Wait(reply) => {
                    let _ = reply.send(outcome.clone());
                }
            }
        }
        notify
    }
}

/// The queue had been closed: the session has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Closed;

struct State {
    entries: VecDeque<(Vec<u8>, Ack)>,
    queued: usize,
    closed: bool,
}

/// A bounded first-in, first-out queue of input, drained in batches.
pub(crate) struct InputQueue {
    state: Mutex<State>,
    changed: Condvar,
    capacity: usize,
    batch: usize,
}

impl InputQueue {
    /// `capacity` bounds what may wait; `batch` is the most one `take`
    /// joins together (an entry bigger than that is taken alone).
    pub(crate) fn new(capacity: usize, batch: usize) -> Self {
        Self {
            state: Mutex::new(State {
                entries: VecDeque::new(),
                queued: 0,
                closed: false,
            }),
            changed: Condvar::new(),
            capacity: capacity.max(1),
            batch: batch.max(1),
        }
    }

    /// Queues `bytes` for delivery after everything already queued.
    ///
    /// Waits while the queue has no room for them. An empty entry is
    /// delivered at once: there is nothing to send, so it cannot fail.
    pub(crate) fn push(&self, bytes: Vec<u8>, ack: Ack) -> Result<(), Closed> {
        let Ok(mut state) = self.state.lock() else {
            return Err(Closed);
        };
        loop {
            if state.closed {
                return Err(Closed);
            }
            if state.queued == 0 || state.queued + bytes.len() <= self.capacity {
                break;
            }
            state = match self.changed.wait(state) {
                Ok(state) => state,
                Err(_) => return Err(Closed),
            };
        }
        if bytes.is_empty() {
            if let Ack::Wait(reply) = ack {
                let _ = reply.send(Ok(()));
            }
            return Ok(());
        }
        state.queued += bytes.len();
        state.entries.push_back((bytes, ack));
        drop(state);
        self.changed.notify_all();
        Ok(())
    }

    /// The next batch: every entry waiting, oldest first, up to `batch`
    /// bytes (and always at least one entry). Waits for one to arrive, and
    /// returns `None` once the queue is closed.
    pub(crate) fn take(&self) -> Option<Batch> {
        let mut state = self.state.lock().ok()?;
        loop {
            if state.closed {
                return None;
            }
            if !state.entries.is_empty() {
                break;
            }
            state = self.changed.wait(state).ok()?;
        }
        let mut bytes = Vec::new();
        let mut acks = Vec::new();
        while let Some((next, _)) = state.entries.front() {
            if !acks.is_empty() && bytes.len() + next.len() > self.batch {
                break;
            }
            let Some((next, ack)) = state.entries.pop_front() else {
                break;
            };
            state.queued -= next.len();
            bytes.extend_from_slice(&next);
            acks.push(ack);
        }
        drop(state);
        // Room for whoever was waiting to push.
        self.changed.notify_all();
        Some(Batch { bytes, acks })
    }

    /// Ends the queue: whatever is still waiting fails, every waiting
    /// `push` returns `Closed`, and `take` returns `None` from now on.
    /// Calling it again does nothing.
    pub(crate) fn close(&self) {
        let left = match self.state.lock() {
            Ok(mut state) => {
                state.closed = true;
                state.queued = 0;
                std::mem::take(&mut state.entries)
            }
            Err(_) => VecDeque::new(),
        };
        self.changed.notify_all();
        for (_, ack) in left {
            if let Ack::Wait(reply) = ack {
                let _ = reply.send(Err("the session has ended".to_owned()));
            }
        }
    }

    /// Bytes waiting for delivery, not counting a batch being delivered.
    #[cfg(test)]
    fn queued(&self) -> usize {
        self.state.lock().map(|state| state.queued).unwrap_or(0)
    }
}

/// Delivers a queue's batches with `send`, one at a time, until the queue is
/// closed; `failed` is called for a failed batch an entry asked to have
/// reported (`Ack::Notify`).
///
/// Runs on a thread of its own, so nothing that pushes ever waits for a
/// delivery - only, past `capacity`, for room.
pub(crate) fn deliver(
    queue: &InputQueue,
    mut send: impl FnMut(&[u8]) -> Result<(), String>,
    failed: impl Fn(),
) {
    while let Some(batch) = queue.take() {
        let outcome = send(&batch.bytes);
        if batch.finish(&outcome) {
            failed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    fn waiter() -> (Ack, mpsc::Receiver<Result<(), String>>) {
        let (reply, outcome) = mpsc::sync_channel(1);
        (Ack::Wait(reply), outcome)
    }

    #[test]
    fn everything_waiting_is_taken_together_in_order() {
        let queue = InputQueue::new(1024, 1024);
        for chunk in [&b"ab"[..], b"c", b"", b"\x1b[A", b"\xff\x00"] {
            queue.push(chunk.to_vec(), Ack::Notify).unwrap();
        }
        let batch = queue.take().unwrap();
        assert_eq!(batch.bytes, b"abc\x1b[A\xff\x00");
        assert_eq!(batch.acks.len(), 4, "the empty entry is not queued");
        assert_eq!(queue.queued(), 0);
    }

    #[test]
    fn a_batch_stops_at_its_limit_on_an_entry_boundary() {
        let queue = InputQueue::new(1024, 4);
        for chunk in [&b"ab"[..], b"cd", b"e", b"0123456789", b"f"] {
            queue.push(chunk.to_vec(), Ack::Notify).unwrap();
        }
        let taken: Vec<Vec<u8>> = (0..4).map(|_| queue.take().unwrap().bytes).collect();
        // Never split, never joined past the limit - except an entry larger
        // than a batch, which goes alone.
        assert_eq!(
            taken,
            vec![
                b"abcd".to_vec(),
                b"e".to_vec(),
                b"0123456789".to_vec(),
                b"f".to_vec()
            ]
        );
    }

    #[test]
    fn a_full_queue_makes_the_pusher_wait_and_drops_nothing() {
        let queue = Arc::new(InputQueue::new(4, 4));
        queue.push(b"abcd".to_vec(), Ack::Notify).unwrap();
        let pusher = {
            let queue = Arc::clone(&queue);
            thread::spawn(move || {
                let started = Instant::now();
                queue.push(b"ef".to_vec(), Ack::Notify).unwrap();
                started.elapsed()
            })
        };
        thread::sleep(Duration::from_millis(150));
        assert_eq!(queue.queued(), 4, "the second push is still waiting");
        assert_eq!(queue.take().unwrap().bytes, b"abcd");
        let waited = pusher.join().unwrap();
        assert!(waited >= Duration::from_millis(100), "{waited:?}");
        assert_eq!(queue.take().unwrap().bytes, b"ef");
    }

    #[test]
    fn an_entry_bigger_than_the_queue_gets_in_once_it_is_empty() {
        let queue = InputQueue::new(4, 4);
        queue.push(b"0123456789".to_vec(), Ack::Notify).unwrap();
        assert_eq!(queue.take().unwrap().bytes, b"0123456789");
    }

    #[test]
    fn closing_fails_what_waits_and_wakes_everybody() {
        let queue = Arc::new(InputQueue::new(2, 2));
        let (ack, outcome) = waiter();
        queue.push(b"ab".to_vec(), ack).unwrap();
        let pusher = {
            let queue = Arc::clone(&queue);
            thread::spawn(move || queue.push(b"cd".to_vec(), Ack::Notify))
        };
        thread::sleep(Duration::from_millis(50));
        queue.close();
        assert_eq!(pusher.join().unwrap(), Err(Closed));
        assert!(outcome.recv().unwrap().is_err());
        assert!(queue.take().is_none());
        assert_eq!(queue.push(b"x".to_vec(), Ack::Notify), Err(Closed));
        queue.close();

        // A worker waiting for input returns once the queue closes.
        let queue = Arc::new(InputQueue::new(8, 8));
        let worker = {
            let queue = Arc::clone(&queue);
            thread::spawn(move || deliver(&queue, |_| Ok(()), || {}))
        };
        thread::sleep(Duration::from_millis(50));
        queue.close();
        worker.join().unwrap();
    }

    #[test]
    fn a_failed_batch_is_reported_once_and_to_every_waiter() {
        let queue = InputQueue::new(64, 64);
        let (first, first_outcome) = waiter();
        queue.push(b"a".to_vec(), first).unwrap();
        queue.push(b"b".to_vec(), Ack::Notify).unwrap();
        queue.push(b"c".to_vec(), Ack::Notify).unwrap();
        let batch = queue.take().unwrap();
        assert!(batch.finish(&Err("no".to_owned())));
        assert_eq!(first_outcome.recv().unwrap(), Err("no".to_owned()));

        let (ack, outcome) = waiter();
        queue.push(b"d".to_vec(), ack).unwrap();
        queue.push(b"e".to_vec(), Ack::Notify).unwrap();
        assert!(!queue.take().unwrap().finish(&Ok(())));
        assert_eq!(outcome.recv().unwrap(), Ok(()));
    }

    /// The point of the queue: a burst typed while deliveries are slow costs
    /// a few of them, and what arrives is exactly what was typed.
    #[test]
    fn a_burst_typed_during_slow_deliveries_is_coalesced_exactly() {
        let queue = Arc::new(InputQueue::new(CAPACITY, 12 * 1024));
        let sent = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        let failures = Arc::new(Mutex::new(0));
        let worker = {
            let queue = Arc::clone(&queue);
            let sent = Arc::clone(&sent);
            let failures = Arc::clone(&failures);
            thread::spawn(move || {
                deliver(
                    &queue,
                    |bytes| {
                        // A process start, at its slowest-but-ordinary.
                        thread::sleep(Duration::from_millis(40));
                        sent.lock().unwrap().push(bytes.to_vec());
                        Ok(())
                    },
                    || *failures.lock().unwrap() += 1,
                )
            })
        };
        let typed: Vec<u8> = (0..200_u32)
            .map(|at| u8::try_from(at % 251).unwrap())
            .collect();
        let started = Instant::now();
        for byte in &typed {
            queue.push(vec![*byte], Ack::Notify).unwrap();
            thread::sleep(Duration::from_millis(1));
        }
        let pushing = started.elapsed();
        // A waiting push marks the end: it is delivered after all the rest.
        let (ack, outcome) = waiter();
        queue.push(b"!".to_vec(), ack).unwrap();
        outcome.recv().unwrap().unwrap();
        queue.close();
        worker.join().unwrap();

        let sent = sent.lock().unwrap();
        let joined: Vec<u8> = sent.concat();
        assert_eq!(&joined[..typed.len()], &typed[..]);
        assert_eq!(&joined[typed.len()..], b"!");
        // One delivery per 40 ms of typing, give or take, rather than 200.
        let bound = usize::try_from(pushing.as_millis() / 40).unwrap() + 4;
        assert!(
            sent.len() <= bound,
            "{} deliveries for 200 keys typed over {pushing:?}",
            sent.len()
        );
        assert_eq!(*failures.lock().unwrap(), 0);
    }

    /// A stand-in for pairmux that records each invocation's arguments, one
    /// line per process, and answers like a successful `send`.
    fn stub_pairmux(dir: &std::path::Path) -> std::path::PathBuf {
        #[cfg(windows)]
        {
            let stub = dir.join("pairmux.cmd");
            std::fs::write(
                &stub,
                "@echo off\r\necho %*>>\"%~dp0calls.log\"\r\necho {\"ok\":true}\r\n",
            )
            .unwrap();
            stub
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let stub = dir.join("pairmux");
            std::fs::write(
                &stub,
                "#!/bin/sh\necho \"$@\" >> \"$(dirname \"$0\")/calls.log\"\necho '{\"ok\":true}'\n",
            )
            .unwrap();
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            stub
        }
    }

    /// Each recorded `send`'s bytes, decoded from its `--hex` arguments.
    fn sends(dir: &std::path::Path) -> Vec<Vec<u8>> {
        let log = std::fs::read_to_string(dir.join("calls.log")).unwrap_or_default();
        log.lines()
            .map(|line| {
                let words: Vec<&str> = line.split_whitespace().collect();
                let hex = words.iter().position(|word| *word == "--hex").unwrap();
                assert_eq!(words[hex - 2], "send", "{line}");
                words[hex + 1..]
                    .iter()
                    .flat_map(|word| {
                        assert!(word.len() <= 2 * 4096, "an argument over SEND_CHUNK");
                        (0..word.len())
                            .step_by(2)
                            .map(|at| u8::from_str_radix(&word[at..at + 2], 16).unwrap())
                    })
                    .collect()
            })
            .collect()
    }

    /// The whole path a page's keystrokes take, through real `pairmux send`
    /// processes - a stand-in that counts them: 200 keys arriving together
    /// cost a few processes, not 200, a paste is cut only at `SEND_BATCH`,
    /// and what the processes were given is exactly what was typed, in order.
    #[test]
    fn typing_costs_a_few_sends_and_delivers_the_exact_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let binary = stub_pairmux(temp.path());
        let mux = crate::remote::mux::Mux::for_session("claude-STUBSEND01", temp.path()).unwrap();
        let queue = Arc::new(InputQueue::new(CAPACITY, crate::remote::mux::SEND_BATCH));
        let worker = {
            let queue = Arc::clone(&queue);
            let binary = binary.clone();
            thread::spawn(move || {
                deliver(
                    &queue,
                    |bytes| mux.send(&binary, bytes).map_err(|error| error.to_string()),
                    || panic!("a delivery failed"),
                )
            })
        };
        // Every byte value, as separate keystrokes.
        let typed: Vec<u8> = (0..200_u32)
            .map(|at| u8::try_from((at * 37) % 256).unwrap())
            .collect();
        for byte in &typed {
            queue.push(vec![*byte], Ack::Notify).unwrap();
        }
        let (ack, outcome) = waiter();
        queue.push(Vec::new(), Ack::Notify).unwrap();
        queue.push(b"\r".to_vec(), ack).unwrap();
        outcome.recv().unwrap().unwrap();
        let typing = sends(temp.path());
        let mut expected = typed.clone();
        expected.push(b'\r');
        assert_eq!(typing.concat(), expected);
        assert!(typing.len() <= 4, "{} sends for 201 keys", typing.len());

        // A paste bigger than one process carries. Not through a batch file:
        // cmd.exe stops at 8191 characters, where pairmux itself does not.
        if cfg!(windows) {
            queue.close();
            worker.join().unwrap();
            return;
        }
        std::fs::remove_file(temp.path().join("calls.log")).unwrap();
        let pasted: Vec<u8> = (0..30_000_u32)
            .map(|at| u8::try_from(at % 253).unwrap())
            .collect();
        let (ack, outcome) = waiter();
        queue.push(pasted.clone(), ack).unwrap();
        outcome.recv().unwrap().unwrap();
        let pasting = sends(temp.path());
        assert_eq!(pasting.concat(), pasted);
        assert_eq!(
            pasting.iter().map(Vec::len).collect::<Vec<_>>(),
            [12_288, 12_288, 5_424]
        );

        queue.close();
        worker.join().unwrap();
    }
}
