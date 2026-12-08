//! `prim_buffer`, the zero-copy byte queue backing `prim_file` and `file`
//! buffered reads.
//!
//! Preserves the 9 NIF entry points expected by OTP's preloaded
//! `prim_buffer.erl` (`new/0`, `size/1`, `peek_head/1`, `copying_read/2`,
//! `write/2`, `skip/2`, `find_byte_index/2`, `try_lock/1`, `unlock/1`) over a
//! `VecDeque<Segment>` of shared binary windows and a small-write coalescing
//! buffer.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use dreamvm_core_bif::registry::CoreBifEnv;
use dreamvm_core_bif::yielding::{ExcClass, raise_cold_raw};
use dreamvm_core_bif::{BIF_RAW, BifErr, BifRet, BifVal};
use dreamvm_core_heap::region::{TrackedBinBox, alloc_tracked_bin_box};
use dreamvm_core_word::RawWord;

/// Coalesce small writes up to this byte capacity before flushing to a segment.
const COALESCE_LIMIT: usize = 4096;

/// Queued bytes `backing[window]`.
struct Segment {
    backing: Arc<TrackedBinBox>,
    window: Range<usize>,
}

impl Segment {
    fn bytes(&self) -> &[u8] {
        &self.backing[self.window.clone()]
    }
}

/// Validated list of binary segments and their total byte size.
struct IoVec {
    segments: Vec<Segment>,
    size: usize,
}

#[derive(Default)]
struct Queue {
    segments: VecDeque<Segment>,
    queued: usize,
    accumulator: Vec<u8>,
}

impl Queue {
    fn size(&self) -> usize {
        self.queued + self.accumulator.len()
    }

    fn push(&mut self, segment: Segment) {
        if !segment.window.is_empty() {
            self.queued += segment.window.len();
            self.segments.push_back(segment);
        }
    }

    fn flush_accumulator(&mut self) {
        if !self.accumulator.is_empty() {
            let backing = Arc::new(alloc_tracked_bin_box(&self.accumulator));
            let window = 0..self.accumulator.len();
            self.accumulator.clear();
            self.push(Segment { backing, window });
        }
    }

    fn write(&mut self, iovec: IoVec) {
        if iovec.size == 0 {
            return;
        }
        if self.accumulator.len() + iovec.size <= COALESCE_LIMIT {
            for segment in &iovec.segments {
                self.accumulator.extend_from_slice(segment.bytes());
            }
            return;
        }
        self.flush_accumulator();
        for segment in iovec.segments {
            self.push(segment);
        }
    }

    /// Drops the first `count` bytes, which the caller has checked exist: queued segments
    /// first, then the accumulator that holds the newest bytes.
    fn dequeue(&mut self, count: usize) {
        let from_segments = count.min(self.queued);
        self.queued -= from_segments;
        let mut left = from_segments;
        while let Some(front) = self.segments.front_mut() {
            let len = front.window.len();
            if left < len {
                front.window.start += left;
                break;
            }
            left -= len;
            self.segments.pop_front();
        }
        self.accumulator.drain(..count - from_segments);
    }

    /// Copies the first `dst.len()` bytes into `dst`; the caller has checked they exist.
    /// Reads the segments, then the accumulator, without allocating or flushing either.
    fn copy_front_into(&self, dst: &mut [u8]) {
        let mut copied = 0;
        for segment in &self.segments {
            if copied == dst.len() {
                return;
            }
            let take = (dst.len() - copied).min(segment.window.len());
            dst[copied..copied + take].copy_from_slice(&segment.bytes()[..take]);
            copied += take;
        }
        let rest = &mut dst[copied..];
        rest.copy_from_slice(&self.accumulator[..rest.len()]);
    }

    fn find(&self, needle: u8) -> Option<usize> {
        let mut offset = 0;
        for segment in &self.segments {
            if let Some(index) = segment.bytes().iter().position(|&b| b == needle) {
                return Some(offset + index);
            }
            offset += segment.window.len();
        }
        memchr::memchr(needle, &self.accumulator).map(|index| offset + index)
    }
}

struct PrimBuffer {
    queue: Mutex<Queue>,
    external_lock: AtomicBool,
}

impl PrimBuffer {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A boot-snapshot image of a buffer: its queued bytes, and whether the `try_lock/1` lock is
/// held, so a restored buffer answers `busy` exactly as the captured one.
pub(crate) fn try_capture_prim_buffer(
    any: &(dyn core::any::Any + Send + Sync),
) -> Option<(Vec<u8>, bool)> {
    let pb = any.downcast_ref::<PrimBuffer>()?;
    let q = pb.queue();
    let mut bytes = vec![0; q.size()];
    q.copy_front_into(&mut bytes);
    Some((bytes, pb.external_lock.load(Ordering::Acquire)))
}

/// The buffer a `try_capture_prim_buffer` image describes, with its byte count.
pub(crate) fn rehydrate_prim_buffer(
    bytes: &[u8],
    locked: bool,
) -> (Arc<dyn core::any::Any + Send + Sync>, usize, &'static str) {
    let mut q = Queue::default();
    if !bytes.is_empty() {
        let backing = Arc::new(alloc_tracked_bin_box(bytes));
        q.push(Segment {
            backing,
            window: 0..bytes.len(),
        });
    }
    let len = bytes.len();
    (
        Arc::new(PrimBuffer {
            queue: Mutex::new(q),
            external_lock: AtomicBool::new(locked),
        }),
        len,
        core::any::type_name::<PrimBuffer>(),
    )
}

fn with_queue<R>(
    env: &CoreBifEnv<'_, '_, '_>,
    buffer: Option<RawWord>,
    f: impl FnOnce(&mut Queue) -> R,
) -> Option<R> {
    let arc = env.get_resource_arc::<PrimBuffer>(buffer?)?;
    Some(f(&mut arc.queue()))
}

fn byte_count(env: &CoreBifEnv<'_, '_, '_>, term: Option<RawWord>) -> Option<usize> {
    env.as_u64(term?).and_then(|v| usize::try_from(v).ok())
}

/// Validates a complete proper list of whole-byte binaries before mutating the
/// buffer queue. Aligned off-heap binaries are shared zero-copy; heap and
/// bit-offset binaries are packed into one shared backing.
fn inspect_iovec(env: &mut CoreBifEnv<'_, '_, '_>, list: RawWord) -> Option<IoVec> {
    enum Pending {
        Shared(Arc<TrackedBinBox>, Range<usize>),
        Copied(Range<usize>),
    }
    let mut pending = Vec::new();
    let mut copied = Vec::new();
    let mut size = 0usize;
    let mut rest = list;
    while let Some((head, tail)) = env.as_cons(rest) {
        let bits = env.bit_size(head)?;
        if bits % 8 != 0 {
            return None;
        }
        if bits != 0 {
            if let Some((backing, window)) = env.shared_refc_window(head) {
                size += window.len();
                pending.push(Pending::Shared(backing, window));
            } else {
                let bytes = env.copy_aligned_bitstring_bytes(head)?;
                size += bytes.len();
                let start = copied.len();
                copied.extend_from_slice(&bytes);
                pending.push(Pending::Copied(start..copied.len()));
            }
        }
        rest = tail;
    }
    if !rest.is_nil() {
        return None;
    }
    let copied = (!copied.is_empty()).then(|| Arc::new(alloc_tracked_bin_box(&copied)));
    let segments = pending
        .into_iter()
        .map(|item| match item {
            Pending::Shared(backing, window) => Segment { backing, window },
            Pending::Copied(window) => Segment {
                backing: Arc::clone(copied.as_ref().expect("copied backing present")),
                window,
            },
        })
        .collect();
    Some(IoVec { segments, size })
}

pub(crate) fn impl_prim_buffer_new_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    let w = env.alloc_resource(PrimBuffer {
        queue: Mutex::new(Queue::default()),
        external_lock: AtomicBool::new(false),
    });
    env.ret_raw(w)
}

pub(crate) fn impl_prim_buffer_size_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    match with_queue(env, args.first().map(|v| v.raw(BIF_RAW)), |queue| {
        queue.size()
    }) {
        Some(size) => {
            let w = env.alloc_u64(size as u64);
            env.ret_raw(w)
        }
        None => BifRet::err(BifErr::BadArg),
    }
}

pub(crate) fn impl_prim_buffer_peek_head_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let head = with_queue(env, args.first().map(|v| v.raw(BIF_RAW)), |queue| {
        queue.flush_accumulator();
        queue
            .segments
            .front()
            .map(|head| (Arc::clone(&head.backing), head.window.clone()))
    });
    let Some(Some((backing, window))) = head else {
        return BifRet::err(BifErr::BadArg);
    };
    match env.alloc_shared_binary_window(backing, window) {
        Ok(w) => env.ret_raw(w),
        Err(e) => BifRet::err(e),
    }
}

pub(crate) fn impl_prim_buffer_copying_read_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(count) = byte_count(env, args.get(1).map(|v| v.raw(BIF_RAW))) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(buffer) = args
        .first()
        .and_then(|v| env.get_resource_arc::<PrimBuffer>(v.raw(BIF_RAW)))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut queue = buffer.queue();
    if count > queue.size() {
        return BifRet::err(BifErr::BadArg);
    }
    // As in OTP, the result's storage is admitted before the queue is touched and the bytes
    // are copied straight into it: a result that cannot be allocated (`system_limit`) leaves
    // the buffer as it was and copies nothing. The bytes leave the queue once the caller owns
    // them, under the same guard.
    let result = match env.alloc_bytes_filled(count, 0, |dst| {
        queue.copy_front_into(dst);
        count
    }) {
        Ok(result) => result,
        Err(err) => return BifRet::err(err),
    };
    queue.dequeue(count);
    drop(queue);
    env.ret_raw(result)
}

pub(crate) fn impl_prim_buffer_write_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(buffer), Some(list)) = (
        args.first().map(|v| v.raw(BIF_RAW)),
        args.get(1).map(|v| v.raw(BIF_RAW)),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(iovec) = inspect_iovec(env, list) else {
        return BifRet::err(BifErr::BadArg);
    };
    if with_queue(env, Some(buffer), |queue| queue.write(iovec)).is_none() {
        return BifRet::err(BifErr::BadArg);
    }
    env.ret_atom_str("ok")
}

pub(crate) fn impl_prim_buffer_skip_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(count) = byte_count(env, args.get(1).map(|v| v.raw(BIF_RAW))) else {
        return BifRet::err(BifErr::BadArg);
    };
    let skipped = with_queue(env, args.first().map(|v| v.raw(BIF_RAW)), |queue| {
        let fits = count <= queue.size();
        if fits {
            queue.dequeue(count);
        }
        fits
    });
    if skipped == Some(true) {
        env.ret_atom_str("ok")
    } else {
        BifRet::err(BifErr::BadArg)
    }
}

pub(crate) fn impl_prim_buffer_find_byte_index_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(needle) = args
        .get(1)
        .and_then(|t| env.as_i64(t.raw(BIF_RAW)))
        .and_then(|v| i32::try_from(v).ok())
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let found = with_queue(env, args.first().map(|v| v.raw(BIF_RAW)), |queue| {
        u8::try_from(needle).ok().map(|needle| queue.find(needle))
    });
    match found {
        Some(Some(Some(index))) => {
            let idx = env.alloc_u64(index as u64);
            env.ret_ok_tuple(idx)
        }
        Some(Some(None)) => env.ret_atom_str("not_found"),
        _ => BifRet::err(BifErr::BadArg),
    }
}

pub(crate) fn impl_prim_buffer_try_lock_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let acquired = args
        .first()
        .and_then(|t| env.get_resource_arc::<PrimBuffer>(t.raw(BIF_RAW)))
        .map(|buffer| {
            buffer
                .external_lock
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
        });
    match acquired {
        Some(true) => env.ret_atom_str("acquired"),
        Some(false) => env.ret_atom_str("busy"),
        None => BifRet::err(BifErr::BadArg),
    }
}

pub(crate) fn impl_prim_buffer_unlock_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let released = args
        .first()
        .and_then(|t| env.get_resource_arc::<PrimBuffer>(t.raw(BIF_RAW)))
        .map(|buffer| {
            buffer
                .external_lock
                .compare_exchange(true, false, Ordering::Release, Ordering::Relaxed)
                .is_ok()
        });
    match released {
        Some(true) => env.ret_atom_str("ok"),
        Some(false) => raise_cold_raw(
            ExcClass::Error,
            RawWord::atom(env.meta.atoms.intern("lock_order_violation")),
        ),
        None => BifRet::err(BifErr::BadArg),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn iovec(parts: &[&[u8]]) -> IoVec {
        let segments: Vec<Segment> = parts
            .iter()
            .map(|bytes| Segment {
                backing: Arc::new(alloc_tracked_bin_box(bytes)),
                window: 0..bytes.len(),
            })
            .collect();
        let size = parts.iter().map(|p| p.len()).sum();
        IoVec { segments, size }
    }

    fn with_env<R>(test: impl FnOnce(&mut CoreBifEnv<'_, '_, '_>) -> R) -> R {
        use dreamvm_core_bif::RegionOwnerBifExt;
        use dreamvm_core_heap::ets::EtsRegistry;
        use dreamvm_core_word::AtomTable;

        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = dreamvm_core_heap::RegionOwner::with_capacity(4096, 0);
        owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, &ets);
                test(&mut env)
            })
            .expect("bif ctx")
            .0
    }

    fn new_buffer(env: &mut CoreBifEnv<'_, '_, '_>, bytes: &[u8]) -> RawWord {
        let buffer = env.alloc_resource(PrimBuffer {
            queue: Mutex::new(Queue::default()),
            external_lock: AtomicBool::new(false),
        });
        let arc = env.get_resource_arc::<PrimBuffer>(buffer).unwrap();
        arc.queue().write(iovec(&[bytes]));
        buffer
    }

    /// OTP's `copying_read` takes its result storage before it dequeues, so a result the
    /// isolate has no room for is `system_limit` and the bytes are still queued.
    #[test]
    fn copying_read_keeps_its_bytes_when_the_result_cannot_be_allocated() {
        use dreamvm_core_heap::quota::{
            IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota,
        };

        with_env(|env| {
            let buffer = new_buffer(env, &[7; 4096]);
            let arc = env.get_resource_arc::<PrimBuffer>(buffer).unwrap();
            let args = [
                BifVal::from_raw_unchecked_call(BIF_RAW, buffer),
                BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(4096)),
            ];
            let tight = Arc::new(IsolateQuotaAccount::new(IsolateMemoryQuota {
                max_binary_bytes: 1024,
                max_total_bytes: 8192,
                ..IsolateMemoryQuota::default()
            }));
            let refused = with_isolate_quota(Some(&tight), || {
                impl_prim_buffer_copying_read_2(env, &args).into_result()
            });
            assert_eq!(refused.map(|_| ()), Err(BifErr::SystemLimit));
            assert_eq!(arc.queue().size(), 4096);

            assert!(
                impl_prim_buffer_copying_read_2(env, &args)
                    .into_result()
                    .is_ok()
            );
            assert_eq!(arc.queue().size(), 0);
        });
    }

    fn front(queue: &Queue, count: usize) -> Vec<u8> {
        let mut out = vec![0; count];
        queue.copy_front_into(&mut out);
        out
    }

    #[test]
    fn boot_image_keeps_queued_bytes_and_lock_state() {
        for locked in [false, true] {
            let buffer = PrimBuffer {
                queue: Mutex::new(Queue::default()),
                external_lock: AtomicBool::new(locked),
            };
            buffer.queue().write(iovec(&[b"ab", b"cd"]));
            let (image, captured_lock) = try_capture_prim_buffer(&buffer).expect("a prim_buffer");
            assert_eq!(image, b"abcd");
            assert_eq!(captured_lock, locked);
            let (restored, len, _) = rehydrate_prim_buffer(&image, captured_lock);
            let restored = restored
                .downcast_ref::<PrimBuffer>()
                .expect("a prim_buffer");
            assert_eq!(len, 4);
            assert_eq!(restored.external_lock.load(Ordering::Acquire), locked);
            assert_eq!(front(&restored.queue(), 4), b"abcd");
        }
        // Bytes spread over a flushed segment and the coalescing buffer keep their order, and
        // a trailing byte of the data is data, not the lock.
        let buffer = PrimBuffer {
            queue: Mutex::new(Queue::default()),
            external_lock: AtomicBool::new(false),
        };
        buffer.queue().write(iovec(&[&[7; 5000]]));
        buffer.queue().write(iovec(&[&[1]]));
        let (image, locked) = try_capture_prim_buffer(&buffer).expect("a prim_buffer");
        assert_eq!(
            (image.len(), image.last().copied(), locked),
            (5001, Some(1), false)
        );
        let (restored, len, _) = rehydrate_prim_buffer(&image, locked);
        let restored = restored.downcast_ref::<PrimBuffer>().unwrap();
        assert_eq!(len, 5001);
        assert!(!restored.external_lock.load(Ordering::Acquire));
        assert_eq!(front(&restored.queue(), 5001), image);
        let (empty, len, _) = rehydrate_prim_buffer(&[], false);
        let empty = empty.downcast_ref::<PrimBuffer>().unwrap();
        assert_eq!(len, 0);
        assert!(!empty.external_lock.load(Ordering::Acquire));
    }

    #[test]
    fn small_writes_preserve_byte_stream_order_and_size() {
        let mut queue = Queue::default();
        queue.write(iovec(&[&[1; 900]]));
        queue.write(iovec(&[&[2; 900]]));
        assert_eq!(queue.size(), 1800);
        queue.write(iovec(&[&[3; 900]]));
        assert_eq!(queue.size(), 2700);
        queue.flush_accumulator();
        assert_eq!(front(&queue, 3), [1, 1, 1]);
        assert_eq!(queue.find(2), Some(900));
        assert_eq!(queue.find(3), Some(1800));
        queue.dequeue(1800);
        assert_eq!(queue.size(), 900);
        assert_eq!(front(&queue, 3), [3, 3, 3]);
    }

    /// Bytes still in the coalescing accumulator are read, dropped and found where they are,
    /// after the segments and without flushing into a quota-charged backing.
    #[test]
    fn accumulator_bytes_are_read_dequeued_and_found_in_place() {
        let mut queue = Queue::default();
        queue.write(iovec(&[&[1; 3000]]));
        queue.write(iovec(&[&[2; 2000]])); // too big to coalesce: queued as a segment
        queue.write(iovec(&[b"xyz"]));
        assert_eq!((queue.queued, queue.accumulator.len()), (5000, 3));
        assert_eq!(&front(&queue, 5003)[4998..], [2, 2, b'x', b'y', b'z']);
        assert_eq!(queue.find(b'z'), Some(5002));
        assert_eq!(queue.find(2), Some(3000));
        assert_eq!(queue.find(9), None);

        queue.dequeue(5001);
        assert_eq!((queue.queued, queue.accumulator.len()), (0, 2));
        assert!(queue.segments.is_empty());
        assert_eq!(front(&queue, 2), b"yz");
        queue.dequeue(1);
        assert_eq!(queue.size(), 1);
    }

    #[test]
    fn large_writes_read_skip_and_find_across_segments() {
        let mut queue = Queue::default();
        queue.write(iovec(&[b"ab"]));
        queue.write(iovec(&[&[3; 2500], &[], &[4; 2500]]));
        assert_eq!(queue.size(), 5002);
        queue.flush_accumulator();
        assert_eq!(front(&queue, 4), [b'a', b'b', 3, 3]);
        assert_eq!(queue.find(4), Some(2502));
        queue.dequeue(2600);
        assert_eq!(queue.size(), 2402);
        assert_eq!(front(&queue, 3), [4, 4, 4]);
        assert_eq!(queue.find(4), Some(0));
        assert_eq!(queue.find(3), None);
    }
}
