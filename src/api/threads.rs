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
//!   "`max_connections`"). A job of [`Lane::End`] that waits for the
//!   reserved thread is also taken by a request thread that has ended its
//!   own job.
//! * **Time limits.** One thread holds the deadlines of all the open
//!   transactions and stops those that are due. It depends on no runtime of
//!   the application, which may have no time driver, or be dropped while the
//!   transaction lives. It is created before a database is opened, too.
//!
//! **A thread is free before its caller hears of the result**: under the
//! pool's mutex it takes its next job, or counts itself idle, and only then
//! sends the reply ([`Tell`]). So a caller that has its result finds that
//! thread for its next call, also when no other can be created.
//!
//! **Panics** (rmp #420). A panic of a job is caught, reported as a `tracing`
//! event of target `lpg::background` and told to the caller; the thread goes
//! on. A panic of the time thread is reported too, and makes the database
//! unusable: the transaction it was ending may be half undone.
//!
//! The three kinds exist once per process. Their state machines, [`Pool`]
//! and [`Times`], are built on [`crate::sync`], so that the models below run
//! on instances of their own.

use std::any::Any;
use std::cell::Cell;
use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::pin;
use std::sync::LazyLock;
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

use tokio::runtime::Handle;
use tokio::sync::oneshot;

use super::database::Txs;
use super::internal;
use crate::error::Error;
use crate::gqlstatus::codes;
use crate::storage::engine::report_panic;
use crate::sync::atomic::{AtomicBool, Ordering};
use crate::sync::thread::{self, Thread};
use crate::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use crate::tx::status::{Reason, Status};

/// The stack of each thread: the deepest plan runs on it (TS-20 Plan
/// depth, rmp #382). Address space, of which a thread uses only the pages it
/// touches.
const STACK: usize = crate::query::plan::REQUEST_STACK;

/// How long a request thread waits for work before it ends.
///
/// None in a `shuttle` run, whose `wait_timeout` never times out
/// (`shuttle-std` 0.1.2, `src/sync/condvar.rs:214`): a thread at rest would
/// count as a deadlock at the end of the schedule. The `loom` models cover
/// the hand-over to a thread at rest.
const KEEP_ALIVE: Duration = Duration::from_secs(if cfg!(shuttle) { 0 } else { 10 });

/// A unit of work. It returns how its caller is told of its end.
type Job = Box<dyn FnOnce() -> Tell + Send>;

/// Tells a caller that its job has ended: called once the thread has taken
/// its next job or is counted idle, so it does no work and waits for
/// nothing.
type Tell = Box<dyn FnOnce() + Send>;

/// What a call does when no request thread is to be had.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Lane {
    /// It fails.
    Request,
    /// A job that ends a transaction and waits for no other request: a
    /// commit, a rollback, a clean-up. It is queued for the thread reserved
    /// for them, and runs there or on the next request thread to end its
    /// job.
    End,
    /// `close`: it runs on the thread reserved for it, and fails if another
    /// database is closing on it.
    Close,
}

crate::sync::thread_local! {
    /// The kind of this thread while it runs a job ([`run`]).
    #[allow(
        clippy::missing_const_for_thread_local,
        reason = "loom's thread_local! takes no `const` block"
    )]
    static AT_WORK: Cell<Option<Lane>> = Cell::new(None);
}

/// Whether this thread is one of the crate's at a job, whose stack holds the
/// deepest values and which may take its time. A thread that tells a caller
/// of a job's end is not.
pub(super) fn at_work() -> bool {
    AT_WORK.with(Cell::get).is_some()
}

/// Whether this is a reserved thread at a job, on which others may wait.
pub(super) fn on_reserved() -> bool {
    matches!(AT_WORK.with(Cell::get), Some(Lane::End | Lane::Close))
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Waits for `cv`, at most until `at`. Under a model checker, neither of
/// which models time, until it is notified.
fn wait_until<'a, T>(cv: &Condvar, s: MutexGuard<'a, T>, at: Instant) -> MutexGuard<'a, T> {
    let left = at.saturating_duration_since(Instant::now());
    cv.wait_timeout(s, left)
        .unwrap_or_else(PoisonError::into_inner)
        .0
}

fn builder(name: &str) -> thread::Builder {
    let b = thread::Builder::new().name(name.to_owned());
    // The models' threads need no deep stack, and are created by the
    // thousand.
    if cfg!(any(loom, shuttle)) {
        b
    } else {
        b.stack_size(STACK)
    }
}

/// Runs `f`, whose panic does not end the thread and is reported.
pub(super) fn guarded<T>(f: impl FnOnce() -> T) -> Option<T> {
    catch_unwind(AssertUnwindSafe(f)).map_err(report).ok()
}

/// Reports the panic `p` of this thread, which goes on. A subscriber of the
/// application that panics on the report loses it, and the payload is dropped
/// where a panic of its own drop is caught.
fn report(p: Box<dyn Any + Send>) {
    let _ = catch_unwind(AssertUnwindSafe(move || {
        let thread = std::thread::current();
        report_panic(thread.name().unwrap_or("unnamed"), &*p, false);
    }));
}

/// Runs `job` at work in `lane`.
fn run(lane: Lane, job: Job) -> Tell {
    let before = AT_WORK.with(|a| a.replace(Some(lane)));
    let tell = guarded(job).unwrap_or_else(|| Box::new(|| ()));
    AT_WORK.with(|a| a.set(before));
    tell
}

/// The request threads, and the two reserved ones.
struct Pool {
    state: Mutex<PoolState>,
    /// Signalled for a request thread.
    work: Condvar,
    /// Signalled for the reserved thread of [`Lane::End`].
    end_work: Condvar,
    /// Signalled for the reserved thread of [`Lane::Close`].
    close_work: Condvar,
}

#[derive(Default)]
struct PoolState {
    /// Jobs handed to idle threads that have not taken them yet: never more
    /// than `idle`.
    jobs: VecDeque<Job>,
    /// Request threads that wait for work, or go to.
    idle: usize,
    /// Jobs of [`Lane::End`] for which no request thread was to be had.
    ends: VecDeque<Job>,
    /// The `close` for the reserved thread.
    close: Option<Job>,
    /// Whether that thread has one, waiting or running.
    closing: bool,
    /// Whether the reserved threads exist.
    end_thread: bool,
    close_thread: bool,
    /// Request threads that live.
    #[cfg(test)]
    threads: usize,
    /// Tests only: fewer than the most request threads that may live, as a
    /// system that refuses the next one.
    #[cfg(test)]
    most: Option<usize>,
    /// Models only: the keep-alive time is over, and the reserved threads
    /// end.
    #[cfg(any(loom, shuttle))]
    over: bool,
}

impl PoolState {
    /// Counts one more request thread, if one may be created.
    fn may_create(&mut self) -> bool {
        #[cfg(test)]
        {
            if self.most.is_some_and(|m| self.threads >= m) {
                return false;
            }
            self.threads += 1;
        }
        true
    }

    /// Counts one request thread less.
    fn gone(&mut self) {
        #[cfg(test)]
        {
            self.threads -= 1;
        }
    }

    fn over(&self) -> bool {
        #[cfg(any(loom, shuttle))]
        {
            self.over
        }
        #[cfg(not(any(loom, shuttle)))]
        {
            false
        }
    }
}

static REQUESTS: LazyLock<Arc<Pool>> = LazyLock::new(Pool::new);

/// Tests only: the most request threads that may live, as a system that
/// refuses the next one; `None` for no limit.
#[cfg(test)]
pub(crate) fn most_threads(n: Option<usize>) {
    locked(&REQUESTS.state).most = n;
}

impl Pool {
    fn new() -> Arc<Pool> {
        Arc::new(Pool {
            state: Mutex::new(PoolState::default()),
            work: Condvar::new(),
            end_work: Condvar::new(),
            close_work: Condvar::new(),
        })
    }

    /// Runs `job` on a free or a new request thread, else as `lane` says.
    /// Gives it back when it does not run.
    fn submit(self: &Arc<Self>, lane: Lane, job: Job) -> Result<(), (io::Error, Job)> {
        let Err(job) = self.offer(job) else {
            return Ok(());
        };
        let Err((e, job)) = self.create(job) else {
            return Ok(());
        };
        // A thread may have become idle meanwhile, and would not look at the
        // queue below again.
        let Err(job) = self.offer(job) else {
            return Ok(());
        };
        let mut s = locked(&self.state);
        match lane {
            Lane::End if self.reserve(&mut s, lane).is_ok() => {
                if s.jobs.len() < s.idle {
                    s.jobs.push_back(job);
                    drop(s);
                    self.work.notify_one();
                } else {
                    s.ends.push_back(job);
                    drop(s);
                    self.end_work.notify_one();
                }
                Ok(())
            }
            Lane::Close if !s.closing && self.reserve(&mut s, lane).is_ok() => {
                s.closing = true;
                s.close = Some(job);
                drop(s);
                self.close_work.notify_one();
                Ok(())
            }
            _ => Err((e, job)),
        }
    }

    /// Hands `job` to an idle thread, if there is one for it.
    fn offer(&self, job: Job) -> Result<(), Job> {
        let mut s = locked(&self.state);
        if s.jobs.len() >= s.idle {
            return Err(job);
        }
        s.jobs.push_back(job);
        drop(s);
        self.work.notify_one();
        Ok(())
    }

    /// Creates a request thread that runs `job` first.
    fn create(self: &Arc<Self>, job: Job) -> Result<(), (io::Error, Job)> {
        if !locked(&self.state).may_create() {
            return Err((io::ErrorKind::WouldBlock.into(), job));
        }
        // The builder drops its closure when it fails, so the job stays
        // here until the thread takes it.
        let first = Arc::new(Mutex::new(Some(job)));
        let (theirs, pool) = (first.clone(), self.clone());
        let spawned = builder("lpg-request").spawn(move || {
            let job = locked(&theirs).take();
            drop(theirs);
            pool.serve(Lane::Request, job);
        });
        match spawned {
            Ok(_) => Ok(()),
            Err(e) => {
                locked(&self.state).gone();
                let job = locked(&first).take().expect("no thread took the job");
                Err((e, job))
            }
        }
    }

    /// Creates the reserved thread of `lane`, unless it exists.
    fn reserve(self: &Arc<Self>, s: &mut PoolState, lane: Lane) -> io::Result<()> {
        let (name, exists) = match lane {
            Lane::Request => return Ok(()),
            Lane::End => ("lpg-request-end", &mut s.end_thread),
            Lane::Close => ("lpg-request-close", &mut s.close_thread),
        };
        if !*exists {
            let pool = self.clone();
            builder(name).spawn(move || pool.serve(lane, None))?;
            *exists = true;
        }
        Ok(())
    }

    /// The loop of a thread of `lane`, whose first job is `job`.
    fn serve(&self, lane: Lane, mut job: Option<Job>) {
        while let Some(j) = job.or_else(|| self.rest(lane)) {
            let tell = run(lane, j);
            job = self.next(lane);
            // From here the caller may make its next call.
            guarded(tell);
        }
    }

    /// The next job of a thread of `lane` that has ended one; a request
    /// thread is idle when there is none, and must then [`Pool::rest`].
    fn next(&self, lane: Lane) -> Option<Job> {
        let mut s = locked(&self.state);
        match lane {
            Lane::Request => {
                // One handed to an idle thread, which then goes on waiting,
                // or one that waits for the reserved thread.
                let job = s.jobs.pop_front().or_else(|| s.ends.pop_front());
                if job.is_none() {
                    s.idle += 1;
                }
                job
            }
            Lane::End => s.ends.pop_front(),
            Lane::Close => {
                s.closing = false;
                None
            }
        }
    }

    /// Waits for a job for a thread of `lane`; `None` ends the thread.
    fn rest(&self, lane: Lane) -> Option<Job> {
        let until = Instant::now() + KEEP_ALIVE;
        let mut s = locked(&self.state);
        loop {
            let job = match lane {
                Lane::Request => s.jobs.pop_front(),
                Lane::End => s.ends.pop_front(),
                Lane::Close => s.close.take(),
            };
            let ends = s.over() || (lane == Lane::Request && Instant::now() >= until);
            if lane == Lane::Request && (job.is_some() || ends) {
                s.idle -= 1;
            }
            if job.is_some() {
                return job;
            }
            if ends {
                if lane == Lane::Request {
                    s.gone();
                }
                return None;
            }
            s = match lane {
                Lane::Request => wait_until(&self.work, s, until),
                Lane::End => self
                    .end_work
                    .wait(s)
                    .unwrap_or_else(PoisonError::into_inner),
                Lane::Close => self
                    .close_work
                    .wait(s)
                    .unwrap_or_else(PoisonError::into_inner),
            };
        }
    }
}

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
    let mut s = locked(&REQUESTS.state);
    REQUESTS
        .reserve(&mut s, Lane::End)
        .and_then(|()| REQUESTS.reserve(&mut s, Lane::Close))
        .and_then(|()| TIMES.create(&mut locked(&TIMES.state)))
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

/// Drops `v`, whose drop takes long, on a request thread: at once if this is
/// one of the crate's threads at a job, or if no other is to be had.
pub(crate) fn dispose<T: Send + 'static>(v: T) {
    if !at_work() {
        // The drop needs no answer. Refused, the call has dropped `v` here.
        let _ = start(Lane::Request, move || drop(v));
    }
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

/// The job that runs `f` as the caller's thread would: with its `tracing`
/// dispatcher and its tokio runtime, if it has one.
fn in_context(f: impl FnOnce() -> Tell + Send + 'static) -> Job {
    let d = tracing::dispatcher::get_default(Clone::clone);
    // The algorithm trace of the caller's thread (rmp #71, test only):
    // every pooled thread adopts the caller's, or none.
    #[cfg(test)]
    let sink = crate::algo::trace::current();
    let runtime = Handle::try_current().ok();
    Box::new(move || {
        let _runtime = runtime.as_ref().map(Handle::enter);
        #[cfg(test)]
        crate::algo::trace::adopt(sink);
        tracing::dispatcher::with_default(&d, f)
    })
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
    let (tx, rx) = oneshot::channel();
    let job = in_context(move || {
        // The result of a caller that is gone is dropped here, at work.
        let r = guarded(|| {
            let r = f();
            (!tx.is_closed()).then_some(r)
        });
        Box::new(move || {
            // After a panic, dropping `tx` tells the caller.
            if let Some(Some(r)) = r
                && let Err(r) = tx.send(r)
            {
                // Gone since: what the result holds may take long to drop.
                hand(move || drop(r), || ());
            }
        })
    });
    REQUESTS.submit(lane, job).map_err(|(e, _)| no_thread(&e))?;
    Ok(Reply(rx))
}

/// Has a thread of the crate run `work`, which ends something and waits for
/// no other request, then `after`, once that thread is free again or if
/// `work` panicked. Nobody is told of a panic but the report.
pub(super) fn hand(work: impl FnOnce() + Send + 'static, after: impl FnOnce() + Send + 'static) {
    let job = in_context(move || {
        guarded(work);
        Box::new(after)
    });
    // The reserved thread takes it at the latest, so it runs here only if
    // that thread does not exist, which no open database allows
    // ([`reserve`]).
    if let Err((_, job)) = REQUESTS.submit(Lane::End, job) {
        run(Lane::Request, job)();
    }
}

/// Wakes a thread that waits in [`wait`].
struct Unpark {
    thread: Thread,
    /// Whether it was woken since it last looked. The token of `unpark`
    /// alone is not enough: the code polled may use `park` itself and take
    /// it. futures-executor 0.3.34 keeps the same flag
    /// (`src/local_pool.rs`, `ThreadNotify`).
    woken: AtomicBool,
}

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        // Release pairs with the Acquire in `wait`: the poll that follows
        // sees what the waker did before.
        if !self.woken.swap(true, Ordering::Release) {
            self.thread.unpark();
        }
    }
}

/// Runs `f` to its end on this thread, one of a request, parked between two
/// polls. The runtime of the request's caller drives its timers and its I/O,
/// if it has one; none is needed otherwise (`Handle::block_on` needs one).
pub(super) fn wait<F: Future>(f: F) -> F::Output {
    let me = Arc::new(Unpark {
        thread: thread::current(),
        woken: AtomicBool::new(false),
    });
    let waker = Waker::from(me.clone());
    let mut cx = Context::from_waker(&waker);
    let mut f = pin!(f);
    loop {
        if let Poll::Ready(r) = f.as_mut().poll(&mut cx) {
            return r;
        }
        while !me.woken.swap(false, Ordering::Acquire) {
            thread::park();
        }
    }
}

/// The deadlines of the open transactions (module documentation).
struct Times {
    state: Mutex<TimesState>,
    changed: Condvar,
}

/// A deadline: when, and a number that tells equal instants apart.
pub(super) type Deadline = (Instant, u64);

/// What the thread of the time limits does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Sleep {
    /// It looks at the deadlines before it sleeps again.
    #[default]
    Awake,
    /// It sleeps until this instant, or until it is woken.
    Until(Option<Instant>),
}

/// What a deadline stops: a status, and the transaction it belongs to.
type Due = (Weak<Txs>, Arc<Status>);

#[derive(Default)]
struct TimesState {
    created: bool,
    next: u64,
    due: BTreeMap<Deadline, Due>,
    sleep: Sleep,
    /// Tests only: how often the thread woke.
    #[cfg(test)]
    wakes: u64,
    /// Models only: the thread ends.
    #[cfg(any(loom, shuttle))]
    over: bool,
}

static TIMES: LazyLock<Arc<Times>> = LazyLock::new(Times::new);

/// Tests only: the thread of the time limits panics at the next deadline.
#[cfg(test)]
pub(crate) static PANIC_TIME_LIMIT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

impl Times {
    fn new() -> Arc<Times> {
        Arc::new(Times {
            state: Mutex::new(TimesState::default()),
            changed: Condvar::new(),
        })
    }

    /// Creates the thread, unless it exists.
    fn create(self: &Arc<Self>, s: &mut TimesState) -> io::Result<()> {
        if !s.created {
            let times = self.clone();
            builder("lpg-request-time").spawn(move || {
                // `serve` catches what a transaction's end throws; should
                // anything else panic, the limits still hold.
                while guarded(|| times.serve()).is_none() {}
            })?;
            s.created = true;
        }
        Ok(())
    }

    /// Adds a deadline at `at`. It wakes the thread only if that sleeps past
    /// it.
    fn add(self: &Arc<Self>, at: Instant, due: Due) -> io::Result<Deadline> {
        let mut s = locked(&self.state);
        self.create(&mut s)?;
        let key = (at, s.next);
        s.next += 1;
        s.due.insert(key, due);
        let late = match s.sleep {
            Sleep::Awake => false,
            Sleep::Until(until) => until.is_none_or(|u| at < u),
        };
        if late {
            // The next earlier deadline needs no second wake-up.
            s.sleep = Sleep::Awake;
        }
        drop(s);
        if late {
            self.changed.notify_one();
        }
        Ok(key)
    }

    /// Removes a deadline. The thread may still wake at it, once.
    fn remove(&self, key: Deadline) {
        let entry = locked(&self.state).due.remove(&key);
        // Outside the lock: it may hold the last reference to a status.
        drop(entry);
    }

    fn serve(&self) {
        let mut s = locked(&self.state);
        loop {
            #[cfg(any(loom, shuttle))]
            if s.over {
                return;
            }
            let now = Instant::now();
            let later = s.due.split_off(&(now, u64::MAX));
            let due = std::mem::replace(&mut s.due, later);
            if due.is_empty() {
                let next = s.due.first_key_value().map(|(&(at, _), _)| at);
                s.sleep = Sleep::Until(next);
                s = match next {
                    None => self.changed.wait(s).unwrap_or_else(PoisonError::into_inner),
                    Some(at) => wait_until(&self.changed, s, at),
                };
                s.sleep = Sleep::Awake;
                #[cfg(test)]
                {
                    s.wakes += 1;
                }
                continue;
            }
            drop(s);
            // Every status first, so that no transaction is late because
            // another one's writes take long to undo.
            let stopped: Vec<_> = due
                .into_values()
                .filter(|(_, status)| status.stop(Reason::TimedOut))
                .collect();
            for (txs, status) in stopped {
                give_back(&txs, &status);
            }
            s = locked(&self.state);
        }
    }
}

/// Aborts the transaction of `status`, whose time is over, if no statement
/// of it runs. A panic makes its database unusable. `txs` never keeps the
/// database open: its last handle may be dropped meanwhile, and waits for
/// this ([`Txs`]).
fn give_back(txs: &Weak<Txs>, status: &Arc<Status>) {
    let done = catch_unwind(AssertUnwindSafe(|| {
        #[cfg(test)]
        assert!(
            !PANIC_TIME_LIMIT.swap(false, std::sync::atomic::Ordering::SeqCst),
            "a test panic of the time limits"
        );
        if let Some(txs) = txs.upgrade() {
            txs.give_back(status);
        }
    }));
    if let Err(p) = done {
        guarded(|| {
            if let Some(txs) = txs.upgrade() {
                txs.break_down();
            }
            report_panic("lpg-request-time", &*p, true);
        });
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
    txs: Weak<Txs>,
    status: Arc<Status>,
) -> Result<Option<Deadline>, Error> {
    let Some(at) = Instant::now().checked_add(limit) else {
        return Ok(None);
    };
    TIMES
        .add(at, (txs, status))
        .map(Some)
        .map_err(|e| no_thread(&e))
}

/// Forgets a deadline of [`stop_after`].
pub(super) fn forget(key: Deadline) {
    TIMES.remove(key);
}

/// Models of the pool, of [`wait`] and of the time limits (TS-30
/// Concurrency). A lost wake-up or a job that waits behind the one it must
/// end is a deadlock, which `loom` reports.
#[cfg(all(test, loom))]
mod loom_tests {
    use super::*;
    use std::future::poll_fn;

    /// Something that happens once.
    #[derive(Clone, Default)]
    struct Flag(Arc<(Mutex<bool>, Condvar)>);

    impl Flag {
        fn set(&self) {
            *locked(&self.0.0) = true;
            self.0.1.notify_all();
        }

        fn wait(&self) {
            let mut s = locked(&self.0.0);
            while !*s {
                s = self.0.1.wait(s).unwrap_or_else(PoisonError::into_inner);
            }
        }
    }

    /// A job that runs `f` and then sets `told`.
    fn job(told: &Flag, f: impl FnOnce() + Send + 'static) -> Job {
        let told = told.clone();
        Box::new(move || {
            f();
            Box::new(move || told.set())
        })
    }

    /// A pool that may have one request thread.
    fn pool() -> Arc<Pool> {
        let p = Pool::new();
        locked(&p.state).most = Some(1);
        p
    }

    /// The keep-alive time is over; the reserved threads end too.
    fn expire(p: &Pool) {
        locked(&p.state).over = true;
        p.work.notify_all();
        p.end_work.notify_all();
        p.close_work.notify_all();
    }

    fn submit(p: &Arc<Pool>, lane: Lane, job: Job) -> bool {
        p.submit(lane, job).is_ok()
    }

    /// Every schedule with at most three preemptions, `loom`'s advice for a
    /// model of this size (`loom` 0.7.2 `src/model.rs`, `preemption_bound`).
    fn model(f: impl Fn() + Sync + Send + 'static) {
        let mut b = loom::model::Builder::new();
        b.preemption_bound = Some(3);
        b.check(f);
    }

    /// A caller that has its reply has a thread for its next call, although
    /// no second one may live, whether the first thread waits, is about to,
    /// or ends for want of work.
    #[test]
    fn loom_a_caller_with_its_reply_finds_a_thread() {
        model(|| {
            let p = pool();
            let (first, second) = (Flag::default(), Flag::default());
            assert!(submit(&p, Lane::Request, job(&first, || ())));
            let p2 = p.clone();
            let clock = loom::thread::spawn(move || expire(&p2));
            first.wait();
            assert!(submit(&p, Lane::Request, job(&second, || ())), "refused");
            second.wait();
            clock.join().expect("the clock");
        });
    }

    /// The same for two databases closed one after the other on the reserved
    /// thread.
    #[test]
    fn loom_a_close_after_another_is_not_refused() {
        model(|| {
            let p = Pool::new();
            locked(&p.state).most = Some(0);
            for _ in 0..2 {
                let closed = Flag::default();
                assert!(submit(&p, Lane::Close, job(&closed, || ())), "refused");
                closed.wait();
            }
            expire(&p);
        });
    }

    /// With every request thread at a statement that waits for a lock, the
    /// commit of the lock's holder runs. A second statement that waits is
    /// refused; run on the reserved thread (`on_end`), as a request that
    /// ends in COMMIT was, it leaves the commit no thread.
    fn holder(on_end: bool) {
        model(move || {
            let p = pool();
            let (committed, told) = (Flag::default(), Flag::default());
            let statement = || {
                let c = committed.clone();
                job(&Flag::default(), move || c.wait())
            };
            assert!(submit(&p, Lane::Request, statement()));
            let lane = if on_end { Lane::End } else { Lane::Request };
            assert_eq!(submit(&p, lane, statement()), on_end);
            let c = committed.clone();
            assert!(submit(&p, Lane::End, job(&told, move || c.set())));
            told.wait();
            expire(&p);
        });
    }

    #[test]
    fn loom_the_holders_commit_runs_when_every_thread_waits_for_it() {
        holder(false);
    }

    #[test]
    fn loom_the_model_fails_when_a_statement_takes_the_reserved_thread() {
        let r = catch_unwind(|| holder(true));
        assert!(r.is_err(), "the mutation was not detected");
    }

    /// Two commits, the second needed by the first to end, as if they were in
    /// one group: the second does not wait for the reserved thread once a
    /// request thread is free.
    #[test]
    fn loom_a_freed_request_thread_takes_a_queued_commit() {
        model(|| {
            let p = pool();
            let (go, second, told) = (Flag::default(), Flag::default(), Flag::default());
            let g = go.clone();
            assert!(submit(
                &p,
                Lane::Request,
                job(&Flag::default(), move || g.wait())
            ));
            let s = second.clone();
            assert!(submit(&p, Lane::End, job(&told, move || s.wait())));
            assert!(submit(&p, Lane::End, job(&second, || ())));
            go.set();
            told.wait();
            expire(&p);
        });
    }

    /// A stop racing a wait whose poll takes the thread's park token, as an
    /// authoriser that parks does: the wait ends.
    #[test]
    fn loom_a_stop_ends_a_wait_whose_poll_takes_the_token() {
        model(|| {
            let status = Arc::new(Status::new(Arc::default()));
            let s = status.clone();
            // Not joined: `loom`'s `join` fails when the waker's `unpark`
            // comes while it blocks (0.7.2, `src/rt/notify.rs:122`). A model
            // ends only once every thread has.
            loom::thread::spawn(move || assert!(s.stop(Reason::Terminated)));
            let r = wait(async {
                let mut stopped = pin!(status.stopped());
                poll_fn(|cx| {
                    let r = stopped.as_mut().poll(cx);
                    // `park_timeout(0)`, which `loom` does not have: takes
                    // the token if there is one, and does not block.
                    thread::current().unpark();
                    thread::park();
                    r
                })
                .await
            });
            assert_eq!(r, Reason::Terminated);
        });
    }

    fn end(t: &Times) {
        locked(&t.state).over = true;
        t.changed.notify_all();
    }

    /// Deadlines added, forgotten and expiring while the thread starts,
    /// sleeps and wakes: one that is due stops its status, one that is not,
    /// or was forgotten, does not keep the thread from it.
    #[test]
    fn loom_a_due_deadline_is_never_slept_past() {
        model(|| {
            let t = Times::new();
            let status = || Arc::new(Status::new(Arc::default()));
            let (late, due) = (status(), status());
            let add = |at, s: &Arc<Status>| t.add(at, (Weak::new(), s.clone())).unwrap();
            let far = add(Instant::now() + Duration::from_secs(3_600), &late);
            let near = add(Instant::now(), &due);
            // The model runs in far less than the hour.
            assert_eq!(wait(due.stopped()), Reason::TimedOut);
            t.remove(near);
            t.remove(far);
            assert_eq!(late.reason(), None);
            end(&t);
        });
    }

    /// Forgetting a deadline while it expires: the thread goes on.
    #[test]
    fn loom_a_deadline_forgotten_while_it_expires_harms_nothing() {
        model(|| {
            let t = Times::new();
            let status = Arc::new(Status::new(Arc::default()));
            let key = t
                .add(Instant::now(), (Weak::new(), status.clone()))
                .unwrap();
            t.remove(key);
            let next = Arc::new(Status::new(Arc::default()));
            t.add(Instant::now(), (Weak::new(), next.clone())).unwrap();
            assert_eq!(wait(next.stopped()), Reason::TimedOut);
            end(&t);
        });
    }
}

#[cfg(all(test, not(any(loom, shuttle))))]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// How long a test waits for what must happen.
    const BOUND: Duration = Duration::from_secs(20);

    /// With one thread allowed and at work, a request is refused, and does
    /// not wait behind it; a commit and a `close` run on their reserved
    /// threads; the second `close` is refused while the first runs.
    #[test]
    fn a_job_is_never_queued_behind_the_jobs_at_work() {
        reserve().unwrap();
        most_threads(Some(1));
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
        // The thread is free, since its caller has the reply.
        wait(blocking(|| ())).unwrap();
        most_threads(None);
    }

    /// The next call finds the thread of the one whose reply came, on a
    /// request thread and on the reserved one of `close`.
    #[test]
    fn a_thread_is_free_when_its_caller_has_the_reply() {
        reserve().unwrap();
        most_threads(Some(1));
        for i in 0..2_000 {
            assert_eq!(wait(blocking(move || i)).unwrap(), i);
        }
        let (free, held) = mpsc::channel::<()>();
        let mut busy = start(Lane::Request, move || held.recv().is_ok()).unwrap();
        for i in 0..2_000 {
            assert_eq!(wait(blocking_on(Lane::Close, move || i)).unwrap(), i);
        }
        free.send(()).unwrap();
        assert!(wait(busy.done()).unwrap());
        most_threads(None);
    }

    /// A commit queued behind another on the reserved thread runs on the
    /// first request thread that is free, while the other still runs.
    #[test]
    fn a_queued_commit_runs_on_a_freed_request_thread() {
        reserve().unwrap();
        most_threads(Some(1));
        let (free, held) = mpsc::channel::<()>();
        let mut busy = start(Lane::Request, move || held.recv().is_ok()).unwrap();
        let (free1, held1) = mpsc::channel::<()>();
        let (at, reached) = mpsc::channel();
        let mut first = start(Lane::End, move || {
            at.send(()).unwrap();
            held1.recv().is_ok()
        })
        .unwrap();
        reached.recv_timeout(BOUND).unwrap();
        let (ran, second) = mpsc::channel();
        let _reply = start(Lane::End, move || {
            ran.send(std::thread::current().name().map(str::to_owned))
        })
        .unwrap();
        assert!(second.recv_timeout(Duration::from_millis(20)).is_err());
        free.send(()).unwrap();
        assert!(wait(busy.done()).unwrap());
        let thread = second.recv_timeout(BOUND).expect("the second commit runs");
        assert_eq!(thread.as_deref(), Some("lpg-request"));
        free1.send(()).unwrap();
        assert!(wait(first.done()).unwrap());
        most_threads(None);
    }

    /// A panic of a job is the caller's error, and its thread goes on.
    #[test]
    fn a_panic_reaches_the_caller_and_leaves_the_thread() {
        reserve().unwrap();
        most_threads(Some(0));
        for lane in [Lane::End, Lane::Close] {
            for _ in 0..2 {
                let r = wait(blocking_on(lane, || panic!("a test's panic")));
                assert_eq!(r.unwrap_err().code(), "50N00");
            }
            assert_eq!(wait(blocking_on(lane, || 1)).unwrap(), 1);
        }
        most_threads(None);
    }

    /// A wake-up during a poll that takes the thread's park token is not
    /// lost.
    #[test]
    fn a_wake_up_survives_a_poll_that_parks() {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut polls = 0;
            wait(std::future::poll_fn(|cx| {
                polls += 1;
                if polls == 2 {
                    return Poll::Ready(());
                }
                let w = cx.waker().clone();
                std::thread::spawn(move || w.wake()).join().unwrap();
                std::thread::park_timeout(Duration::ZERO);
                Poll::Pending
            }));
            tx.send(()).unwrap();
        });
        rx.recv_timeout(BOUND).expect("the wait ends");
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

    /// Short transactions with the same time limit do not wake the thread,
    /// which sleeps until the first one's deadline.
    #[test]
    fn a_later_deadline_does_not_wake_the_thread() {
        let times = Times::new();
        let status = Arc::new(Status::new(Arc::default()));
        let add = |secs| {
            let at = Instant::now() + Duration::from_secs(secs);
            times.add(at, (Weak::new(), status.clone())).unwrap()
        };
        let asleep = |until: Option<Instant>| {
            let t0 = Instant::now();
            while locked(&times.state).sleep != Sleep::Until(until) {
                assert!(t0.elapsed() < BOUND, "it does not sleep until {until:?}");
                thread::yield_now();
            }
        };
        let first = add(600);
        asleep(Some(first.0));
        let before = locked(&times.state).wakes;
        times.remove(first);
        for _ in 0..1_000 {
            times.remove(add(600));
        }
        let s = locked(&times.state);
        assert_eq!(s.sleep, Sleep::Until(Some(first.0)));
        assert_eq!(s.wakes, before);
        drop(s);
        // An earlier one does.
        let sooner = add(300);
        asleep(Some(sooner.0));
    }
}
