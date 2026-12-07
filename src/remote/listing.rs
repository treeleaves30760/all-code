//! The session list, pushed: how every open page learns at once that a
//! session was created, renamed, switched model or mode, resized, gained or
//! lost a viewer, or ended.
//!
//! A page used to learn all of that by asking `GET /api/sessions` every five
//! seconds, so a new session took 2.5 s on average to appear. Now every such
//! change moves one number, the list's generation, and each page's list
//! socket (`/ws?list=1`) wakes on it, builds the list the way the route does,
//! and sends it when it differs from what that page last got. The route stays:
//! it is what the page asks before its socket is up, and what a page falls
//! back to when the socket cannot be had.
//!
//! The generation is also how a page orders the two channels it hears about
//! a card on. A session's own socket sends a `card` frame the moment the card
//! changes, carrying the generation its change took; a list frame carries the
//! generation read before its cards were built. A list frame from before a
//! `card` frame the page already applied is older for that card, and the page
//! keeps the card's fields (`overlayPushedCards`); the change also moved the
//! generation, so a list frame that has it follows within milliseconds.
//!
//! Being told too often is harmless (a list that has not changed is not
//! sent), so anything that might have changed a card says so. Being told too
//! rarely is what the page's slow check over the same socket is for.
//!
//! The same socket tells the page when the page's own folder changed
//! (`web_watch`): one `{"t":"web","rev":"…"}` frame after the first list, and
//! another whenever the folder's revision moves. The folder's generation is
//! woken on the same condition variable as the list's, so a feed waits on one
//! thing for both.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::remote::fanout::{Frame, Frames};
use crate::remote::server::Registry;
use crate::remote::web_watch::{Subscription, WebWatch};

/// A number that grows whenever a card in the list may have changed, and a
/// way to wait for it to.
#[derive(Debug, Default)]
pub(crate) struct ListSignal {
    generation: Mutex<u64>,
    moved: Condvar,
}

impl ListSignal {
    /// Says the list may have changed, and wakes every list socket. Returns
    /// the new generation. Call it after the state has changed, never before:
    /// a socket woken by it must build the new card.
    pub(crate) fn bump(&self) -> u64 {
        let Ok(mut generation) = self.generation.lock() else {
            return 0;
        };
        *generation += 1;
        self.moved.notify_all();
        *generation
    }

    pub(crate) fn current(&self) -> u64 {
        self.generation.lock().map_or(0, |generation| *generation)
    }

    /// Wakes every waiter without moving the generation: one of them has
    /// been asked to look again, or to stop. The caller sets what it was
    /// asked first; the waiter checks it under the same lock as the
    /// generation (`wait_past`), which is what makes the wake-up impossible
    /// to miss.
    pub(crate) fn wake_all(&self) {
        let _guard = self.generation.lock();
        self.moved.notify_all();
    }

    /// Waits until the generation is past `seen`, `woken` says so, or
    /// `timeout` passes, and returns the generation then.
    ///
    /// `woken` is checked under the generation's lock, before sleeping and on
    /// every wake-up. A flag set before `wake_all` - which takes that lock to
    /// notify - is therefore either seen here before the wait, or set while
    /// this thread waits, and then its notification reaches it: there is no
    /// gap between the check and the sleep in which it can be lost.
    fn wait_past(&self, seen: u64, timeout: Duration, woken: impl Fn() -> bool) -> u64 {
        let Ok(generation) = self.generation.lock() else {
            return seen;
        };
        match self
            .moved
            .wait_timeout_while(generation, timeout, |generation| {
                *generation == seen && !woken()
            }) {
            Ok((generation, _)) => *generation,
            Err(_) => seen,
        }
    }
}

/// How often a list socket's waiting thread looks whether its page has gone.
/// Only a bound on how long a finished socket's thread lingers; a change in
/// the list wakes it at once.
const CLOSED_CHECK: Duration = Duration::from_secs(5);

/// One page's view of the list: what it was last sent, and whether it asked
/// to be told the list again.
pub(crate) struct ListFeed {
    registry: Arc<Registry>,
    seen: Mutex<Option<u64>>,
    last: Mutex<String>,
    /// The page asked (`{"t":"list"}`): look now even if the generation did
    /// not move. Sent only if it differs from what the page has.
    asked: AtomicBool,
    closed: AtomicBool,
    /// The page's folder, when this feed also says that it changed.
    web: Option<WebFeed>,
}

/// One page's view of the page's folder: which of its generations it was
/// last told of. Holding the subscription is what keeps the watch running.
struct WebFeed {
    watch: Arc<WebWatch>,
    _subscription: Subscription,
    sent: Mutex<Option<u64>>,
}

impl ListFeed {
    /// A feed of the list alone. The server's feeds carry the folder too
    /// (`with_web`); this is the list's own behaviour, for its tests.
    #[cfg(test)]
    pub(crate) fn new(registry: Arc<Registry>) -> Arc<Self> {
        Self::build(registry, None)
    }

    /// A feed that also tells its page when the page's folder changed.
    pub(crate) fn with_web(registry: Arc<Registry>, watch: &Arc<WebWatch>) -> Arc<Self> {
        let web = WebFeed {
            watch: Arc::clone(watch),
            _subscription: watch.subscribe(),
            sent: Mutex::new(None),
        };
        Self::build(registry, Some(web))
    }

    fn build(registry: Arc<Registry>, web: Option<WebFeed>) -> Arc<Self> {
        Arc::new(Self {
            registry,
            seen: Mutex::new(None),
            last: Mutex::new(String::new()),
            asked: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            web,
        })
    }

    /// The page's slow check: compare what it has with the list now, and
    /// look at the page's folder if nothing else is watching it.
    pub(crate) fn ask(&self) {
        if let Some(web) = &self.web {
            web.watch.safety_check();
        }
        self.asked.store(true, Ordering::Release);
        self.registry.list_signal().wake_all();
    }

    /// The page has gone: the waiting thread returns.
    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.registry.list_signal().wake_all();
    }

    /// Whether the page asked for the list or has gone: what, besides a new
    /// generation, ends this feed's wait.
    fn woken(&self) -> bool {
        self.closed.load(Ordering::Acquire)
            || self.asked.load(Ordering::Acquire)
            || self.web.as_ref().is_some_and(|web| {
                let generation = web.watch.generation();
                // Generation 0 is a revision not yet read (`take_web`).
                generation != 0 && web.sent.lock().is_ok_and(|sent| *sent != Some(generation))
            })
    }

    /// The folder frame to send now, if the folder's generation moved since
    /// this page was last told. Only the revision: what the folder holds is
    /// read through `/api/web`, shaped by the page's grade.
    fn take_web(&self) -> Option<String> {
        let web = self.web.as_ref()?;
        let (generation, revision) = web.watch.current();
        // Not read yet: another page's socket, connecting at the same moment,
        // counted itself first and is reading the revision now. Its read moves
        // the generation and wakes this feed, which then sends the real one;
        // a page is never told an empty revision.
        if generation == 0 {
            return None;
        }
        let mut sent = web.sent.lock().ok()?;
        if *sent == Some(generation) {
            return None;
        }
        *sent = Some(generation);
        Some(serde_json::json!({ "t": "web", "rev": revision }).to_string())
    }

    /// The list frame to send now, if the list differs from what this page
    /// was last sent. The generation is read before the cards are built, so
    /// the frame never claims a generation newer than its cards.
    fn take(&self, generation: u64) -> Option<String> {
        let cards = self.registry.cards();
        let body = serde_json::to_string(&cards).ok()?;
        let mut last = self.last.lock().ok()?;
        if *last == body {
            return None;
        }
        let frame = format!(r#"{{"t":"sessions","gen":{generation},"sessions":{body}}}"#);
        *last = body;
        Some(frame)
    }
}

impl Frames for Arc<ListFeed> {
    /// Waits for the list to change (or for the page to ask), and returns
    /// the frame that says how. The first call answers at once: a page that
    /// just connected, or reconnected, is sent the whole list before anything
    /// else, which is what makes a dropped connection converge.
    fn next_frame(&self) -> Option<Arc<Frame>> {
        let signal = self.registry.list_signal();
        loop {
            if self.closed.load(Ordering::Acquire) {
                return None;
            }
            let generation = signal.current();
            let seen = self.seen.lock().ok().and_then(|seen| *seen);
            let asked = self.asked.swap(false, Ordering::AcqRel);
            if seen != Some(generation) || asked {
                if let Ok(mut slot) = self.seen.lock() {
                    *slot = Some(generation);
                }
                if let Some(frame) = self.take(generation) {
                    return Some(Arc::new(Frame::Text(frame)));
                }
                continue;
            }
            // After the list, so a page that just connected is sent the list
            // first, as before, and then the folder's revision.
            if let Some(frame) = self.take_web() {
                return Some(Arc::new(Frame::Text(frame)));
            }
            signal.wait_past(generation, CLOSED_CHECK, || self.woken());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn a_bump_wakes_a_waiter_at_once_and_returns_the_new_generation() {
        let signal = Arc::new(ListSignal::default());
        let waiter = {
            let signal = Arc::clone(&signal);
            std::thread::spawn(move || {
                let started = Instant::now();
                let generation = signal.wait_past(0, Duration::from_secs(30), || false);
                (generation, started.elapsed())
            })
        };
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(signal.bump(), 1);
        let (generation, waited) = waiter.join().unwrap();
        assert_eq!(generation, 1);
        assert!(waited < Duration::from_secs(5), "woke after {waited:?}");
        // Already past: no wait at all.
        assert_eq!(signal.wait_past(0, Duration::from_secs(30), || false), 1);
    }

    #[test]
    fn a_feed_sends_the_list_at_once_then_only_when_it_changes() {
        let registry = Arc::new(Registry::default());
        let feed = ListFeed::new(Arc::clone(&registry));
        let first = feed.next_frame().expect("the list on connect");
        let Frame::Text(text) = &*first else {
            panic!("expected text")
        };
        let value: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(value["t"], "sessions");
        assert_eq!(value["gen"], 0);
        assert_eq!(value["sessions"], serde_json::json!([]));

        // A bump with nothing changed sends nothing; a close ends the wait.
        let waiter = {
            let feed = Arc::clone(&feed);
            std::thread::spawn(move || feed.next_frame().is_none())
        };
        registry.list_signal().bump();
        feed.ask();
        std::thread::sleep(Duration::from_millis(50));
        let started = Instant::now();
        feed.close();
        assert!(waiter.join().unwrap(), "a closed feed returns None");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    fn text(frame: Option<Arc<Frame>>) -> serde_json::Value {
        let frame = frame.expect("a frame");
        let Frame::Text(text) = &*frame else {
            panic!("expected text")
        };
        serde_json::from_str(text).unwrap()
    }

    /// A page is sent the list, then the folder's revision; then a frame
    /// whenever the folder changes, and nothing else.
    #[test]
    fn a_feed_with_the_folder_sends_its_revision_after_the_list_and_on_each_change() {
        use crate::remote::web::WebDir;
        use crate::remote::web_watch::{Mode, WebWatch};

        let temp = tempfile::tempdir().unwrap();
        let web = WebDir::new(temp.path());
        web.scaffold().unwrap();
        let registry = Arc::new(Registry::default());
        let watch = WebWatch::with_mode(web.clone(), registry.list_signal_shared(), Mode::Stat);
        let feed = ListFeed::with_web(Arc::clone(&registry), &watch);
        assert_eq!(text(feed.next_frame())["t"], "sessions");
        let first = text(feed.next_frame());
        assert_eq!(first["t"], "web");
        assert_eq!(first["rev"], web.revision());
        assert_eq!(
            first.as_object().unwrap().len(),
            2,
            "the revision only: {first}"
        );

        let waiter = {
            let feed = Arc::clone(&feed);
            std::thread::spawn(move || {
                let started = Instant::now();
                (text(feed.next_frame()), started.elapsed())
            })
        };
        std::thread::sleep(Duration::from_millis(50));
        std::fs::write(web.root().join("settings.json"), r#"{"theme":"paper"}"#).unwrap();
        assert!(watch.check());
        let (frame, waited) = waiter.join().unwrap();
        assert_eq!(frame["t"], "web");
        assert_eq!(frame["rev"], web.revision());
        assert!(waited < Duration::from_secs(4), "woke after {waited:?}");
        feed.close();
        assert!(feed.next_frame().is_none());
    }

    /// Two pages connecting at once: the second subscribes while the first
    /// has counted itself but not yet read the folder's revision. The second
    /// must not be told the unread (empty) revision; it is told the real one
    /// the moment the first's read lands.
    #[test]
    fn a_page_connecting_while_the_revision_is_first_read_is_never_told_an_empty_one() {
        use crate::remote::web::WebDir;
        use crate::remote::web_watch::{Mode, WebWatch};

        let temp = tempfile::tempdir().unwrap();
        let web = WebDir::new(temp.path());
        web.scaffold().unwrap();
        let registry = Arc::new(Registry::default());
        let watch = WebWatch::with_mode(web.clone(), registry.list_signal_shared(), Mode::Stat);
        watch.count_without_reading();
        let feed = ListFeed::with_web(Arc::clone(&registry), &watch);
        assert_eq!(text(feed.next_frame())["t"], "sessions");
        let waiter = {
            let feed = Arc::clone(&feed);
            std::thread::spawn(move || text(feed.next_frame()))
        };
        std::thread::sleep(Duration::from_millis(100));
        watch.finish_first_read();
        let frame = waiter.join().unwrap();
        assert_eq!(frame["t"], "web");
        assert_eq!(frame["rev"], web.revision(), "told {frame}");
        feed.close();
    }

    /// The wake-up condition is part of what the wait checks under its lock,
    /// so one raised before the waiter gets there - between its look at the
    /// flags and its sleep - is not slept through for the full timeout.
    #[test]
    fn a_wake_up_raised_before_the_wait_is_not_missed() {
        let signal = ListSignal::default();
        let raised = AtomicBool::new(true);
        let started = Instant::now();
        let generation = signal.wait_past(0, Duration::from_secs(30), || {
            raised.load(Ordering::Acquire)
        });
        assert_eq!(generation, 0);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    /// The same through a feed: the page asks, or goes, after the feed looked
    /// at its flags and before it waits. Reproduced by raising the flag with
    /// no notification at all - the waiter must find it under the lock.
    #[test]
    fn a_feed_finds_an_ask_or_a_close_raised_before_it_waits() {
        let registry = Arc::new(Registry::default());
        let feed = ListFeed::new(Arc::clone(&registry));
        feed.next_frame().expect("the list on connect");
        let signal = registry.list_signal();
        let generation = signal.current();
        let woken = || feed.woken();

        // Asked, without a wake-up.
        feed.asked.store(true, Ordering::Release);
        let started = Instant::now();
        signal.wait_past(generation, Duration::from_secs(30), woken);
        assert!(started.elapsed() < Duration::from_secs(1));
        // Gone, again without a wake-up: the feed ends at once instead of
        // after `CLOSED_CHECK`.
        feed.asked.store(false, Ordering::Release);
        feed.closed.store(true, Ordering::Release);
        let started = Instant::now();
        signal.wait_past(generation, Duration::from_secs(30), woken);
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(feed.next_frame().is_none());
    }
}
