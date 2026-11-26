//! The identity of each module generation's funs, for term order.
//!
//! ERTS orders two local funs by their fun entries: module name, then index,
//! then `old_uniq`, before their free variables (`erts/emulator/beam/utils.c`).
//! A DREAM local fun names its generation by `mod_id` rather than carrying
//! those fields, so this table records them once per generation, when the code
//! server publishes it. Entries are never removed: a fun of a purged generation
//! still orders by the same identity. Reads are lock-free, so any comparison
//! that has the VM's [`crate::AtomTable`] can resolve a fun from any thread.

use std::sync::OnceLock;

/// What term order reads for the funs of one module generation.
#[derive(Clone, Debug)]
pub struct FunIdentity {
    /// The module's name.
    pub module_atom: u32,
    /// `(index, old_uniq)` of each lambda, by its position in the generation's
    /// lambda table. ERTS keeps both as C `int`, and orders them as signed.
    pub lambdas: Box<[(i32, i32)]>,
}

const FIRST_SEGMENT: usize = 64;
const SEGMENTS: usize = 26;

/// Append-only `mod_id` → [`FunIdentity`] map with lock-free reads.
pub struct FunIdentityTable {
    /// Segment `k` holds `FIRST_SEGMENT << k` ids, allocated on first use.
    segments: [OnceLock<Box<[OnceLock<FunIdentity>]>>; SEGMENTS],
}

impl Default for FunIdentityTable {
    fn default() -> Self {
        Self {
            segments: std::array::from_fn(|_| OnceLock::new()),
        }
    }
}

impl std::fmt::Debug for FunIdentityTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FunIdentityTable").finish_non_exhaustive()
    }
}

/// The segment and offset of `mod_id`.
fn locate(mod_id: u32) -> Option<(usize, usize)> {
    let n = mod_id as usize / FIRST_SEGMENT + 1;
    let segment = (usize::BITS - 1 - n.leading_zeros()) as usize;
    let start = FIRST_SEGMENT * ((1 << segment) - 1);
    (segment < SEGMENTS).then_some((segment, mod_id as usize - start))
}

impl FunIdentityTable {
    /// Records `mod_id`'s identity; a generation is recorded once, and a repeat
    /// keeps the first record.
    pub fn record(&self, mod_id: u32, identity: FunIdentity) {
        let Some((segment, offset)) = locate(mod_id) else {
            return;
        };
        let slots = self.segments[segment].get_or_init(|| {
            (0..FIRST_SEGMENT << segment)
                .map(|_| OnceLock::new())
                .collect()
        });
        let _ = slots[offset].set(identity);
    }

    /// `mod_id`'s identity, when its generation was recorded.
    #[must_use]
    pub fn get(&self, mod_id: u32) -> Option<&FunIdentity> {
        let (segment, offset) = locate(mod_id)?;
        self.segments[segment].get()?.get(offset)?.get()
    }

    /// `(module_atom, index, old_uniq)` of lambda `lambda` of generation `mod_id`.
    #[must_use]
    pub fn lambda(&self, mod_id: u32, lambda: u32) -> Option<(u32, i32, i32)> {
        let identity = self.get(mod_id)?;
        let &(index, old_uniq) = identity.lambdas.get(lambda as usize)?;
        Some((identity.module_atom, index, old_uniq))
    }
}

/// A local fun's entry, as term order and the hashes read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalFunEntry {
    /// The module's name.
    pub module_atom: u32,
    /// ERTS's `int` fields, compared as signed.
    pub index: i32,
    /// `None` for a fun with no recorded generation (a VM without a code server),
    /// which orders by its module and lambda alone.
    pub old_uniq: Option<i32>,
    /// The free variables' offset in the fun's words, counted from its header.
    pub env_start: usize,
    pub env_len: usize,
}

/// The entry of the local fun whose boxed closure words, from its `HDR_CLOSURE` header,
/// are `words`: a decoded fun carries its entry, a generation's fun reads it from `funs`,
/// and an atom-keyed one names its module directly. Callers provide a validated closure
/// object; returns `None` for an external fun, a missing `FunIdentityTable` generation
/// entry, a non-small wire `old_uniq`, or a slice shorter than the declared environment.
#[must_use]
pub fn local_fun_entry(
    words: &[crate::RawWord],
    funs: Option<&FunIdentityTable>,
) -> Option<LocalFunEntry> {
    let header = words.first()?.0;
    let flags = (header >> 7) as u8;
    if flags & crate::CLOSURE_FLAG_EXT_FUN != 0 {
        return None;
    }
    let len = crate::RawWord::header_payload(header);
    let packed = words.get(1)?.0;
    let lambda = (packed >> 32) as u32;
    let entry = if flags & crate::CLOSURE_FLAG_WIRE_FUN != 0 {
        // `[(arity << 32) | old_index, old_uniq, uniq, creator | free variables]`.
        let old_uniq = words.get(3)?.as_small()? as i32;
        LocalFunEntry {
            module_atom: packed as u32,
            index: lambda as i32,
            old_uniq: Some(old_uniq),
            env_start: 6,
            env_len: len.checked_sub(4)?,
        }
    } else if flags & crate::CLOSURE_FLAG_NATIVE_FUN != 0 {
        LocalFunEntry {
            module_atom: (packed >> 32) as u32,
            index: (packed & 0xFF) as i32,
            old_uniq: None,
            env_start: 2,
            env_len: len,
        }
    } else if flags & crate::CLOSURE_FLAG_HAS_MOD_ID != 0 {
        let (module_atom, index, old_uniq) = funs?.lambda(packed as u32, lambda)?;
        LocalFunEntry {
            module_atom,
            index,
            old_uniq: Some(old_uniq),
            env_start: 2,
            env_len: len,
        }
    } else {
        LocalFunEntry {
            module_atom: packed as u32,
            index: lambda as i32,
            old_uniq: None,
            env_start: 2,
            env_len: len,
        }
    };
    (words.len() >= entry.env_start + entry.env_len).then_some(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_cover_ids_without_overlap() {
        let mut seen = std::collections::HashSet::new();
        for id in 0..10_000u32 {
            let (segment, offset) = locate(id).unwrap();
            assert!(offset < FIRST_SEGMENT << segment, "id {id}");
            assert!(seen.insert((segment, offset)), "id {id} reuses a slot");
        }
    }

    #[test]
    fn records_are_read_back_and_first_wins() {
        let table = FunIdentityTable::default();
        assert!(table.get(70).is_none());
        table.record(
            70,
            FunIdentity {
                module_atom: 5,
                lambdas: vec![(0, -11), (1, -11)].into(),
            },
        );
        table.record(
            70,
            FunIdentity {
                module_atom: 6,
                lambdas: vec![].into(),
            },
        );
        assert_eq!(table.lambda(70, 1), Some((5, 1, -11)));
        assert_eq!(table.lambda(70, 2), None);
        assert_eq!(table.lambda(71, 0), None);
    }
}
