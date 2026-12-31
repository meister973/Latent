//! Runs jobs in the background, and only the newest of those that are waiting. Browsing quickly asks
//! for many photos that nobody wants to see anymore once there is time for them.

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Condvar, Mutex},
    thread,
};

/// One finishes what can't be stopped while the other starts on what is wanted now. Each may need a
/// few hundred MB.
const WORKERS: usize = 2;

type Job = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct Slot {
    job: Option<Job>,
    closed: bool,
}

pub struct Newest(Arc<(Mutex<Slot>, Condvar)>);

impl Newest {
    pub fn new() -> Self {
        let shared = Arc::<(Mutex<Slot>, Condvar)>::default();
        for _ in 0..WORKERS {
            let shared = shared.clone();
            thread::spawn(move || work(&shared));
        }
        Self(shared)
    }

    /// Instead of the one that is waiting. Those that run already go on.
    pub fn run(&self, job: impl FnOnce() + Send + 'static) {
        self.0.0.lock().unwrap().job = Some(Box::new(job));
        self.0.1.notify_one();
    }
}

impl Drop for Newest {
    fn drop(&mut self) {
        self.0.0.lock().unwrap().closed = true;
        self.0.1.notify_all();
    }
}

fn work((slot, wake): &(Mutex<Slot>, Condvar)) {
    loop {
        let job = {
            let is_idle = |slot: &mut Slot| slot.job.is_none() && !slot.closed;
            let mut slot = wake.wait_while(slot.lock().unwrap(), is_idle).unwrap();
            if slot.closed {
                return;
            }
            slot.job.take()
        };
        if let Some(job) = job {
            // The next one may do better.
            let _ = catch_unwind(AssertUnwindSafe(job));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    #[test]
    fn only_the_newest_job_is_done() {
        let newest = Newest::new();
        let (tx, rx) = channel();
        let (start, started) = channel();
        // Keep all of them busy, and let one of them fail after that.
        let gates: Vec<_> = (0..WORKERS)
            .map(|i| {
                let (open, gate) = channel::<()>();
                let start = start.clone();
                newest.run(move || {
                    start.send(()).unwrap();
                    gate.recv().unwrap();
                    assert!(i > 0, "on purpose");
                });
                started.recv().unwrap();
                open
            })
            .collect();
        for i in 0..100 {
            let tx = tx.clone();
            newest.run(move || tx.send(i).unwrap());
        }
        assert!(rx.try_recv().is_err());
        gates.iter().for_each(|gate| gate.send(()).unwrap());
        assert_eq!(rx.recv().unwrap(), 99);
        for i in 100..110 {
            let tx = tx.clone();
            newest.run(move || tx.send(i).unwrap());
            assert_eq!(rx.recv().unwrap(), i);
        }
        assert!(rx.try_recv().is_err());
    }
}
