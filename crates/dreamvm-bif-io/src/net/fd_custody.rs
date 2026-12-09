//! Who selects each descriptor, across the `socket` NIF and the classic `inet`
//! drivers.
//!
//! OTP's `erl_check_io.c` keeps one select state per descriptor number for
//! drivers and NIFs together: a select takes the descriptor from whoever held
//! it. [`FdCustodyTable`] is that state for one VM. Each backend polls with its
//! own reactor, but a readiness sample counts only while the [`WatchId`] it was
//! taken for still owns the descriptor here.
//!
//! Lock order: a socket's `control` lock or an inet port's descriptor lock,
//! then the table, which is a leaf: the reactors a change concerns are woken
//! once its lock is released ([`CustodyGuard`]), and for an inet port once its
//! descriptor lock is too ([`CustodyGuard::release`]).

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::io;
use std::ops::{Deref, DerefMut};
use std::sync::{Mutex, MutexGuard, PoisonError};

use dreamvm_core_heap::cold_resources::ColdHandleId;

/// `(st_dev, st_ino)` of an open socket.
pub(crate) type FdIdentity = (u64, u64);

fn known_identity(identity: Option<FdIdentity>) -> Option<FdIdentity> {
    identity.filter(|&id| id != (0, 0))
}

/// One lifetime of a descriptor number, the unit OTP selects on. A new
/// `generation` starts whenever a number comes to refer to a different open
/// socket, so a recycled number never shares a key with its previous use, even
/// while handles wrapping that previous socket stay open. Handles that wrap
/// one descriptor without duplicating it share its key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FdKey {
    pub(crate) fd: i32,
    generation: u64,
}

/// One uninterrupted ownership of a descriptor (for a classic port, of one
/// direction of it). Never reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct WatchId(u64);

/// The classic port that selects one direction of a descriptor.
#[cfg(feature = "ports")]
#[derive(Clone, Copy, Debug)]
struct ClassicWatchOwner {
    port_key: u64,
    /// The port's socket installation the select was made on.
    epoch: u64,
    watch: WatchId,
}

/// A port's watches on one descriptor, by direction.
#[cfg(feature = "ports")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ClassicWatches {
    pub(crate) read: Option<WatchId>,
    pub(crate) write: Option<WatchId>,
}

#[cfg(feature = "ports")]
impl ClassicWatches {
    pub(crate) fn is_empty(self) -> bool {
        self.read.is_none() && self.write.is_none()
    }
}

/// Who selects a descriptor.
#[derive(Clone, Copy, Debug)]
enum FdSelectionOwner {
    /// `driver_select` tracks reading and writing separately, so two ports can
    /// each own one direction.
    #[cfg(feature = "ports")]
    Classic {
        read: Option<ClassicWatchOwner>,
        write: Option<ClassicWatchOwner>,
    },
    /// `enif_select` takes the whole descriptor for one handle.
    Nif { sock: ColdHandleId, watch: WatchId },
}

#[derive(Clone, Copy)]
pub(crate) enum FdOpen {
    Fresh,
    Borrowed,
    /// A classic port does its I/O on an owned duplicate. It also reserves
    /// the donor number for select ownership.
    #[cfg(feature = "ports")]
    DuplicatedDonor,
}

/// The open socket a descriptor number refers to in its current generation.
struct FdLifetime {
    generation: u64,
    /// Open handles using this generation.
    handles: usize,
    /// The socket's identity, when known.
    identity: Option<FdIdentity>,
    /// A classic port reserved an unidentified donor number. Other handles
    /// cannot join that reservation.
    exclusive: bool,
    /// The watch NIF handles select under. It passes from handle to handle,
    /// also across a time without a select, until a classic port selects.
    nif_watch: Option<WatchId>,
}

/// Whose selects a change of the table ended.
#[derive(Clone, Copy, Debug, Default)]
struct Evicted {
    #[cfg_attr(not(unix), allow(dead_code, reason = "only Unix reactors are woken"))]
    nif: bool,
    classic: bool,
}

#[derive(Default)]
pub(crate) struct FdCustodyInner {
    lifetimes: HashMap<i32, FdLifetime>,
    /// The latest selector of each descriptor. An entry lasts until its owner
    /// has no select left, so a later deselect never hands the descriptor back
    /// to whoever it was taken from.
    owners: HashMap<FdKey, FdSelectionOwner>,
    next_generation: u64,
    next_watch: u64,
    /// Descriptors whose NIF owner or its interest changed since the `socket`
    /// reactor last drained them.
    nif_dirty: HashSet<FdKey>,
    #[cfg(unix)]
    nif_waker: std::sync::Weak<ReactorWaker>,
    #[cfg(all(unix, feature = "ports"))]
    classic_waker: std::sync::Weak<ReactorWaker>,
    /// The reactors that lost a descriptor under the current lock.
    evicted: Evicted,
    /// Reports every identity as `(0, 0)`, as some Unix hosts do for sockets.
    #[cfg(test)]
    pub(crate) ambiguous_identity: bool,
}

impl FdCustodyInner {
    /// Registers a handle on descriptor number `fd`, returning its key.
    ///
    /// A fresh descriptor (a new or accepted socket, or a duplicate) was free
    /// until now, so whatever the number referred to before is closed and it
    /// starts a generation. A borrowed one (a donor) joins the current
    /// generation only while the number still refers to the same socket, and
    /// otherwise starts its own.
    ///
    /// A borrowed handle requires a known identity. A classic port holding a
    /// duplicate can reserve an unidentified donor number while it is free.
    pub(crate) fn open_fd(
        &mut self,
        fd: i32,
        kind: FdOpen,
        identity: Option<FdIdentity>,
    ) -> io::Result<FdKey> {
        #[cfg(test)]
        let identity = if self.ambiguous_identity {
            identity.map(|_| (0, 0))
        } else {
            identity
        };
        let identity = known_identity(identity);
        if matches!(kind, FdOpen::Borrowed) && identity.is_none() {
            return Err(io::Error::from_raw_os_error(libc::ENOTSUP));
        }
        let fresh = matches!(kind, FdOpen::Fresh);
        let exclusive = !fresh && identity.is_none();
        if !fresh {
            if exclusive
                && (self.lifetimes.contains_key(&fd) || self.owners.keys().any(|k| k.fd == fd))
            {
                return Err(io::Error::from_raw_os_error(libc::EBUSY));
            }
            if let Some(life) = self.lifetimes.get_mut(&fd) {
                if life.exclusive {
                    return Err(io::Error::from_raw_os_error(libc::EBUSY));
                }
                if life.identity == identity {
                    life.handles += 1;
                    return Ok(FdKey {
                        fd,
                        generation: life.generation,
                    });
                }
            }
        }
        self.next_generation += 1;
        let generation = self.next_generation;
        self.lifetimes.insert(
            fd,
            FdLifetime {
                generation,
                handles: 1,
                identity,
                exclusive,
                nif_watch: None,
            },
        );
        Ok(FdKey { fd, generation })
    }

    /// Unregisters a closed handle on `key`, retiring the generation with the
    /// last one.
    pub(crate) fn close_fd(&mut self, key: FdKey) {
        if let Some(life) = self.current_life(key) {
            life.handles -= 1;
            if life.handles == 0 {
                self.lifetimes.remove(&key.fd);
            }
        }
    }

    /// The generation of descriptor number `fd`'s current lifetime, if it has one.
    pub(crate) fn lifetime_generation(&self, fd: i32) -> Option<u64> {
        self.lifetimes.get(&fd).map(|life| life.generation)
    }

    /// `key`'s lifetime, unless its number refers to another socket by now.
    fn current_life(&mut self, key: FdKey) -> Option<&mut FdLifetime> {
        self.lifetimes
            .get_mut(&key.fd)
            .filter(|life| life.generation == key.generation)
    }

    fn mint(&mut self) -> WatchId {
        self.next_watch += 1;
        WatchId(self.next_watch)
    }

    /// The NIF handle that owns `key`, and its watch.
    pub(crate) fn nif_owner(&self, key: FdKey) -> Option<(ColdHandleId, WatchId)> {
        match self.owners.get(&key)? {
            FdSelectionOwner::Nif { sock, watch } => Some((*sock, *watch)),
            #[cfg(feature = "ports")]
            FdSelectionOwner::Classic { .. } => None,
        }
    }

    /// Every descriptor a NIF handle owns.
    pub(crate) fn nif_owners(&self) -> Vec<(FdKey, ColdHandleId, WatchId)> {
        self.owners
            .keys()
            .filter_map(|&key| self.nif_owner(key).map(|(sock, watch)| (key, sock, watch)))
            .collect()
    }

    /// Whether `key` is what its descriptor number refers to now.
    pub(crate) fn is_current(&self, key: FdKey) -> bool {
        self.lifetime_generation(key.fd) == Some(key.generation)
    }

    /// The handle that selects `key` under `watch`.
    pub(crate) fn watch_owner(&self, key: FdKey, watch: WatchId) -> Option<ColdHandleId> {
        self.nif_owner(key)
            .and_then(|(sock, current)| (current == watch).then_some(sock))
    }

    /// The handle readiness sampled for `sampled` goes to. OTP resolves a
    /// polled event against the descriptor's current select, so another handle
    /// that has the descriptor by then receives it. A sample from before a
    /// classic port selected the descriptor, or from before its number came to
    /// refer to another socket, reaches nobody.
    pub(crate) fn delivery_owner(&self, key: FdKey, sampled: WatchId) -> Option<ColdHandleId> {
        self.watch_owner(key, sampled)
            .filter(|_| self.is_current(key))
    }

    /// Makes NIF handle `sock` the owner of `key` when it selects, evicting any
    /// classic port. Returns whether it was not the owner, so any select it
    /// still holds was stolen.
    pub(crate) fn claim_nif(&mut self, sock: ColdHandleId, key: FdKey) -> bool {
        self.nif_dirty.insert(key);
        let before = self.nif_owner(key);
        let watch = before
            .map(|(_, watch)| watch)
            .or_else(|| self.current_life(key)?.nif_watch)
            .unwrap_or_else(|| self.mint());
        if let Some(life) = self.current_life(key) {
            life.nif_watch = Some(watch);
        }
        let previous = self
            .owners
            .insert(key, FdSelectionOwner::Nif { sock, watch });
        self.evicted.classic |=
            previous.is_some_and(|owner| !matches!(owner, FdSelectionOwner::Nif { .. }));
        before.is_none_or(|(owner, _)| owner != sock)
    }

    /// Records whether NIF handle `sock` on `key` still has a select. An owner
    /// left without one gives up the descriptor.
    pub(crate) fn set_nif_armed(&mut self, sock: ColdHandleId, key: FdKey, armed: bool) {
        if self.nif_owner(key).is_none_or(|(owner, _)| owner != sock) {
            return;
        }
        if !armed {
            self.owners.remove(&key);
        }
        self.nif_dirty.insert(key);
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn mark_nif_dirty(&mut self, key: FdKey) {
        self.nif_dirty.insert(key);
    }

    pub(crate) fn take_nif_dirty(&mut self) -> HashSet<FdKey> {
        std::mem::take(&mut self.nif_dirty)
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn nif_dirty_is_empty(&self) -> bool {
        self.nif_dirty.is_empty()
    }

    #[cfg(unix)]
    pub(crate) fn set_nif_waker(&mut self, waker: &std::sync::Arc<ReactorWaker>) {
        self.nif_waker = std::sync::Arc::downgrade(waker);
    }
}

/// `driver_select` for the classic `inet` ports.
#[cfg(feature = "ports")]
impl FdCustodyInner {
    #[cfg(unix)]
    pub(crate) fn set_classic_waker(&mut self, waker: &std::sync::Arc<ReactorWaker>) {
        self.classic_waker = std::sync::Arc::downgrade(waker);
    }

    fn classic(&self, key: FdKey) -> (Option<ClassicWatchOwner>, Option<ClassicWatchOwner>) {
        match self.owners.get(&key) {
            Some(FdSelectionOwner::Classic { read, write }) => (*read, *write),
            _ => (None, None),
        }
    }

    fn set_classic(
        &mut self,
        key: FdKey,
        read: Option<ClassicWatchOwner>,
        write: Option<ClassicWatchOwner>,
    ) {
        if read.is_none() && write.is_none() {
            self.owners.remove(&key);
        } else {
            self.owners
                .insert(key, FdSelectionOwner::Classic { read, write });
        }
    }

    /// Selects the asked-for directions of `key` for a port, taking each from
    /// any other port and the whole descriptor from a NIF handle. A direction
    /// the port already selects on this `epoch` keeps its watch. Returns the
    /// watches of the asked-for directions.
    pub(crate) fn claim_classic(
        &mut self,
        key: FdKey,
        port_key: u64,
        epoch: u64,
        read: bool,
        write: bool,
    ) -> ClassicWatches {
        if !read && !write {
            return ClassicWatches::default();
        }
        if let Some(life) = self.current_life(key) {
            life.nif_watch = None;
        }
        if self.nif_owner(key).is_some() {
            self.owners.remove(&key);
            self.nif_dirty.insert(key);
            self.evicted.nif = true;
        }
        let (mut reader, mut writer) = self.classic(key);
        for (wanted, slot) in [(read, &mut reader), (write, &mut writer)] {
            if wanted && slot.is_none_or(|o| (o.port_key, o.epoch) != (port_key, epoch)) {
                *slot = Some(ClassicWatchOwner {
                    port_key,
                    epoch,
                    watch: self.mint(),
                });
            }
        }
        self.set_classic(key, reader, writer);
        ClassicWatches {
            read: reader.filter(|_| read).map(|o| o.watch),
            write: writer.filter(|_| write).map(|o| o.watch),
        }
    }

    /// The `watches` that still own their direction of `key`.
    pub(crate) fn owned_classic(&self, key: FdKey, watches: ClassicWatches) -> ClassicWatches {
        let (reader, writer) = self.classic(key);
        let owned = |watch: Option<WatchId>, owner: Option<ClassicWatchOwner>| {
            watch.filter(|&w| owner.is_some_and(|o| o.watch == w))
        };
        ClassicWatches {
            read: owned(watches.read, reader),
            write: owned(watches.write, writer),
        }
    }

    /// Deselects the directions of `key` that `watches` still own.
    pub(crate) fn release_classic(&mut self, key: FdKey, watches: ClassicWatches) {
        let owned = self.owned_classic(key, watches);
        if !owned.is_empty() {
            let (reader, writer) = self.classic(key);
            self.set_classic(
                key,
                reader.filter(|_| owned.read.is_none()),
                writer.filter(|_| owned.write.is_none()),
            );
        }
    }

    /// Moves a port's select from `from` to `to` after it installed another
    /// socket under the same descriptor number. Installing selects nothing, so
    /// a direction someone else took stays theirs.
    pub(crate) fn rebind_classic(
        &mut self,
        from: FdKey,
        to: FdKey,
        port_key: u64,
        epoch: u64,
        watches: ClassicWatches,
    ) -> ClassicWatches {
        let owned = self.owned_classic(from, watches);
        self.release_classic(from, watches);
        if self.nif_owner(to).is_some() {
            return ClassicWatches::default();
        }
        let (reader, writer) = self.classic(to);
        self.claim_classic(
            to,
            port_key,
            epoch,
            owned.read.is_some() && reader.is_none(),
            owned.write.is_some() && writer.is_none(),
        )
    }
}

/// The descriptor select state a VM's `socket` NIF and classic `inet` drivers
/// share, so that each descriptor's readiness reaches only its latest selector.
///
/// [`CoreSocketRegistry::with_fd_custody`](crate::net::CoreSocketRegistry::with_fd_custody)
/// and the port host take one; without it each keeps its own.
#[derive(Default)]
pub struct FdCustodyTable {
    inner: Mutex<FdCustodyInner>,
    /// Runs once in the next `FDOPEN`, right after it duplicated the donor.
    #[cfg(all(test, feature = "ports"))]
    pub(crate) after_donor_dup: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl FdCustodyTable {
    /// Creates an empty table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn lock(&self) -> CustodyGuard<'_> {
        CustodyGuard {
            inner: self.inner.lock().unwrap_or_else(PoisonError::into_inner),
            #[cfg(unix)]
            wakes: PendingWakes::default(),
        }
    }
}

/// The locked table. Dropping it releases the lock and then wakes the reactors
/// whose descriptors were taken meanwhile, so no wake byte is written under it.
pub(crate) struct CustodyGuard<'a> {
    // Fields drop in this order.
    inner: MutexGuard<'a, FdCustodyInner>,
    #[cfg(unix)]
    wakes: PendingWakes,
}

impl Deref for CustodyGuard<'_> {
    type Target = FdCustodyInner;

    fn deref(&self) -> &FdCustodyInner {
        &self.inner
    }
}

impl DerefMut for CustodyGuard<'_> {
    fn deref_mut(&mut self) -> &mut FdCustodyInner {
        &mut self.inner
    }
}

#[cfg(unix)]
impl CustodyGuard<'_> {
    fn collect_wakes(&mut self) {
        let evicted = std::mem::take(&mut self.inner.evicted);
        if evicted.nif {
            self.wakes.0[0] = self.inner.nif_waker.upgrade();
        }
        #[cfg(feature = "ports")]
        if evicted.classic {
            self.wakes.0[1] = self.inner.classic_waker.upgrade();
        }
    }

    /// Releases the table and leaves waking the reactors to the caller, who
    /// holds another lock.
    #[cfg(feature = "ports")]
    #[must_use]
    pub(crate) fn release(mut self) -> PendingWakes {
        self.collect_wakes();
        std::mem::take(&mut self.wakes)
    }
}

#[cfg(unix)]
impl Drop for CustodyGuard<'_> {
    fn drop(&mut self) {
        self.collect_wakes();
    }
}

/// Reactors to wake, which dropping it does.
#[cfg(unix)]
#[derive(Default)]
pub(crate) struct PendingWakes([Option<std::sync::Arc<ReactorWaker>>; 2]);

#[cfg(all(unix, feature = "ports"))]
impl PendingWakes {
    /// A wake of the classic ports' reactor.
    pub(crate) fn classic(waker: &std::sync::Arc<ReactorWaker>) -> Self {
        Self([None, Some(std::sync::Arc::clone(waker))])
    }

    /// Takes over the wakes of `other`, which concerns the same reactors. One
    /// wake each is enough, so nothing is woken here.
    pub(crate) fn merge(&mut self, mut other: Self) {
        for (slot, waker) in self.0.iter_mut().zip(&mut other.0) {
            if let Some(waker) = waker.take() {
                *slot = Some(waker);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.0.iter().all(Option::is_none)
    }
}

#[cfg(unix)]
impl Drop for PendingWakes {
    fn drop(&mut self) {
        for waker in self.0.iter().flatten() {
            waker.wake();
        }
    }
}

/// A port's registration on a descriptor, given up when dropped.
#[cfg(feature = "ports")]
pub(crate) struct FdHandle {
    custody: std::sync::Arc<FdCustodyTable>,
    key: FdKey,
}

/// Why a donor was not registered.
#[cfg(feature = "ports")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DonorRefused {
    /// Its number changed lifetimes since it was examined.
    Changed,
    /// Its identity cannot be distinguished from another holder of the number.
    Ambiguous,
}

#[cfg(feature = "ports")]
impl FdHandle {
    /// Registers `fd`, a descriptor the port just created.
    pub(crate) fn open_fresh(
        custody: &std::sync::Arc<FdCustodyTable>,
        fd: i32,
        identity: Option<FdIdentity>,
    ) -> Option<Self> {
        let key = custody.lock().open_fd(fd, FdOpen::Fresh, identity).ok()?;
        Some(Self {
            custody: std::sync::Arc::clone(custody),
            key,
        })
    }

    /// Registers the donor number `fd`, whose socket was identified after its
    /// lifetime was seen to be `seen`. If the number changed lifetimes since,
    /// it may name another socket, whose registration must stay.
    pub(crate) fn open_donor(
        custody: &std::sync::Arc<FdCustodyTable>,
        fd: i32,
        seen: Option<u64>,
        identity: Option<FdIdentity>,
    ) -> Result<Self, DonorRefused> {
        let mut table = custody.lock();
        if table.lifetime_generation(fd) != seen {
            return Err(DonorRefused::Changed);
        }
        let key = table
            .open_fd(fd, FdOpen::DuplicatedDonor, identity)
            .map_err(|_| DonorRefused::Ambiguous)?;
        Ok(Self {
            custody: std::sync::Arc::clone(custody),
            key,
        })
    }

    pub(crate) fn key(&self) -> FdKey {
        self.key
    }

    pub(crate) fn custody(&self) -> CustodyGuard<'_> {
        self.custody.lock()
    }
}

#[cfg(feature = "ports")]
impl Drop for FdHandle {
    fn drop(&mut self) {
        self.custody.lock().close_fd(self.key);
    }
}

#[cfg(unix)]
pub(crate) use unix::*;

#[cfg(unix)]
mod unix {
    use std::io;
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

    use super::{FdIdentity, known_identity};
    #[cfg(target_os = "linux")]
    use crate::net::raw_sockopt::EpollPoller;
    use crate::net::raw_sockopt::fd_inode_identity;

    /// The descriptor a reactor polls.
    #[derive(Clone, Debug)]
    pub(crate) enum PollTargetFd {
        /// A socket DREAM owns, kept open while it is polled.
        Owned(Arc<OwnedFd>),
        /// A caller's descriptor number, which the caller may close or reuse at
        /// any time. It is polled only while it has the identity it had when
        /// it was handed over.
        Unowned {
            fd: i32,
            origin_inode: Option<FdIdentity>,
        },
    }

    impl PollTargetFd {
        pub(crate) fn raw_fd(&self) -> i32 {
            match self {
                Self::Owned(fd) => fd.as_raw_fd(),
                Self::Unowned { fd, .. } => *fd,
            }
        }

        pub(crate) fn is_owned(&self) -> bool {
            matches!(self, Self::Owned(_))
        }

        /// Whether the number still refers to the socket it was registered for.
        pub(crate) fn is_valid(&self) -> bool {
            self.admits(self.raw_fd())
        }

        /// Whether `fd`, the target itself or a duplicate of it, refers to the
        /// socket the target was registered for.
        pub(crate) fn admits(&self, fd: i32) -> bool {
            match self {
                Self::Owned(_) => true,
                Self::Unowned { origin_inode, .. } => {
                    matches_inode(*origin_inode, || fd_inode_identity(fd).ok())
                }
            }
        }
    }

    fn matches_inode(
        origin: Option<FdIdentity>,
        current: impl FnOnce() -> Option<FdIdentity>,
    ) -> bool {
        known_identity(origin).is_some_and(|id| current() == Some(id))
    }

    #[test]
    fn inode_recheck_requires_a_known_identity() {
        for unknown in [None, Some((0, 0))] {
            assert!(!matches_inode(unknown, || unknown));
            assert!(!matches_inode(Some((1, 42)), || unknown));
        }
        assert!(matches_inode(Some((1, 42)), || Some((1, 42))));
    }

    /// Why `epoll` does not watch a target.
    #[cfg(target_os = "linux")]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum WatchRefused {
        /// The donor is closed or names another socket, or the descriptor
        /// cannot be polled.
        Invalid,
        /// The host had no memory or watch left, or an earlier registration is
        /// still in the way. The target is good, so the watch is tried again.
        Retry,
    }

    #[cfg(target_os = "linux")]
    impl WatchRefused {
        /// Why `epoll_ctl` refused `target` with `err`.
        pub(crate) fn of(target: &PollTargetFd, err: &io::Error) -> Self {
            let passing = [libc::ENOMEM, libc::ENOSPC, libc::EEXIST];
            if err.raw_os_error().is_some_and(|e| passing.contains(&e)) && target.is_valid() {
                Self::Retry
            } else {
                Self::Invalid
            }
        }
    }

    /// Adds `target` to `poller`, unless it is a donor that no longer refers to
    /// its socket. Sets `need_rebuild` when a wrong registration may remain.
    #[cfg(target_os = "linux")]
    pub(crate) fn add_epoll_watch_checked(
        poller: &EpollPoller,
        target: &PollTargetFd,
        events: u32,
        token: u64,
        need_rebuild: &mut bool,
    ) -> Result<(), WatchRefused> {
        if !target.is_valid() {
            return Err(WatchRefused::Invalid);
        }
        if let Err(err) = poller.add(target.raw_fd(), events, token) {
            *need_rebuild |= err.raw_os_error() == Some(libc::EEXIST);
            return Err(WatchRefused::of(target, &err));
        }
        // A donor closed and reused during the add is evicted at once.
        if !target.is_valid() {
            delete_epoll_watch(poller, target, need_rebuild);
            return Err(WatchRefused::Invalid);
        }
        Ok(())
    }

    /// Removes `target` from `poller`. Sets `need_rebuild` when the kernel
    /// refuses, since the old registration can survive as long as its socket.
    #[cfg(target_os = "linux")]
    pub(crate) fn delete_epoll_watch(
        poller: &EpollPoller,
        target: &PollTargetFd,
        need_rebuild: &mut bool,
    ) {
        if poller.delete(target.raw_fd()).is_err() {
            *need_rebuild = true;
        }
    }

    /// The wake channel of a reactor thread, and the flag that ends the thread.
    #[derive(Debug, Default)]
    pub(crate) struct ReactorWaker {
        started: AtomicBool,
        stopped: AtomicBool,
        /// A wake byte is in the channel, so further wakes need not write one.
        pending: AtomicBool,
        tx: Mutex<Option<UnixStream>>,
    }

    impl ReactorWaker {
        fn tx(&self) -> MutexGuard<'_, Option<UnixStream>> {
            self.tx.lock().unwrap_or_else(PoisonError::into_inner)
        }

        #[cfg(all(test, target_os = "linux"))]
        pub(crate) fn is_started(&self) -> bool {
            self.started.load(Ordering::Acquire)
        }

        pub(crate) fn is_stopped(&self) -> bool {
            self.stopped.load(Ordering::SeqCst)
        }

        /// Creates the channel and has `spawn` start the thread on its read end,
        /// unless it runs already. A failure leaves the reactor unstarted and
        /// the next call tries again; a stopped reactor never restarts.
        pub(crate) fn start(
            &self,
            spawn: impl FnOnce(OwnedFd) -> io::Result<()>,
        ) -> io::Result<()> {
            if self.is_stopped() {
                return Err(io::Error::other("the reactor was stopped"));
            }
            if self.started.load(Ordering::Acquire) {
                return Ok(());
            }
            let mut tx = self.tx();
            if self.is_stopped() {
                return Err(io::Error::other("the reactor was stopped"));
            }
            if self.started.load(Ordering::Acquire) {
                return Ok(());
            }
            // A close-on-exec pair on every Unix host; `pipe2` is not.
            let (read, write) = UnixStream::pair()?;
            read.set_nonblocking(true)?;
            write.set_nonblocking(true)?;
            spawn(read.into())?;
            *tx = Some(write);
            self.started.store(true, Ordering::Release);
            Ok(())
        }

        /// Makes the reactor read its state again. Call after changing it.
        pub(crate) fn wake(&self) {
            if !self.started.load(Ordering::Acquire) || self.pending.swap(true, Ordering::SeqCst) {
                return;
            }
            let guard = self.tx();
            let Some(tx) = guard.as_ref() else {
                return;
            };
            // A wake stays pending only once a byte is in the channel: written
            // now, or already there when the nonblocking channel is full.
            loop {
                match rustix::io::write(tx, &[1]) {
                    Ok(_) | Err(rustix::io::Errno::AGAIN) => return,
                    Err(rustix::io::Errno::INTR) => {}
                    Err(err) => {
                        self.pending.store(false, Ordering::SeqCst);
                        tracing::warn!(%err, "reactor wake failed; the next wake retries");
                        return;
                    }
                }
            }
        }

        /// Takes the pending wakes. The reactor reads its state after this, so
        /// a change made before a coalesced wake is always seen.
        pub(crate) fn drain(&self, rx: &OwnedFd) {
            let mut buf = [0u8; 64];
            while matches!(rustix::io::read(rx, &mut buf), Ok(n) if n > 0) {}
            self.pending.store(false, Ordering::SeqCst);
        }

        /// Tells the thread to end. Closing the channel wakes it.
        pub(crate) fn stop(&self) {
            self.stopped.store(true, Ordering::SeqCst);
            *self.tx() = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOCKET: Option<FdIdentity> = Some((1, 42));

    fn test_handle() -> ColdHandleId {
        ColdHandleId {
            slot_idx: 1,
            generation: 1,
            kind: dreamvm_core_heap::cold_resources::ColdKind::Resource,
        }
    }

    #[test]
    fn a_donor_joins_only_the_socket_it_wraps() {
        let mut custody = FdCustodyInner::default();
        let owned = custody.open_fd(5, FdOpen::Fresh, SOCKET).unwrap();
        assert_eq!(custody.open_fd(5, FdOpen::Borrowed, SOCKET).unwrap(), owned);
        // Another socket on the number, seen first by a donor or by its owner.
        let other = custody.open_fd(5, FdOpen::Borrowed, Some((1, 43))).unwrap();
        assert_ne!(other, owned);
        let fresh = custody.open_fd(5, FdOpen::Fresh, Some((1, 43))).unwrap();
        assert_ne!(fresh, other);
        // Handles of earlier sockets do not end the current lifetime.
        custody.close_fd(owned);
        custody.close_fd(owned);
        custody.close_fd(other);
        assert_eq!(
            custody.open_fd(5, FdOpen::Borrowed, Some((1, 43))).unwrap(),
            fresh
        );
    }

    #[test]
    fn borrowed_registration_requires_a_known_identity() {
        let mut custody = FdCustodyInner::default();
        for unknown in [None, Some((0, 0))] {
            assert_eq!(
                custody
                    .open_fd(5, FdOpen::Borrowed, unknown)
                    .unwrap_err()
                    .raw_os_error(),
                Some(libc::ENOTSUP)
            );
            assert_eq!(custody.lifetime_generation(5), None);

            let owned = custody.open_fd(5, FdOpen::Fresh, unknown).unwrap();
            assert_eq!(
                custody
                    .open_fd(5, FdOpen::Borrowed, unknown)
                    .unwrap_err()
                    .raw_os_error(),
                Some(libc::ENOTSUP)
            );
            assert!(custody.is_current(owned));
            custody.close_fd(owned);
        }
    }

    #[cfg(feature = "ports")]
    #[test]
    fn ports_own_reading_and_writing_separately() {
        let mut custody = FdCustodyInner::default();
        let key = custody.open_fd(5, FdOpen::Fresh, SOCKET).unwrap();
        let a = custody.claim_classic(key, 1, 1, true, true);
        // Selecting again keeps the watch; a new installation replaces it.
        assert_eq!(custody.claim_classic(key, 1, 1, true, true), a);
        let b = custody.claim_classic(key, 2, 1, true, false);
        assert_eq!(b.write, None);
        let left = custody.owned_classic(key, a);
        assert_eq!((left.read, left.write), (None, a.write));
        // `B` deselecting hands nothing back, and `A` cannot release for `B`.
        custody.release_classic(key, ClassicWatches { write: None, ..a });
        assert_eq!(custody.owned_classic(key, b), b);
        custody.release_classic(key, b);
        assert_eq!(custody.owned_classic(key, a), left);
        // Selecting once more is a new watch.
        let again = custody.claim_classic(key, 1, 1, true, false);
        assert_ne!(again.read, a.read);
        let reinstalled = custody.rebind_classic(key, key, 1, 2, again);
        assert!(reinstalled.read.is_some() && reinstalled.read != again.read);
    }

    #[cfg(feature = "ports")]
    #[test]
    fn a_port_and_a_nif_handle_take_the_descriptor_from_each_other() {
        let mut custody = FdCustodyInner::default();
        let key = custody.open_fd(5, FdOpen::Fresh, SOCKET).unwrap();
        let sock = test_handle();
        assert!(custody.claim_nif(sock, key));
        let (_, first) = custody.nif_owner(key).unwrap();
        custody.take_nif_dirty();

        let port = custody.claim_classic(key, 1, 1, true, false);
        assert!(custody.take_nif_dirty().contains(&key));
        assert_eq!(custody.delivery_owner(key, first), None);

        assert!(custody.claim_nif(sock, key), "its select had been stolen");
        assert!(custody.owned_classic(key, port).is_empty());
        // The sample from before the interruption stays dead.
        assert_eq!(custody.delivery_owner(key, first), None);
        // Installing a socket does not take the descriptor back.
        assert!(custody.rebind_classic(key, key, 1, 2, port).is_empty());
        custody.release_classic(key, port);
        assert!(custody.nif_owner(key).is_some());
    }
}
