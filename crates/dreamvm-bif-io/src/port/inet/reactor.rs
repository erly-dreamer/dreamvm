//! One `poll(2)` thread that drives every inet port's readiness and timeouts.
//!
//! The reactor caches the active port list and polled descriptor table in
//! thread-local scratch buffers and rebuilds them only when a registration
//! generation counter advances or a port's interest changes, avoiding per-wakeup
//! `Mutex` acquisitions, `HashMap` allocations, and `Vec` rebuilds.

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Instant;

use rustix::event::{PollFd, PollFlags, Timespec, poll};

use super::InetPort;

/// One descriptor a port selects, by the number the driver selects on.
pub(crate) struct WatchSlot {
    pub(crate) port_idx: usize,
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
    /// Advances on port registration and deregistration.
    reg_gen: AtomicU64,
    /// Advances whenever external callers wake the reactor after changing interest.
    interest_gen: AtomicU64,
    wake_tx: OnceLock<OwnedFd>,
}

impl Reactor {
    /// Registers `port` under its port word, starting the thread on first use.
    pub(crate) fn register(self: &Arc<Self>, key: u64, port: &Arc<InetPort>) {
        lock(&self.ports).insert(key, Arc::downgrade(port));
        self.reg_gen.fetch_add(1, Ordering::Release);
        self.start();
        self.wake();
    }

    /// The registered port under `key`, if it is still open.
    pub(crate) fn port(&self, key: u64) -> Option<Arc<InetPort>> {
        lock(&self.ports).get(&key).and_then(Weak::upgrade)
    }

    pub(crate) fn deregister(&self, key: u64) {
        lock(&self.ports).remove(&key);
        self.reg_gen.fetch_add(1, Ordering::Release);
        self.wake();
    }

    /// Makes the thread re-read every port's interest.
    pub(crate) fn wake(&self) {
        self.interest_gen.fetch_add(1, Ordering::Release);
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
    let mut cached_reg = u64::MAX;
    let mut ports: Vec<Arc<InetPort>> = Vec::new();
    let mut port_deadlines: Vec<Option<Instant>> = Vec::new();
    let mut port_deferred: Vec<bool> = Vec::new();
    let mut raw_watches: Vec<WatchSlot> = Vec::new();
    let mut active_watches: Vec<WatchSlot> = Vec::new();
    let mut owner: HashMap<i32, u64> = HashMap::new();
    let mut fired_buf: Vec<(usize, Fired)> = Vec::new();
    let mut port_fired_scratch: Vec<Fired> = Vec::new();

    loop {
        while matches!(rustix::io::read(wake_rx, &mut drain), Ok(n) if n > 0) {}
        let Some(this) = reactor.upgrade() else {
            return;
        };
        let cur_reg = this.reg_gen.load(Ordering::Acquire);
        let cached_int = this.interest_gen.load(Ordering::Acquire);
        if cur_reg != cached_reg {
            ports.clear();
            ports.extend(lock(&this.ports).values().filter_map(Weak::upgrade));
            cached_reg = cur_reg;
        }
        drop(this);

        port_deadlines.clear();
        port_deferred.clear();
        raw_watches.clear();
        active_watches.clear();
        owner.clear();

        let mut min_deadline: Option<Instant> = None;
        let mut any_deferred = false;
        for (idx, port) in ports.iter().enumerate() {
            let (deadline, has_deferred) = port.fill_interest(idx, &mut raw_watches);
            port_deadlines.push(deadline);
            port_deferred.push(has_deferred);
            if let Some(d) = deadline {
                min_deadline = Some(min_deadline.map_or(d, |m| m.min(d)));
            }
            any_deferred |= has_deferred;
        }

        if any_deferred {
            let now = Instant::now();
            for (idx, port) in ports.iter().enumerate() {
                if port_deferred[idx] {
                    let _ = port.on_event(&[], now);
                }
            }
            continue;
        }

        // A descriptor number two ports select belongs to the later one.
        if raw_watches.len() <= 1 {
            for w in raw_watches.drain(..) {
                if w.read || w.write {
                    active_watches.push(w);
                }
            }
        } else {
            for watch in &raw_watches {
                let stamp = owner.entry(watch.event).or_insert(watch.stamp);
                *stamp = (*stamp).max(watch.stamp);
            }
            for w in raw_watches.drain(..) {
                if owner.get(&w.event) == Some(&w.stamp) && (w.read || w.write) {
                    active_watches.push(w);
                }
            }
        }

        let mut fds = Vec::with_capacity(1 + active_watches.len());
        fds.push(PollFd::new(wake_rx, PollFlags::IN));
        for w in &active_watches {
            let mut flags = PollFlags::empty();
            if w.read {
                flags |= PollFlags::IN;
            }
            if w.write {
                flags |= PollFlags::OUT;
            }
            fds.push(PollFd::new(w.fd.as_ref(), flags));
        }

        // Steady-state inner poll loop: zero heap allocations and zero registry locks
        // while the port set and watch masks remain unchanged.
        loop {
            let timeout = min_deadline.map(|d| {
                let wait = d.saturating_duration_since(Instant::now());
                Timespec {
                    tv_sec: i64::try_from(wait.as_secs()).unwrap_or(i64::MAX),
                    tv_nsec: i64::from(wait.subsec_nanos()),
                }
            });
            match poll(&mut fds, timeout.as_ref()) {
                Ok(_) => {}
                Err(rustix::io::Errno::INTR) => continue,
                Err(_) => return,
            }

            if fds[0]
                .revents()
                .intersects(PollFlags::IN | PollFlags::ERR | PollFlags::HUP)
            {
                while matches!(rustix::io::read(wake_rx, &mut drain), Ok(n) if n > 0) {}
            }

            let Some(this) = reactor.upgrade() else {
                return;
            };
            let reg_changed = this.reg_gen.load(Ordering::Acquire) != cached_reg;
            let int_changed = this.interest_gen.load(Ordering::Acquire) != cached_int;
            drop(this);

            fired_buf.clear();
            // An error or hangup is reported as whichever mode the descriptor waits for.
            for (fd, w) in fds.iter().skip(1).zip(&active_watches) {
                let rev = fd.revents();
                if rev.is_empty() {
                    continue;
                }
                let failed = rev.intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL);
                let readable = w.read && (failed || rev.contains(PollFlags::IN));
                let writable = w.write && (failed || rev.contains(PollFlags::OUT));
                if readable || writable {
                    fired_buf.push((
                        w.port_idx,
                        Fired {
                            event: w.event,
                            readable,
                            writable,
                        },
                    ));
                }
            }

            let now = Instant::now();
            let mut needs_rebuild = reg_changed || int_changed;

            // `active_watches` was filled in ascending `port_idx` order, so entries
            // for each port are contiguous in `fired_buf`.
            let mut i = 0;
            while i < fired_buf.len() {
                let pidx = fired_buf[i].0;
                let start = i;
                while i < fired_buf.len() && fired_buf[i].0 == pidx {
                    i += 1;
                }
                if i - start == 1 {
                    let single = [fired_buf[start].1];
                    if ports[pidx].on_event(&single, now) {
                        needs_rebuild = true;
                    }
                } else {
                    port_fired_scratch.clear();
                    port_fired_scratch.extend(fired_buf[start..i].iter().map(|&(_, f)| f));
                    if ports[pidx].on_event(&port_fired_scratch, now) {
                        needs_rebuild = true;
                    }
                }
            }

            if min_deadline.is_some_and(|d| d <= now) {
                for (pidx, &dl) in port_deadlines.iter().enumerate() {
                    if dl.is_some_and(|d| d <= now) && !fired_buf.iter().any(|&(fp, _)| fp == pidx)
                    {
                        let _ = ports[pidx].on_event(&[], now);
                    }
                }
                needs_rebuild = true;
            }

            if needs_rebuild {
                break;
            }
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}
