//! `OwnedTerm` equality is exact term equality (`=:=`), and its hash agrees.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use dreamvm_core_word::{AtomTable, RawWord};
use dreamvm_nif::core_codec::{
    BeamEncode, CoreEncodeError, OwnedTerm, TermSink, encode_to_detached_slab,
};
use erly_symbols::Atom;

fn hash_of(term: &OwnedTerm) -> u64 {
    let mut hasher = DefaultHasher::new();
    term.hash(&mut hasher);
    hasher.finish()
}

fn term<T: BeamEncode>(value: &T) -> OwnedTerm {
    OwnedTerm::encode(value).expect("encodes")
}

/// `value` encoded with an atom table whose ids differ from a fresh one.
fn term_in_shifted_table<T: BeamEncode>(value: &T) -> OwnedTerm {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    for junk in 0..50 {
        atoms.intern(&format!("unrelated_atom_{junk}"));
    }
    let slab = encode_to_detached_slab(value, Arc::clone(&atoms), None).expect("encodes");
    OwnedTerm::from_vm_slab(slab, atoms, None, None, Atom::known("nonode@nohost"), 0)
}

fn assert_equal(a: &OwnedTerm, b: &OwnedTerm) {
    assert_eq!(a, b);
    assert_eq!(hash_of(a), hash_of(b), "equal terms hash equally");
}

#[test]
fn integers_and_floats_follow_exact_equality() {
    assert_ne!(term(&1_i64), term(&1.0_f64));
    assert_ne!(term(&0.0_f64), term(&-0.0_f64));
    assert_equal(&term(&-0.0_f64), &term(&-0.0_f64));
    assert_equal(&term(&(1_i64 << 62)), &term(&(1_i64 << 62)));
    assert_ne!(term(&(1_i64 << 62)), term(&((1_i64 << 62) + 1)));
}

#[test]
fn atoms_compare_by_text_across_atom_tables() {
    let value = (
        dreamvm_nif::core_codec::OwnedTerm::from_atom(Atom::known("global")),
        Atom::known("registered_name"),
    );
    assert_equal(&term(&value), &term_in_shifted_table(&value));
    assert_ne!(
        term(&Atom::known("one")),
        term_in_shifted_table(&Atom::known("two"))
    );
}

#[test]
fn maps_compare_by_their_entries_in_any_order() {
    // Past 32 keys a map is a hash-array-mapped trie.
    let entries: Vec<(i64, String)> = (0..40).map(|k| (k, format!("v{k}"))).collect();
    let ordered: BTreeMap<i64, String> = entries.iter().cloned().collect();
    let hashed: HashMap<i64, String> = entries.iter().rev().cloned().collect();
    assert_equal(&term(&ordered), &term(&hashed));
    let mut changed = ordered.clone();
    changed.insert(7, "different".to_owned());
    assert_ne!(term(&ordered), term(&changed));
}

/// A generated term with a reference `=:=`.
#[derive(Clone, Debug)]
enum Gen {
    Int(i64),
    Float(f64),
    Atom(String),
    Bin(Vec<u8>),
    List(Vec<Self>),
    Tuple(Vec<Self>),
    /// Distinct integer keys.
    Map(Vec<(i64, Self)>),
}

impl Gen {
    fn exact_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => a.to_bits() == b.to_bits(),
            (Self::Atom(a), Self::Atom(b)) => a == b,
            (Self::Bin(a), Self::Bin(b)) => a == b,
            (Self::List(a), Self::List(b)) | (Self::Tuple(a), Self::Tuple(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.exact_eq(y))
            }
            (Self::Map(a), Self::Map(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .all(|(k, v)| b.iter().any(|(k2, v2)| k == k2 && v.exact_eq(v2)))
            }
            _ => false,
        }
    }

    /// The same term with its map entries reversed.
    fn reordered(&self) -> Self {
        match self {
            Self::List(items) => Self::List(items.iter().map(Self::reordered).collect()),
            Self::Tuple(items) => Self::Tuple(items.iter().map(Self::reordered).collect()),
            Self::Map(entries) => Self::Map(
                entries
                    .iter()
                    .rev()
                    .map(|(k, v)| (*k, v.reordered()))
                    .collect(),
            ),
            leaf => leaf.clone(),
        }
    }
}

impl BeamEncode for Gen {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
        match self {
            Self::Int(n) => sink.write_i64(*n),
            Self::Float(f) => sink.write_f64(*f),
            Self::Atom(name) => Atom::known(name).encode_beam(sink),
            Self::Bin(bytes) => sink.write_binary(bytes),
            Self::List(items) => items.encode_beam(sink),
            Self::Tuple(items) => {
                let words = items
                    .iter()
                    .map(|item| item.encode_beam(sink))
                    .collect::<Result<Vec<_>, _>>()?;
                sink.write_tuple(&words)
            }
            Self::Map(entries) => {
                let pairs = entries
                    .iter()
                    .map(|(k, v)| Ok((sink.write_i64(*k)?, v.encode_beam(sink)?)))
                    .collect::<Result<Vec<_>, CoreEncodeError>>()?;
                sink.write_map_pairs(&pairs)
            }
        }
    }
}

/// A small deterministic generator, so failures replay.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn term(&mut self, depth: u32) -> Gen {
        let leaf = depth == 0 || self.below(3) == 0;
        match if leaf {
            self.below(4)
        } else {
            4 + self.below(3)
        } {
            // A small range makes equal pairs common.
            0 => Gen::Int(i64::try_from(self.below(4)).expect("small") - 1),
            1 => Gen::Float([0.0, -0.0, 1.0, 1.5][self.below(4) as usize]),
            2 => Gen::Atom(["a", "b", "global"][self.below(3) as usize].to_owned()),
            3 => Gen::Bin(vec![0; self.below(3) as usize]),
            4 => Gen::List((0..self.below(3)).map(|_| self.term(depth - 1)).collect()),
            5 => Gen::Tuple((0..self.below(3)).map(|_| self.term(depth - 1)).collect()),
            _ => Gen::Map(
                (0..self.below(3))
                    .map(|k| (i64::try_from(k).expect("small"), self.term(depth - 1)))
                    .collect(),
            ),
        }
    }
}

#[test]
fn equality_matches_exact_term_equality_and_hash_agrees() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut equal_pairs = 0;
    for _ in 0..2000 {
        let (a, b) = (rng.term(3), rng.term(3));
        let (ta, tb) = (term(&a), term_in_shifted_table(&b));
        assert_eq!(ta == tb, a.exact_eq(&b), "{a:?} =:= {b:?}");
        if ta == tb {
            equal_pairs += 1;
            assert_eq!(hash_of(&ta), hash_of(&tb), "{a:?} hashes as {b:?}");
        }
        // Reflexive across atom tables and map entry order.
        assert_equal(&ta, &term_in_shifted_table(&a.reordered()));
    }
    assert!(
        equal_pairs > 50,
        "the generator produces equal pairs ({equal_pairs})"
    );
}
