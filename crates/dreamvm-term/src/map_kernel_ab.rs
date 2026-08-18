//! Default-off `instructions:u` A/B harness for the large-map storage kernel.
//!
//! ADR 0051 requires a bounded tournament with a named unresolved decision
//! before a production authority switches. The decision here is whether the
//! in-tree [`crate::otp_hamt`] kernel can carry production large-map storage
//! in place of `imbl::HashMap`. The harness runs one workload per
//! (backend, operation, size) so an external `perf stat -e instructions:u`
//! can attribute the whole process to exactly one cell.
//!
//! This module has no runtime consumer and is deleted once the decision is
//! recorded.

use crate::term::Term;
use crate::term_hamt::TermHamt;

/// Which storage kernel the workload exercises.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// The previous `imbl::HashMap` storage.
    Imbl,
    /// The in-tree `otp_hamt` kernel behind its `Term` adapter.
    OtpHamt,
}

/// Which map operation the workload exercises.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    /// Build a fresh map of `size` integer keys.
    Insert,
    /// Look up every present key, then every absent key.
    Get,
    /// Overwrite every existing key once.
    Update,
    /// Walk every pair once.
    Iterate,
    /// Remove every key one at a time.
    Remove,
}

fn keys(size: usize) -> Vec<Term> {
    (0..size)
        .map(|index| Term::int(i64::try_from(index).expect("bench index fits i64")))
        .collect()
}

fn absent_keys(size: usize) -> Vec<Term> {
    (0..size)
        .map(|index| Term::int(i64::try_from(index + size).expect("bench index fits i64")))
        .collect()
}

fn build_imbl(keys: &[Term]) -> imbl::HashMap<Term, Term> {
    let mut map = imbl::HashMap::new();
    for key in keys {
        map.insert(key.clone(), key.clone());
    }
    map
}

fn build_otp(keys: &[Term]) -> TermHamt {
    let mut map = TermHamt::new();
    for key in keys {
        map.insert(key.clone(), key.clone());
    }
    map
}

/// Run `rounds` iterations of one (backend, operation, size) cell.
///
/// Returns an accumulator so the optimiser cannot drop the work.
#[must_use]
pub fn run(backend: Backend, operation: Operation, size: usize, rounds: usize) -> u64 {
    let keys = keys(size);
    let absent = absent_keys(size);
    let mut sink = 0_u64;

    match backend {
        Backend::Imbl => {
            let base = build_imbl(&keys);
            for _ in 0..rounds {
                match operation {
                    Operation::Insert => sink = sink.wrapping_add(build_imbl(&keys).len() as u64),
                    Operation::Get => {
                        for key in &keys {
                            sink = sink.wrapping_add(u64::from(base.get(key).is_some()));
                        }
                        for key in &absent {
                            sink = sink.wrapping_add(u64::from(base.get(key).is_some()));
                        }
                    }
                    Operation::Update => {
                        let mut map = base.clone();
                        for key in &keys {
                            map.insert(key.clone(), key.clone());
                        }
                        sink = sink.wrapping_add(map.len() as u64);
                    }
                    Operation::Iterate => {
                        for (key, _) in &base {
                            sink = sink.wrapping_add(u64::from(key.is_integer()));
                        }
                    }
                    Operation::Remove => {
                        let mut map = base.clone();
                        for key in &keys {
                            sink = sink.wrapping_add(u64::from(map.remove(key).is_some()));
                        }
                    }
                }
            }
        }
        Backend::OtpHamt => {
            let base = build_otp(&keys);
            for _ in 0..rounds {
                match operation {
                    Operation::Insert => sink = sink.wrapping_add(build_otp(&keys).len() as u64),
                    Operation::Get => {
                        for key in &keys {
                            sink = sink.wrapping_add(u64::from(base.get(key).is_some()));
                        }
                        for key in &absent {
                            sink = sink.wrapping_add(u64::from(base.get(key).is_some()));
                        }
                    }
                    Operation::Update => {
                        let mut map = base.clone();
                        for key in &keys {
                            map.insert(key.clone(), key.clone());
                        }
                        sink = sink.wrapping_add(map.len() as u64);
                    }
                    Operation::Iterate => {
                        for (key, _) in &base {
                            sink = sink.wrapping_add(u64::from(key.is_integer()));
                        }
                    }
                    Operation::Remove => {
                        let mut map = base.clone();
                        for key in &keys {
                            sink = sink.wrapping_add(u64::from(map.remove(key).is_some()));
                        }
                    }
                }
            }
        }
    }

    sink
}
