//! A few threads that stay, for work done on every picture in bands. Starting threads
//! for each picture (as `std::thread::scope` would) costs more than some of the work.
//!
//! `run` lends the workers a closure that borrows from the caller's stack. That is sound
//! because `run` does not return, by any road, before every worker has finished with it:
//! see the comments there.

use std::{
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread::{self, JoinHandle},
};

type Work<'a> = dyn Fn(usize) + Sync + 'a;

#[derive(Default)]
struct State {
    /// The job in hand: what to call, with each number below `count` once.
    work: Option<*const Work<'static>>,
    count: usize,
    /// The next number nobody has taken yet.
    next: usize,
    /// How many calls are being made right now.
    running: usize,
    panicked: bool,
    stop: bool,
}

// SAFETY: the pointer is only followed while `run` keeps what it points at alive, and
// what it points at is `Sync`.
unsafe impl Send for State {}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    /// There is work to take, or it is time to go.
    wake: Condvar,
    /// A call has finished.
    done: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub(crate) struct Pool {
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
}

impl Pool {
    /// For work in up to `threads` parts at once: the caller's thread does one of them,
    /// so one fewer is started. If a thread cannot be started the pool is that much
    /// smaller, down to the caller alone.
    pub fn new(threads: usize) -> Self {
        let shared = Arc::new(Shared::default());
        let workers = (1..threads.max(1))
            .filter_map(|index| {
                let shared = shared.clone();
                thread::Builder::new()
                    .name(format!("tincan-convert-{index}"))
                    .spawn(move || worker(&shared))
                    .ok()
            })
            .collect();
        Self { shared, workers }
    }

    /// How many parts are worth cutting the work into.
    pub fn threads(&self) -> usize {
        self.workers.len() + 1
    }

    /// Calls `work` with every number below `count`, each once, on this thread and the
    /// pool's, and returns when all of them have returned. Panics if any of them did.
    pub fn run(&self, count: usize, work: &Work<'_>) {
        if self.workers.is_empty() || count <= 1 {
            (0..count).for_each(work);
            return;
        }
        // SAFETY: only the lifetime is changed. The pointer is put where the workers
        // find it, and `Finish` below, on every way out of this function (a panic in
        // `work` on this thread included), first stops further numbers being taken, then
        // waits until no call is running, then takes the pointer away again, all under
        // the lock the workers hold while they take a number. So no worker follows the
        // pointer after this function has returned.
        let lent: *const Work<'static> = unsafe { std::mem::transmute(work as *const Work<'_>) };
        {
            let mut state = self.shared.lock();
            state.work = Some(lent);
            state.count = count;
            state.next = 0;
            state.panicked = false;
        }
        self.shared.wake.notify_all();
        let finish = Finish(&self.shared);
        loop {
            let mut state = self.shared.lock();
            if state.next >= state.count {
                break;
            }
            let index = state.next;
            state.next += 1;
            drop(state);
            work(index);
        }
        drop(finish);
        if std::mem::take(&mut self.shared.lock().panicked) {
            panic!("a part of the picture's conversion panicked");
        }
    }
}

/// Ends a job: see `Pool::run`.
struct Finish<'a>(&'a Shared);

impl Drop for Finish<'_> {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.next = state.count;
        while state.running > 0 {
            state = self.0.done.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.work = None;
    }
}

fn worker(shared: &Shared) {
    let mut state = shared.lock();
    loop {
        if state.stop {
            return;
        }
        let Some(work) = state.work.filter(|_| state.next < state.count) else {
            state = shared.wake.wait(state).unwrap_or_else(|e| e.into_inner());
            continue;
        };
        let index = state.next;
        state.next += 1;
        state.running += 1;
        drop(state);
        // SAFETY: the number was taken, and `running` raised, under the lock while the
        // job was in hand: `Pool::run` is still waiting, and what it lent is alive.
        let outcome = catch_unwind(AssertUnwindSafe(|| unsafe { (*work)(index) }));
        state = shared.lock();
        state.running -= 1;
        state.panicked |= outcome.is_err();
        shared.done.notify_all();
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.shared.lock().stop = true;
        self.shared.wake.notify_all();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn every_part_is_done_once_and_before_run_returns() {
        for threads in [1, 2, 4] {
            let pool = Pool::new(threads);
            assert_eq!(pool.threads(), threads);
            for count in [0, 1, 3, 4, 9] {
                for _ in 0..200 {
                    // Borrowed from this stack, which is the point.
                    let done: Vec<AtomicUsize> = (0..count).map(|_| AtomicUsize::new(0)).collect();
                    pool.run(count, &|index| {
                        done[index].fetch_add(1, Ordering::Relaxed);
                    });
                    assert!(
                        done.iter().all(|n| n.load(Ordering::Relaxed) == 1),
                        "{threads} threads, {count} parts"
                    );
                }
            }
        }
    }

    #[test]
    fn the_parts_run_on_more_than_one_thread() {
        let pool = Pool::new(3);
        let seen = Mutex::new(std::collections::HashSet::new());
        for _ in 0..50 {
            pool.run(3, &|_| {
                seen.lock().unwrap().insert(thread::current().id());
                thread::sleep(std::time::Duration::from_millis(1));
            });
        }
        assert!(seen.lock().unwrap().len() > 1);
    }

    #[test]
    fn a_panic_in_a_part_reaches_the_caller_and_the_pool_goes_on() {
        let pool = Pool::new(3);
        for bad in 0..3 {
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                pool.run(3, &|index| {
                    if index == bad {
                        panic!("on purpose");
                    }
                });
            }));
            assert!(outcome.is_err());
        }
        let done = AtomicUsize::new(0);
        pool.run(8, &|_| {
            done.fetch_add(1, Ordering::Relaxed);
        });
        assert_eq!(done.load(Ordering::Relaxed), 8);
    }
}
