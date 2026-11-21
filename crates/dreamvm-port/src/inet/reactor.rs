//! One `poll(2)` thread that drives every inet port's readiness and timeouts.
//!
//! Each iteration asks every registered port what it waits for, polls those
//! descriptors with the nearest timeout, and hands readiness and expiry back to
//! the port. Control calls wake the thread through a pipe after changing what
//! a port waits for.

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Instant;

use rustix::event::{PollFd, PollFlags, Timespec, poll};

use super::InetPort;

/// What a port currently waits for.
pub(crate) struct Interest {
    /// The descriptors to poll.
    pub(crate) sockets: Vec<Watch>,
    /// The earliest pending timeout.
    pub(crate) deadline: Option<Instant>,
}

/// One descriptor a port selects, by the number the driver selects on.
pub(crate) struct Watch {
    pub(crate) event: i32,
    /// When the port last selected it; the latest selector owns the number.
    pub(crate) stamp: u64,
    pub(crate) fd: Arc<OwnedFd>,
    pub(crate) read: bool,
    pub(crate) write: bool,
}

/// Readiness the reactor observed for one port, over all its descriptors.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Ready {
    pub(crate) readable: bool,
    pub(crate) writable: bool,
}

/// What one polled descriptor reported.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Fired {
    pub(crate) event: i32,
    pub(crate) readable: bool,
    pub(crate) writable: bool,
}

#[derive(Default)]
pub(crate) struct Reactor {
    ports: Mutex<HashMap<u64, Weak<InetPort>>>,
    wake_tx: OnceLock<OwnedFd>,
}

impl Reactor {
    /// Registers `port` under its port word, starting the thread on first use.
    pub(crate) fn register(self: &Arc<Self>, key: u64, port: &Arc<InetPort>) {
        lock(&self.ports).insert(key, Arc::downgrade(port));
        self.start();
        self.wake();
    }

    /// The registered port under `key`, if it is still open.
    pub(crate) fn port(&self, key: u64) -> Option<Arc<InetPort>> {
        lock(&self.ports).get(&key).and_then(Weak::upgrade)
    }

    pub(crate) fn deregister(&self, key: u64) {
        lock(&self.ports).remove(&key);
        self.wake();
    }

    /// Makes the thread re-read every port's interest.
    pub(crate) fn wake(&self) {
        if let Some(tx) = self.wake_tx.get() {
            let _ = rustix::io::write(tx, &[1]);
        }
    }

    fn start(self: &Arc<Self>) {
        if self.wake_tx.get().is_some() {
            return;
        }
        let Ok((rx, tx)) = rustix::pipe::pipe_with(
            rustix::pipe::PipeFlags::CLOEXEC | rustix::pipe::PipeFlags::NONBLOCK,
        ) else {
            return;
        };
        if self.wake_tx.set(tx).is_err() {
            return;
        }
        let reactor = Arc::downgrade(self);
        let _ = std::thread::Builder::new()
            .name("dreamvm-inet-poll".to_owned())
            .spawn(move || run(&reactor, &rx));
    }
}

fn run(reactor: &Weak<Reactor>, wake_rx: &OwnedFd) {
    let mut drain = [0u8; 64];
    loop {
        while matches!(rustix::io::read(wake_rx, &mut drain), Ok(n) if n > 0) {}
        let Some(this) = reactor.upgrade() else {
            return;
        };
        let ports: Vec<Arc<InetPort>> = lock(&this.ports)
            .values()
            .filter_map(Weak::upgrade)
            .collect();
        drop(this);

        let interests: Vec<Interest> = ports.iter().map(|p| p.interest()).collect();
        let deadline = interests.iter().filter_map(|i| i.deadline).min();
        let mut fds = vec![PollFd::new(wake_rx, PollFlags::IN)];
        // A descriptor number two ports select belongs to the later one.
        let mut owner: HashMap<i32, u64> = HashMap::new();
        for watch in interests.iter().flat_map(|i| &i.sockets) {
            let stamp = owner.entry(watch.event).or_insert(watch.stamp);
            *stamp = (*stamp).max(watch.stamp);
        }
        let mut polled = Vec::new();
        for (idx, interest) in interests.iter().enumerate() {
            for watch in &interest.sockets {
                if owner.get(&watch.event) != Some(&watch.stamp) {
                    continue;
                }
                let mut flags = PollFlags::empty();
                if watch.read {
                    flags |= PollFlags::IN;
                }
                if watch.write {
                    flags |= PollFlags::OUT;
                }
                if !flags.is_empty() {
                    fds.push(PollFd::new(watch.fd.as_ref(), flags));
                    polled.push((idx, watch.event, watch.read, watch.write));
                }
            }
        }
        let timeout = deadline.map(|d| {
            let wait = d.saturating_duration_since(Instant::now());
            Timespec {
                tv_sec: i64::try_from(wait.as_secs()).unwrap_or(i64::MAX),
                tv_nsec: i64::from(wait.subsec_nanos()),
            }
        });
        if let Err(err) = poll(&mut fds, timeout.as_ref())
            && err != rustix::io::Errno::INTR
        {
            return;
        }
        let mut fired = vec![Vec::new(); ports.len()];
        // An error or hangup is reported as whichever mode the descriptor waits for.
        for (fd, &(idx, event, read, write)) in fds.iter().skip(1).zip(&polled) {
            let rev = fd.revents();
            let failed = rev.intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL);
            let readable = read && (failed || rev.contains(PollFlags::IN));
            let writable = write && (failed || rev.contains(PollFlags::OUT));
            if readable || writable {
                fired[idx].push(Fired {
                    event,
                    readable,
                    writable,
                });
            }
        }
        drop(fds);
        drop(interests);
        let now = Instant::now();
        for (port, fired) in ports.iter().zip(fired) {
            port.on_event(&fired, now);
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}
