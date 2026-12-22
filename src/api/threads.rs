//! The threads the crate's synchronous work runs on (TS-02 Threads; rmp
//! #410), and the thread of the time limits.
//!
//! * **Request threads.** A pool with no bound: a request at work has a
//!   thread (module documentation of [`super`]). A job is handed to a free
//!   thread, or to a new one created with it; when neither exists, the call
//!   fails at once ([`Lane`]). It is never queued behind the jobs at work:
//!   those may all wait for a lock whose holder's commit would be the job
//!   queued. This is why the pool is the crate's own. tokio's
//!   `spawn_blocking` queues the task and reports success when the operating
//!   system refuses a thread and at least one of its threads lives, and
//!   panics when none does (`spawn_task`, tokio 1.54.2
//!   `src/runtime/blocking/pool.rs`). A thread ends after 10 seconds without
//!   work, tokio's default `thread_keep_alive`.
//! * **Reserved threads.** The commit, the rollback and `close` are what
//!   ends the waits of the others, so a thread is kept for the first two and
//!   one for `close`, created before a database is opened ([`reserve`]) and
//!   used only when no request thread is to be had. MySQL keeps a
//!   connection for the administrator the same way when
//!   `max_connections` is reached (MySQL 8.0 Reference Manual,
//!   "`max_connections`").
//! * **Time limits.** One thread holds the deadlines of all the open
//!   transactions and stops those that are due. It depends on no runtime of
//!   the application, which may have no time driver, or be dropped while the
//!   transaction lives. It is created before a database is opened, too.
//!
//! The three kinds exist once per process. `std` primitives, not
//! [`crate::sync`]: the threads are statics, and no model checker runs them.

use std::collections::{BTreeMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::pin;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::Thread;
use std::time::{Duration, Instant};
use std::{io, thread};

use tokio::runtime::Handle;
use tokio::sync::oneshot;

use super::database::DbInner;
use super::internal;
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::tx::status::{Reason, Status};

/// The stack of each thread: the deepest plan runs on it (TS-20 Plan
/// depth, rmp #382). Address space, of which a thread uses only the pages it
/// touches.
const STACK: usize = crate::query::plan::REQUEST_STACK;

/// How long a request thread waits for work before it ends.
const KEEP_ALIVE: Duration = Duration::from_secs(10);

/// A unit of work.
type Job = Box<dyn FnOnce() + Send>;

/// What a call does when no request thread is to be had.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Lane {
    /// It fails.
    Request,
    /// A commit or a rollback: it runs on the thread reserved for them,
    /// after those it already has.
    End,
    /// `close`: it runs on the thread reserved for it, and fails if another
    /// database is closing on it.
    Close,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn builder(name: &str) -> thread::Builder {
    thread::Builder::new()
        .name(name.to_owned())
        .stack_size(STACK)
}

/// Runs `job`, whose panic does not end the thread. The job has told its
/// caller by then ([`blocking_on`]).
fn run(job: Job) {
    let _ = catch_unwind(AssertUnwindSafe(job));
}

/// The request threads.
struct Pool {
    state: Mutex<PoolState>,
    work: Condvar,
}

struct PoolState {
    /// Jobs handed to waiting threads that have not woken yet: never more
    /// than `idle`.
    jobs: VecDeque<Job>,
    /// Threads that wait for work.
    idle: usize,
    /// Threads that live.
    #[cfg(test)]
    threads: usize,
}

static REQUESTS: Pool = Pool {
    state: Mutex::new(PoolState {
        jobs: VecDeque::new(),
        idle: 0,
        #[cfg(test)]
        threads: 0,
    }),
    work: Condvar::new(),
};

/// Tests only: the most request threads that may live, as a system that
/// refuses the next one.
#[cfg(test)]
pub(crate) static MOST_THREADS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(usize::MAX);

impl Pool {
    /// Runs `job` on a free or a new thread; gives it back when there is
    /// neither.
    fn submit(&'static self, job: Job) -> Result<(), (io::Error, Job)> {
        let mut s = locked(&self.state);
        if s.jobs.len() < s.idle {
            s.jobs.push_back(job);
            drop(s);
            self.work.notify_one();
            return Ok(());
        }
        #[cfg(test)]
        {
            if s.threads >= MOST_THREADS.load(std::sync::atomic::Ordering::SeqCst) {
                return Err((io::ErrorKind::WouldBlock.into(), job));
            }
            s.threads += 1;
        }
        drop(s);
        // The builder drops its closure when it fails, so the job stays
        // here until the thread takes it.
        let first = Arc::new(Mutex::new(Some(job)));
        let theirs = first.clone();
        let spawned = builder("lpg-request").spawn(move || {
            let job = locked(&theirs).take();
            drop(theirs);
            self.serve(job);
        });
        match spawned {
            Ok(_) => Ok(()),
            Err(e) => {
                #[cfg(test)]
                {
                    locked(&self.state).threads -= 1;
                }
                let job = locked(&first).take().expect("no thread took the job");
                Err((e, job))
            }
        }
    }

    /// The loop of a thread, whose first job is `job`.
    fn serve(&self, mut job: Option<Job>) {
        loop {
            if let Some(j) = job.take() {
                run(j);
            }
            let mut s = locked(&self.state);
            if let Some(j) = s.jobs.pop_front() {
                // Handed to a waiting thread, which then goes on waiting.
                job = Some(j);
                continue;
            }
            s.idle += 1;
            let until = Instant::now() + KEEP_ALIVE;
            loop {
                if let Some(j) = s.jobs.pop_front() {
                    s.idle -= 1;
                    job = Some(j);
                    break;
                }
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    s.idle -= 1;
                    #[cfg(test)]
                    {
                        s.threads -= 1;
                    }
                    return;
                }
                s = self
                    .work
                    .wait_timeout(s, left)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
        }
    }
}

/// A thread kept for one kind of work, once created.
struct Reserved {
    name: &'static str,
    state: Mutex<ReservedState>,
    work: Condvar,
    /// Whether it takes a job while it has another.
    queues: bool,
}

struct ReservedState {
    created: bool,
    jobs: VecDeque<Job>,
    running: bool,
}

impl Reserved {
    const fn new(name: &'static str, queues: bool) -> Reserved {
        Reserved {
            name,
            state: Mutex::new(ReservedState {
                created: false,
                jobs: VecDeque::new(),
                running: false,
            }),
            work: Condvar::new(),
            queues,
        }
    }

    /// Creates the thread, unless it exists.
    fn create(&'static self) -> io::Result<()> {
        let mut s = locked(&self.state);
        if !s.created {
            builder(self.name).spawn(|| self.serve())?;
            s.created = true;
        }
        Ok(())
    }

    fn submit(&'static self, job: Job) -> io::Result<()> {
        self.create()?;
        let mut s = locked(&self.state);
        if !self.queues && (s.running || !s.jobs.is_empty()) {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        s.jobs.push_back(job);
        drop(s);
        self.work.notify_one();
        Ok(())
    }

    fn serve(&self) {
        let mut s = locked(&self.state);
        loop {
            match s.jobs.pop_front() {
                Some(job) => {
                    s.running = true;
                    drop(s);
                    run(job);
                    s = locked(&self.state);
                    s.running = false;
                }
                None => s = self.work.wait(s).unwrap_or_else(PoisonError::into_inner),
            }
        }
    }
}

static ENDS: Reserved = Reserved::new("lpg-request-end", true);
static CLOSES: Reserved = Reserved::new("lpg-request-close", false);

/// The error of a call for which no thread is to be had (51N66, "resource
/// exhaustion"). Neo4j refuses such a request too, with
/// `Neo.TransientError.Request.NoThreadsAvailable` (Neo4j Status Codes,
/// "There are no available threads to serve this request at the moment").
fn no_thread(e: &io::Error) -> Error {
    Error::new(
        codes::C51N66,
        format!("resource exhaustion: no thread can be created: {e}"),
    )
}

/// Creates the reserved threads and the thread of the time limits, unless
/// they exist: called before a database is created or opened, so that one
/// that is open can always end its transactions and close.
///
/// # Errors
///
/// 51N66 if a thread cannot be created.
pub(super) fn reserve() -> Result<(), Error> {
    ENDS.create()
        .and_then(|()| CLOSES.create())
        .and_then(|()| TIMES.create())
        .map_err(|e| no_thread(&e))
}

/// Runs `f` on a request thread, with the caller's `tracing` dispatcher and
/// the caller's tokio runtime, if it has one, as the current one, so that
/// the authoriser's futures may use it.
///
/// Dropping the returned future does not stop `f`: a request that must
/// stop runs under [`super::session::StopOnDrop`].
///
/// # Errors
///
/// 50N00 if `f` panicked; 51N66, with `f` dropped, if no thread can be
/// created.
pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Error> {
    blocking_on(Lane::Request, f).await
}

/// [`blocking`], doing what `lane` says when no request thread is to be
/// had.
///
/// # Errors
///
/// As [`blocking`].
pub(super) async fn blocking_on<T: Send + 'static>(
    lane: Lane,
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Error> {
    start(lane, f)?.done().await
}

/// The outcome of a call that runs ([`start`]).
#[derive(Debug)]
pub(super) struct Reply<T>(oneshot::Receiver<T>);

impl<T> Reply<T> {
    /// Waits for it. Dropped before, the future may be made again.
    ///
    /// # Errors
    ///
    /// 50N00 if the call panicked.
    pub(super) async fn done(&mut self) -> Result<T, Error> {
        (&mut self.0)
            .await
            .map_err(|_| internal("a statement's thread panicked"))
    }
}

/// Starts [`blocking_on`] and returns without waiting.
///
/// # Errors
///
/// 51N66, with `f` dropped, if no thread can be created.
pub(super) fn start<T: Send + 'static>(
    lane: Lane,
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<Reply<T>, Error> {
    let d = tracing::dispatcher::get_default(Clone::clone);
    // The algorithm trace of the caller's thread (rmp #71, test only):
    // every pooled thread adopts the caller's, or none.
    #[cfg(test)]
    let sink = crate::algo::trace::current();
    let runtime = Handle::try_current().ok();
    let (tx, rx) = oneshot::channel();
    let job: Job = Box::new(move || {
        let _runtime = runtime.as_ref().map(Handle::enter);
        #[cfg(test)]
        crate::algo::trace::adopt(sink);
        // A panic drops `tx`, which tells the caller.
        let r = tracing::dispatcher::with_default(&d, f);
        // Refused when the caller is gone: the result is dropped here.
        let _ = tx.send(r);
    });
    let submitted = match (REQUESTS.submit(job), lane) {
        (Ok(()), _) => Ok(()),
        (Err((e, _)), Lane::Request) => Err(e),
        (Err((_, job)), Lane::End) => ENDS.submit(job),
        (Err((_, job)), Lane::Close) => CLOSES.submit(job),
    };
    submitted.map_err(|e| no_thread(&e))?;
    Ok(Reply(rx))
}

/// Wakes a thread parked in [`wait`].
struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Runs `f` to its end on this thread, one of a request, parked between two
/// polls. The runtime of the request's caller drives its timers and its I/O,
/// if it has one; none is needed otherwise (`Handle::block_on` needs one).
pub(super) fn wait<F: Future>(f: F) -> F::Output {
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut f = pin!(f);
    loop {
        if let Poll::Ready(r) = f.as_mut().poll(&mut cx) {
            return r;
        }
        thread::park();
    }
}

/// The deadlines of the open transactions (module documentation).
struct Times {
    state: Mutex<TimesState>,
    changed: Condvar,
}

/// A deadline: when, and a number that tells equal instants apart.
pub(super) type Deadline = (Instant, u64);

struct TimesState {
    created: bool,
    next: u64,
    due: BTreeMap<Deadline, (Weak<DbInner>, Arc<Status>)>,
}

static TIMES: Times = Times {
    state: Mutex::new(TimesState {
        created: false,
        next: 0,
        due: BTreeMap::new(),
    }),
    changed: Condvar::new(),
};

impl Times {
    fn create(&'static self) -> io::Result<()> {
        let mut s = locked(&self.state);
        if !s.created {
            builder("lpg-request-time").spawn(|| self.serve())?;
            s.created = true;
        }
        Ok(())
    }

    fn serve(&self) {
        let mut s = locked(&self.state);
        loop {
            let now = Instant::now();
            let later = s.due.split_off(&(now, u64::MAX));
            let due = std::mem::replace(&mut s.due, later);
            if due.is_empty() {
                s = match s.due.first_key_value() {
                    None => self.changed.wait(s).unwrap_or_else(PoisonError::into_inner),
                    Some((&(at, _), _)) => {
                        self.changed
                            .wait_timeout(s, at.saturating_duration_since(now))
                            .unwrap_or_else(PoisonError::into_inner)
                            .0
                    }
                };
                continue;
            }
            drop(s);
            // Every status first, so that no transaction is late because
            // another one's writes take long to undo.
            let stopped: Vec<_> = due
                .into_values()
                .filter(|(_, status)| status.stop(Reason::TimedOut))
                .collect();
            for (db, status) in stopped {
                if let Some(db) = db.upgrade() {
                    let _ = catch_unwind(AssertUnwindSafe(|| db.give_back(&status)));
                }
            }
            s = locked(&self.state);
        }
    }
}

/// Stops `status` with [`Reason::TimedOut`] after `limit`, unless
/// [`forget`] is called first. `None` for a limit past the end of the clock.
///
/// # Errors
///
/// 51N66 if the thread of the time limits does not exist and cannot be
/// created.
pub(super) fn stop_after(
    limit: Duration,
    db: Weak<DbInner>,
    status: Arc<Status>,
) -> Result<Option<Deadline>, Error> {
    let Some(at) = Instant::now().checked_add(limit) else {
        return Ok(None);
    };
    TIMES.create().map_err(|e| no_thread(&e))?;
    let mut s = locked(&TIMES.state);
    let key = (at, s.next);
    s.next += 1;
    let first = s.due.first_key_value().is_none_or(|(k, _)| key < *k);
    s.due.insert(key, (db, status));
    drop(s);
    if first {
        TIMES.changed.notify_one();
    }
    Ok(Some(key))
}

/// Forgets a deadline of [`stop_after`].
pub(super) fn forget(key: Deadline) {
    let entry = locked(&TIMES.state).due.remove(&key);
    // Outside the lock: it may hold the last reference to a status.
    drop(entry);
}

#[cfg(all(test, not(any(loom, shuttle))))]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;
    use std::sync::mpsc;

    /// How long a test waits for what must happen.
    const BOUND: Duration = Duration::from_secs(20);

    /// With one thread allowed and at work, a request is refused, and does
    /// not wait behind it; a commit and a `close` run on their reserved
    /// threads; the second `close` is refused while the first runs.
    #[test]
    fn a_job_is_never_queued_behind_the_jobs_at_work() {
        reserve().unwrap();
        MOST_THREADS.store(1, Ordering::SeqCst);
        let (free, held) = mpsc::channel::<()>();
        let mut busy = start(Lane::Request, move || held.recv().is_ok()).unwrap();
        let e = start(Lane::Request, || ()).unwrap_err();
        assert_eq!(e.code(), "51N66", "{e}");
        for i in 0..3 {
            assert_eq!(wait(blocking_on(Lane::End, move || i)).unwrap(), i);
        }
        let (free2, held2) = mpsc::channel::<()>();
        let mut close = start(Lane::Close, move || held2.recv().is_ok()).unwrap();
        assert_eq!(start(Lane::Close, || ()).unwrap_err().code(), "51N66");
        free2.send(()).unwrap();
        assert!(wait(close.done()).unwrap());
        free.send(()).unwrap();
        assert!(wait(busy.done()).unwrap());
        // The thread is free again, at the latest once it has said so.
        let t0 = Instant::now();
        while let Err(e) = wait(blocking(|| ())) {
            assert_eq!(e.code(), "51N66");
            assert!(t0.elapsed() < BOUND);
            thread::yield_now();
        }
        MOST_THREADS.store(usize::MAX, Ordering::SeqCst);
    }

    /// A panic of a job is the caller's error, and its thread goes on.
    #[test]
    fn a_panic_reaches_the_caller_and_leaves_the_thread() {
        reserve().unwrap();
        MOST_THREADS.store(0, Ordering::SeqCst);
        for _ in 0..2 {
            let r = wait(blocking_on(Lane::End, || panic!("a test's panic")));
            assert_eq!(r.unwrap_err().code(), "50N00");
        }
        assert_eq!(wait(blocking_on(Lane::End, || 1)).unwrap(), 1);
        MOST_THREADS.store(usize::MAX, Ordering::SeqCst);
    }

    /// Deadlines are kept in order, whatever the order they come in, and a
    /// forgotten one stops nothing.
    #[test]
    fn deadlines_stop_their_status_and_no_other() {
        let status = || Arc::new(Status::new(Arc::default()));
        let (late, soon, gone) = (status(), status(), status());
        let ms = Duration::from_millis;
        let after = |d, s: &Arc<Status>| stop_after(d, Weak::new(), s.clone()).unwrap();
        assert!(after(Duration::MAX, &gone).is_none());
        let far = after(ms(600_000), &late).unwrap();
        after(ms(30), &soon).unwrap();
        forget(after(ms(10), &gone).unwrap());
        let t0 = Instant::now();
        while soon.reason() != Some(Reason::TimedOut) {
            assert!(t0.elapsed() < BOUND);
            thread::yield_now();
        }
        assert!(t0.elapsed() >= ms(20));
        assert_eq!((late.reason(), gone.reason()), (None, None));
        forget(far);
    }
}
