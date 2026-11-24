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
use dreamvm_core_bif::{BifErr, BifRet, BifVal};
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

    fn dequeue(&mut self, mut count: usize) {
        self.queued -= count;
        while let Some(front) = self.segments.front_mut() {
            let len = front.window.len();
            if count < len {
                front.window.start += count;
                return;
            }
            count -= len;
            self.segments.pop_front();
        }
    }

    fn copy_front(&self, count: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(count);
        for segment in &self.segments {
            let take = (count - out.len()).min(segment.window.len());
            out.extend_from_slice(&segment.bytes()[..take]);
            if out.len() == count {
                break;
            }
        }
        out
    }

    fn find(&self, needle: u8) -> Option<usize> {
        let mut offset = 0;
        for segment in &self.segments {
            if let Some(index) = segment.bytes().iter().position(|&b| b == needle) {
                return Some(offset + index);
            }
            offset += segment.window.len();
        }
        None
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

pub(crate) fn try_capture_prim_buffer(any: &(dyn core::any::Any + Send + Sync)) -> Option<Vec<u8>> {
    let pb = any.downcast_ref::<PrimBuffer>()?;
    let q = pb.queue();
    let mut out = Vec::with_capacity(q.size());
    for seg in &q.segments {
        out.extend_from_slice(seg.bytes());
    }
    out.extend_from_slice(&q.accumulator);
    Some(out)
}

pub(crate) fn rehydrate_prim_buffer(
    bytes: &[u8],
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
            external_lock: AtomicBool::new(false),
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
    match with_queue(env, args.first().map(|v| v.raw()), |queue| queue.size()) {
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
    let head = with_queue(env, args.first().map(|v| v.raw()), |queue| {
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
    let Some(count) = byte_count(env, args.get(1).map(|v| v.raw())) else {
        return BifRet::err(BifErr::BadArg);
    };
    let read = with_queue(env, args.first().map(|v| v.raw()), |queue| {
        queue.flush_accumulator();
        (count <= queue.queued).then(|| {
            let bytes = queue.copy_front(count);
            queue.dequeue(count);
            bytes
        })
    });
    match read {
        Some(Some(bytes)) => env.ret_bytes(&bytes),
        _ => BifRet::err(BifErr::BadArg),
    }
}

pub(crate) fn impl_prim_buffer_write_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let (Some(buffer), Some(list)) = (args.first().map(|v| v.raw()), args.get(1).map(|v| v.raw()))
    else {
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
    let Some(count) = byte_count(env, args.get(1).map(|v| v.raw())) else {
        return BifRet::err(BifErr::BadArg);
    };
    let skipped = with_queue(env, args.first().map(|v| v.raw()), |queue| {
        queue.flush_accumulator();
        let fits = count <= queue.queued;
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
        .and_then(|t| env.as_i64(t.raw()))
        .and_then(|v| i32::try_from(v).ok())
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let found = with_queue(env, args.first().map(|v| v.raw()), |queue| {
        queue.flush_accumulator();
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
        .and_then(|t| env.get_resource_arc::<PrimBuffer>(t.raw()))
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
        .and_then(|t| env.get_resource_arc::<PrimBuffer>(t.raw()))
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
            RawWord::atom(env.atoms.intern("lock_order_violation")),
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

    #[test]
    fn small_writes_preserve_byte_stream_order_and_size() {
        let mut queue = Queue::default();
        queue.write(iovec(&[&[1; 900]]));
        queue.write(iovec(&[&[2; 900]]));
        assert_eq!(queue.size(), 1800);
        queue.write(iovec(&[&[3; 900]]));
        assert_eq!(queue.size(), 2700);
        queue.flush_accumulator();
        assert_eq!(queue.copy_front(3), [1, 1, 1]);
        assert_eq!(queue.find(2), Some(900));
        assert_eq!(queue.find(3), Some(1800));
        queue.dequeue(1800);
        assert_eq!(queue.size(), 900);
        assert_eq!(queue.copy_front(3), [3, 3, 3]);
    }

    #[test]
    fn large_writes_read_skip_and_find_across_segments() {
        let mut queue = Queue::default();
        queue.write(iovec(&[b"ab"]));
        queue.write(iovec(&[&[3; 2500], &[], &[4; 2500]]));
        assert_eq!(queue.size(), 5002);
        queue.flush_accumulator();
        assert_eq!(queue.copy_front(4), [b'a', b'b', 3, 3]);
        assert_eq!(queue.find(4), Some(2502));
        queue.dequeue(2600);
        assert_eq!(queue.size(), 2402);
        assert_eq!(queue.copy_front(3), [4, 4, 4]);
        assert_eq!(queue.find(4), Some(0));
        assert_eq!(queue.find(3), None);
    }
}
