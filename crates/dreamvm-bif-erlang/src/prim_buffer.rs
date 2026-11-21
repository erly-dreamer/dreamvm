//! `prim_buffer`, the byte queue `file` and `prim_file` buffer reads through.
//!
//! The NIFs follow `erts/emulator/nifs/common/prim_buffer_nif.c`. Small writes
//! collect in an accumulator that becomes one queued binary of exactly its
//! length before any read, skip or search. Larger writes queue each written
//! binary as its own segment, sharing the caller's bytes. `prim_buffer.erl`
//! builds `read/2` and `read_iovec/2` from `peek_head/1`, `skip/2` and
//! `copying_read/2`, so the segment boundaries and backings are observable
//! through `binary:referenced_byte_size/1`.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use dreamvm_core_bif::compat_v1_shim::{
    CompatBifArgs, CompatExceptionSpec, CompatNativeCall, CompatOutcome, CompatTermRef,
};
use dreamvm_core_heap::region::{TrackedBinBox, alloc_tracked_bin_box};

/// `ACCUMULATOR_SIZE`: writes combine until the accumulator would reach it.
const ACCUMULATOR_SIZE: usize = 2048;

/// The `max_elements` that `write_nif` passes `enif_inspect_iovec`; the rest of
/// the list is written by a rescheduled call.
const WRITE_CHUNK_ELEMENTS: usize = 64;

/// `ERL_ONHEAP_BINARY_LIMIT`: a head no longer than this is returned as a copy.
const ON_HEAP_BINARY_LIMIT: usize = 64;

/// Queued bytes `backing[window]`, one `ErlNifIOQueue` entry.
struct Segment {
    backing: Arc<TrackedBinBox>,
    window: Range<usize>,
}

impl Segment {
    fn bytes(&self) -> &[u8] {
        &self.backing[self.window.clone()]
    }
}

/// One `ErlNifIOVec`: the binaries of up to [`WRITE_CHUNK_ELEMENTS`] list
/// elements and their total size.
struct IoVec {
    segments: Vec<Segment>,
    size: usize,
}

#[derive(Default)]
struct Queue {
    segments: VecDeque<Segment>,
    /// `enif_ioq_size`: the bytes in `segments`.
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

    /// `enqueue_write_accumulator`: queue the accumulated bytes as one binary of
    /// exactly their length.
    fn flush_accumulator(&mut self) {
        if !self.accumulator.is_empty() {
            let backing = Arc::new(alloc_tracked_bin_box(&self.accumulator));
            let window = 0..self.accumulator.len();
            self.accumulator.clear();
            self.push(Segment { backing, window });
        }
    }

    /// `combine_small_writes`, else the accumulator and then every binary of
    /// `iovec` queued in order.
    fn write(&mut self, iovec: IoVec) {
        if self.accumulator.len() + iovec.size >= ACCUMULATOR_SIZE {
            self.flush_accumulator();
            if iovec.size >= ACCUMULATOR_SIZE / 2 {
                for segment in iovec.segments {
                    self.push(segment);
                }
                return;
            }
        }
        for segment in &iovec.segments {
            self.accumulator.extend_from_slice(segment.bytes());
        }
    }

    /// `enif_ioq_deq`; the caller has checked `count <= self.queued`.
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

    /// A copy of the first `count` queued bytes; `count <= self.queued`.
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

/// `buffer_data_t`: the queue and the advisory `try_lock/1` lock, which guards
/// nothing in the NIF itself.
struct PrimBuffer {
    queue: Mutex<Queue>,
    external_lock: AtomicBool,
}

impl PrimBuffer {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn with_queue<R>(buffer: Option<CompatTermRef<'_>>, f: impl FnOnce(&mut Queue) -> R) -> Option<R> {
    buffer?.with_resource::<PrimBuffer, _>(|buffer| f(&mut buffer.queue()))
}

/// `enif_get_uint64`.
fn byte_count(term: Option<CompatTermRef<'_>>) -> Option<usize> {
    term?.as_u64().and_then(|v| usize::try_from(v).ok())
}

/// `enif_inspect_iovec(env, 64, List, &Tail, &IoVec)`: up to 64 elements, each
/// a binary, of a list whose remainder is a list. Aligned off-heap binaries are
/// shared; heap and bit-offset binaries are copied into one common backing.
fn inspect_iovec<'call>(list: CompatTermRef<'call>) -> Option<(IoVec, CompatTermRef<'call>)> {
    enum Pending {
        Shared(Arc<TrackedBinBox>, Range<usize>),
        Copied(Range<usize>),
    }
    let mut pending = Vec::new();
    let mut copied = Vec::new();
    let mut size = 0;
    let mut elements = 0;
    let mut rest = list;
    while let Some((head, tail)) = rest.list_head_tail() {
        let bits = head.bit_size()?;
        if bits % 8 != 0 {
            return None;
        }
        if bits != 0 {
            if let Some((backing, window)) = head.shared_refc_window() {
                size += window.len();
                pending.push(Pending::Shared(backing, window));
            } else {
                let bytes = head.copy_aligned_bitstring_bytes()?;
                size += bytes.len();
                pending.push(Pending::Copied(copied.len()..copied.len() + bytes.len()));
                copied.extend_from_slice(&bytes);
            }
        }
        rest = tail;
        elements += 1;
        if elements >= WRITE_CHUNK_ELEMENTS {
            break;
        }
    }
    if !rest.is_nil() && rest.list_head_tail().is_none() {
        return None;
    }
    let copied = Arc::new(alloc_tracked_bin_box(&copied));
    let segments = pending
        .into_iter()
        .map(|item| match item {
            Pending::Shared(backing, window) => Segment { backing, window },
            Pending::Copied(window) => Segment {
                backing: Arc::clone(&copied),
                window,
            },
        })
        .collect();
    Some((IoVec { segments, size }, rest))
}

pub(crate) fn impl_prim_buffer_new_0<'call>(
    call: &mut CompatNativeCall<'call>,
    _args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    call.return_built(|b| {
        b.resource(PrimBuffer {
            queue: Mutex::new(Queue::default()),
            external_lock: AtomicBool::new(false),
        })
    })
}

pub(crate) fn impl_prim_buffer_size_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    match with_queue(args.get(0), |queue| queue.size()) {
        Some(size) => call.return_u64(size as u64),
        None => call.raise(CompatExceptionSpec::Badarg),
    }
}

pub(crate) fn impl_prim_buffer_peek_head_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let head = with_queue(args.get(0), |queue| {
        queue.flush_accumulator();
        queue
            .segments
            .front()
            .map(|head| (Arc::clone(&head.backing), head.window.clone()))
    });
    let Some(Some((backing, window))) = head else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    if window.len() > ON_HEAP_BINARY_LIMIT {
        call.return_built(|b| b.shared_binary_window(backing, window))
    } else {
        call.return_bytes(&backing[window])
    }
}

pub(crate) fn impl_prim_buffer_copying_read_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(count) = byte_count(args.get(1)) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let read = with_queue(args.get(0), |queue| {
        queue.flush_accumulator();
        (count <= queue.queued).then(|| {
            let bytes = queue.copy_front(count);
            queue.dequeue(count);
            bytes
        })
    });
    match read {
        Some(Some(bytes)) => call.return_bytes(&bytes),
        _ => call.raise(CompatExceptionSpec::Badarg),
    }
}

/// Writes the list 64 elements at a time, as the rescheduled `write_nif` does:
/// a bad element fails the call after every earlier chunk is queued.
pub(crate) fn impl_prim_buffer_write_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let (Some(buffer), Some(mut rest)) = (args.get(0), args.get(1)) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    loop {
        let Some((iovec, tail)) = inspect_iovec(rest) else {
            return call.raise(CompatExceptionSpec::Badarg);
        };
        if with_queue(Some(buffer), |queue| queue.write(iovec)).is_none() {
            return call.raise(CompatExceptionSpec::Badarg);
        }
        if tail.is_nil() {
            return call.return_atom_str("ok");
        }
        rest = tail;
    }
}

pub(crate) fn impl_prim_buffer_skip_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let Some(count) = byte_count(args.get(1)) else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let skipped = with_queue(args.get(0), |queue| {
        queue.flush_accumulator();
        let fits = count <= queue.queued;
        if fits {
            queue.dequeue(count);
        }
        fits
    });
    if skipped == Some(true) {
        call.return_atom_str("ok")
    } else {
        call.raise(CompatExceptionSpec::Badarg)
    }
}

pub(crate) fn impl_prim_buffer_find_byte_index_2<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    // `enif_get_int`, then the byte range only after the accumulator is queued.
    let Some(needle) = args
        .get(1)
        .and_then(|t| t.as_i64())
        .and_then(|v| i32::try_from(v).ok())
    else {
        return call.raise(CompatExceptionSpec::Badarg);
    };
    let found = with_queue(args.get(0), |queue| {
        queue.flush_accumulator();
        u8::try_from(needle).ok().map(|needle| queue.find(needle))
    });
    match found {
        Some(Some(Some(index))) => call.return_built(|b| {
            let ok = b.atom_str("ok")?;
            let index = b.u64(index as u64)?;
            b.tuple(&[ok, index])
        }),
        Some(Some(None)) => call.return_atom_str("not_found"),
        _ => call.raise(CompatExceptionSpec::Badarg),
    }
}

pub(crate) fn impl_prim_buffer_try_lock_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let acquired = args.get(0).and_then(|t| {
        t.with_resource::<PrimBuffer, _>(|buffer| {
            buffer
                .external_lock
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
        })
    });
    match acquired {
        Some(true) => call.return_atom_str("acquired"),
        Some(false) => call.return_atom_str("busy"),
        None => call.raise(CompatExceptionSpec::Badarg),
    }
}

pub(crate) fn impl_prim_buffer_unlock_1<'call>(
    call: &mut CompatNativeCall<'call>,
    args: CompatBifArgs<'call>,
) -> CompatOutcome<'call> {
    let released = args.get(0).and_then(|t| {
        t.with_resource::<PrimBuffer, _>(|buffer| {
            buffer
                .external_lock
                .compare_exchange(true, false, Ordering::Release, Ordering::Relaxed)
                .is_ok()
        })
    });
    match released {
        Some(true) => call.return_atom_str("ok"),
        Some(false) => call.raise(CompatExceptionSpec::ErrorName("lock_order_violation")),
        None => call.raise(CompatExceptionSpec::Badarg),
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

    fn windows(queue: &Queue) -> Vec<(usize, usize)> {
        queue
            .segments
            .iter()
            .map(|s| (s.window.len(), s.backing.len()))
            .collect()
    }

    #[test]
    fn small_writes_combine_until_the_accumulator_would_fill() {
        let mut queue = Queue::default();
        queue.write(iovec(&[&[1; 900]]));
        queue.write(iovec(&[&[2; 900]]));
        assert_eq!((queue.size(), queue.accumulator.len()), (1800, 1800));
        // 1800 + 900 reaches the accumulator size and 900 is a small write.
        queue.write(iovec(&[&[3; 900]]));
        assert_eq!(windows(&queue), [(1800, 1800)]);
        assert_eq!(queue.accumulator, vec![3; 900]);
    }

    #[test]
    fn large_writes_queue_each_binary_after_the_accumulator() {
        let mut queue = Queue::default();
        queue.write(iovec(&[b"ab"]));
        queue.write(iovec(&[&[3; 1100], &[], &[4; 1100]]));
        assert_eq!(windows(&queue), [(2, 2), (1100, 1100), (1100, 1100)]);
        queue.dequeue(1500);
        assert_eq!(windows(&queue), [(702, 1100)]);
        assert_eq!(queue.copy_front(3), [4, 4, 4]);
        assert_eq!(queue.find(4), Some(0));
        assert_eq!(queue.find(3), None);
    }
}
