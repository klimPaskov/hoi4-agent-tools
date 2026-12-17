//! Fair, cancellable admission to this process's execution capacity.
//!
//! Adapted from `src/hoi4_agent_tools/core/request-scheduler.ts`, commit `b55a8aad`. It shares
//! capacity across all sessions using one engine: waiting sessions are served in turn, so one busy
//! session cannot starve the others, and a cancelled wait frees its place and its byte reservation.

use std::sync::{Arc, Condvar, Mutex};

use crate::clock::CancelToken;
use crate::error::{JobError, JobResult};

struct Pending {
    ticket: u64,
    owner: u64,
    bytes: usize,
}

#[derive(Default)]
struct State {
    active: usize,
    pending_bytes: usize,
    pending: Vec<Pending>,
    last_owner: Option<u64>,
    started: Vec<u64>,
    next_ticket: u64,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    capacity: usize,
    max_pending: usize,
    max_pending_bytes: usize,
}

/// Admits at most `capacity` actions at once, in fair order.
#[derive(Clone)]
pub struct RequestScheduler {
    shared: Arc<Shared>,
}

impl RequestScheduler {
    pub fn new(capacity: usize) -> Self {
        Self::with_limits(capacity, 1024, 134_217_728)
    }

    pub fn with_limits(capacity: usize, max_pending: usize, max_pending_bytes: usize) -> Self {
        assert!(capacity >= 1, "Execution capacity must be a positive integer");
        Self { shared: Arc::new(Shared { state: Mutex::new(State::default()), wake: Condvar::new(), capacity, max_pending, max_pending_bytes }) }
    }

    /// Runs `action` once admitted. `owner` identifies the session; `bytes` is the size reserved
    /// in the queue while it waits.
    pub fn run<T>(&self, owner: u64, bytes: usize, cancel: &CancelToken, action: impl FnOnce() -> JobResult<T>) -> JobResult<T> {
        cancel.check()?;
        let shared = &self.shared;
        let ticket = {
            let mut state = shared.state.lock().expect("scheduler lock");
            if state.pending.len() >= shared.max_pending || bytes > shared.max_pending_bytes.saturating_sub(state.pending_bytes) {
                return Err(JobError::new("REQUEST_QUEUE_FULL", "The server request queue is full; retry after current work completes"));
            }
            let ticket = state.next_ticket;
            state.next_ticket += 1;
            state.pending.push(Pending { ticket, owner, bytes });
            state.pending_bytes += bytes;
            self.drain(&mut state);
            ticket
        };
        // A cancelled wait wakes the queue; the lock is taken first so the wake cannot be lost.
        let waker = {
            let shared = shared.clone();
            cancel.on_cancel(move || {
                let _guard = shared.state.lock();
                shared.wake.notify_all();
            })
        };
        {
            let mut state = shared.state.lock().expect("scheduler lock");
            loop {
                if let Some(position) = state.started.iter().position(|started| *started == ticket) {
                    state.started.swap_remove(position);
                    break;
                }
                if cancel.is_cancelled() {
                    if let Some(position) = state.pending.iter().position(|entry| entry.ticket == ticket) {
                        let entry = state.pending.remove(position);
                        state.pending_bytes -= entry.bytes;
                        self.drain(&mut state);
                        return Err(cancel.reason().unwrap_or_else(|| JobError::aborted("Request cancelled")));
                    }
                }
                state = shared.wake.wait(state).expect("scheduler lock");
            }
        }
        drop(waker);
        let outcome = cancel.check().and_then(|()| action());
        let mut state = shared.state.lock().expect("scheduler lock");
        state.active -= 1;
        self.drain(&mut state);
        outcome
    }

    fn drain(&self, state: &mut State) {
        let shared = &self.shared;
        while state.active < shared.capacity && !state.pending.is_empty() {
            let other = state.pending.iter().position(|entry| Some(entry.owner) != state.last_owner).unwrap_or(0);
            let entry = state.pending.remove(other);
            // Move this session's remaining work behind every other waiting session. Merely
            // avoiding the last owner can alternate two busy sessions forever.
            let (same, others): (Vec<Pending>, Vec<Pending>) = std::mem::take(&mut state.pending).into_iter().partition(|pending| pending.owner == entry.owner);
            state.pending = others.into_iter().chain(same).collect();
            state.pending_bytes -= entry.bytes;
            state.active += 1;
            state.last_owner = Some(entry.owner);
            state.started.push(entry.ticket);
        }
        shared.wake.notify_all();
    }

    /// How many actions run now (for tests).
    pub fn active(&self) -> usize {
        self.shared.state.lock().expect("scheduler lock").active
    }

    /// How many bytes the waiting requests reserve (for tests).
    pub fn pending_bytes(&self) -> usize {
        self.shared.state.lock().expect("scheduler lock").pending_bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    #[test]
    fn finishes_a_burst_of_100_calls_without_exceeding_capacity() {
        let scheduler = RequestScheduler::new(3);
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let done = Arc::new(AtomicUsize::new(0));
        let threads: Vec<_> = (0..100)
            .map(|index| {
                let (scheduler, active, peak, done) = (scheduler.clone(), active.clone(), peak.clone(), done.clone());
                std::thread::spawn(move || {
                    scheduler
                        .run(index % 7, 1024, &CancelToken::new(), || {
                            let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                            peak.fetch_max(now, Ordering::SeqCst);
                            std::thread::yield_now();
                            active.fetch_sub(1, Ordering::SeqCst);
                            done.fetch_add(1, Ordering::SeqCst);
                            Ok(())
                        })
                        .unwrap();
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(done.load(Ordering::SeqCst), 100);
        assert!(peak.load(Ordering::SeqCst) <= 3);
        assert_eq!(scheduler.active(), 0);
        assert_eq!(scheduler.pending_bytes(), 0);
    }

    #[test]
    fn removes_cancelled_waiters_and_frees_their_byte_reservation() {
        let scheduler = RequestScheduler::with_limits(1, 8, 4096);
        let (entered, entered_receiver) = mpsc::channel();
        let (release, release_receiver) = mpsc::channel::<()>();
        let holder = {
            let scheduler = scheduler.clone();
            std::thread::spawn(move || {
                scheduler
                    .run(1, 10, &CancelToken::new(), || {
                        entered.send(()).unwrap();
                        release_receiver.recv().unwrap();
                        Ok(())
                    })
                    .unwrap();
            })
        };
        entered_receiver.recv().unwrap();
        let token = CancelToken::new();
        let waiter = {
            let (scheduler, token) = (scheduler.clone(), token.clone());
            std::thread::spawn(move || scheduler.run(2, 4000, &token, || Ok(())))
        };
        while scheduler.pending_bytes() == 0 {
            std::thread::yield_now();
        }
        // A request that does not fit the reservation is refused while the waiter holds its bytes.
        let refused = scheduler.run(3, 200, &CancelToken::new(), || Ok(())).unwrap_err();
        assert_eq!(refused.code, "REQUEST_QUEUE_FULL");
        token.cancel();
        assert!(waiter.join().unwrap().unwrap_err().is_abort());
        assert_eq!(scheduler.pending_bytes(), 0);
        release.send(()).unwrap();
        holder.join().unwrap();
        // Capacity recovered: the same request now runs.
        scheduler.run(3, 200, &CancelToken::new(), || Ok(())).unwrap();
    }

    #[test]
    fn recovers_capacity_after_a_failure() {
        let scheduler = RequestScheduler::new(1);
        let error = scheduler.run::<()>(1, 1, &CancelToken::new(), || Err(JobError::new("BOOM", "no"))).unwrap_err();
        assert_eq!(error.code, "BOOM");
        scheduler.run(1, 1, &CancelToken::new(), || Ok(())).unwrap();
    }

    #[test]
    fn rotates_across_every_waiting_session() {
        let scheduler = RequestScheduler::new(1);
        let (entered, entered_receiver) = mpsc::channel();
        let (release, release_receiver) = mpsc::channel::<()>();
        let blocker = {
            let scheduler = scheduler.clone();
            std::thread::spawn(move || {
                scheduler
                    .run(0, 1, &CancelToken::new(), || {
                        entered.send(()).unwrap();
                        release_receiver.recv().unwrap();
                        Ok(())
                    })
                    .unwrap();
            })
        };
        entered_receiver.recv().unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut threads = Vec::new();
        // Sessions 1, 2 and 3 queue two requests each; the first request of each is queued in turn.
        for round in 0..2 {
            for session in 1..=3_u64 {
                let (queue, order) = (scheduler.clone(), order.clone());
                let expected_queued = (round * 3 + (session as usize - 1) + 1) * 8;
                threads.push(std::thread::spawn(move || {
                    queue
                        .run(session, 8, &CancelToken::new(), || {
                            order.lock().unwrap().push(session);
                            Ok(())
                        })
                        .unwrap();
                }));
                while scheduler.pending_bytes() < expected_queued {
                    std::thread::yield_now();
                }
            }
        }
        release.send(()).unwrap();
        blocker.join().unwrap();
        for thread in threads {
            thread.join().unwrap();
        }
        let order = order.lock().unwrap().clone();
        assert_eq!(order, vec![1, 2, 3, 1, 2, 3]);
    }
}
