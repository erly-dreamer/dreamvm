//! Pinned OTP `utils.c` qsort for unique exact map keys.
//!
//! YCF charges one unit before each partition-loop body. The synchronous
//! small selection sort charges `n * fit_in_bits(n) * 2` afterward, including
//! empty and singleton recursive partitions. A paid yield resumes after that
//! debit rather than repeating the comparison, sort, or seed selection.

use super::*;

type Pair = (Value, Value);

enum Work {
    Sort {
        start: usize,
        len: usize,
        seed: u32,
    },
    Partition {
        start: usize,
        end: usize,
        current: usize,
        original_end: usize,
        seed: u32,
        paid: bool,
    },
    Return,
}

pub(in crate::term_to_binary) struct MapSort {
    pairs: Vec<Pair>,
    work: Vec<Work>,
    comparator_address: u64,
}

fn hash(mut key: u64) -> u32 {
    // OTP 29.0.5 erl_process.h::erts_sched_local_random_hash_64_to_32_shift.
    key = (!key).wrapping_add(key << 18);
    key ^= key >> 31;
    key = key.wrapping_add(key << 2).wrapping_add(key << 4);
    key ^= key >> 11;
    key = key.wrapping_add(key << 6);
    key ^= key >> 22;
    key as u32
}

fn compare(
    reader: &Reader<'_>,
    left: &Pair,
    right: &Pair,
) -> Result<core::cmp::Ordering, YieldingResumeFailure> {
    project(reader.etf_encode_compare(&left.0, &right.0))
}

impl MapSort {
    pub(super) fn new(pairs: Vec<Pair>) -> Result<Self, YieldingResumeFailure> {
        let comparator_address = compare as *const () as usize as u64;
        let allocation_address = pairs.as_ptr() as usize as u64;
        let seed = if pairs.len() <= 128 {
            1
        } else {
            hash(allocation_address ^ comparator_address)
        };
        Self::with_seed(pairs, comparator_address, seed)
    }

    fn with_seed(
        pairs: Vec<Pair>,
        comparator_address: u64,
        seed: u32,
    ) -> Result<Self, YieldingResumeFailure> {
        let mut work = Vec::new();
        work.try_reserve(1)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        work.push(Work::Sort {
            start: 0,
            len: pairs.len(),
            seed,
        });
        Ok(Self {
            pairs,
            work,
            comparator_address,
        })
    }

    /// `false` is an actual paid work trap with the exact partial order kept.
    pub(super) fn advance(
        &mut self,
        reader: &Reader<'_>,
        units: &mut i64,
    ) -> Result<bool, YieldingResumeFailure> {
        while !self.work.is_empty() {
            self.work
                .try_reserve(2)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            match self.work.pop().expect("nonempty sort work") {
                Work::Return => {}
                Work::Sort { start, len, seed } if len <= 16 => {
                    // The pinned helper calls a non-yielding selection sort.
                    for current in start..start + len.saturating_sub(1) {
                        let mut smallest = current;
                        for candidate in current + 1..start + len {
                            if compare(reader, &self.pairs[candidate], &self.pairs[smallest])?
                                .is_lt()
                            {
                                smallest = candidate;
                            }
                        }
                        self.pairs.swap(current, smallest);
                    }
                    let bits = (usize::BITS - len.leading_zeros()).max(1) as usize;
                    *units -= (len * bits * 2) as i64;
                    if *units <= 0 {
                        self.work.push(Work::Return);
                        return Ok(false);
                    }
                    let _ = seed;
                }
                Work::Sort { start, len, seed } => {
                    // Addresses are entropy only. They are never converted
                    // back to pointers or used as owner or source identities.
                    let base = (self.pairs.as_ptr() as usize)
                        .wrapping_add(start.wrapping_mul(core::mem::size_of::<Pair>()))
                        as u64;
                    let material = u64::from(seed)
                        .wrapping_add(self.comparator_address)
                        .wrapping_add(base)
                        .wrapping_sub(len as u64);
                    let pivot = start + hash(material) as usize % len;
                    self.pairs.swap(start, pivot);
                    self.work.push(Work::Partition {
                        start,
                        current: start + 1,
                        end: start + len,
                        original_end: start + len,
                        seed,
                        paid: false,
                    });
                }
                Work::Partition {
                    start,
                    mut end,
                    mut current,
                    original_end,
                    seed,
                    paid,
                } => {
                    if current == end {
                        let pivot = end - 1;
                        self.pairs.swap(start, pivot);
                        let child_seed = seed.wrapping_add(1);
                        self.work.push(Work::Sort {
                            start: end,
                            len: original_end - end,
                            seed: child_seed,
                        });
                        self.work.push(Work::Sort {
                            start,
                            len: pivot - start,
                            seed: child_seed,
                        });
                        continue;
                    }
                    if !paid {
                        *units -= 1;
                        if *units <= 0 {
                            self.work.push(Work::Partition {
                                start,
                                end,
                                current,
                                original_end,
                                seed,
                                paid: true,
                            });
                            return Ok(false);
                        }
                    }
                    match compare(reader, &self.pairs[current], &self.pairs[start])? {
                        core::cmp::Ordering::Less => current += 1,
                        core::cmp::Ordering::Greater => {
                            end -= 1;
                            self.pairs.swap(current, end);
                        }
                        // A canonical map cannot contain equal exact keys.
                        // OTP's general-purpose duplicate slow path is not an
                        // admissible encode input and needs no retained state.
                        core::cmp::Ordering::Equal => {
                            return Err(YieldingResumeFailure::Projection);
                        }
                    }
                    self.work.push(Work::Partition {
                        start,
                        end,
                        current,
                        original_end,
                        seed,
                        paid: false,
                    });
                }
            }
        }
        Ok(true)
    }

    pub(super) fn into_pairs(self) -> Vec<Pair> {
        self.pairs
    }
}
