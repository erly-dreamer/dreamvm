//! The identity of each module generation's funs, for term order, `=:=` and
//! the map hash.
//!
//! ERTS names a local fun by its fun entry, keyed by module, index, arity and
//! the module's MD5 (`erl_fun.c`, `fun_cmp`), and orders two funs by their
//! entries' module name, index and `old_uniq` before their free variables
//! (`utils.c`). A DREAM local fun names its generation by `mod_id` rather than
//! carrying those fields, so this table records them once per generation, when
//! the code server publishes it. A fun decoded from the external term format
//! carries the same fields itself, so both forms of one fun resolve to one
//! identity. Entries are never removed: a fun of a purged generation keeps the
//! same identity. Reads are lock-free, so any comparison that has the VM's
//! [`crate::AtomTable`] can resolve a fun from any thread.

use std::sync::OnceLock;

/// What term order, `=:=` and the map hash read of the funs of one module generation.
#[derive(Clone, Debug)]
pub struct FunIdentity {
    /// The module's name.
    pub module_atom: u32,
    /// The module's MD5, the 16-byte `uniq` its funs carry in `NEW_FUN_EXT`.
    pub uniq: [u8; 16],
    /// Each lambda, by its position in the generation's lambda table.
    pub lambdas: Box<[FunLambda]>,
}

/// One lambda of a module generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FunLambda {
    /// `index` and `old_uniq` as ERTS keeps them: C `int`, ordered as signed.
    pub index: i32,
    pub old_uniq: i32,
    /// The arity a call passes, without the free variables.
    pub arity: u8,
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

    /// The generation `mod_id` and its lambda `lambda`.
    #[must_use]
    pub fn lambda(&self, mod_id: u32, lambda: u32) -> Option<(&FunIdentity, FunLambda)> {
        let identity = self.get(mod_id)?;
        let lambda = *identity.lambdas.get(lambda as usize)?;
        Some((identity, lambda))
    }
}

/// A local fun's entry, as term order, `=:=` and the hashes read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalFunEntry {
    /// The module's name.
    pub module_atom: u32,
    /// ERTS's `int` fields, compared as signed.
    pub index: i32,
    /// `None` for a fun with no recorded generation (a VM without a code server),
    /// which orders by its module and lambda alone.
    pub old_uniq: Option<i32>,
    /// Where the fun's 16-byte `uniq` lives, when it has one.
    pub uniq: FunUniq,
    /// The arity a call passes, when the fun's entry records it.
    pub arity: Option<u8>,
    /// The free variables' offset in the fun's words, counted from its header.
    pub env_start: usize,
    pub env_len: usize,
}

/// The 16-byte `uniq` (module MD5) of a local fun.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FunUniq {
    /// The fun has no recorded generation.
    None,
    /// Read from the fun's generation.
    Bytes([u8; 16]),
    /// The 16-byte binary a decoded fun carries.
    Binary(crate::RawWord),
}

/// The entry of the local fun whose boxed closure words, from its `HDR_CLOSURE` header,
/// are `words`: a decoded fun carries its entry, a generation's fun reads it from `funs`,
/// and an atom-keyed one names its module directly. Callers provide a validated closure
/// object; returns `None` for an external fun, a missing `FunIdentityTable`
/// generation entry, non-small wire metadata, or a slice shorter than the declared
/// environment.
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
        let arity = (words.get(2)?.as_small()? >> 32) as u8;
        let old_uniq = words.get(3)?.as_small()? as i32;
        LocalFunEntry {
            module_atom: packed as u32,
            index: lambda as i32,
            old_uniq: Some(old_uniq),
            uniq: FunUniq::Binary(*words.get(4)?),
            arity: Some(arity),
            env_start: 6,
            env_len: len.checked_sub(4)?,
        }
    } else if flags & crate::CLOSURE_FLAG_NATIVE_FUN != 0 {
        LocalFunEntry {
            module_atom: (packed >> 32) as u32,
            index: (packed & 0xFF) as i32,
            old_uniq: None,
            uniq: FunUniq::None,
            arity: None,
            env_start: 2,
            env_len: len,
        }
    } else if flags & crate::CLOSURE_FLAG_HAS_MOD_ID != 0 {
        let (identity, lambda) = funs?.lambda(packed as u32, lambda)?;
        LocalFunEntry {
            module_atom: identity.module_atom,
            index: lambda.index,
            old_uniq: Some(lambda.old_uniq),
            uniq: FunUniq::Bytes(identity.uniq),
            arity: Some(lambda.arity),
            env_start: 2,
            env_len: len,
        }
    } else {
        LocalFunEntry {
            module_atom: packed as u32,
            index: lambda as i32,
            old_uniq: None,
            uniq: FunUniq::None,
            arity: None,
            env_start: 2,
            env_len: len,
        }
    };
    (words.len() >= entry.env_start + entry.env_len).then_some(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lambda(index: i32, old_uniq: i32) -> FunLambda {
        FunLambda {
            index,
            old_uniq,
            arity: 0,
        }
    }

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
                uniq: [1; 16],
                lambdas: vec![lambda(0, -11), lambda(1, -11)].into(),
            },
        );
        table.record(
            70,
            FunIdentity {
                module_atom: 6,
                uniq: [2; 16],
                lambdas: vec![].into(),
            },
        );
        let (identity, second) = table.lambda(70, 1).unwrap();
        assert_eq!((identity.module_atom, identity.uniq), (5, [1; 16]));
        assert_eq!(second, lambda(1, -11));
        assert!(table.lambda(70, 2).is_none());
        assert!(table.lambda(71, 0).is_none());
    }
}
