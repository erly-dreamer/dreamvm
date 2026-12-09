//! One reactor thread (`epoll(7)` on Linux, `poll(2)` elsewhere) that drives
//! every inet port's readiness and timeouts.
//!
//! The thread watches what [`FdCustodyTable`] says the ports own: one
//! [`FdSlot`] per descriptor number, whose two directions may belong to
//! different ports. It keeps no port alive while it waits.
//!
//! On Linux, `epoll` attaches to the underlying open file description without
//! holding an in-flight `fdget` reference during waits and detaches closed
//! `FDOPEN` donor sockets automatically without attaching recycled descriptor
//! numbers across unrelated rebuilds.

use std::collections::HashMap;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use dreamvm_core_actor::io_port_driver::PortError;

use super::InetPort;
use crate::net::fd_custody::{
    ClassicWatches, FdCustodyTable, FdKey, PendingWakes, PollTargetFd, ReactorWaker, WatchId,
};
#[cfg(target_os = "linux")]
use crate::net::fd_custody::{WatchRefused, add_epoll_watch_checked, delete_epoll_watch};
#[cfg(target_os = "linux")]
use crate::net::raw_sockopt::{EpollPoller, EpollReadyEvent};

/// One descriptor a port selects.
pub(crate) struct WatchSlot {
    pub(crate) port_idx: usize,
    pub(crate) key: FdKey,
    pub(crate) watches: ClassicWatches,
    pub(crate) target: PollTargetFd,
}

/// Readiness the reactor observed for one port, over all its descriptors.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Ready {
    pub(crate) readable: bool,
    pub(crate) writable: bool,
}

/// What one polled descriptor reported for one port.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Fired {
    pub(crate) key: FdKey,
    /// The watches that fired.
    pub(crate) watches: ClassicWatches,
    /// The descriptor no longer refers to the socket they were made on.
    pub(crate) nval: bool,
}

/// One direction of a descriptor, and the port that selects it.
#[derive(Clone, Debug)]
struct DirWatchTarget {
    port_idx: usize,
    watch: WatchId,
    target: PollTargetFd,
}

/// What the reactor polls one descriptor number for.
#[derive(Debug)]
struct FdSlot {
    key: FdKey,
    read: Option<DirWatchTarget>,
    write: Option<DirWatchTarget>,
}

impl FdSlot {
    #[cfg(target_os = "linux")]
    fn watches(&self) -> ClassicWatches {
        ClassicWatches {
            read: self.read.as_ref().map(|d| d.watch),
            write: self.write.as_ref().map(|d| d.watch),
        }
    }

    /// The descriptor to poll, preferring one that keeps the socket open.
    fn target(&self) -> Option<&PollTargetFd> {
        let targets = [&self.read, &self.write];
        let mut targets = targets.into_iter().flatten().map(|d| &d.target);
        let first = targets.next()?;
        Some(targets.find(|t| t.is_owned()).unwrap_or(first))
    }

    /// Queues an event for the owner of each direction it concerns.
    fn fire(&self, read: bool, write: bool, nval: bool, out: &mut Vec<(usize, Fired)>) {
        if let Some(dir) = self.read.as_ref().filter(|_| read) {
            let watches = ClassicWatches {
                read: Some(dir.watch),
                write: None,
            };
            let key = self.key;
            out.push((dir.port_idx, Fired { key, watches, nval }));
        }
        if let Some(dir) = self.write.as_ref().filter(|_| write) {
            let watches = ClassicWatches {
                read: None,
                write: Some(dir.watch),
            };
            let key = self.key;
            out.push((dir.port_idx, Fired { key, watches, nval }));
        }
    }

    /// Queues polled readiness. A failed socket is ready both ways. A donor
    /// whose number was closed or reused since it was polled is invalid, not
    /// ready.
    fn fire_ready(&self, read: bool, write: bool, failed: bool, out: &mut Vec<(usize, Fired)>) {
        if self.target().is_some_and(PollTargetFd::is_valid) {
            self.fire(read || failed, write || failed, false, out);
        } else {
            self.fire(true, true, true, out);
        }
    }
}

/// Groups the ports' selects by descriptor number, leaving out what other
/// selectors took over. A donor number that now names another socket is
/// reported invalid.
fn desired_slots(
    custody: &FdCustodyTable,
    selected: &mut Vec<WatchSlot>,
    desired: &mut HashMap<i32, FdSlot>,
    fired: &mut Vec<(usize, Fired)>,
) {
    desired.clear();
    let custody = custody.lock();
    for w in selected.iter() {
        let watches = custody.owned_classic(w.key, w.watches);
        if watches.is_empty() {
            continue;
        }
        let dir = |watch: Option<WatchId>| {
            watch.map(|watch| DirWatchTarget {
                port_idx: w.port_idx,
                watch,
                target: w.target.clone(),
            })
        };
        let new = FdSlot {
            key: w.key,
            read: dir(watches.read),
            write: dir(watches.write),
        };
        // A socket the port holds open pins its number.
        if !w.target.is_owned() && !custody.is_current(w.key) {
            new.fire(true, true, true, fired);
            continue;
        }
        match desired.get_mut(&w.key.fd) {
            Some(slot) if slot.key == new.key => {
                slot.read = new.read.or(slot.read.take());
                slot.write = new.write.or(slot.write.take());
            }
            _ => {
                desired.insert(w.key.fd, new);
            }
        }
    }
    // Dropping the last reference closes a socket, which may block.
    drop(custody);
    selected.clear();
}

/// Drops events whose watch lost its descriptor since it was polled. Returns
/// whether there were any, so the polled set is outdated.
fn retain_owned(custody: &FdCustodyTable, fired: &mut Vec<(usize, Fired)>) -> bool {
    let before = fired.len();
    if before > 0 {
        let custody = custody.lock();
        fired.retain(|(_, f)| !custody.owned_classic(f.key, f.watches).is_empty());
    }
    fired.len() < before
}

/// The pause before polling again after the poll call failed.
const WAIT_FAILURE_BACKOFF: Duration = Duration::from_millis(1);

/// How many waits in a row may fail before the ports' waiting operations fail
/// with them.
const MAX_WAIT_FAILURES: u32 = 100;

/// Faults a test injects into the reactor.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct ReactorFaults {
    /// How many of the next waits fail with `EINVAL`.
    pub(crate) waits: std::sync::atomic::AtomicU32,
    /// The next start of the thread fails with `EAGAIN`.
    pub(crate) spawn: std::sync::atomic::AtomicBool,
}

#[cfg(test)]
impl ReactorFaults {
    /// A wait that is to fail does not block.
    fn before_wait(&self, timeout_ms: libc::c_int) -> libc::c_int {
        match self.waits.load(Ordering::SeqCst) {
            0 => timeout_ms,
            _ => 0,
        }
    }

    /// What a wait that returned `waited` reports.
    fn after_wait(&self, waited: std::io::Result<usize>) -> std::io::Result<usize> {
        let take = |left: u32| left.checked_sub(1);
        match self
            .waits
            .try_update(Ordering::SeqCst, Ordering::SeqCst, take)
        {
            Ok(_) => Err(std::io::Error::from_raw_os_error(libc::EINVAL)),
            Err(_) => waited,
        }
    }
}

pub(crate) struct Reactor {
    custody: Arc<FdCustodyTable>,
    ports: Mutex<HashMap<u64, Weak<InetPort>>>,
    /// Advances on port registration and deregistration.
    reg_gen: AtomicU64,
    /// Counts non-timeout `epoll_wait` / `poll` returns for idle-spin assertions in tests.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) poll_wakeups: AtomicU64,
    #[cfg(test)]
    pub(crate) faults: Arc<ReactorFaults>,
    waker: Arc<ReactorWaker>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Reactor {
    pub(crate) fn new(custody: Arc<FdCustodyTable>) -> Self {
        let waker = Arc::default();
        custody.lock().set_classic_waker(&waker);
        Self {
            custody,
            ports: Mutex::default(),
            reg_gen: AtomicU64::new(0),
            #[cfg(all(test, target_os = "linux"))]
            poll_wakeups: AtomicU64::new(0),
            #[cfg(test)]
            faults: Arc::default(),
            waker,
            thread: Mutex::default(),
        }
    }

    /// Ensures the reactor thread is running. A transient `EAGAIN` or `EMFILE`
    /// is retried by the next call; a stopped reactor stays stopped.
    pub(crate) fn ensure_started(self: &Arc<Self>) -> Result<(), PortError> {
        self.waker
            .start(|rx| {
                #[cfg(target_os = "linux")]
                let watches = EpollWatches::new(&rx)?;
                #[cfg(test)]
                if self.faults.spawn.swap(false, Ordering::SeqCst) {
                    return Err(std::io::Error::from_raw_os_error(libc::EAGAIN));
                }
                let reactor = Arc::downgrade(self);
                let waker = Arc::clone(&self.waker);
                let handle = std::thread::Builder::new()
                    .name("dreamvm-inet-poll".to_owned())
                    .spawn(move || {
                        #[cfg(target_os = "linux")]
                        run(&reactor, &rx, watches, &waker);
                        #[cfg(not(target_os = "linux"))]
                        run(&reactor, &rx, &waker);
                    })?;
                *lock(&self.thread) = Some(handle);
                Ok(())
            })
            .map_err(|_| PortError::SystemLimit)
    }

    /// Registers `port` under its port word, starting the thread first so a
    /// registered port is always served. The thread sees it at the next wake.
    ///
    /// # Errors
    /// The thread could not start, or was stopped; `port` is not registered.
    pub(crate) fn register(
        self: &Arc<Self>,
        key: u64,
        port: &Arc<InetPort>,
    ) -> Result<(), PortError> {
        self.ensure_started()?;
        lock(&self.ports).insert(key, Arc::downgrade(port));
        self.reg_gen.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    /// The registered port under `key`, if it is still open.
    pub(crate) fn port(&self, key: u64) -> Option<Arc<InetPort>> {
        lock(&self.ports).get(&key).and_then(Weak::upgrade)
    }

    /// The port words of every registered port.
    pub(crate) fn port_keys(&self) -> Vec<u64> {
        lock(&self.ports).keys().copied().collect()
    }

    pub(crate) fn deregister(&self, key: u64) {
        lock(&self.ports).remove(&key);
        self.reg_gen.fetch_add(1, Ordering::SeqCst);
        self.wake();
    }

    /// Makes the thread re-read every port's interest.
    pub(crate) fn wake(&self) {
        self.waker.wake();
    }

    /// [`Self::wake`] for later.
    pub(crate) fn pending_wake(&self) -> PendingWakes {
        PendingWakes::classic(&self.waker)
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.waker.is_stopped()
    }

    /// Ends the thread and waits for it, unless called from the thread itself,
    /// which then ends once it returns to its loop. Call it without any port's
    /// or the port table's lock: the thread may be waiting for one.
    pub(crate) fn stop(&self) {
        self.waker.stop();
        let thread = lock(&self.thread).take();
        if let Some(thread) = thread
            && thread.thread().id() != std::thread::current().id()
        {
            let _ = thread.join();
        }
    }
}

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

/// The registered ports as of the last registration change, and what they
/// asked for in the current pass. Ports are held weakly: a port keeps its host
/// and this reactor alive, so a strong reference kept across a wait would keep
/// all three forever.
#[derive(Default)]
struct Ports {
    /// `None` before the first pass.
    reg_gen: Option<u64>,
    ports: Vec<Weak<InetPort>>,
    deadlines: Vec<Option<Instant>>,
    deferred: Vec<usize>,
    selected: Vec<WatchSlot>,
    min_deadline: Option<Instant>,
    scratch: Vec<Fired>,
    /// How many waits in a row failed.
    wait_failures: u32,
}

impl Ports {
    /// Reads every port's selects and deadlines, after running the ports that
    /// left work for this thread. `false` when the reactor is gone.
    fn collect(&mut self, reactor: &Weak<Reactor>) -> bool {
        loop {
            let Some(this) = reactor.upgrade() else {
                return false;
            };
            let reg_gen = this.reg_gen.load(Ordering::SeqCst);
            if self.reg_gen != Some(reg_gen) {
                self.ports.clear();
                self.ports.extend(lock(&this.ports).values().cloned());
                self.reg_gen = Some(reg_gen);
            }
            drop(this);

            self.deadlines.clear();
            self.deferred.clear();
            self.selected.clear();
            for (idx, port) in self.ports.iter().enumerate() {
                let (deadline, deferred) = port.upgrade().map_or((None, false), |port| {
                    port.fill_interest(idx, &mut self.selected)
                });
                self.deadlines.push(deadline);
                if deferred {
                    self.deferred.push(idx);
                }
            }
            self.min_deadline = self.deadlines.iter().flatten().min().copied();
            if self.deferred.is_empty() {
                return true;
            }
            let now = Instant::now();
            for &idx in &self.deferred {
                if let Some(port) = self.ports[idx].upgrade() {
                    port.on_event(&[], now);
                }
            }
        }
    }

    /// Runs the ports in `fired`, and those whose deadline passed. Returns
    /// whether what the ports ask for may have changed.
    fn dispatch(&mut self, fired: &mut [(usize, Fired)], now: Instant) -> bool {
        let mut changed = false;
        fired.sort_unstable_by_key(|&(idx, _)| idx);
        for group in fired.chunk_by(|a, b| a.0 == b.0) {
            let Some(port) = self.ports[group[0].0].upgrade() else {
                changed = true;
                continue;
            };
            self.scratch.clear();
            self.scratch.extend(group.iter().map(|&(_, f)| f));
            changed |= port.on_event(&self.scratch, now);
        }
        if self.min_deadline.is_some_and(|d| d <= now) {
            for (idx, deadline) in self.deadlines.iter().enumerate() {
                if deadline.is_some_and(|d| d <= now)
                    && !fired.iter().any(|&(fired_idx, _)| fired_idx == idx)
                    && let Some(port) = self.ports[idx].upgrade()
                {
                    port.on_event(&[], now);
                }
            }
            changed = true;
        }
        changed
    }

    /// The poll call failed with `err`. Deadlines still run, and once polling
    /// has kept failing, what waits for readiness fails with `err` instead of
    /// waiting on. Pauses before the next try.
    fn wait_failed(&mut self, err: &std::io::Error) {
        let now = Instant::now();
        self.dispatch(&mut [], now);
        self.wait_failures = self.wait_failures.saturating_add(1);
        if self.wait_failures >= MAX_WAIT_FAILURES {
            if self.wait_failures == MAX_WAIT_FAILURES {
                tracing::warn!(%err, "inet polling keeps failing; failing the waiting operations");
            }
            let errno = rustix::io::Errno::from_io_error(err).unwrap_or(rustix::io::Errno::IO);
            for port in self.ports.iter().filter_map(Weak::upgrade) {
                port.poll_failed(errno);
            }
        }
        std::thread::sleep(WAIT_FAILURE_BACKOFF);
    }
}

#[cfg(target_os = "linux")]
const WAKE_TOKEN: u64 = u64::MAX;

/// A descriptor number's `epoll` registration.
#[cfg(target_os = "linux")]
struct EpollSlot {
    slot: FdSlot,
    events: u32,
    token: u64,
}

/// The `epoll` instance and what is registered in it. A token names one
/// registration with one pair of watches: whenever either changes the slot
/// gets a new token, so an event already queued for the old pair finds nobody.
#[cfg(target_os = "linux")]
struct EpollWatches {
    poller: EpollPoller,
    registered: HashMap<i32, EpollSlot>,
    token_to_fd: HashMap<u64, i32>,
    next_token: u64,
    stale: Vec<i32>,
    /// A registration may be wrong: rebuild the instance.
    need_rebuild: bool,
    /// The host had no room for a registration: apply again soon.
    retry: bool,
}

#[cfg(target_os = "linux")]
impl EpollWatches {
    fn new(wake_rx: &OwnedFd) -> std::io::Result<Self> {
        Ok(Self {
            poller: Self::poller(wake_rx)?,
            registered: HashMap::new(),
            token_to_fd: HashMap::new(),
            next_token: 1,
            stale: Vec::new(),
            need_rebuild: false,
            retry: false,
        })
    }

    fn poller(wake_rx: &OwnedFd) -> std::io::Result<EpollPoller> {
        let poller = EpollPoller::new()?;
        poller.add(wake_rx.as_raw_fd(), libc::EPOLLIN as u32, WAKE_TOKEN)?;
        Ok(poller)
    }

    fn fresh_token(&mut self) -> u64 {
        let token = self.next_token;
        self.next_token = match token + 1 {
            WAKE_TOKEN => 1,
            next => next,
        };
        token
    }

    /// Registers exactly `desired`, and reports donors that turn out invalid.
    /// Nothing is called for a slot whose watches did not change.
    fn apply(&mut self, desired: &mut HashMap<i32, FdSlot>, fired: &mut Vec<(usize, Fired)>) {
        self.retry = false;
        // Vanished and replaced sockets go first, before their `OwnedFd`s drop.
        // If `EPOLL_CTL_DEL` fails (for example because the caller closed or
        // recycled the donor number while another duplicate keeps the old open
        // file description alive), the rebuild drops the orphaned registration.
        self.stale.extend(
            self.registered
                .iter()
                .filter(|(fd, old)| desired.get(fd).is_none_or(|new| new.key != old.slot.key))
                .map(|(&fd, _)| fd),
        );
        for fd in std::mem::take(&mut self.stale) {
            if let Some(old) = self.registered.remove(&fd) {
                self.token_to_fd.remove(&old.token);
                if let Some(target) = old.slot.target() {
                    delete_epoll_watch(&self.poller, target, &mut self.need_rebuild);
                }
            }
        }
        for (fd, slot) in desired.drain() {
            let Some(target) = slot.target().cloned() else {
                continue;
            };
            let mut events: u32 = 0;
            if slot.read.is_some() {
                events |= libc::EPOLLIN as u32;
            }
            if slot.write.is_some() {
                events |= libc::EPOLLOUT as u32;
            }
            let old = self.registered.remove(&fd);
            if let Some(old) = &old {
                if old.slot.watches() == slot.watches() {
                    let (events, token) = (old.events, old.token);
                    self.registered.insert(
                        fd,
                        EpollSlot {
                            slot,
                            events,
                            token,
                        },
                    );
                    continue;
                }
                self.token_to_fd.remove(&old.token);
            }
            let token = self.fresh_token();
            let watched = if old.is_some() {
                // A donor closed or recycled meanwhile fails here; it is not
                // added again.
                let modified = if target.is_valid() {
                    self.poller
                        .modify(fd, events, token)
                        .map_err(|err| WatchRefused::of(&target, &err))
                } else {
                    Err(WatchRefused::Invalid)
                };
                self.need_rebuild |= modified.is_err();
                modified
            } else {
                add_epoll_watch_checked(
                    &self.poller,
                    &target,
                    events,
                    token,
                    &mut self.need_rebuild,
                )
            };
            match watched {
                Ok(()) => {
                    self.token_to_fd.insert(token, fd);
                    self.registered.insert(
                        fd,
                        EpollSlot {
                            slot,
                            events,
                            token,
                        },
                    );
                }
                Err(refused) => self.refused(&slot, refused, fired),
            }
        }
    }

    /// `epoll` did not take `slot`. An invalid donor is reported to its ports;
    /// what the host only had no room for, and any socket the port holds open,
    /// is tried again.
    fn refused(&mut self, slot: &FdSlot, why: WatchRefused, fired: &mut Vec<(usize, Fired)>) {
        if why == WatchRefused::Retry || slot.target().is_some_and(PollTargetFd::is_owned) {
            self.retry = true;
        } else {
            slot.fire(true, true, true, fired);
        }
    }

    /// Replaces the instance while [`Self::need_rebuild`] asks for it. Leaves
    /// the old one and the request in place when the host has no descriptor
    /// or memory for another.
    fn rebuild(&mut self, wake_rx: &OwnedFd, fired: &mut Vec<(usize, Fired)>) {
        // A donor lost during the re-add can ask for one more round.
        for _ in 0..=self.registered.len() {
            if !self.need_rebuild {
                return;
            }
            let Ok(poller) = Self::poller(wake_rx) else {
                return;
            };
            self.need_rebuild = false;
            let mut lost = Vec::new();
            for (&fd, old) in &self.registered {
                let added = old
                    .slot
                    .target()
                    .ok_or(WatchRefused::Invalid)
                    .and_then(|target| {
                        add_epoll_watch_checked(
                            &poller,
                            target,
                            old.events,
                            old.token,
                            &mut self.need_rebuild,
                        )
                    });
                if let Err(refused) = added {
                    lost.push((fd, refused));
                }
            }
            self.poller = poller;
            for (fd, refused) in lost {
                if let Some(old) = self.registered.remove(&fd) {
                    self.token_to_fd.remove(&old.token);
                    self.refused(&old.slot, refused, fired);
                }
            }
        }
    }

    /// Queues what `ev` reports. `false` when no registration has its token.
    fn resolve(&self, ev: &EpollReadyEvent, fired: &mut Vec<(usize, Fired)>) -> bool {
        let Some(found) = self
            .token_to_fd
            .get(&ev.token)
            .and_then(|fd| self.registered.get(fd))
        else {
            return false;
        };
        let has = |bits: i32| ev.events & bits as u32 != 0;
        found.slot.fire_ready(
            has(libc::EPOLLIN),
            has(libc::EPOLLOUT),
            has(libc::EPOLLERR | libc::EPOLLHUP),
            fired,
        );
        true
    }
}

#[cfg(target_os = "linux")]
fn run(
    reactor: &Weak<Reactor>,
    wake_rx: &OwnedFd,
    mut watches: EpollWatches,
    waker: &ReactorWaker,
) {
    let Some(custody) = reactor.upgrade().map(|this| Arc::clone(&this.custody)) else {
        return;
    };
    #[cfg(test)]
    let Some(faults) = reactor.upgrade().map(|this| Arc::clone(&this.faults)) else {
        return;
    };
    let mut ports = Ports::default();
    let mut desired: HashMap<i32, FdSlot> = HashMap::new();
    let mut ready_events: Vec<EpollReadyEvent> = Vec::new();
    let mut fired: Vec<(usize, Fired)> = Vec::new();
    let mut last_wait_had_orphan = false;

    while !waker.is_stopped() {
        waker.drain(wake_rx);
        if !ports.collect(reactor) {
            return;
        }
        fired.clear();
        desired_slots(&custody, &mut ports.selected, &mut desired, &mut fired);
        watches.apply(&mut desired, &mut fired);
        watches.rebuild(wake_rx, &mut fired);
        retain_owned(&custody, &mut fired);
        if !fired.is_empty() {
            ports.dispatch(&mut fired, Instant::now());
            continue;
        }

        // Zero `epoll_ctl` calls and zero heap allocations while the port set
        // and the watches stay as they are.
        loop {
            // Never spin on an orphaned registration the host has no
            // descriptor to rebuild away.
            if watches.need_rebuild && last_wait_had_orphan {
                std::thread::sleep(Duration::from_millis(1));
            }
            let mut timeout_ms = deadline_timeout_ms(ports.min_deadline);
            if (watches.need_rebuild || watches.retry) && !(0..=10).contains(&timeout_ms) {
                timeout_ms = 10;
            }
            #[cfg(test)]
            let timeout_ms = faults.before_wait(timeout_ms);
            let waited = watches.poller.wait(&mut ready_events, timeout_ms);
            #[cfg(test)]
            let waited = faults.after_wait(waited);
            match waited {
                Ok(_) => ports.wait_failures = 0,
                Err(e) if e.raw_os_error() == Some(libc::EINTR) => continue,
                Err(e) => {
                    // Never exit the thread on a poll error: rebuild.
                    watches.need_rebuild = true;
                    ports.wait_failed(&e);
                    break;
                }
            }
            #[cfg(test)]
            if !ready_events.is_empty()
                && let Some(this) = reactor.upgrade()
            {
                this.poll_wakeups.fetch_add(1, Ordering::Relaxed);
            }
            if waker.is_stopped() {
                return;
            }

            let mut woken = false;
            last_wait_had_orphan = false;
            fired.clear();
            for ev in &ready_events {
                if ev.token == WAKE_TOKEN {
                    woken = true;
                } else if !watches.resolve(ev, &mut fired) {
                    last_wait_had_orphan = true;
                }
            }
            watches.need_rebuild |= last_wait_had_orphan;
            let outdated = retain_owned(&custody, &mut fired);
            let changed = ports.dispatch(&mut fired, Instant::now());
            if changed || woken || outdated || watches.need_rebuild || watches.retry {
                break;
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn run(reactor: &Weak<Reactor>, wake_rx: &OwnedFd, waker: &ReactorWaker) {
    let Some(custody) = reactor.upgrade().map(|this| Arc::clone(&this.custody)) else {
        return;
    };
    #[cfg(test)]
    let Some(faults) = reactor.upgrade().map(|this| Arc::clone(&this.faults)) else {
        return;
    };
    let mut ports = Ports::default();
    let mut desired: HashMap<i32, FdSlot> = HashMap::new();
    let mut slots: Vec<FdSlot> = Vec::new();
    let mut fds: Vec<libc::pollfd> = Vec::new();
    let mut fired: Vec<(usize, Fired)> = Vec::new();

    while !waker.is_stopped() {
        waker.drain(wake_rx);
        if !ports.collect(reactor) {
            return;
        }
        fired.clear();
        desired_slots(&custody, &mut ports.selected, &mut desired, &mut fired);
        slots.clear();
        fds.clear();
        fds.push(libc::pollfd {
            fd: wake_rx.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        });
        for (fd, slot) in desired.drain() {
            if !slot.target().is_some_and(PollTargetFd::is_valid) {
                slot.fire(true, true, true, &mut fired);
                continue;
            }
            let mut events: libc::c_short = 0;
            if slot.read.is_some() {
                events |= libc::POLLIN;
            }
            if slot.write.is_some() {
                events |= libc::POLLOUT;
            }
            fds.push(libc::pollfd {
                fd,
                events,
                revents: 0,
            });
            slots.push(slot);
        }
        retain_owned(&custody, &mut fired);
        if !fired.is_empty() {
            ports.dispatch(&mut fired, Instant::now());
            continue;
        }

        loop {
            for pfd in &mut fds {
                pfd.revents = 0;
            }
            let timeout_ms = deadline_timeout_ms(ports.min_deadline);
            #[cfg(test)]
            let timeout_ms = faults.before_wait(timeout_ms);
            let waited = crate::net::raw_sockopt::poll_ordinals(&mut fds, timeout_ms);
            #[cfg(test)]
            let waited = faults.after_wait(waited);
            match waited {
                Ok(_) => ports.wait_failures = 0,
                Err(e) if e.raw_os_error() == Some(libc::EINTR) => continue,
                Err(e) => {
                    ports.wait_failed(&e);
                    break;
                }
            }
            if waker.is_stopped() {
                return;
            }
            let woken = fds[0].revents != 0;
            fired.clear();
            for (pfd, slot) in fds[1..].iter().zip(&slots) {
                let has = |bits: libc::c_short| pfd.revents & bits != 0;
                if has(libc::POLLNVAL) {
                    slot.fire(true, true, true, &mut fired);
                } else if pfd.revents != 0 {
                    slot.fire_ready(
                        has(libc::POLLIN),
                        has(libc::POLLOUT),
                        has(libc::POLLERR | libc::POLLHUP),
                        &mut fired,
                    );
                }
            }
            let outdated = retain_owned(&custody, &mut fired);
            let changed = ports.dispatch(&mut fired, Instant::now());
            if changed || woken || outdated {
                break;
            }
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    use super::*;
    use crate::net::fd_custody::FdHandle;
    use crate::net::raw_sockopt::fd_inode_identity;

    /// One descriptor that ports 0 and 1 select, and the reactor's `epoll` side.
    struct Rig {
        custody: Arc<FdCustodyTable>,
        handle: FdHandle,
        target: PollTargetFd,
        /// What each port selects.
        selects: [ClassicWatches; 2],
        epoll: EpollWatches,
        wake_rx: OwnedFd,
        _wake_tx: OwnedFd,
    }

    impl Rig {
        fn donor(fd: i32) -> Self {
            let custody = Arc::new(FdCustodyTable::new());
            let identity = fd_inode_identity(fd).ok();
            let handle = FdHandle::open_donor(&custody, fd, None, identity)
                .unwrap_or_else(|_| panic!("a free number"));
            let (wake_rx, wake_tx) = rustix::pipe::pipe().expect("pipe");
            Self {
                custody,
                handle,
                target: PollTargetFd::Unowned {
                    fd,
                    origin_inode: identity,
                },
                selects: Default::default(),
                epoll: EpollWatches::new(&wake_rx).expect("epoll"),
                wake_rx,
                _wake_tx: wake_tx,
            }
        }

        fn select(&mut self, port: usize, read: bool, write: bool) {
            let key = self.handle.key();
            let mut custody = self.custody.lock();
            self.selects[port] = custody.claim_classic(key, port as u64, 1, read, write);
        }

        /// The part of a reactor pass before its wait.
        fn pass(&mut self) -> Vec<(usize, Fired)> {
            let mut selected: Vec<WatchSlot> = (0..2)
                .map(|port_idx| WatchSlot {
                    port_idx,
                    key: self.handle.key(),
                    watches: self.selects[port_idx],
                    target: self.target.clone(),
                })
                .collect();
            let (mut desired, mut fired) = (HashMap::new(), Vec::new());
            desired_slots(&self.custody, &mut selected, &mut desired, &mut fired);
            assert!(desired.len() <= 1, "one slot per descriptor");
            self.epoll.apply(&mut desired, &mut fired);
            self.epoll.rebuild(&self.wake_rx, &mut fired);
            fired
        }

        fn poll(&mut self) -> Vec<EpollReadyEvent> {
            let mut events = Vec::new();
            self.epoll.poller.wait(&mut events, 0).expect("epoll_wait");
            events
        }

        fn poll_and_fire(&mut self) -> Vec<(usize, bool, bool, bool)> {
            let events = self.poll();
            self.fire(&events)
        }

        /// What `events` report, as `(port, read, write, invalid)`.
        fn fire(&self, events: &[EpollReadyEvent]) -> Vec<(usize, bool, bool, bool)> {
            let mut fired = Vec::new();
            for ev in events {
                self.epoll.resolve(ev, &mut fired);
            }
            summary(&fired)
        }
    }

    fn summary(fired: &[(usize, Fired)]) -> Vec<(usize, bool, bool, bool)> {
        fired
            .iter()
            .map(|(port, f)| {
                let (read, write) = (f.watches.read, f.watches.write);
                (*port, read.is_some(), write.is_some(), f.nval)
            })
            .collect()
    }

    const A_READS: (usize, bool, bool, bool) = (0, true, false, false);
    const B_READS: (usize, bool, bool, bool) = (1, true, false, false);
    const B_WRITES: (usize, bool, bool, bool) = (1, false, true, false);

    #[test]
    fn one_descriptor_serves_a_reading_and_a_writing_port() {
        let (mut sock, mut peer) = UnixStream::pair().expect("pair");
        let mut rig = Rig::donor(sock.as_raw_fd());
        rig.select(0, true, false);
        rig.select(1, false, true);
        assert!(rig.pass().is_empty());
        assert_eq!(rig.poll_and_fire(), [B_WRITES]);
        peer.write_all(b"x").expect("write");
        assert_eq!(rig.poll_and_fire(), [A_READS, B_WRITES]);
        sock.read_exact(&mut [0]).expect("read");
        assert_eq!(rig.poll_and_fire(), [B_WRITES]);
        // A failed socket is both ports' business.
        drop(peer);
        assert_eq!(rig.poll_and_fire(), [A_READS, B_WRITES]);
    }

    #[test]
    fn an_event_queued_before_the_watch_changed_reaches_nobody() {
        let (sock, mut peer) = UnixStream::pair().expect("pair");
        let mut rig = Rig::donor(sock.as_raw_fd());
        rig.select(0, true, false);
        assert!(rig.pass().is_empty());
        peer.write_all(b"x").expect("write");
        let queued = rig.poll();
        assert_eq!(rig.fire(&queued), [A_READS]);

        // An unchanged pass keeps the registration.
        assert!(rig.pass().is_empty());
        assert_eq!(rig.fire(&queued), [A_READS]);

        // Port 1 takes the reading over, with the same `epoll` interest.
        rig.select(1, true, false);
        assert!(rig.pass().is_empty());
        assert_eq!(rig.fire(&queued), []);
        assert_eq!(rig.poll_and_fire(), [B_READS]);
    }

    #[test]
    fn an_event_of_a_watch_another_selector_took_is_dropped() {
        let (sock, mut peer) = UnixStream::pair().expect("pair");
        let mut rig = Rig::donor(sock.as_raw_fd());
        rig.select(0, true, false);
        rig.select(1, false, true);
        assert!(rig.pass().is_empty());
        peer.write_all(b"x").expect("write");
        let mut fired = Vec::new();
        for ev in rig.poll() {
            rig.epoll.resolve(&ev, &mut fired);
        }
        // Between the wait and the dispatch, port 1 also starts reading.
        rig.select(1, true, false);
        retain_owned(&rig.custody, &mut fired);
        assert_eq!(summary(&fired), [B_WRITES]);
    }

    #[test]
    fn a_donor_number_reused_for_another_socket_is_invalid() {
        for change_interest in [false, true] {
            let (sock, mut peer) = UnixStream::pair().expect("pair");
            let (other, _other_peer) = UnixStream::pair().expect("pair");
            // Keeps the first socket, and so its `epoll` registration, alive.
            let _kept = sock.try_clone().expect("dup");
            let mut rig = Rig::donor(sock.as_raw_fd());
            rig.select(0, true, false);
            assert!(rig.pass().is_empty());
            let mut number = OwnedFd::from(sock);
            rustix::io::dup2(&other, &mut number).expect("dup2");
            peer.write_all(b"x").expect("write");

            let invalid = [(0, true, false, true)];
            if change_interest {
                rig.selects[0] =
                    rig.custody
                        .lock()
                        .claim_classic(rig.handle.key(), 0, 2, true, false);
                assert_eq!(summary(&rig.pass()), invalid);
                assert!(rig.epoll.registered.is_empty());
            } else {
                assert_eq!(rig.poll_and_fire(), invalid);
            }
            // Without the select nothing is left registered.
            rig.selects[0] = ClassicWatches::default();
            assert!(rig.pass().is_empty());
            assert!(!rig.epoll.need_rebuild && rig.poll().is_empty());
        }
    }

    #[test]
    fn a_watch_the_kernel_has_no_room_for_is_tried_again() {
        for errno in [libc::ENOSPC, libc::ENOMEM] {
            let (sock, mut peer) = UnixStream::pair().expect("pair");
            let mut rig = Rig::donor(sock.as_raw_fd());
            peer.write_all(b"x").expect("write");
            rig.select(0, true, false);
            rig.epoll.poller.fail_next_ctl.set(errno);
            assert!(rig.pass().is_empty() && rig.epoll.retry);
            assert_eq!(rig.poll_and_fire(), []);
            assert!(rig.pass().is_empty());
            assert_eq!(rig.poll_and_fire(), [A_READS]);

            // So is a changed interest.
            rig.select(1, false, true);
            rig.epoll.poller.fail_next_ctl.set(errno);
            assert!(rig.pass().is_empty() && rig.epoll.retry);
            assert!(rig.pass().is_empty());
            assert_eq!(rig.poll_and_fire(), [A_READS, B_WRITES]);
        }
    }
}
