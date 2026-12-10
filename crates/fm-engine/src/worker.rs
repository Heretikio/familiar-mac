//! Per-app worker threads (DESIGN 19.2): every AX call for one app identity
//! (pid plus start time) runs on that app's own thread, in order; different
//! apps run in parallel. The caller waits with a deadline, so a hung app
//! gives `ax_timeout` while its worker finishes the stuck call in the
//! background. A worker exits after a quiet period.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::refs::AppKey;

type Job = Box<dyn FnOnce() + Send + 'static>;

/// How waiting for a job ended.
#[derive(Debug)]
pub(crate) enum JobError {
    /// The deadline passed; the job may still run.
    Deadline,
    /// The job panicked.
    Panicked(String),
}

/// A job's result, to be waited for.
pub(crate) struct Pending<R> {
    rx: Receiver<Result<R, String>>,
}

impl<R> Pending<R> {
    pub fn wait(self, deadline: Duration) -> Result<R, JobError> {
        match self.rx.recv_timeout(deadline) {
            Ok(Ok(r)) => Ok(r),
            Ok(Err(p)) => Err(JobError::Panicked(p)),
            Err(RecvTimeoutError::Timeout) => Err(JobError::Deadline),
            Err(RecvTimeoutError::Disconnected) => {
                Err(JobError::Panicked("the worker stopped".to_string()))
            }
        }
    }
}

type Map = Arc<Mutex<HashMap<AppKey, Sender<Job>>>>;

/// The worker table.
pub(crate) struct Workers {
    map: Map,
    idle: Duration,
}

impl Workers {
    pub fn new(idle: Duration) -> Workers {
        Workers {
            map: Arc::new(Mutex::new(HashMap::new())),
            idle,
        }
    }

    /// Queues `f` on the worker of `app`, starting one (and running `init`
    /// on it first) when none is running.
    pub fn submit<R: Send + 'static>(
        &self,
        app: AppKey,
        init: impl FnOnce() + Send + 'static,
        f: impl FnOnce() -> R + Send + 'static,
    ) -> Pending<R> {
        let (tx, rx) = mpsc::sync_channel(1);
        let job: Job = Box::new(move || {
            let r = catch_unwind(AssertUnwindSafe(f)).map_err(|p| {
                p.downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| p.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "panic".to_string())
            });
            let _ = tx.send(r);
        });
        let mut map = self.map.lock().unwrap_or_else(|p| p.into_inner());
        let job = match map.get(&app) {
            Some(s) => match s.send(job) {
                Ok(()) => return Pending { rx },
                Err(mpsc::SendError(job)) => job,
            },
            None => job,
        };
        let (stx, srx) = mpsc::channel::<Job>();
        stx.send(job).expect("fresh channel");
        map.insert(app, stx);
        let table = self.map.clone();
        let idle = self.idle;
        let spawned = std::thread::Builder::new()
            .name(format!("fm-app-{}", app.pid))
            .spawn(move || worker_loop(app, srx, table, idle, init));
        if spawned.is_err() {
            map.remove(&app);
        }
        Pending { rx }
    }

    /// How many workers are running (tests).
    #[cfg(test)]
    pub fn running(&self) -> usize {
        self.map.lock().map(|m| m.len()).unwrap_or(0)
    }
}

fn worker_loop(app: AppKey, rx: Receiver<Job>, table: Map, idle: Duration, init: impl FnOnce()) {
    let _ = catch_unwind(AssertUnwindSafe(init));
    loop {
        match rx.recv_timeout(idle) {
            Ok(job) => job(),
            Err(RecvTimeoutError::Timeout) => {
                // Leave only when nothing was queued meanwhile; senders queue
                // while holding the table lock, so this check cannot race.
                let mut map = table.lock().unwrap_or_else(|p| p.into_inner());
                match rx.try_recv() {
                    Ok(job) => {
                        drop(map);
                        job();
                    }
                    Err(_) => {
                        map.remove(&app);
                        return;
                    }
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: AppKey = AppKey { pid: 1, start: 1 };

    #[test]
    fn runs_jobs_in_order_and_reports_panics() {
        let w = Workers::new(Duration::from_secs(60));
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut pend = Vec::new();
        for i in 0..5 {
            let l = log.clone();
            pend.push(w.submit(A, || {}, move || l.lock().unwrap().push(i)));
        }
        for p in pend {
            p.wait(Duration::from_secs(5)).unwrap();
        }
        assert_eq!(*log.lock().unwrap(), vec![0, 1, 2, 3, 4]);
        let p = w.submit(A, || {}, || -> u8 { panic!("boom") });
        match p.wait(Duration::from_secs(5)) {
            Err(JobError::Panicked(m)) => assert_eq!(m, "boom"),
            other => panic!("{other:?}"),
        }
        assert_eq!(w.running(), 1);
    }

    #[test]
    fn idle_workers_leave_and_come_back() {
        let w = Workers::new(Duration::from_millis(1));
        w.submit(A, || {}, || 1)
            .wait(Duration::from_secs(5))
            .unwrap();
        for _ in 0..200 {
            if w.running() == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(w.running(), 0);
        assert_eq!(
            w.submit(A, || {}, || 2)
                .wait(Duration::from_secs(5))
                .unwrap(),
            2
        );
    }

    #[test]
    fn a_stuck_job_hits_the_deadline() {
        let w = Workers::new(Duration::from_secs(60));
        let (tx, rx) = mpsc::channel::<()>();
        let p = w.submit(A, || {}, move || rx.recv().ok());
        assert!(matches!(
            p.wait(Duration::from_millis(5)),
            Err(JobError::Deadline)
        ));
        tx.send(()).unwrap();
    }
}
