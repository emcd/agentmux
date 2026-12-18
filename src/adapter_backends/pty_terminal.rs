//! Pty terminal machinery: the bounded feed from the child's
//! master, the `!Send` libghostty-vt terminal rendering thread,
//! and the shared snapshot cache the poll path reads without
//! waiting.
//!
//! The reader applies backpressure to the child when the terminal
//! lags (bounded channel, never unbounded allocation), the
//! terminal batch-drains queued chunks before rendering once,
//! and snapshot nudges coalesce to at most one queued job. A
//! render is presented as current only when it succeeded, is
//! recent, and includes every chunk queued so far — lagging
//! output is never dressed as current.

use std::io::Write;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

/// Tail window cap for one snapshot poll.
const SNAPSHOT_TAIL_LINES: usize = 200;

/// A terminal job: feed child output, or refresh the shared
/// snapshot now (a wake-up hint, not a rendezvous — the poller
/// reads the shared snapshot without waiting for it).
pub(crate) enum TerminalJob {
    Feed(Vec<u8>),
    Snapshot,
}

/// The terminal's latest rendered tail plus the outcome of the
/// most recent render attempt. The poll path reads this under a
/// nonblocking lock: it never waits for the terminal thread.
/// Freshness is the latest render's success and recency — never a
/// thread heartbeat: a failed render revokes freshness even though
/// the previous snapshot was good, and a thread that merely idles
/// does not renew it.
pub(crate) struct SnapshotCache {
    lines: Vec<String>,
    last_render_ok: bool,
    last_render_at: Option<Instant>,
    /// Feed chunks included in the latest successful render.
    published_through: u64,
}

impl SnapshotCache {
    pub(crate) fn new() -> Self {
        Self {
            lines: Vec::new(),
            last_render_ok: false,
            last_render_at: None,
            published_through: 0,
        }
    }

    /// Records a successful render: new content, fresh now, with
    /// the feed position it includes.
    pub(crate) fn record_ok(&mut self, lines: Vec<String>, through: u64) {
        self.lines = lines;
        self.last_render_ok = true;
        self.last_render_at = Some(Instant::now());
        self.published_through = through;
    }

    /// Records a failed render: previous content is retained for
    /// diagnosis but is no longer fresh, however recently it was
    /// rendered successfully.
    pub(crate) fn record_err(&mut self) {
        self.last_render_ok = false;
        self.last_render_at = Some(Instant::now());
    }

    /// The lines iff the latest render succeeded within the
    /// freshness window AND includes every chunk the reader has
    /// queued (`queued_total`): output still in the feed backlog
    /// is lagging output, never presented as current.
    pub(crate) fn fresh_lines(&self, queued_total: u64) -> Option<&[String]> {
        if !self.last_render_ok || self.published_through != queued_total {
            return None;
        }
        let at = self.last_render_at?;
        if at.elapsed() < Duration::from_secs(2) {
            Some(&self.lines)
        } else {
            None
        }
    }
}

/// Publishes one completed render into the shared cache. The
/// terminal thread acquires the lock blocking: a completed result
/// is never dropped because a poller happened to hold the lock in
/// the same instant (pollers stay nonblocking via `try_lock` and
/// read not-yet instead).
fn publish_render(
    snapshot: &Mutex<SnapshotCache>,
    result: Result<Vec<String>, ()>,
    published_through: u64,
) {
    let mut cache = snapshot
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match result {
        Ok(lines) => cache.record_ok(lines, published_through),
        Err(()) => cache.record_err(),
    }
}

/// Pumps master bytes into the terminal and answers snapshots on
/// the terminal's own thread.
pub(crate) fn run_reader(
    mut reader: Box<dyn std::io::Read + Send>,
    feed: mpsc::SyncSender<TerminalJob>,
    queued: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
    child_exited: Arc<AtomicBool>,
) {
    let mut buf = vec![0u8; 4096];
    while !shutdown.load(Ordering::Acquire) {
        match std::io::Read::read(&mut reader, &mut buf) {
            Ok(0) => {
                child_exited.store(true, Ordering::Release);
                break;
            },
            Ok(n) => {
                // Bounded handoff: blocks when the terminal lags,
                // applying backpressure to the child instead of
                // allocating without bound. A dead terminal drops
                // the receiver and the send fails; teardown kills
                // the child, which frees any writer the terminal
                // thread is parked behind, so the queue drains and
                // the loop reaches its shutdown check.
                //
                // Accounting BEFORE visibility: the queued count
                // is published before the chunk enters the channel,
                // so a poll landing while this send is blocked (or
                // merely in flight) sees queued > published and
                // reads not-yet — never the previous render dressed
                // as current. A failed send never entered the
                // channel, so it rolls the count back.
                queued.fetch_add(1, Ordering::AcqRel);
                if feed.send(TerminalJob::Feed(buf[..n].to_vec())).is_err() {
                    queued.fetch_sub(1, Ordering::AcqRel);
                    break;
                }
            },
            Err(_) => {
                child_exited.store(true, Ordering::Release);
                break;
            },
        }
    }
}

/// Owns the `!Send` terminal: feeds child output and publishes
/// rendered tails into the shared snapshot. Terminal-initiated
/// writes (device-attribute replies and friends) go back to the
/// child through the shared master writer, using the same handler
/// set as the in-process transport.
pub(crate) fn run_terminal(
    feed_rx: mpsc::Receiver<TerminalJob>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    snapshot: Arc<Mutex<SnapshotCache>>,
    snapshot_queued: Arc<AtomicBool>,
    cols: u16,
    rows: u16,
) {
    let mut terminal =
        match libghostty_vt::Terminal::new(libghostty_vt::TerminalOptions {
            cols,
            rows,
            max_scrollback: 10_000,
        }) {
            Ok(terminal) => terminal,
            Err(_) => return,
        };
    crate::pty::transport::runtime::install_handlers(
        &mut terminal,
        writer,
        cols,
        rows,
    );
    let mut fed_since_render = false;
    let mut fed_count: u64 = 0;
    loop {
        match feed_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(job) => {
                // Batch: drain everything already queued before
                // rendering once, instead of formatting per chunk.
                let mut pending = Some(job);
                while let Some(job) = pending.take() {
                    match job {
                        TerminalJob::Feed(bytes) => {
                            terminal.vt_write(&bytes);
                            fed_count += 1;
                            fed_since_render = true;
                        },
                        TerminalJob::Snapshot => {
                            // Clear before rendering: a poll during
                            // the render may legitimately requeue.
                            snapshot_queued.store(false, Ordering::Release);
                            fed_since_render = true;
                        },
                    }
                    pending = feed_rx.try_recv().ok();
                }
            },
            Err(mpsc::RecvTimeoutError::Timeout) => {},
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        // Publish on new bytes and on a nudge only: the latest
        // render's outcome alone decides freshness. Idle loops do
        // not render and do not renew anything — a snapshot that
        // stops being rendered goes stale on its own timestamp,
        // and a failed render revokes freshness immediately
        // without overwriting the last good lines.
        if fed_since_render {
            fed_since_render = false;
            publish_render(&snapshot, render_tail(&mut terminal), fed_count);
        }
    }
}

/// Renders the terminal's plain-text tail, newest last. A render
/// failure is an error, never an empty snapshot: the caller treats
/// it as not-yet so a dead renderer cannot read as fresh-empty.
fn render_tail(
    terminal: &mut libghostty_vt::Terminal<'_, '_>,
) -> Result<Vec<String>, ()> {
    let bytes = match libghostty_vt::fmt::Formatter::new(
        terminal,
        libghostty_vt::fmt::FormatterOptions::new()
            .with_format(libghostty_vt::fmt::Format::Plain)
            .with_trim(true),
    ) {
        Ok(mut formatter) => match formatter.format_alloc(None) {
            Ok(bytes) => bytes.as_ref().to_vec(),
            Err(_) => return Err(()),
        },
        Err(_) => return Err(()),
    };
    let tail = String::from_utf8_lossy(&bytes).to_string();
    let mut lines: Vec<String> = tail
        .lines()
        .rev()
        .take(SNAPSHOT_TAIL_LINES)
        .map(str::to_string)
        .collect();
    lines.reverse();
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_render_revokes_freshness_until_next_success() {
        let mut cache = SnapshotCache::new();
        assert!(cache.fresh_lines(0).is_none(), "never rendered");
        cache.record_ok(vec!["good".to_string()], 1);
        assert_eq!(
            cache.fresh_lines(1),
            Some(["good".to_string()].as_slice())
        );
        assert!(
            cache.fresh_lines(2).is_none(),
            "unrendered backlog never reads as current"
        );
        cache.record_err();
        assert!(
            cache.fresh_lines(1).is_none(),
            "failed render must not present previous content as fresh"
        );
        cache.record_ok(vec!["recovered".to_string()], 2);
        assert_eq!(
            cache.fresh_lines(2),
            Some(["recovered".to_string()].as_slice())
        );
    }

    #[test]
    fn failed_render_publication_waits_for_the_lock() {
        // Publication contention: a completed failed render must
        // never be dropped because a poller held the cache lock.
        // The publisher blocks, then publishes — freshness is
        // revoked the moment the lock frees, not left stale-good.
        let cache = Arc::new(Mutex::new(SnapshotCache::new()));
        {
            let mut held = cache.lock().expect("cache lock");
            held.record_ok(vec!["good".to_string()], 0);
        }
        let held = cache.lock().expect("cache lock held by test");
        let publisher_cache = Arc::clone(&cache);
        let published = std::thread::spawn(move || {
            publish_render(&publisher_cache, Err(()), 0);
        });
        std::thread::sleep(Duration::from_millis(200));
        assert!(
            !published.is_finished(),
            "publisher must wait for the lock, not drop the result"
        );
        drop(held);
        published.join().expect("publisher thread");
        let cache = cache.lock().expect("cache lock");
        assert!(
            cache.fresh_lines(0).is_none(),
            "failed render published under contention revokes freshness"
        );
    }

    /// Reader fake: yields one chunk, then blocks until released
    /// (then reports EOF). Lets the test park the producer thread
    /// at an exact point.
    struct GatedReader {
        state: Arc<(Mutex<bool>, std::sync::Condvar)>,
        yielded: bool,
    }

    impl std::io::Read for GatedReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if !self.yielded {
                self.yielded = true;
                buf[..3].copy_from_slice(b"abc");
                return Ok(3);
            }
            let (lock, released) = &*self.state;
            let mut open = lock.lock().expect("gate lock");
            while !*open {
                open = released.wait(open).expect("gate wait");
            }
            Ok(0)
        }
    }

    #[test]
    fn producer_blocked_mid_send_never_presents_lagging_output_as_fresh() {
        // Producer/poll interleaving control. With a rendezvous
        // (capacity-0) channel and no receiver, the producer
        // accounts the chunk and parks INSIDE send. A poll in
        // that window must read not-yet: the accounting precedes
        // visibility, so queued (1) != published (0). Counting
        // after send would leave queued == published == 0 here
        // and hand the poller the previous render as fresh —
        // the exact lag-as-current failure this pins.
        let shutdown = Arc::new(AtomicBool::new(false));
        let child_exited = Arc::new(AtomicBool::new(false));
        let queued = Arc::new(AtomicU64::new(0));
        let cache = Arc::new(Mutex::new(SnapshotCache::new()));
        {
            let mut held = cache.lock().expect("cache lock");
            held.record_ok(vec!["old".to_string()], 0);
        }
        let (feed_tx, feed_rx) = mpsc::sync_channel::<TerminalJob>(0);
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let producer = std::thread::spawn({
            let queued = Arc::clone(&queued);
            let shutdown = Arc::clone(&shutdown);
            let child_exited = Arc::clone(&child_exited);
            let gate = Arc::clone(&gate);
            move || {
                run_reader(
                    Box::new(GatedReader {
                        state: gate,
                        yielded: false,
                    }),
                    feed_tx,
                    queued,
                    shutdown,
                    child_exited,
                );
            }
        });
        // Wait until the producer has accounted the chunk; it is
        // now parked in the rendezvous send (no receiver yet).
        let deadline = Instant::now() + Duration::from_secs(5);
        while queued.load(Ordering::Acquire) == 0 {
            assert!(
                Instant::now() < deadline,
                "producer never accounted its chunk"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let snapshot = cache.lock().expect("cache lock");
        assert!(
            snapshot
                .fresh_lines(queued.load(Ordering::Acquire))
                .is_none(),
            "chunk accounted but not yet delivered/rendered: \
             previous render must not read as fresh"
        );
        drop(snapshot);
        // Deliver + render: published catches up and freshness
        // is legitimate again.
        let job = feed_rx.recv().expect("producer chunk delivered");
        assert!(
            matches!(job, TerminalJob::Feed(bytes) if bytes == b"abc"),
            "delivered chunk is the producer's bytes"
        );
        {
            let mut held = cache.lock().expect("cache lock");
            held.record_ok(vec!["new".to_string()], 1);
        }
        let snapshot = cache.lock().expect("cache lock");
        assert_eq!(
            snapshot.fresh_lines(queued.load(Ordering::Acquire)),
            Some(["new".to_string()].as_slice()),
            "rendered-through output is fresh"
        );
        drop(snapshot);
        // Release the gate: the reader reports EOF and exits.
        {
            let (lock, released) = &*gate;
            *lock.lock().expect("gate lock") = true;
            released.notify_all();
        }
        shutdown.store(true, Ordering::Release);
        producer.join().expect("producer thread");
    }
}
