//! One reactor thread (`epoll(7)` on Linux, `poll(2)` elsewhere) that drives
//! every inet port's readiness and timeouts.
//!
//! On Linux, `epoll` attaches to the underlying open file description without
//! holding an in-flight `fdget` reference during waits and detaches closed
//! `FDOPEN` donor sockets automatically without attaching recycled descriptor
//! numbers across unrelated rebuilds.

use std::collections::HashMap;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use dreamvm_core_actor::io_port_driver::PortError;

use super::InetPort;

/// One descriptor a port selects, by the number the driver selects on.
pub(crate) struct WatchSlot {
    pub(crate) port_idx: usize,
    #[cfg(target_os = "linux")]
    pub(crate) port_key: u64,
    pub(crate) event: i32,
    /// Monotonic socket-installation epoch (`OPEN` / `FDOPEN`) on this port.
    pub(crate) epoch: u64,
    /// When the port last selected it; the latest selector owns the number.
    pub(crate) stamp: u64,
    /// Owned socket for driver-allocated (`OPEN`) watches, or `None` for caller-owned
    /// `FDOPEN` donor ordinals so superseded donors are not held open.
    pub(crate) fd: Option<Arc<OwnedFd>>,
    /// Expected `(st_dev, st_ino)` captured at `FDOPEN` admission for donor watches.
    pub(crate) inode: Option<(u64, u64)>,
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
    pub(crate) epoch: u64,
    pub(crate) readable: bool,
    pub(crate) writable: bool,
    pub(crate) nval: bool,
}

#[derive(Default)]
pub(crate) struct Reactor {
    ports: Mutex<HashMap<u64, Weak<InetPort>>>,
    /// Advances on port registration and deregistration.
    reg_gen: AtomicU64,
    /// Advances whenever external callers wake the reactor after changing interest.
    interest_gen: AtomicU64,
    /// Counts non-timeout `epoll_wait` / `poll` returns for idle-spin assertions in tests.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) poll_wakeups: AtomicU64,
    /// Published `true` strictly after the reactor thread is spawned and `wake_tx` is stored.
    started: AtomicBool,
    /// Dekker-ordered wake coalescing flag paired with `reg_gen`/`interest_gen`.
    wake_pending: Arc<AtomicBool>,
    wake_tx: Mutex<Option<OwnedFd>>,
}

impl Reactor {
    /// Ensures the reactor thread is running before a port slot is allocated.
    ///
    /// Spawns the thread *before* publishing `wake_tx` / `started` so a transient
    /// `EAGAIN` / `EMFILE` never permanently poisons `inet_drv`; the next call retries.
    pub(crate) fn ensure_started(self: &Arc<Self>) -> Result<(), PortError> {
        if self.started.load(Ordering::Acquire) {
            return Ok(());
        }
        let mut guard = lock(&self.wake_tx);
        if self.started.load(Ordering::Acquire) {
            return Ok(());
        }
        let (rx, tx) = rustix::pipe::pipe_with(
            rustix::pipe::PipeFlags::CLOEXEC | rustix::pipe::PipeFlags::NONBLOCK,
        )
        .map_err(|_| PortError::SystemLimit)?;
        #[cfg(target_os = "linux")]
        let poller = {
            let poller =
                crate::net::raw_sockopt::EpollPoller::new().map_err(|_| PortError::SystemLimit)?;
            poller
                .add(rx.as_raw_fd(), libc::EPOLLIN as u32, WAKE_TOKEN)
                .map_err(|_| PortError::SystemLimit)?;
            poller
        };
        let reactor = Arc::downgrade(self);
        let wake_pending = Arc::clone(&self.wake_pending);
        #[cfg(target_os = "linux")]
        std::thread::Builder::new()
            .name("dreamvm-inet-poll".to_owned())
            .spawn(move || run(&reactor, &rx, poller, &wake_pending))
            .map_err(|_| PortError::SystemLimit)?;
        #[cfg(not(target_os = "linux"))]
        std::thread::Builder::new()
            .name("dreamvm-inet-poll".to_owned())
            .spawn(move || run(&reactor, &rx, &wake_pending))
            .map_err(|_| PortError::SystemLimit)?;
        *guard = Some(tx);
        self.started.store(true, Ordering::Release);
        Ok(())
    }

    /// Registers `port` under its port word. Callers invoke [`Self::ensure_started`]
    /// prior to opening the port slot so registration never fails silently.
    pub(crate) fn register(self: &Arc<Self>, key: u64, port: &Arc<InetPort>) {
        lock(&self.ports).insert(key, Arc::downgrade(port));
        self.reg_gen.fetch_add(1, Ordering::SeqCst);
        let _ = self.ensure_started();
        self.wake();
    }

    /// The registered port under `key`, if it is still open.
    pub(crate) fn port(&self, key: u64) -> Option<Arc<InetPort>> {
        lock(&self.ports).get(&key).and_then(Weak::upgrade)
    }

    pub(crate) fn deregister(&self, key: u64) {
        lock(&self.ports).remove(&key);
        self.reg_gen.fetch_add(1, Ordering::SeqCst);
        self.wake();
    }

    /// Makes the thread re-read every port's interest, coalescing bursts via Dekker ordering.
    pub(crate) fn wake(&self) {
        self.interest_gen.fetch_add(1, Ordering::SeqCst);
        if !self.started.load(Ordering::Acquire) {
            return;
        }
        if self.wake_pending.swap(true, Ordering::SeqCst) {
            return;
        }
        let guard = lock(&self.wake_tx);
        let Some(ref tx) = *guard else {
            self.wake_pending.store(false, Ordering::SeqCst);
            return;
        };
        loop {
            match rustix::io::write(tx, &[1]) {
                Ok(_) | Err(rustix::io::Errno::AGAIN) => return,
                Err(rustix::io::Errno::INTR) => {}
                Err(_) => {
                    self.wake_pending.store(false, Ordering::SeqCst);
                    return;
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
const WAKE_TOKEN: u64 = u64::MAX;

fn deadline_timeout_ms(min_deadline: Option<Instant>) -> libc::c_int {
    match min_deadline {
        None => -1,
        Some(d) => {
            let now = Instant::now();
            if d <= now {
                0
            } else {
                let wait = d - now;
                let ms = wait.as_millis();
                if ms == 0 {
                    1
                } else {
                    libc::c_int::try_from(ms).unwrap_or(libc::c_int::MAX)
                }
            }
        }
    }
}

fn dispatch_fired_and_deadlines(
    ports: &[Arc<InetPort>],
    port_deadlines: &[Option<Instant>],
    fired_buf: &mut [(usize, Fired)],
    port_fired_scratch: &mut Vec<Fired>,
    min_deadline: Option<Instant>,
    now: Instant,
) -> bool {
    let mut changed = false;
    fired_buf.sort_unstable_by_key(|&(pidx, _)| pidx);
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
                changed = true;
            }
        } else {
            port_fired_scratch.clear();
            port_fired_scratch.extend(fired_buf[start..i].iter().map(|&(_, f)| f));
            if ports[pidx].on_event(port_fired_scratch, now) {
                changed = true;
            }
        }
    }

    if min_deadline.is_some_and(|d| d <= now) {
        for (pidx, &dl) in port_deadlines.iter().enumerate() {
            if dl.is_some_and(|d| d <= now) && !fired_buf.iter().any(|&(fp, _)| fp == pidx) {
                let _ = ports[pidx].on_event(&[], now);
            }
        }
        changed = true;
    }
    changed
}

#[cfg(target_os = "linux")]
fn add_watch_checked(
    poller: &crate::net::raw_sockopt::EpollPoller,
    raw_fd: i32,
    is_owned: bool,
    expected_inode: Option<(u64, u64)>,
    events: u32,
    token: u64,
    need_rebuild: &mut bool,
) -> bool {
    if is_owned {
        return poller.add(raw_fd, events, token).is_ok();
    }
    let Some(exp) = expected_inode else {
        return false;
    };
    if crate::net::raw_sockopt::fd_inode_identity(raw_fd).ok() != Some(exp) {
        return false;
    }
    if poller.add(raw_fd, events, token).is_err() {
        return false;
    }
    // Re-check `(st_dev, st_ino)` after `EPOLL_CTL_ADD` so a concurrent donor
    // close + descriptor reuse during `add` is immediately evicted.
    if crate::net::raw_sockopt::fd_inode_identity(raw_fd).ok() != Some(exp) {
        if poller.delete(raw_fd).is_err() {
            *need_rebuild = true;
        }
        return false;
    }
    true
}

#[cfg(target_os = "linux")]
fn run(
    reactor: &Weak<Reactor>,
    wake_rx: &OwnedFd,
    mut poller: crate::net::raw_sockopt::EpollPoller,
    wake_pending: &AtomicBool,
) {
    struct EpollSlot {
        port_key: u64,
        port_idx: usize,
        event: i32,
        epoch: u64,
        fd: Option<Arc<OwnedFd>>,
        inode: Option<(u64, u64)>,
        read: bool,
        write: bool,
        events: u32,
        token: u64,
    }

    let mut drain = [0u8; 64];
    let mut cached_reg = u64::MAX;
    let mut ports: Vec<Arc<InetPort>> = Vec::new();
    let mut port_deadlines: Vec<Option<Instant>> = Vec::new();
    let mut port_deferred: Vec<bool> = Vec::new();
    let mut raw_watches: Vec<WatchSlot> = Vec::new();
    let mut active_watches: Vec<WatchSlot> = Vec::new();
    let mut owner: HashMap<i32, u64> = HashMap::new();
    let mut registered: HashMap<i32, EpollSlot> = HashMap::new();
    let mut token_to_fd: HashMap<u64, i32> = HashMap::new();
    let mut desired_by_fd: HashMap<i32, usize> = HashMap::new();
    let mut stale_fds: Vec<i32> = Vec::new();
    let mut ready_events: Vec<crate::net::raw_sockopt::EpollReadyEvent> = Vec::new();
    let mut fired_buf: Vec<(usize, Fired)> = Vec::new();
    let mut port_fired_scratch: Vec<Fired> = Vec::new();
    let mut next_token: u64 = 1;
    let mut force_rebuild_poller = false;
    let mut last_wait_had_orphan = false;

    loop {
        while matches!(rustix::io::read(wake_rx, &mut drain), Ok(n) if n > 0) {}
        wake_pending.store(false, Ordering::SeqCst);
        let Some(this) = reactor.upgrade() else {
            return;
        };
        let cur_reg = this.reg_gen.load(Ordering::SeqCst);
        let cached_int = this.interest_gen.load(Ordering::SeqCst);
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

        desired_by_fd.clear();
        for (idx, w) in active_watches.iter().enumerate() {
            let raw_fd = w.fd.as_deref().map_or(w.event, AsRawFd::as_raw_fd);
            desired_by_fd.insert(raw_fd, idx);
        }

        let mut need_rebuild_poller = core::mem::take(&mut force_rebuild_poller);

        // Pass A: delete vanished watches or watches replaced by a new `(port_key, epoch)`
        // before dropping any `OwnedFd`. If `EPOLL_CTL_DEL` fails (for example because the
        // caller closed or recycled the donor number while another duplicate keeps the old
        // open file description alive), rebuild `epfd` so no orphaned `epitem` can spin.
        stale_fds.clear();
        for (&raw_fd, slot) in &registered {
            let keep = desired_by_fd.get(&raw_fd).is_some_and(|&idx| {
                let w = &active_watches[idx];
                w.port_key == slot.port_key
                    && w.epoch == slot.epoch
                    && w.inode == slot.inode
                    && match (&w.fd, &slot.fd) {
                        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                        (None, None) => true,
                        _ => false,
                    }
            });
            if !keep {
                stale_fds.push(raw_fd);
            }
        }
        for raw_fd in stale_fds.drain(..) {
            if let Some(slot) = registered.remove(&raw_fd) {
                token_to_fd.remove(&slot.token);
                if poller.delete(raw_fd).is_err() {
                    need_rebuild_poller = true;
                }
                drop(slot);
            }
        }

        // Pass B: update interest masks on existing `(port_key, epoch)` watches via
        // `EPOLL_CTL_MOD` (pruning closed/recycled donors on `ENOENT`/`EBADF` instead of
        // falling back to `EPOLL_CTL_ADD`) and add genuinely new watches once with
        // `(st_dev, st_ino)` verification.
        fired_buf.clear();
        for w in active_watches.drain(..) {
            let raw_fd = w.fd.as_deref().map_or(w.event, AsRawFd::as_raw_fd);
            let mut events: u32 = 0;
            if w.read {
                events |= libc::EPOLLIN as u32;
            }
            if w.write {
                events |= libc::EPOLLOUT as u32;
            }
            if let Some(slot) = registered.get_mut(&raw_fd) {
                slot.port_idx = w.port_idx;
                slot.event = w.event;
                slot.read = w.read;
                slot.write = w.write;
                if slot.events != events {
                    if poller.modify(raw_fd, events, slot.token).is_ok() {
                        slot.events = events;
                    } else {
                        let tok = slot.token;
                        registered.remove(&raw_fd);
                        token_to_fd.remove(&tok);
                        need_rebuild_poller = true;
                        fired_buf.push((
                            w.port_idx,
                            Fired {
                                event: w.event,
                                epoch: w.epoch,
                                readable: false,
                                writable: false,
                                nval: true,
                            },
                        ));
                    }
                }
            } else {
                let token = next_token;
                next_token = next_token.wrapping_add(1);
                if next_token == WAKE_TOKEN {
                    next_token = 1;
                }
                if add_watch_checked(
                    &poller,
                    raw_fd,
                    w.fd.is_some(),
                    w.inode,
                    events,
                    token,
                    &mut need_rebuild_poller,
                ) {
                    token_to_fd.insert(token, raw_fd);
                    registered.insert(
                        raw_fd,
                        EpollSlot {
                            port_key: w.port_key,
                            port_idx: w.port_idx,
                            event: w.event,
                            epoch: w.epoch,
                            fd: w.fd,
                            inode: w.inode,
                            read: w.read,
                            write: w.write,
                            events,
                            token,
                        },
                    );
                } else {
                    fired_buf.push((
                        w.port_idx,
                        Fired {
                            event: w.event,
                            epoch: w.epoch,
                            readable: false,
                            writable: false,
                            nval: true,
                        },
                    ));
                }
            }
        }

        let mut rebuild_failed = false;
        while need_rebuild_poller {
            need_rebuild_poller = false;
            // Never exit the reactor thread on transient `EMFILE`/`ENOMEM`: keep the
            // existing `poller`, mark `force_rebuild_poller = true`, and retry
            // automatically once descriptors become available.
            let Ok(new_poller) = crate::net::raw_sockopt::EpollPoller::new() else {
                force_rebuild_poller = true;
                rebuild_failed = true;
                break;
            };
            if new_poller
                .add(wake_rx.as_raw_fd(), libc::EPOLLIN as u32, WAKE_TOKEN)
                .is_err()
            {
                force_rebuild_poller = true;
                rebuild_failed = true;
                break;
            }
            stale_fds.clear();
            for (&raw_fd, slot) in &registered {
                if !add_watch_checked(
                    &new_poller,
                    raw_fd,
                    slot.fd.is_some(),
                    slot.inode,
                    slot.events,
                    slot.token,
                    &mut need_rebuild_poller,
                ) {
                    stale_fds.push(raw_fd);
                }
            }
            for raw_fd in stale_fds.drain(..) {
                if let Some(slot) = registered.remove(&raw_fd) {
                    token_to_fd.remove(&slot.token);
                    fired_buf.push((
                        slot.port_idx,
                        Fired {
                            event: slot.event,
                            epoch: slot.epoch,
                            readable: false,
                            writable: false,
                            nval: true,
                        },
                    ));
                }
            }
            poller = new_poller;
        }

        if !fired_buf.is_empty() {
            let now = Instant::now();
            let _ = dispatch_fired_and_deadlines(
                &ports,
                &port_deadlines,
                &mut fired_buf,
                &mut port_fired_scratch,
                None,
                now,
            );
            continue;
        }

        // Steady-state inner epoll loop: zero `epoll_ctl` syscalls and zero heap
        // allocations while the port set and watch masks remain unchanged.
        loop {
            if rebuild_failed && last_wait_had_orphan {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let base_timeout = deadline_timeout_ms(min_deadline);
            let timeout_ms = if force_rebuild_poller && !(0..=10).contains(&base_timeout) {
                10
            } else {
                base_timeout
            };
            let n = match poller.wait(&mut ready_events, timeout_ms) {
                Ok(n) => n,
                Err(e) if e.raw_os_error() == Some(libc::EINTR) => continue,
                Err(_) => {
                    // Never exit the reactor thread permanently on transient poll errors;
                    // back off 1 ms and rebuild the poller cleanly on the outer loop.
                    force_rebuild_poller = true;
                    std::thread::sleep(Duration::from_millis(1));
                    break;
                }
            };
            #[cfg(test)]
            if n > 0
                && let Some(this) = reactor.upgrade()
            {
                this.poll_wakeups.fetch_add(1, Ordering::Relaxed);
            }
            let _ = n;

            let mut woke_pipe = false;
            let mut orphan_token = false;
            fired_buf.clear();
            for ev in &ready_events {
                if ev.token == WAKE_TOKEN {
                    woke_pipe = true;
                    continue;
                }
                let Some(&raw_fd) = token_to_fd.get(&ev.token) else {
                    orphan_token = true;
                    continue;
                };
                let Some(slot) = registered.get(&raw_fd) else {
                    orphan_token = true;
                    continue;
                };
                let rev = ev.events;
                let failed = (rev & ((libc::EPOLLERR | libc::EPOLLHUP) as u32)) != 0;
                let readable = slot.read && (failed || (rev & (libc::EPOLLIN as u32)) != 0);
                let writable = slot.write && (failed || (rev & (libc::EPOLLOUT as u32)) != 0);
                if readable || writable {
                    fired_buf.push((
                        slot.port_idx,
                        Fired {
                            event: slot.event,
                            epoch: slot.epoch,
                            readable,
                            writable,
                            nval: false,
                        },
                    ));
                }
            }

            if woke_pipe {
                while matches!(rustix::io::read(wake_rx, &mut drain), Ok(n) if n > 0) {}
                wake_pending.store(false, Ordering::SeqCst);
            }
            last_wait_had_orphan = orphan_token;
            if orphan_token {
                force_rebuild_poller = true;
            }

            let Some(this) = reactor.upgrade() else {
                return;
            };
            let reg_changed = this.reg_gen.load(Ordering::SeqCst) != cached_reg;
            let int_changed = this.interest_gen.load(Ordering::SeqCst) != cached_int;
            drop(this);

            let now = Instant::now();
            let mut needs_rebuild =
                reg_changed || int_changed || orphan_token || force_rebuild_poller;
            if dispatch_fired_and_deadlines(
                &ports,
                &port_deadlines,
                &mut fired_buf,
                &mut port_fired_scratch,
                min_deadline,
                now,
            ) {
                needs_rebuild = true;
            }

            if needs_rebuild {
                break;
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn run(reactor: &Weak<Reactor>, wake_rx: &OwnedFd, wake_pending: &AtomicBool) {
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
        wake_pending.store(false, Ordering::SeqCst);
        let Some(this) = reactor.upgrade() else {
            return;
        };
        let cur_reg = this.reg_gen.load(Ordering::SeqCst);
        let cached_int = this.interest_gen.load(Ordering::SeqCst);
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

        fired_buf.clear();
        active_watches.retain(|w| {
            let valid = w.fd.is_some()
                || w.inode.is_some_and(|exp| {
                    crate::net::raw_sockopt::fd_inode_identity(w.event).ok() == Some(exp)
                });
            if !valid {
                fired_buf.push((
                    w.port_idx,
                    Fired {
                        event: w.event,
                        epoch: w.epoch,
                        readable: false,
                        writable: false,
                        nval: true,
                    },
                ));
            }
            valid
        });
        if !fired_buf.is_empty() {
            let now = Instant::now();
            let _ = dispatch_fired_and_deadlines(
                &ports,
                &port_deadlines,
                &mut fired_buf,
                &mut port_fired_scratch,
                None,
                now,
            );
            continue;
        }

        let mut fds = Vec::with_capacity(1 + active_watches.len());
        fds.push(libc::pollfd {
            fd: wake_rx.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        for w in &active_watches {
            let mut events: libc::c_short = 0;
            if w.read {
                events |= libc::POLLIN;
            }
            if w.write {
                events |= libc::POLLOUT;
            }
            fds.push(libc::pollfd {
                fd: w.fd.as_deref().map_or(w.event, AsRawFd::as_raw_fd),
                events,
                revents: 0,
            });
        }

        loop {
            for pfd in &mut fds {
                pfd.revents = 0;
            }
            let timeout_ms = deadline_timeout_ms(min_deadline);
            match crate::net::raw_sockopt::poll_ordinals(&mut fds, timeout_ms) {
                Ok(_) => {}
                Err(e) if e.raw_os_error() == Some(libc::EINTR) => continue,
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(1));
                    break;
                }
            }

            if (fds[0].revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP)) != 0 {
                while matches!(rustix::io::read(wake_rx, &mut drain), Ok(n) if n > 0) {}
                wake_pending.store(false, Ordering::SeqCst);
            }

            let Some(this) = reactor.upgrade() else {
                return;
            };
            let reg_changed = this.reg_gen.load(Ordering::SeqCst) != cached_reg;
            let int_changed = this.interest_gen.load(Ordering::SeqCst) != cached_int;
            drop(this);

            fired_buf.clear();
            for (fd, w) in fds.iter().skip(1).zip(&active_watches) {
                let rev = fd.revents;
                if rev == 0 {
                    continue;
                }
                let nval = (rev & libc::POLLNVAL) != 0;
                let failed = (rev & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0;
                let readable = w.read && (failed || (rev & libc::POLLIN) != 0);
                let writable = w.write && (failed || (rev & libc::POLLOUT) != 0);
                if readable || writable || nval {
                    fired_buf.push((
                        w.port_idx,
                        Fired {
                            event: w.event,
                            epoch: w.epoch,
                            readable,
                            writable,
                            nval,
                        },
                    ));
                }
            }

            let now = Instant::now();
            let mut needs_rebuild = reg_changed || int_changed;
            if dispatch_fired_and_deadlines(
                &ports,
                &port_deadlines,
                &mut fired_buf,
                &mut port_fired_scratch,
                min_deadline,
                now,
            ) {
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
