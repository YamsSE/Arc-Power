//! One persistent worker thread for a serialized operation class.
//!
//! The native GPU apply has two constraints that conflict with a plain
//! thread-pool job: every write must be serialized (two setter calls must never
//! overlap), and the apply-transaction guard is deliberately thread-bound
//! (`InternalApplyGuard` holds `PhantomData<Rc<()>>`), so it can only be
//! acquired and dropped on one thread.
//!
//! A single long-lived thread satisfies both. Callers submit a request and wait
//! with their own deadline; a slow write is never abandoned, so the worker stays
//! busy with it and every later request queues behind it instead of overlapping.
//! A timed-out caller gets `Submit::Timeout` and can take its fatal path while
//! the write finishes in the background.
use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

thread_local! {
    static ON_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// True on the worker thread itself. A nested submit from here would deadlock
/// (the worker waiting for a reply it can only produce), so callers run inline.
pub fn is_worker_thread() -> bool { ON_WORKER.with(|flag| flag.get()) }

/// The bounded wait's two outcomes.
#[derive(Debug)]
pub enum Submit<T> {
    Done(Result<T, String>),
    /// The deadline passed. The request is NOT cancelled: it is still queued or
    /// executing, and later requests remain behind it.
    Timeout,
}

struct Job<Req, Res> {
    request: Req,
    reply: mpsc::SyncSender<Result<Res, String>>,
}

pub struct SerialWorker<Req, Res> {
    sender: Mutex<Option<mpsc::Sender<Job<Req, Res>>>>,
    handle: Mutex<Option<JoinHandle<()>>>,
    /// Submitted but not yet completed (queued or executing).
    pending: Arc<AtomicUsize>,
    /// Executing a request right now.
    executing: Arc<AtomicBool>,
}

impl<Req, Res> SerialWorker<Req, Res>
where
    Req: Send + 'static,
    Res: Send + 'static,
{
    /// Start the worker. `handler` runs only on this thread, one request at a
    /// time, in submission order.
    pub fn spawn<F>(name: &str, mut handler: F) -> Result<Self, String>
    where
        F: FnMut(Req) -> Result<Res, String> + Send + 'static,
    {
        let (sender, receiver) = mpsc::channel::<Job<Req, Res>>();
        let pending = Arc::new(AtomicUsize::new(0));
        let executing = Arc::new(AtomicBool::new(false));
        let worker_pending = Arc::clone(&pending);
        let worker_executing = Arc::clone(&executing);
        let handle = thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                ON_WORKER.with(|flag| flag.set(true));
                while let Ok(job) = receiver.recv() {
                    worker_executing.store(true, Ordering::SeqCst);
                    let result = catch_unwind(AssertUnwindSafe(|| handler(job.request)))
                        .unwrap_or_else(|_| Err("the serial worker panicked".into()));
                    worker_executing.store(false, Ordering::SeqCst);
                    // Release the queue slot before replying so a caller that
                    // sees its reply never observes its own job as pending.
                    worker_pending.fetch_sub(1, Ordering::SeqCst);
                    let _ = job.reply.send(result);
                }
            })
            .map_err(|error| format!("could not start the {name} worker: {error}"))?;
        Ok(Self {
            sender: Mutex::new(Some(sender)),
            handle: Mutex::new(Some(handle)),
            pending,
            executing,
        })
    }

    /// Submit one request and wait at most `deadline` for its result.
    ///
    /// On `Submit::Timeout` the request keeps running: no later request can
    /// start before it finishes, so the serialization guarantee survives the
    /// caller giving up.
    pub fn submit(&self, request: Req, deadline: Duration) -> Submit<Res> {
        let sender = match self.sender.lock() {
            Ok(guard) => guard.clone(),
            Err(_) => None,
        };
        let Some(sender) = sender else { return Submit::Timeout };
        let (reply, response) = mpsc::sync_channel(1);
        self.pending.fetch_add(1, Ordering::SeqCst);
        if sender.send(Job { request, reply }).is_err() {
            self.pending.fetch_sub(1, Ordering::SeqCst);
            return Submit::Timeout;
        }
        match response.recv_timeout(deadline) {
            Ok(result) => Submit::Done(result),
            Err(_) => Submit::Timeout,
        }
    }

}

/// Observation and lifecycle helpers: no `Req`/`Res` bounds, so `Drop` and
/// callers that only need the queue state can use them.
impl<Req, Res> SerialWorker<Req, Res> {
    /// A request is executing right now.
    pub fn in_flight(&self) -> bool { self.executing.load(Ordering::SeqCst) }

    /// Submissions still queued or executing.
    pub fn pending(&self) -> usize { self.pending.load(Ordering::SeqCst) }

    /// Wait until nothing is queued. Returns false at the deadline.
    pub fn wait_idle(&self, deadline: Duration) -> bool {
        let until = Instant::now() + deadline;
        while self.pending.load(Ordering::SeqCst) > 0 {
            if Instant::now() >= until { return false; }
            thread::sleep(Duration::from_millis(5));
        }
        true
    }

    /// Stop accepting work and wait for the current request, bounded. Returns
    /// false when the worker was detached (a wedged write keeps running).
    pub fn shutdown(&self, deadline: Duration) -> bool {
        if let Ok(mut sender) = self.sender.lock() { sender.take(); }
        let handle = self.handle.lock().ok().and_then(|mut guard| guard.take());
        let Some(handle) = handle else { return true };
        let until = Instant::now() + deadline;
        while !handle.is_finished() && Instant::now() < until {
            thread::sleep(Duration::from_millis(10));
        }
        if !handle.is_finished() {
            // Dropping the handle detaches the thread; the write keeps running
            // but the caller (app exit) is never blocked on it.
            return false;
        }
        let _ = handle.join();
        true
    }
}

impl<Req, Res> Drop for SerialWorker<Req, Res> {
    fn drop(&mut self) {
        // Tests and any short-lived owner get a bounded clean stop; a wedged
        // worker is detached rather than joined forever.
        let _ = self.shutdown(Duration::from_millis(200));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc as std_mpsc;

    #[test]
    fn a_normal_write_is_unaffected() {
        let worker = SerialWorker::<u32, u32>::spawn("test-normal", |request| Ok(request + 1)).unwrap();
        match worker.submit(41, Duration::from_secs(1)) {
            Submit::Done(Ok(42)) => {}
            other => panic!("a normal request must complete: {other:?}"),
        }
    }

    #[test]
    fn a_slow_write_times_out_but_completes_and_the_next_request_runs_in_order() {
        let completed = Arc::new(AtomicBool::new(false));
        let order = Arc::new(Mutex::new(Vec::<u32>::new()));
        let (done_tx, done_rx) = std_mpsc::channel::<()>();
        let finished = Arc::clone(&completed);
        let seen = Arc::clone(&order);
        let worker = SerialWorker::<u32, u32>::spawn("test-slow", move |request| {
            seen.lock().unwrap().push(request);
            if request == 1 {
                thread::sleep(Duration::from_millis(150));
                finished.store(true, Ordering::SeqCst);
                let _ = done_tx.send(());
            }
            Ok(request * 10)
        }).unwrap();
        match worker.submit(1, Duration::from_millis(30)) {
            Submit::Timeout => {}
            other => panic!("the slow write must exceed the deadline: {other:?}"),
        }
        assert!(!completed.load(Ordering::SeqCst), "the write keeps running after the deadline");
        done_rx.recv_timeout(Duration::from_secs(3)).expect("the write still completes");
        match worker.submit(2, Duration::from_secs(2)) {
            Submit::Done(Ok(20)) => {}
            other => panic!("the next request must run after the timed-out write: {other:?}"),
        }
        assert_eq!(*order.lock().unwrap(), vec![1, 2], "requests keep their order");
    }

    #[test]
    fn concurrent_callers_are_serialized_and_never_overlap() {
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let order = Arc::new(Mutex::new(Vec::<u32>::new()));
        let inside = Arc::clone(&active);
        let max = Arc::clone(&peak);
        let seen = Arc::clone(&order);
        let worker = Arc::new(SerialWorker::<u32, u32>::spawn("test-serial", move |request| {
            let now = inside.fetch_add(1, Ordering::SeqCst) + 1;
            max.fetch_max(now, Ordering::SeqCst);
            seen.lock().unwrap().push(request);
            thread::sleep(Duration::from_millis(40));
            inside.fetch_sub(1, Ordering::SeqCst);
            Ok(request)
        }).unwrap());
        let callers: Vec<_> = (1..=4).map(|request| {
            let worker = Arc::clone(&worker);
            thread::spawn(move || match worker.submit(request, Duration::from_secs(5)) {
                Submit::Done(Ok(value)) => value,
                other => panic!("request {request} failed: {other:?}"),
            })
        }).collect();
        let mut results: Vec<u32> = callers.into_iter().map(|handle| handle.join().unwrap()).collect();
        results.sort();
        assert_eq!(results, vec![1, 2, 3, 4]);
        assert_eq!(peak.load(Ordering::SeqCst), 1, "two writes must never overlap");
    }

    #[test]
    fn shutdown_during_a_slow_write_is_bounded_and_never_hangs() {
        let (write_started_tx, write_started_rx) = std_mpsc::channel::<()>();
        let (done_tx, _done_rx) = std_mpsc::channel::<()>();
        let worker = Arc::new(SerialWorker::<u32, u32>::spawn("test-shutdown", move |request| {
            let _ = write_started_tx.send(());
            thread::sleep(Duration::from_millis(600));
            let _ = done_tx.send(());
            Ok(request)
        }).unwrap());
        let submitter = {
            let worker = Arc::clone(&worker);
            thread::spawn(move || worker.submit(7, Duration::from_secs(5)))
        };
        // Wait for the write to enter the worker before starting the bounded
        // shutdown; a fixed sleep races a slow-to-start submitter thread.
        write_started_rx.recv_timeout(Duration::from_secs(3)).expect("the slow write started");
        let started = Instant::now();
        let joined = worker.shutdown(Duration::from_millis(80));
        let elapsed = started.elapsed();
        assert!(!joined, "a wedged write is detached, not waited out");
        assert!(elapsed < Duration::from_millis(500), "shutdown must be bounded, took {elapsed:?}");
        let _ = submitter.join();
    }

    #[test]
    fn the_worker_thread_identifies_itself() {
        let worker = SerialWorker::<bool, bool>::spawn("test-identity", |_| Ok(is_worker_thread())).unwrap();
        assert!(!is_worker_thread(), "callers are not the worker");
        match worker.submit(true, Duration::from_secs(1)) {
            Submit::Done(Ok(true)) => {}
            other => panic!("the handler must report the worker thread: {other:?}"),
        }
    }
}
