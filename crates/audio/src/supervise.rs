//! Keeps one sound device open for as long as a call lasts. A device that cannot be
//! opened is tried again every few seconds (a headset plugged in mid-call starts working);
//! one that goes away while open is reopened at once, which lands on the system's default
//! when the chosen one is gone. The person is told once per outage, not once per attempt.
//!
//! Generic over what "open" and "work" mean, so that it can be tested without a sound card.

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use anyhow::Result;

/// What one turn of work on an open device came to.
pub(crate) enum Step {
    Continue,
    /// The device is gone or has to be opened again.
    Lost,
}

/// How long to wait between attempts to open a device that will not open.
pub(crate) const RETRY: Duration = Duration::from_secs(5);
/// A device lost again sooner than this after opening is treated as one that will not
/// open: wait before the next attempt, and say nothing more.
const SETTLED: Duration = Duration::from_secs(10);

/// Runs until `stop` is set. `open` makes the device (called again after a loss or a
/// failure); `work` does one turn on it and should block for a few milliseconds at most.
/// `on_error` gets what the person should be told; `what` names the device in it.
pub(crate) fn supervise<S>(
    stop: &AtomicBool,
    what: &str,
    retry: Duration,
    on_error: &dyn Fn(String),
    mut open: impl FnMut() -> Result<S>,
    mut work: impl FnMut(&mut S) -> Step,
) {
    // Whether the person already knows this device is not working.
    let mut told = false;
    while !stop.load(Ordering::Relaxed) {
        match open() {
            Ok(mut device) => {
                let opened = Instant::now();
                loop {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    if let Step::Lost = work(&mut device) {
                        break;
                    }
                    if told && opened.elapsed() >= SETTLED {
                        told = false;
                    }
                }
                drop(device);
                if !told {
                    told = true;
                    on_error(format!("{what} disconnected. Trying another one."));
                }
                if opened.elapsed() >= SETTLED.min(retry) {
                    continue;
                }
            }
            Err(err) => {
                if !told {
                    told = true;
                    on_error(format!("{what} unavailable: {err:#}"));
                }
            }
        }
        // Parked rather than asleep, so that stopping does not have to wait this out.
        let until = Instant::now() + retry;
        while !stop.load(Ordering::Relaxed) {
            let now = Instant::now();
            if now >= until {
                break;
            }
            std::thread::park_timeout(until - now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use anyhow::anyhow;

    #[test]
    fn a_lost_device_is_reopened_and_reported_once() {
        let stop = AtomicBool::new(false);
        let said = Mutex::new(Vec::new());
        let mut opened = 0;
        let mut turns = 0;
        supervise(
            &stop,
            "Microphone",
            Duration::from_millis(1),
            &|message| said.lock().unwrap().push(message),
            || {
                opened += 1;
                Ok(opened)
            },
            |device: &mut i32| {
                turns += 1;
                match (*device, turns) {
                    // The first is unplugged after three turns, the second straight away.
                    (1, 3) | (2, _) => Step::Lost,
                    (3, 10) => {
                        stop.store(true, Ordering::Relaxed);
                        Step::Continue
                    }
                    _ => Step::Continue,
                }
            },
        );
        assert_eq!(opened, 3);
        assert_eq!(
            *said.lock().unwrap(),
            vec!["Microphone disconnected. Trying another one."]
        );
    }

    #[test]
    fn a_device_that_will_not_open_is_tried_again() {
        let stop = AtomicBool::new(false);
        let said = Mutex::new(Vec::new());
        let mut attempts = 0;
        supervise(
            &stop,
            "Speakers",
            Duration::from_millis(1),
            &|message| said.lock().unwrap().push(message),
            || {
                attempts += 1;
                if attempts < 4 {
                    Err(anyhow!("no speakers found"))
                } else {
                    Ok(())
                }
            },
            |_| {
                stop.store(true, Ordering::Relaxed);
                Step::Continue
            },
        );
        assert_eq!(attempts, 4);
        assert_eq!(
            *said.lock().unwrap(),
            vec!["Speakers unavailable: no speakers found"]
        );
    }

    #[test]
    fn stopping_does_not_wait_out_a_retry() {
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let started = Instant::now();
        let thread = std::thread::spawn(move || {
            supervise(
                &flag,
                "Speakers",
                Duration::from_secs(60),
                &|_| {},
                || Err::<(), _>(anyhow!("nothing there")),
                |_| Step::Continue,
            )
        });
        std::thread::sleep(Duration::from_millis(50));
        stop.store(true, Ordering::Relaxed);
        thread.thread().unpark();
        thread.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
