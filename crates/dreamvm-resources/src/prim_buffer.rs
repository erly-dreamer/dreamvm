//! Canonical sans-I/O byte buffer shared by prim_buffer and raw file readers.
//!
//! Runtime providers retain this same resource; no second read cache exists.

use dreamvm_error::YieldingResumeFailure;
use dreamvm_term::{ErasedResource, ResourceRef};
use std::any::Any;
use std::collections::VecDeque;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard};

/// A growable byte buffer, stored as a `Repr::Resource` term.
///
/// The Mutex protects the byte queue across scheduler threads.
///
/// `external_lock` mirrors OTP's `buffer_data_t.external_lock` atomic:
/// an advisory mutex used by callers of `try_lock/1` and `unlock/1`,
/// separate from the Mutex guarding the buffer bytes. `false` = unlocked,
/// `true` = locked (OTP: `0` / `1`).
pub struct PrimBufferResource {
    pub selected: Mutex<SelectedBufferState>,
    /// Advisory lock mirroring OTP's `external_lock` atomic.
    /// `false` = unlocked, `true` = locked.
    pub external_lock: AtomicBool,
}

impl PrimBufferResource {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            selected: Mutex::new(SelectedBufferState::default()),
            external_lock: AtomicBool::new(false),
        })
    }

    /// Borrow the same bytes for a raw file operation.
    ///
    /// Reserves flattening storage and the next mutation generation before
    /// changing the queue. Failure preserves every byte and current cursor.
    ///
    /// # Errors
    /// Returns allocation or build refusal before withdrawing any segment.
    pub fn contiguous(&self) -> Result<PrimBufferContiguous<'_>, YieldingResumeFailure> {
        let mut state = self
            .selected
            .lock()
            .expect("prim_buffer bytes lock poisoned");
        let next_generation = state
            .generation
            .checked_add(1)
            .ok_or(YieldingResumeFailure::Build)?;
        if !state.queue.is_empty() {
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(state.len)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            for segment in &state.queue {
                bytes.extend_from_slice(&segment.backing[segment.offset..]);
            }
            bytes.extend_from_slice(&state.accumulator);
            state.queue.clear();
            state.accumulator = bytes;
        }
        Ok(PrimBufferContiguous {
            state,
            next_generation,
        })
    }

    /// Clear the canonical read cache without allocating or moving the file.
    ///
    /// # Errors
    /// Returns build refusal before mutation if its generation is exhausted.
    pub fn clear(&self) -> Result<(), YieldingResumeFailure> {
        let mut state = self
            .selected
            .lock()
            .expect("prim_buffer bytes lock poisoned");
        let generation = state
            .generation
            .checked_add(1)
            .ok_or(YieldingResumeFailure::Build)?;
        state.queue.clear();
        state.accumulator.clear();
        state.len = 0;
        state.generation = generation;
        Ok(())
    }

    pub fn into_resource_ref(self: Arc<Self>) -> ResourceRef {
        let erased: Arc<dyn ErasedResource> = self;
        ResourceRef::from_erased(erased, std::any::type_name::<PrimBufferResource>())
    }
}

pub struct SelectedBufferSegment {
    pub backing: Arc<[u8]>,
    pub offset: usize,
}

#[derive(Default)]
pub struct SelectedBufferState {
    pub queue: VecDeque<SelectedBufferSegment>,
    pub accumulator: Vec<u8>,
    pub len: usize,
    pub generation: u64,
}

pub struct PreparedBufferAppend {
    pub next_len: usize,
    pub next_generation: u64,
    pub flush_backing: Option<Arc<[u8]>>,
    pub direct: bool,
}

/// One experimental write chunk, frozen only when direct publication needs it.
/// A refused terminal keeps the same chunk and any already-frozen backing.
#[cfg(feature = "prim-buffer-owned-chunks")]
#[doc(hidden)]
pub enum OwnedBufferAppendChunk {
    Bytes(Vec<u8>),
    Shared(Arc<[u8]>),
}

#[cfg(feature = "prim-buffer-owned-chunks")]
impl OwnedBufferAppendChunk {
    fn bytes(&self) -> &[u8] {
        match self {
            Self::Bytes(bytes) => bytes,
            Self::Shared(bytes) => bytes,
        }
    }

    fn freeze(&mut self) {
        if let Self::Bytes(bytes) = self {
            *self = Self::Shared(Arc::from(std::mem::take(bytes)));
        }
    }
}

impl SelectedBufferState {
    pub fn prepare_flush(&mut self) -> Result<Option<Arc<[u8]>>, YieldingResumeFailure> {
        if self.accumulator.is_empty() {
            return Ok(None);
        }
        self.queue
            .try_reserve(1)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        Ok(Some(Arc::from(self.accumulator.as_slice())))
    }

    pub fn commit_flush(&mut self, backing: Option<Arc<[u8]>>) {
        if let Some(backing) = backing {
            self.queue
                .push_back(SelectedBufferSegment { backing, offset: 0 });
            self.accumulator.clear();
        }
    }

    pub fn segment(&self, index: usize) -> Option<&[u8]> {
        if let Some(segment) = self.queue.get(index) {
            Some(&segment.backing[segment.offset..])
        } else if index == self.queue.len() && !self.accumulator.is_empty() {
            Some(&self.accumulator)
        } else {
            None
        }
    }

    /// Called after terminal admission. It changes only offsets and queue
    /// nodes, so it cannot refuse a committed return.
    pub fn discard_prefix(&mut self, mut count: usize) {
        debug_assert!(count <= self.len);
        self.len -= count;
        while count != 0 {
            if let Some(front) = self.queue.front_mut() {
                let available = front.backing.len() - front.offset;
                if count < available {
                    front.offset += count;
                    break;
                }
                count -= available;
                self.queue.pop_front();
            } else {
                self.accumulator.drain(..count);
                break;
            }
        }
    }

    pub fn prepare_append(
        &mut self,
        chunk: &[Arc<[u8]>],
        chunk_len: usize,
    ) -> Result<Option<PreparedBufferAppend>, YieldingResumeFailure> {
        if chunk_len == 0 {
            return Ok(None);
        }
        let next_len = self
            .len
            .checked_add(chunk_len)
            .ok_or(YieldingResumeFailure::Build)?;
        let next_generation = self
            .generation
            .checked_add(1)
            .ok_or(YieldingResumeFailure::Build)?;
        let flush = self.accumulator.len() + chunk_len >= 2048;
        let direct = flush && chunk_len >= 1024;
        let queue_growth = usize::from(flush && !self.accumulator.is_empty())
            + if direct {
                chunk.iter().filter(|item| !item.is_empty()).count()
            } else {
                0
            };
        self.queue
            .try_reserve(queue_growth)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        // A flushing small write clears the accumulator before appending.
        // Its chunk is smaller than the old contents, so capacity already fits.
        if !flush {
            self.accumulator
                .try_reserve(chunk_len)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
        }
        let flush_backing = if flush { self.prepare_flush()? } else { None };
        Ok(Some(PreparedBufferAppend {
            next_len,
            next_generation,
            flush_backing,
            direct,
        }))
    }

    pub fn commit_append(&mut self, chunk: &[Arc<[u8]>], prepared: PreparedBufferAppend) {
        self.commit_flush(prepared.flush_backing);
        if prepared.direct {
            for item in chunk.iter().filter(|item| !item.is_empty()) {
                self.queue.push_back(SelectedBufferSegment {
                    backing: Arc::clone(item),
                    offset: 0,
                });
            }
        } else {
            for item in chunk {
                self.accumulator.extend_from_slice(item);
            }
        }
        self.len = prepared.next_len;
        self.generation = prepared.next_generation;
    }

    /// Admit the experimental owned producer's same append geometry.
    /// Freezing changes only unpublished chunk ownership and survives retry.
    #[cfg(feature = "prim-buffer-owned-chunks")]
    #[doc(hidden)]
    pub fn prepare_owned_append(
        &mut self,
        chunk: &mut [OwnedBufferAppendChunk],
        chunk_len: usize,
    ) -> Result<Option<PreparedBufferAppend>, YieldingResumeFailure> {
        if chunk_len == 0 {
            return Ok(None);
        }
        let next_len = self
            .len
            .checked_add(chunk_len)
            .ok_or(YieldingResumeFailure::Build)?;
        let next_generation = self
            .generation
            .checked_add(1)
            .ok_or(YieldingResumeFailure::Build)?;
        let flush = self.accumulator.len() + chunk_len >= 2048;
        let direct = flush && chunk_len >= 1024;
        let queue_growth = usize::from(flush && !self.accumulator.is_empty())
            + if direct {
                chunk.iter().filter(|item| !item.bytes().is_empty()).count()
            } else {
                0
            };
        self.queue
            .try_reserve(queue_growth)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        if !flush {
            self.accumulator
                .try_reserve(chunk_len)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
        }
        let flush_backing = if flush { self.prepare_flush()? } else { None };
        if direct {
            for item in chunk.iter_mut().filter(|item| !item.bytes().is_empty()) {
                item.freeze();
            }
        }
        Ok(Some(PreparedBufferAppend {
            next_len,
            next_generation,
            flush_backing,
            direct,
        }))
    }

    /// Publish after terminal admission using only preadmitted queue storage.
    #[cfg(feature = "prim-buffer-owned-chunks")]
    #[doc(hidden)]
    pub fn commit_owned_append(
        &mut self,
        chunk: &[OwnedBufferAppendChunk],
        prepared: PreparedBufferAppend,
    ) {
        self.commit_flush(prepared.flush_backing);
        if prepared.direct {
            for item in chunk.iter().filter(|item| !item.bytes().is_empty()) {
                let OwnedBufferAppendChunk::Shared(backing) = item else {
                    unreachable!("direct append preparation freezes every nonempty chunk");
                };
                self.queue.push_back(SelectedBufferSegment {
                    backing: Arc::clone(backing),
                    offset: 0,
                });
            }
        } else {
            for item in chunk {
                self.accumulator.extend_from_slice(item.bytes());
            }
        }
        self.len = prepared.next_len;
        self.generation = prepared.next_generation;
    }
}

impl ErasedResource for PrimBufferResource {
    fn is_closed(&self) -> bool {
        // Buffers hold no scarce resource to track; they are alive until GC.
        false
    }

    fn force_close(&self) {
        // No-op: plain memory, GC reclaims it.
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// File-operation borrow of the canonical buffer's contiguous bytes.
/// It cannot escape the resource borrow or replace its resource identity.
pub struct PrimBufferContiguous<'a> {
    state: MutexGuard<'a, SelectedBufferState>,
    next_generation: u64,
}

impl Deref for PrimBufferContiguous<'_> {
    type Target = Vec<u8>;
    fn deref(&self) -> &Self::Target {
        &self.state.accumulator
    }
}

impl DerefMut for PrimBufferContiguous<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.state.accumulator
    }
}

impl Drop for PrimBufferContiguous<'_> {
    fn drop(&mut self) {
        self.state.len = self.state.accumulator.len();
        self.state.generation = self.next_generation;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_flush_reuses_accumulator_capacity_and_preserves_bytes() {
        let mut state = SelectedBufferState::default();
        for byte in [1, 2] {
            let chunk: Arc<[u8]> = vec![byte; 700].into();
            let prepared = state
                .prepare_append(&[Arc::clone(&chunk)], 700)
                .unwrap()
                .unwrap();
            state.commit_append(&[chunk], prepared);
        }
        let capacity = state.accumulator.capacity();
        let chunk: Arc<[u8]> = vec![3; 700].into();
        let prepared = state
            .prepare_append(&[Arc::clone(&chunk)], 700)
            .unwrap()
            .unwrap();
        assert!(!prepared.direct);
        assert_eq!(state.accumulator.len(), 1400);
        assert!(state.queue.is_empty());
        assert_eq!(state.len, 1400);
        assert_eq!(state.accumulator.capacity(), capacity);
        state.commit_append(&[chunk], prepared);
        assert_eq!(state.accumulator.capacity(), capacity);
        assert_eq!(state.len, 2100);
        assert_eq!(state.generation, 3);
        let bytes: Vec<_> = (0..=state.queue.len())
            .flat_map(|index| state.segment(index).unwrap().iter().copied())
            .collect();
        assert_eq!(bytes, [vec![1; 700], vec![2; 700], vec![3; 700]].concat());
    }
}
