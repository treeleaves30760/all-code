//! Delivering one session's output to every attached viewer.
//!
//! The rule this module exists to enforce: **a slow viewer must never slow
//! the agent down.** The pty reader thread is the one thing in a session that
//! cannot be allowed to block - on Windows a ConPTY whose output pipe stops
//! draining can deadlock at teardown, and on every platform a stalled phone
//! would otherwise apply backpressure all the way to the child process.
//!
//! So every subscriber gets a bounded queue and output is offered with
//! `try_send`. A queue that is full drops the frame and sets the
//! subscriber's `lagging` flag; the subscriber's own thread notices, clears
//! it, and asks for a fresh screen snapshot instead of the delta it missed.
//! Dropping output is correct here: a terminal's current screen is the truth,
//! and a snapshot is both smaller and more useful than a replayed backlog.
//!
//! One slot more than `QUEUE_DEPTH` is kept free of output, for `Close`. A
//! viewer that is told the session is over - or that its own peer has gone -
//! must hear it even when its queue is full of output, because nothing else
//! wakes the thread draining that queue: those threads sleep on the queue
//! alone, with no clock behind them.
//!
//! LOCK ORDER, and the reason it is written down: a broadcast copies the
//! subscriber handles out under a short lock and sends OUTSIDE it. Nothing
//! in this module may hold the fanout lock while touching a session's
//! terminal state, or two threads doing the same in the other order deadlock.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};

/// How many frames a viewer may fall behind before it is told to resync.
/// Deep enough to absorb a burst of scrollback, shallow enough that a dead
/// connection is noticed within a screenful.
pub(crate) const QUEUE_DEPTH: usize = 512;

/// One message on its way to a viewer.
#[derive(Debug)]
pub(crate) enum Frame {
    /// A pre-encoded binary frame (see `wire::encode_binary`).
    Binary(Vec<u8>),
    /// A JSON control frame.
    Text(String),
    /// Nothing to write: look at the lagging flag again. See `fell_behind`.
    Nudge,
    /// The session is over; the writer should close the socket.
    Close,
}

/// The sending half held by the fanout, plus the flag the receiving thread
/// reads to discover it missed something.
#[derive(Debug)]
pub(crate) struct Subscriber {
    id: u64,
    tx: SyncSender<Arc<Frame>>,
    lagging: AtomicBool,
    /// Output frames offered and not yet taken. Never more than
    /// `QUEUE_DEPTH`, so the queue always has room for one `Close`.
    queued: Arc<AtomicUsize>,
}

impl Subscriber {
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// Tells this viewer's own thread to finish, after whatever is already
    /// queued for it. Never blocks, and is heard even when the queue is full
    /// of output: the slot it uses is kept for it. Telling a viewer twice, or
    /// one that has already gone, is harmless.
    pub(crate) fn close(&self) {
        let _ = self.tx.try_send(Arc::new(Frame::Close));
    }

    /// Offers one frame. Output counts against `QUEUE_DEPTH`; `Close` does
    /// not.
    fn offer(&self, frame: &Arc<Frame>) -> Result<(), TrySendError<()>> {
        if matches!(**frame, Frame::Close) {
            return self
                .tx
                .try_send(Arc::clone(frame))
                .map_err(|error| match error {
                    TrySendError::Full(_) => TrySendError::Full(()),
                    TrySendError::Disconnected(_) => TrySendError::Disconnected(()),
                });
        }
        if self.queued.fetch_add(1, Ordering::AcqRel) >= QUEUE_DEPTH {
            self.queued.fetch_sub(1, Ordering::AcqRel);
            return Err(TrySendError::Full(()));
        }
        self.tx.try_send(Arc::clone(frame)).map_err(|error| {
            self.queued.fetch_sub(1, Ordering::AcqRel);
            match error {
                TrySendError::Full(_) => TrySendError::Full(()),
                TrySendError::Disconnected(_) => TrySendError::Disconnected(()),
            }
        })
    }

    /// Notes that a frame was dropped, and sees to it that the viewer looks.
    ///
    /// It may have emptied its queue since the offer failed, and be asleep on
    /// it with the flag unseen until the agent next writes. A queue that is
    /// still full wakes it without the nudge.
    fn fell_behind(&self) {
        self.lagging.store(true, Ordering::Release);
        let _ = self.offer(&Arc::new(Frame::Nudge));
    }

    /// Takes the lagging flag, clearing it. A `true` means this viewer
    /// missed output and needs a snapshot rather than the next delta.
    pub(crate) fn take_lagging(&self) -> bool {
        self.lagging.swap(false, Ordering::AcqRel)
    }
}

/// A viewer's end of the fanout: the queue to drain and the handle whose
/// lagging flag it must check.
pub(crate) struct Subscription {
    pub(crate) rx: Feed,
    pub(crate) handle: Arc<Subscriber>,
}

/// The receiving end of one viewer's queue. Taking a frame through it is what
/// frees the frame's place in the queue, so it is the only way to read one.
#[derive(Debug)]
pub(crate) struct Feed {
    rx: Receiver<Arc<Frame>>,
    queued: Arc<AtomicUsize>,
}

impl Feed {
    fn taken(&self, frame: Arc<Frame>) -> Arc<Frame> {
        if !matches!(*frame, Frame::Close) {
            self.queued.fetch_sub(1, Ordering::AcqRel);
        }
        frame
    }

    /// Waits for the next frame; `Err` once every sender has gone.
    pub(crate) fn recv(&self) -> Result<Arc<Frame>, RecvError> {
        self.rx.recv().map(|frame| self.taken(frame))
    }

    #[cfg(all(test, unix))]
    pub(crate) fn recv_timeout(
        &self,
        wait: std::time::Duration,
    ) -> Result<Arc<Frame>, std::sync::mpsc::RecvTimeoutError> {
        self.rx.recv_timeout(wait).map(|frame| self.taken(frame))
    }

    #[cfg(test)]
    pub(crate) fn try_recv(&self) -> Result<Arc<Frame>, std::sync::mpsc::TryRecvError> {
        self.rx.try_recv().map(|frame| self.taken(frame))
    }

    /// Every frame queued right now, without waiting.
    #[cfg(test)]
    pub(crate) fn try_iter(&self) -> impl Iterator<Item = Arc<Frame>> + '_ {
        std::iter::from_fn(|| self.try_recv().ok())
    }
}

/// Something a viewer's thread can wait on for frames: a viewer's `Feed`, or
/// a bare channel in tests.
pub(crate) trait Frames: Send + 'static {
    /// The next frame, waiting for it; `None` once nothing can arrive.
    fn next_frame(&self) -> Option<Arc<Frame>>;
}

impl Frames for Feed {
    fn next_frame(&self) -> Option<Arc<Frame>> {
        self.recv().ok()
    }
}

impl Frames for Receiver<Arc<Frame>> {
    fn next_frame(&self) -> Option<Arc<Frame>> {
        self.recv().ok()
    }
}

#[derive(Debug, Default)]
pub(crate) struct Fanout {
    subscribers: Mutex<Vec<Arc<Subscriber>>>,
    next_id: AtomicU64,
}

impl Fanout {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn subscribe(&self) -> Subscription {
        // One more than the output it may hold: the slot `Close` is kept.
        let (tx, rx) = sync_channel(QUEUE_DEPTH + 1);
        let queued = Arc::new(AtomicUsize::new(0));
        let handle = Arc::new(Subscriber {
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            tx,
            lagging: AtomicBool::new(false),
            queued: Arc::clone(&queued),
        });
        if let Ok(mut subscribers) = self.subscribers.lock() {
            subscribers.push(Arc::clone(&handle));
        }
        Subscription {
            rx: Feed { rx, queued },
            handle,
        }
    }

    pub(crate) fn unsubscribe(&self, id: u64) {
        if let Ok(mut subscribers) = self.subscribers.lock() {
            subscribers.retain(|subscriber| subscriber.id != id);
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.subscribers.lock().map_or(0, |list| list.len())
    }

    /// Offers `frame` to every viewer, never blocking. A viewer whose queue
    /// is full is marked lagging and skipped; one whose receiver is gone is
    /// dropped from the list. `Close` always finds room (see the module
    /// note), so a lagging viewer still learns the session is over.
    pub(crate) fn broadcast(&self, frame: Frame) {
        let frame = Arc::new(frame);
        // Copied out under a short lock; the sends happen with the lock
        // released. See the lock-order note at the top of this module.
        let targets: Vec<Arc<Subscriber>> = match self.subscribers.lock() {
            Ok(subscribers) => subscribers.clone(),
            Err(_) => return,
        };

        let mut dead = Vec::new();
        for subscriber in targets {
            match subscriber.offer(&frame) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => subscriber.fell_behind(),
                Err(TrySendError::Disconnected(_)) => dead.push(subscriber.id),
            }
        }

        if !dead.is_empty()
            && let Ok(mut subscribers) = self.subscribers.lock()
        {
            subscribers.retain(|subscriber| !dead.contains(&subscriber.id));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(frame: &Frame) -> &str {
        match frame {
            Frame::Text(value) => value,
            other => panic!("expected text, got {other:?}"),
        }
    }

    #[test]
    fn a_broadcast_reaches_every_subscriber() {
        let fanout = Fanout::new();
        let first = fanout.subscribe();
        let second = fanout.subscribe();

        fanout.broadcast(Frame::Text("hello".to_owned()));

        assert_eq!(text(&first.rx.recv().unwrap()), "hello");
        assert_eq!(text(&second.rx.recv().unwrap()), "hello");
    }

    #[test]
    fn a_full_queue_marks_the_subscriber_lagging_instead_of_blocking() {
        // The property the pty reader depends on: broadcast returns even
        // when a viewer has stopped reading entirely.
        let fanout = Fanout::new();
        let stalled = fanout.subscribe();

        for index in 0..QUEUE_DEPTH + 10 {
            fanout.broadcast(Frame::Text(format!("{index}")));
        }

        assert!(stalled.handle.take_lagging());
        // And taking it clears it, so one missed burst asks for one resync.
        assert!(!stalled.handle.take_lagging());
    }

    /// The offer fails, the viewer empties its queue and goes to sleep, and
    /// only then is the flag set. Without something to read the viewer would
    /// show an old screen until the agent wrote again.
    #[test]
    fn a_viewer_that_emptied_its_queue_before_the_flag_was_set_is_woken() {
        let fanout = Fanout::new();
        let viewer = fanout.subscribe();
        viewer.handle.fell_behind();
        assert!(matches!(*viewer.rx.try_recv().unwrap(), Frame::Nudge));
        assert!(viewer.handle.take_lagging());
        assert!(viewer.rx.try_recv().is_err());
    }

    #[test]
    fn a_lagging_subscriber_does_not_stop_a_healthy_one() {
        let fanout = Fanout::new();
        let stalled = fanout.subscribe();
        let healthy = fanout.subscribe();
        for index in 0..QUEUE_DEPTH + 10 {
            fanout.broadcast(Frame::Text(format!("{index}")));
            // The healthy viewer drains as it goes.
            let _ = healthy.rx.try_recv();
        }

        assert!(stalled.handle.take_lagging());
        assert_eq!(fanout.len(), 2, "neither subscriber was dropped");
    }

    #[test]
    fn a_dropped_receiver_is_removed_from_the_list() {
        let fanout = Fanout::new();
        let subscription = fanout.subscribe();
        assert_eq!(fanout.len(), 1);

        drop(subscription);
        fanout.broadcast(Frame::Text("anyone there".to_owned()));

        assert_eq!(fanout.len(), 0);
    }

    #[test]
    fn close_is_heard_by_a_viewer_whose_queue_is_full() {
        // Nothing else wakes a viewer's thread: it sleeps on its queue alone.
        // A `Close` dropped because the queue was full would leave it asleep
        // after it had drained everything else.
        let fanout = Fanout::new();
        let stalled = fanout.subscribe();
        for index in 0..QUEUE_DEPTH + 10 {
            fanout.broadcast(Frame::Text(format!("{index}")));
        }
        fanout.broadcast(Frame::Close);
        let frames: Vec<_> = stalled.rx.try_iter().collect();
        assert_eq!(frames.len(), QUEUE_DEPTH + 1);
        assert!(matches!(*frames[QUEUE_DEPTH], Frame::Close));
    }

    #[test]
    fn a_viewer_told_to_close_hears_it_after_its_queued_output() {
        let fanout = Fanout::new();
        let viewer = fanout.subscribe();
        for index in 0..QUEUE_DEPTH {
            fanout.broadcast(Frame::Text(format!("{index}")));
        }
        viewer.handle.close();
        // Twice is harmless.
        viewer.handle.close();
        let frames: Vec<_> = viewer.rx.try_iter().collect();
        assert_eq!(frames.len(), QUEUE_DEPTH + 1);
        assert!(matches!(*frames[QUEUE_DEPTH], Frame::Close));
    }

    #[test]
    fn taking_output_makes_room_for_more() {
        // The count of queued output follows what is taken, so a viewer that
        // keeps up is never marked lagging however much passes through.
        let fanout = Fanout::new();
        let viewer = fanout.subscribe();
        for round in 0..4 {
            for index in 0..QUEUE_DEPTH {
                fanout.broadcast(Frame::Text(format!("{round}-{index}")));
            }
            assert_eq!(viewer.rx.try_iter().count(), QUEUE_DEPTH);
        }
        assert!(!viewer.handle.take_lagging());
    }

    #[test]
    fn unsubscribe_removes_only_the_named_subscriber() {
        let fanout = Fanout::new();
        let first = fanout.subscribe();
        let second = fanout.subscribe();

        fanout.unsubscribe(first.handle.id());

        assert_eq!(fanout.len(), 1);
        fanout.broadcast(Frame::Text("still here".to_owned()));
        assert!(first.rx.try_recv().is_err());
        assert_eq!(text(&second.rx.recv().unwrap()), "still here");
    }
}
