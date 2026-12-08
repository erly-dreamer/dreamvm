//! The `Term` enum and its associated wire-format data carriers.
//!
//! Identity types (`Pid`, `Port`, `Ref`) come from [`erly_symbols`]
//! and are carried verbatim. Wire-format-only shapes (`BigInt`,
//! `Export`, `NewFun`, `EtfFloat`) live here.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::fmt;
use core::hash::{Hash, Hasher};

use erly_symbols::{Atom, Pid, Port, Ref};

/// An Erlang term as it appears on the wire.
///
/// Variants cover the OTP-29 tag set in scope per the crate's scope
/// doc. Legacy tags are widened at decode time so callers see only
/// canonical OTP-26+ shapes. Clone, equality, hashing, debug formatting,
/// and destruction use explicit work stacks so deeply nested values do
/// not consume the Rust call stack. Debug output is always compact:
/// `{:#?}` deliberately produces the same representation as `{:?}`.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Term {
    /// `SMALL_INTEGER_EXT` (97). Unsigned byte value.
    SmallInteger(u8),
    /// `INTEGER_EXT` (98). 32-bit signed.
    Integer(i32),
    /// `SMALL_BIG_EXT` (110) and `LARGE_BIG_EXT` (111).
    BigInt(BigInt),
    /// `NEW_FLOAT_EXT` (70). Legacy `FLOAT_EXT` (99) decodes into this
    /// variant after parsing the ASCII string representation. Stored
    /// in [`EtfFloat`] so equality and hashing are bit-equal: two
    /// terms that encode to the same wire bytes compare equal,
    /// including matching `NaN` bit patterns.
    Float(EtfFloat),
    /// `ATOM_UTF8_EXT` (118), `SMALL_ATOM_UTF8_EXT` (119). Legacy
    /// `ATOM_EXT` (100) and `SMALL_ATOM_EXT` (115) widen into this
    /// variant via [`Atom::from_latin1`].
    Atom(Atom),
    /// `SMALL_TUPLE_EXT` (104), `LARGE_TUPLE_EXT` (105).
    Tuple(Vec<Term>),
    /// `NIL_EXT` (106). The empty list `[]`.
    Nil,
    /// `LIST_EXT` (108) including improper lists. `STRING_EXT` (107)
    /// decodes into this variant as a list of [`Term::SmallInteger`]
    /// for byte-for-byte parity with `binary_to_term/1`.
    ///
    /// A decoded list is never empty and its tail is never a
    /// `Term::List`: valid ETF may write one list as chained
    /// `LIST_EXT` segments (the chain may end in a `STRING_EXT`), and
    /// decoding returns the same term the flat form produces, exactly
    /// as `binary_to_term/1` reads the chain as the one list it
    /// spells. Values built in Rust may still nest.
    List {
        /// The list elements in order.
        elements: Vec<Term>,
        /// The list tail. `Term::Nil` for proper lists; any term for
        /// improper lists like `[1 | 2]`.
        tail: Box<Term>,
    },
    /// `BINARY_EXT` (109). Raw byte string.
    Binary(Vec<u8>),
    /// `BIT_BINARY_EXT` (77). Bit-shaped binary where the trailing
    /// byte carries fewer than 8 significant bits. Construct via
    /// [`BitBinary::new`] to enforce the `bits_in_last_byte`
    /// invariant.
    BitBinary(BitBinary),
    /// `MAP_EXT` (116). Key-value pairs in insertion order. OTP
    /// rejects duplicate keys at decode; so do we.
    Map(Vec<(Term, Term)>),
    /// `RECORD_EXT` (67). OTP 29 native record instance.
    ///
    /// Use [`Term::native_record`] to construct this variant without exposing
    /// its boxed storage.
    NativeRecord(Box<NativeRecord>),
    /// `NEW_PID_EXT` (88). Legacy `PID_EXT` (103) widens into this
    /// variant.
    Pid(Pid),
    /// `V4_PORT_EXT` (120). Legacy `NEW_PORT_EXT` (89) widens.
    Port(Port),
    /// `NEWER_REFERENCE_EXT` (90). Legacy `REFERENCE_EXT` (101) and
    /// `NEW_REFERENCE_EXT` (114) widen into this variant.
    Reference(Ref),
    /// `EXPORT_EXT` (113). A `fun M:F/A` reference.
    Export(Export),
    /// `NEW_FUN_EXT` (112). A compiled-fun reference with free
    /// variables.
    ///
    /// Use [`Term::new_fun`] to construct this variant without exposing its
    /// boxed storage.
    NewFun(Box<NewFun>),
}

impl Term {
    /// Construct an ETF integer using the smallest integer tag for `n`.
    #[must_use]
    pub fn from_i64(n: i64) -> Self {
        crate::term_from_i64(n)
    }

    /// Construct an ETF integer using the smallest integer tag for `n`.
    #[must_use]
    pub fn from_u64(n: u64) -> Self {
        crate::term_from_u64(n)
    }

    /// Construct a native-record term from its wire-level fields.
    ///
    /// This is the ergonomic construction path for [`Term::NativeRecord`];
    /// callers do not need to manage the variant's compact boxed storage.
    pub fn native_record(record: NativeRecord) -> Self {
        Self::NativeRecord(Box::new(record))
    }

    /// Construct a compiled-fun term from its wire-level fields.
    ///
    /// This is the ergonomic construction path for [`Term::NewFun`]; callers
    /// do not need to manage the variant's compact boxed storage.
    pub fn new_fun(fun: NewFun) -> Self {
        Self::NewFun(Box::new(fun))
    }
}

impl fmt::Debug for Term {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        format_term(self, f)
    }
}

enum DebugFrame<'a> {
    Tuple {
        elements: &'a [Term],
        next: usize,
    },
    List {
        elements: &'a [Term],
        tail: &'a Term,
        next: usize,
        tail_written: bool,
    },
    Map {
        pairs: &'a [(Term, Term)],
        next: usize,
        phase: PairPhase,
    },
    NativeRecord {
        fields: &'a [(Atom, Term)],
        next: usize,
        close_pair: bool,
    },
    NewFun {
        free_vars: &'a [Term],
        next: usize,
    },
}

#[derive(Clone, Copy)]
enum PairPhase {
    Key,
    Value,
    Close,
}

impl<'a> DebugFrame<'a> {
    fn next_child(&mut self, f: &mut fmt::Formatter<'_>) -> Result<Option<&'a Term>, fmt::Error> {
        match self {
            Self::Tuple { elements, next } => {
                if let Some(child) = elements.get(*next) {
                    if *next != 0 {
                        f.write_str(", ")?;
                    }
                    *next += 1;
                    Ok(Some(child))
                } else {
                    f.write_str("])")?;
                    Ok(None)
                }
            }
            Self::List {
                elements,
                tail,
                next,
                tail_written,
            } => {
                if let Some(child) = elements.get(*next) {
                    if *next != 0 {
                        f.write_str(", ")?;
                    }
                    *next += 1;
                    return Ok(Some(child));
                }
                if !*tail_written {
                    *tail_written = true;
                    f.write_str("], tail: ")?;
                    return Ok(Some(*tail));
                }
                f.write_str(" }")?;
                Ok(None)
            }
            Self::Map { pairs, next, phase } => loop {
                match phase {
                    PairPhase::Key => {
                        let Some((key, _)) = pairs.get(*next) else {
                            f.write_str("])")?;
                            return Ok(None);
                        };
                        if *next != 0 {
                            f.write_str(", ")?;
                        }
                        f.write_str("(")?;
                        *phase = PairPhase::Value;
                        return Ok(Some(key));
                    }
                    PairPhase::Value => {
                        f.write_str(", ")?;
                        *phase = PairPhase::Close;
                        return Ok(Some(&pairs[*next].1));
                    }
                    PairPhase::Close => {
                        f.write_str(")")?;
                        *next += 1;
                        *phase = PairPhase::Key;
                    }
                }
            },
            Self::NativeRecord {
                fields,
                next,
                close_pair,
            } => loop {
                if *close_pair {
                    f.write_str(")")?;
                    *next += 1;
                    *close_pair = false;
                    continue;
                }
                let Some((name, value)) = fields.get(*next) else {
                    f.write_str("] })")?;
                    return Ok(None);
                };
                if *next != 0 {
                    f.write_str(", ")?;
                }
                f.write_str("(")?;
                write_compact_debug(f, name)?;
                f.write_str(", ")?;
                *close_pair = true;
                return Ok(Some(value));
            },
            Self::NewFun { free_vars, next } => {
                if let Some(child) = free_vars.get(*next) {
                    if *next != 0 {
                        f.write_str(", ")?;
                    }
                    *next += 1;
                    Ok(Some(child))
                } else {
                    f.write_str("] })")?;
                    Ok(None)
                }
            }
        }
    }
}

fn write_compact_debug<T: fmt::Debug + ?Sized>(
    f: &mut fmt::Formatter<'_>,
    value: &T,
) -> fmt::Result {
    // A nested formatting argument has its own flags. In particular, it keeps
    // leaf carriers compact when the outer Term was requested with `{:#?}`.
    write!(f, "{value:?}")
}

fn begin_debug_term<'a>(
    term: &'a Term,
    f: &mut fmt::Formatter<'_>,
) -> Result<Option<DebugFrame<'a>>, fmt::Error> {
    match term {
        Term::SmallInteger(value) => {
            f.write_str("SmallInteger(")?;
            write_compact_debug(f, value)?;
            f.write_str(")")?;
            Ok(None)
        }
        Term::Integer(value) => {
            f.write_str("Integer(")?;
            write_compact_debug(f, value)?;
            f.write_str(")")?;
            Ok(None)
        }
        Term::BigInt(value) => {
            f.write_str("BigInt(")?;
            write_compact_debug(f, value)?;
            f.write_str(")")?;
            Ok(None)
        }
        Term::Float(value) => {
            f.write_str("Float(")?;
            write_compact_debug(f, value)?;
            f.write_str(")")?;
            Ok(None)
        }
        Term::Atom(value) => {
            f.write_str("Atom(")?;
            write_compact_debug(f, value)?;
            f.write_str(")")?;
            Ok(None)
        }
        Term::Tuple(elements) => {
            f.write_str("Tuple([")?;
            Ok(Some(DebugFrame::Tuple { elements, next: 0 }))
        }
        Term::Nil => {
            f.write_str("Nil")?;
            Ok(None)
        }
        Term::List { elements, tail } => {
            f.write_str("List { elements: [")?;
            Ok(Some(DebugFrame::List {
                elements,
                tail,
                next: 0,
                tail_written: false,
            }))
        }
        Term::Binary(value) => {
            f.write_str("Binary(")?;
            write_compact_debug(f, value)?;
            f.write_str(")")?;
            Ok(None)
        }
        Term::BitBinary(value) => {
            f.write_str("BitBinary(")?;
            write_compact_debug(f, value)?;
            f.write_str(")")?;
            Ok(None)
        }
        Term::Map(pairs) => {
            f.write_str("Map([")?;
            Ok(Some(DebugFrame::Map {
                pairs,
                next: 0,
                phase: PairPhase::Key,
            }))
        }
        Term::NativeRecord(record) => {
            f.write_str("NativeRecord(NativeRecord { module: ")?;
            write_compact_debug(f, &record.module)?;
            f.write_str(", name: ")?;
            write_compact_debug(f, &record.name)?;
            f.write_str(", is_exported: ")?;
            write_compact_debug(f, &record.is_exported)?;
            f.write_str(", fields: [")?;
            Ok(Some(DebugFrame::NativeRecord {
                fields: &record.fields,
                next: 0,
                close_pair: false,
            }))
        }
        Term::Pid(value) => {
            f.write_str("Pid(")?;
            write_compact_debug(f, value)?;
            f.write_str(")")?;
            Ok(None)
        }
        Term::Port(value) => {
            f.write_str("Port(")?;
            write_compact_debug(f, value)?;
            f.write_str(")")?;
            Ok(None)
        }
        Term::Reference(value) => {
            f.write_str("Reference(")?;
            write_compact_debug(f, value)?;
            f.write_str(")")?;
            Ok(None)
        }
        Term::Export(value) => {
            f.write_str("Export(")?;
            write_compact_debug(f, value)?;
            f.write_str(")")?;
            Ok(None)
        }
        Term::NewFun(fun) => {
            f.write_str("NewFun(NewFun { size: ")?;
            write_compact_debug(f, &fun.size)?;
            f.write_str(", arity: ")?;
            write_compact_debug(f, &fun.arity)?;
            f.write_str(", uniq: ")?;
            write_compact_debug(f, &fun.uniq)?;
            f.write_str(", index: ")?;
            write_compact_debug(f, &fun.index)?;
            f.write_str(", module: ")?;
            write_compact_debug(f, &fun.module)?;
            f.write_str(", old_index: ")?;
            write_compact_debug(f, &fun.old_index)?;
            f.write_str(", old_uniq: ")?;
            write_compact_debug(f, &fun.old_uniq)?;
            f.write_str(", pid: ")?;
            write_compact_debug(f, &fun.pid)?;
            f.write_str(", free_vars: [")?;
            Ok(Some(DebugFrame::NewFun {
                free_vars: &fun.free_vars,
                next: 0,
            }))
        }
    }
}

fn format_term(root: &Term, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    let mut parents = Vec::new();
    let mut active = None;
    let mut current = Some(root);

    loop {
        if let Some(term) = current.take()
            && let Some(mut frame) = begin_debug_term(term, f)?
            && let Some(child) = frame.next_child(f)?
        {
            if let Some(parent) = active.take() {
                parents.push(parent);
            }
            active = Some(frame);
            current = Some(child);
            continue;
        }

        loop {
            let Some(frame) = active.as_mut() else {
                return Ok(());
            };
            if let Some(child) = frame.next_child(f)? {
                current = Some(child);
                break;
            }
            active = parents.pop();
        }
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        drain_term(self, &mut |_| {});
    }
}

enum DropFrame {
    Terms(alloc::vec::IntoIter<Term>),
    List {
        elements: alloc::vec::IntoIter<Term>,
        tail: Option<Term>,
    },
    Map {
        pairs: alloc::vec::IntoIter<(Term, Term)>,
        value: Option<Term>,
    },
    NativeRecord(alloc::vec::IntoIter<(Atom, Term)>),
}

impl DropFrame {
    fn next(&mut self) -> Option<Term> {
        match self {
            Self::Terms(terms) => terms.next(),
            Self::List { elements, tail } => elements.next().or_else(|| tail.take()),
            Self::Map { pairs, value } => {
                if let Some(value) = value.take() {
                    Some(value)
                } else {
                    let (key, next_value) = pairs.next()?;
                    *value = Some(next_value);
                    Some(key)
                }
            }
            Self::NativeRecord(fields) => fields.next().map(|(_, value)| value),
        }
    }
}

fn take_drop_frame(term: &mut Term) -> Option<DropFrame> {
    match term {
        Term::Tuple(elements) => Some(DropFrame::Terms(core::mem::take(elements).into_iter())),
        Term::List { elements, tail } => Some(DropFrame::List {
            elements: core::mem::take(elements).into_iter(),
            tail: Some(core::mem::replace(tail.as_mut(), Term::Nil)),
        }),
        Term::Map(pairs) => Some(DropFrame::Map {
            pairs: core::mem::take(pairs).into_iter(),
            value: None,
        }),
        Term::NativeRecord(record) => Some(DropFrame::NativeRecord(
            core::mem::take(&mut record.fields).into_iter(),
        )),
        Term::NewFun(fun) => Some(DropFrame::Terms(
            core::mem::take(&mut fun.free_vars).into_iter(),
        )),
        Term::SmallInteger(_)
        | Term::Integer(_)
        | Term::BigInt(_)
        | Term::Float(_)
        | Term::Atom(_)
        | Term::Nil
        | Term::Binary(_)
        | Term::BitBinary(_)
        | Term::Pid(_)
        | Term::Port(_)
        | Term::Reference(_)
        | Term::Export(_) => None,
    }
}

fn next_drop_child(frames: &mut Vec<DropFrame>) -> Option<Term> {
    while let Some(frame) = frames.last_mut() {
        if let Some(term) = frame.next() {
            return Some(term);
        }
        frames.pop();
    }
    None
}

fn descend_drop(
    term: &mut Term,
    frames: &mut Vec<DropFrame>,
    observe: &mut impl FnMut(usize),
) -> Option<Term> {
    let mut frame = take_drop_frame(term)?;
    let child = frame.next();
    if child.is_some() {
        frames.push(frame);
        observe(frames.len());
    }
    child
}

fn drain_term(term: &mut Term, observe: &mut impl FnMut(usize)) {
    let mut frames = Vec::new();
    let mut current = descend_drop(term, &mut frames, observe);

    while let Some(mut term) = current {
        current =
            descend_drop(&mut term, &mut frames, observe).or_else(|| next_drop_child(&mut frames));
        // Every recursive field has been replaced or moved into an owning
        // continuation before `term` is dropped, so this invocation is shallow.
    }

    // On unwind, each frame still owns the original child allocation through
    // its IntoIter. Its remaining Terms are independently safe to drop; no raw
    // pointers, leaked children, or self-referential borrows are involved.
}

impl Clone for Term {
    fn clone(&self) -> Self {
        clone_term(self, &mut |_| {})
    }
}

enum CloneFrame<'a> {
    Tuple {
        source: &'a [Term],
        next: usize,
        output: Vec<Term>,
    },
    List {
        source: &'a [Term],
        tail_source: &'a Term,
        next: usize,
        tail_requested: bool,
        output: Vec<Term>,
        tail: Option<Term>,
    },
    Map {
        source: &'a [(Term, Term)],
        next: usize,
        key: Option<Term>,
        output: Vec<(Term, Term)>,
    },
    NativeRecord {
        source: &'a NativeRecord,
        next: usize,
        output: Vec<(Atom, Term)>,
    },
    NewFun {
        source: &'a NewFun,
        next: usize,
        output: Vec<Term>,
    },
}

impl<'a> CloneFrame<'a> {
    fn new(term: &'a Term) -> Self {
        match term {
            Term::Tuple(source) => Self::Tuple {
                source,
                next: 0,
                output: Vec::with_capacity(source.len()),
            },
            Term::List { elements, tail } => Self::List {
                source: elements,
                tail_source: tail,
                next: 0,
                tail_requested: false,
                output: Vec::with_capacity(elements.len()),
                tail: None,
            },
            Term::Map(source) => Self::Map {
                source,
                next: 0,
                key: None,
                output: Vec::with_capacity(source.len()),
            },
            Term::NativeRecord(source) => Self::NativeRecord {
                source,
                next: 0,
                output: Vec::with_capacity(source.fields.len()),
            },
            Term::NewFun(source) => Self::NewFun {
                source,
                next: 0,
                output: Vec::with_capacity(source.free_vars.len()),
            },
            _ => unreachable!("clone frames are only created for compound terms"),
        }
    }

    fn next_source(&mut self) -> Option<&'a Term> {
        match self {
            Self::Tuple { source, next, .. } => {
                let term = source.get(*next)?;
                *next += 1;
                Some(term)
            }
            Self::List {
                source,
                tail_source,
                next,
                tail_requested,
                ..
            } => {
                if let Some(term) = source.get(*next) {
                    *next += 1;
                    Some(term)
                } else if !*tail_requested {
                    *tail_requested = true;
                    Some(tail_source)
                } else {
                    None
                }
            }
            Self::Map {
                source, next, key, ..
            } => {
                let (source_key, source_value) = source.get(*next)?;
                Some(if key.is_some() {
                    source_value
                } else {
                    source_key
                })
            }
            Self::NativeRecord { source, next, .. } => {
                let term = &source.fields.get(*next)?.1;
                *next += 1;
                Some(term)
            }
            Self::NewFun { source, next, .. } => {
                let term = source.free_vars.get(*next)?;
                *next += 1;
                Some(term)
            }
        }
    }

    fn accept(&mut self, term: Term) {
        match self {
            Self::Tuple { output, .. } | Self::NewFun { output, .. } => output.push(term),
            Self::List {
                source,
                output,
                tail,
                ..
            } => {
                if output.len() < source.len() {
                    output.push(term);
                } else {
                    debug_assert!(tail.is_none());
                    *tail = Some(term);
                }
            }
            Self::Map {
                next, key, output, ..
            } => {
                if let Some(key) = key.take() {
                    output.push((key, term));
                    *next += 1;
                } else {
                    *key = Some(term);
                }
            }
            Self::NativeRecord { source, output, .. } => {
                let name = source.fields[output.len()].0.clone();
                output.push((name, term));
            }
        }
    }

    fn finish(self) -> Term {
        match self {
            Self::Tuple { source, output, .. } => {
                debug_assert_eq!(output.len(), source.len());
                Term::Tuple(output)
            }
            Self::List {
                source,
                output,
                tail,
                ..
            } => {
                debug_assert_eq!(output.len(), source.len());
                Term::List {
                    elements: output,
                    tail: Box::new(tail.expect("clone continuation visits the list tail")),
                }
            }
            Self::Map {
                source,
                key,
                output,
                ..
            } => {
                debug_assert!(key.is_none());
                debug_assert_eq!(output.len(), source.len());
                Term::Map(output)
            }
            Self::NativeRecord { source, output, .. } => {
                debug_assert_eq!(output.len(), source.fields.len());
                Term::native_record(NativeRecord {
                    module: source.module.clone(),
                    name: source.name.clone(),
                    is_exported: source.is_exported,
                    fields: output,
                })
            }
            Self::NewFun { source, output, .. } => {
                debug_assert_eq!(output.len(), source.free_vars.len());
                Term::new_fun(NewFun {
                    size: source.size,
                    arity: source.arity,
                    uniq: source.uniq,
                    index: source.index,
                    module: source.module.clone(),
                    old_index: source.old_index,
                    old_uniq: source.old_uniq,
                    pid: source.pid.clone(),
                    free_vars: output,
                })
            }
        }
    }
}

fn clone_term(term: &Term, observe: &mut impl FnMut(usize)) -> Term {
    if let Some(cloned) = clone_leaf(term) {
        return cloned;
    }

    // Frames borrow the unchanged source and own only already-cloned pieces of
    // their eventual output node. If cloning or allocation unwinds, the source
    // remains intact and those partial Terms use the iterative destructor.
    let mut frames = Vec::new();
    let mut current = term;

    loop {
        let mut completed = if let Some(cloned) = clone_leaf(current) {
            cloned
        } else {
            let mut frame = CloneFrame::new(current);
            if let Some(child) = frame.next_source() {
                frames.push(frame);
                observe(frames.len());
                current = child;
                continue;
            }
            frame.finish()
        };

        loop {
            let Some(frame) = frames.last_mut() else {
                return completed;
            };
            frame.accept(completed);
            if let Some(child) = frame.next_source() {
                current = child;
                break;
            }
            completed = frames.pop().expect("clone continuation exists").finish();
        }
    }
}

fn clone_leaf(term: &Term) -> Option<Term> {
    Some(match term {
        Term::SmallInteger(value) => Term::SmallInteger(*value),
        Term::Integer(value) => Term::Integer(*value),
        Term::BigInt(value) => Term::BigInt(value.clone()),
        Term::Float(value) => Term::Float(*value),
        Term::Atom(value) => Term::Atom(value.clone()),
        Term::Nil => Term::Nil,
        Term::Binary(value) => Term::Binary(value.clone()),
        Term::BitBinary(value) => Term::BitBinary(value.clone()),
        Term::Pid(value) => Term::Pid(value.clone()),
        Term::Port(value) => Term::Port(value.clone()),
        Term::Reference(value) => Term::Reference(value.clone()),
        Term::Export(value) => Term::Export(value.clone()),
        Term::Tuple(_)
        | Term::List { .. }
        | Term::Map(_)
        | Term::NativeRecord(_)
        | Term::NewFun(_) => return None,
    })
}

impl PartialEq for Term {
    fn eq(&self, other: &Self) -> bool {
        terms_equal(self, other, &mut |_, _| {})
    }
}

enum EqFrame<'a> {
    Terms {
        left: &'a [Term],
        right: &'a [Term],
        next: usize,
    },
    List {
        left: &'a [Term],
        right: &'a [Term],
        left_tail: &'a Term,
        right_tail: &'a Term,
        next: usize,
        tail_visited: bool,
    },
    Map {
        left: &'a [(Term, Term)],
        right: &'a [(Term, Term)],
        next: usize,
        value: bool,
    },
    NativeRecord {
        left: &'a [(Atom, Term)],
        right: &'a [(Atom, Term)],
        next: usize,
    },
}

enum EqStep<'a> {
    Pair(&'a Term, &'a Term),
    Mismatch,
    Done,
}

impl<'a> EqFrame<'a> {
    fn next(&mut self) -> EqStep<'a> {
        match self {
            Self::Terms { left, right, next } => {
                let Some(left) = left.get(*next) else {
                    return EqStep::Done;
                };
                let right = &right[*next];
                *next += 1;
                EqStep::Pair(left, right)
            }
            Self::List {
                left,
                right,
                left_tail,
                right_tail,
                next,
                tail_visited,
            } => {
                if let Some(left) = left.get(*next) {
                    let right = &right[*next];
                    *next += 1;
                    EqStep::Pair(left, right)
                } else if !*tail_visited {
                    *tail_visited = true;
                    EqStep::Pair(left_tail, right_tail)
                } else {
                    EqStep::Done
                }
            }
            Self::Map {
                left,
                right,
                next,
                value,
            } => {
                let Some((left_key, left_value)) = left.get(*next) else {
                    return EqStep::Done;
                };
                let (right_key, right_value) = &right[*next];
                if *value {
                    *value = false;
                    *next += 1;
                    EqStep::Pair(left_value, right_value)
                } else {
                    *value = true;
                    EqStep::Pair(left_key, right_key)
                }
            }
            Self::NativeRecord { left, right, next } => {
                let Some((left_name, left_value)) = left.get(*next) else {
                    return EqStep::Done;
                };
                let (right_name, right_value) = &right[*next];
                *next += 1;
                if left_name == right_name {
                    EqStep::Pair(left_value, right_value)
                } else {
                    EqStep::Mismatch
                }
            }
        }
    }
}

fn next_eq_pair<'a>(frames: &mut Vec<EqFrame<'a>>) -> EqStep<'a> {
    while let Some(frame) = frames.last_mut() {
        match frame.next() {
            EqStep::Done => {
                frames.pop();
            }
            step => return step,
        }
    }
    EqStep::Done
}

fn terms_equal(left: &Term, right: &Term, observe: &mut impl FnMut(usize, usize)) -> bool {
    let mut frames = Vec::new();
    let mut current = Some((left, right));
    let mut visited_pairs = 0;

    while let Some((left, right)) = current {
        visited_pairs += 1;
        observe(frames.len(), visited_pairs);
        let equal = match (left, right) {
            (Term::SmallInteger(left), Term::SmallInteger(right)) => left == right,
            (Term::Integer(left), Term::Integer(right)) => left == right,
            (Term::BigInt(left), Term::BigInt(right)) => left == right,
            (Term::Float(left), Term::Float(right)) => left == right,
            (Term::Atom(left), Term::Atom(right)) => left == right,
            (Term::Tuple(left), Term::Tuple(right)) => {
                if left.len() != right.len() {
                    false
                } else {
                    frames.push(EqFrame::Terms {
                        left,
                        right,
                        next: 0,
                    });
                    true
                }
            }
            (Term::Nil, Term::Nil) => true,
            (
                Term::List {
                    elements: left_elements,
                    tail: left_tail,
                },
                Term::List {
                    elements: right_elements,
                    tail: right_tail,
                },
            ) => {
                if left_elements.len() != right_elements.len() {
                    false
                } else {
                    frames.push(EqFrame::List {
                        left: left_elements,
                        right: right_elements,
                        left_tail,
                        right_tail,
                        next: 0,
                        tail_visited: false,
                    });
                    true
                }
            }
            (Term::Binary(left), Term::Binary(right)) => left == right,
            (Term::BitBinary(left), Term::BitBinary(right)) => left == right,
            (Term::Map(left), Term::Map(right)) => {
                if left.len() != right.len() {
                    false
                } else {
                    frames.push(EqFrame::Map {
                        left,
                        right,
                        next: 0,
                        value: false,
                    });
                    true
                }
            }
            (Term::NativeRecord(left), Term::NativeRecord(right)) => {
                if left.module != right.module
                    || left.name != right.name
                    || left.is_exported != right.is_exported
                    || left.fields.len() != right.fields.len()
                {
                    false
                } else {
                    frames.push(EqFrame::NativeRecord {
                        left: &left.fields,
                        right: &right.fields,
                        next: 0,
                    });
                    true
                }
            }
            (Term::Pid(left), Term::Pid(right)) => left == right,
            (Term::Port(left), Term::Port(right)) => left == right,
            (Term::Reference(left), Term::Reference(right)) => left == right,
            (Term::Export(left), Term::Export(right)) => left == right,
            (Term::NewFun(left), Term::NewFun(right)) => {
                left.size == right.size
                    && left.arity == right.arity
                    && left.uniq == right.uniq
                    && left.index == right.index
                    && left.module == right.module
                    && left.old_index == right.old_index
                    && left.old_uniq == right.old_uniq
                    && left.pid == right.pid
                    && if left.free_vars.len() == right.free_vars.len() {
                        frames.push(EqFrame::Terms {
                            left: &left.free_vars,
                            right: &right.free_vars,
                            next: 0,
                        });
                        true
                    } else {
                        false
                    }
            }
            _ => false,
        };

        if !equal {
            return false;
        }
        current = match next_eq_pair(&mut frames) {
            EqStep::Pair(left, right) => Some((left, right)),
            EqStep::Mismatch => return false,
            EqStep::Done => None,
        };
    }

    true
}

impl Eq for Term {}

enum HashFrame<'a> {
    Terms {
        terms: &'a [Term],
        next: usize,
    },
    List {
        elements: &'a [Term],
        tail: &'a Term,
        next: usize,
        tail_visited: bool,
    },
    Map {
        pairs: &'a [(Term, Term)],
        next: usize,
        value: bool,
    },
    NativeRecord {
        fields: &'a [(Atom, Term)],
        next: usize,
    },
}

impl<'a> HashFrame<'a> {
    fn next<H: Hasher>(&mut self, state: &mut H) -> Option<&'a Term> {
        match self {
            Self::Terms { terms, next } => {
                let term = terms.get(*next)?;
                *next += 1;
                Some(term)
            }
            Self::List {
                elements,
                tail,
                next,
                tail_visited,
            } => {
                if let Some(term) = elements.get(*next) {
                    *next += 1;
                    Some(term)
                } else if !*tail_visited {
                    *tail_visited = true;
                    Some(tail)
                } else {
                    None
                }
            }
            Self::Map { pairs, next, value } => {
                let (key, next_value) = pairs.get(*next)?;
                if *value {
                    *value = false;
                    *next += 1;
                    Some(next_value)
                } else {
                    *value = true;
                    Some(key)
                }
            }
            Self::NativeRecord { fields, next } => {
                let (name, value) = fields.get(*next)?;
                *next += 1;
                name.hash(state);
                Some(value)
            }
        }
    }
}

fn next_hash_term<'a, H: Hasher>(
    frames: &mut Vec<HashFrame<'a>>,
    state: &mut H,
) -> Option<&'a Term> {
    while let Some(frame) = frames.last_mut() {
        if let Some(term) = frame.next(state) {
            return Some(term);
        }
        frames.pop();
    }
    None
}

impl Hash for Term {
    fn hash<H: Hasher>(&self, state: &mut H) {
        hash_term(self, state, &mut |_| {});
    }
}

fn hash_term<H: Hasher>(term: &Term, state: &mut H, observe: &mut impl FnMut(usize)) {
    let mut frames = Vec::new();
    let mut current = Some(term);

    while let Some(term) = current {
        core::mem::discriminant(term).hash(state);
        match term {
            Term::SmallInteger(value) => value.hash(state),
            Term::Integer(value) => value.hash(state),
            Term::BigInt(value) => value.hash(state),
            Term::Float(value) => value.hash(state),
            Term::Atom(value) => value.hash(state),
            Term::Tuple(elements) => {
                elements.len().hash(state);
                frames.push(HashFrame::Terms {
                    terms: elements,
                    next: 0,
                });
                observe(frames.len());
            }
            Term::Nil => {}
            Term::List { elements, tail } => {
                elements.len().hash(state);
                frames.push(HashFrame::List {
                    elements,
                    tail,
                    next: 0,
                    tail_visited: false,
                });
                observe(frames.len());
            }
            Term::Binary(value) => value.hash(state),
            Term::BitBinary(value) => value.hash(state),
            Term::Map(pairs) => {
                pairs.len().hash(state);
                frames.push(HashFrame::Map {
                    pairs,
                    next: 0,
                    value: false,
                });
                observe(frames.len());
            }
            Term::NativeRecord(record) => {
                record.module.hash(state);
                record.name.hash(state);
                record.is_exported.hash(state);
                record.fields.len().hash(state);
                frames.push(HashFrame::NativeRecord {
                    fields: &record.fields,
                    next: 0,
                });
                observe(frames.len());
            }
            Term::Pid(value) => value.hash(state),
            Term::Port(value) => value.hash(state),
            Term::Reference(value) => value.hash(state),
            Term::Export(value) => value.hash(state),
            Term::NewFun(fun) => {
                fun.size.hash(state);
                fun.arity.hash(state);
                fun.uniq.hash(state);
                fun.index.hash(state);
                fun.module.hash(state);
                fun.old_index.hash(state);
                fun.old_uniq.hash(state);
                fun.pid.hash(state);
                fun.free_vars.len().hash(state);
                frames.push(HashFrame::Terms {
                    terms: &fun.free_vars,
                    next: 0,
                });
                observe(frames.len());
            }
        }
        current = next_hash_term(&mut frames, state);
    }
}

#[cfg(test)]
mod continuation_shape_tests {
    use std::hash::DefaultHasher;

    use super::*;

    const WIDTH: usize = 10_000;

    fn wide_tuple(first: Term) -> Term {
        let mut elements = Vec::with_capacity(WIDTH);
        elements.push(first);
        elements.resize_with(WIDTH, || Term::SmallInteger(7));
        Term::Tuple(elements)
    }

    #[test]
    fn drop_frame_keeps_the_wide_tuple_in_its_original_allocation() {
        let mut term = wide_tuple(Term::SmallInteger(1));
        let (original_ptr, original_len) = match &term {
            Term::Tuple(elements) => (elements.as_ptr(), elements.len()),
            _ => unreachable!(),
        };

        let frame = take_drop_frame(&mut term).expect("tuple has a drop continuation");
        let DropFrame::Terms(terms) = &frame else {
            panic!("tuple must use a term continuation");
        };
        assert_eq!(terms.as_slice().as_ptr(), original_ptr);
        assert_eq!(terms.as_slice().len(), original_len);
        assert!(matches!(&term, Term::Tuple(elements) if elements.is_empty()));
    }

    #[test]
    fn wide_operations_keep_only_one_continuation_and_equality_exits_early() {
        let left = wide_tuple(Term::SmallInteger(1));
        let right = wide_tuple(Term::SmallInteger(2));

        let mut eq_peak = 0;
        let mut eq_visits = 0;
        assert!(!terms_equal(&left, &right, &mut |frames, visits| {
            eq_peak = eq_peak.max(frames);
            eq_visits = visits;
        }));
        assert_eq!(eq_peak, 1, "siblings must not become pending comparisons");
        assert_eq!(eq_visits, 2, "only the root and first child are compared");

        let mut hash_peak = 0;
        let mut hasher = DefaultHasher::new();
        hash_term(&left, &mut hasher, &mut |frames| {
            hash_peak = hash_peak.max(frames);
        });
        assert_eq!(hash_peak, 1, "siblings must not become pending hash tasks");

        let mut clone_peak = 0;
        let cloned = clone_term(&left, &mut |frames| {
            clone_peak = clone_peak.max(frames);
        });
        assert_eq!(
            clone_peak, 1,
            "siblings must not become pending clone tasks"
        );
        assert_eq!(cloned, left);

        let mut drop_peak = 0;
        let mut dropped = wide_tuple(Term::SmallInteger(3));
        drain_term(&mut dropped, &mut |frames| {
            drop_peak = drop_peak.max(frames);
        });
        assert_eq!(drop_peak, 1, "siblings must stay in their owning iterator");
    }
}

/// IEEE 754 double wrapped for bit-equal `PartialEq`, `Eq`, and
/// `Hash` semantics suitable for ETF round-trip and map-key
/// deduplication. `IEEE` `==` (which makes `NaN != NaN`) is the
/// wrong relation for a wire-format value: two `Term`s that encode
/// to the same bytes should be equal regardless of NaN payload.
///
/// Construction enforces that the value is finite: OTP's
/// `term_to_binary/1` never emits NaN or Infinity, and the decoder
/// rejects them. Use [`EtfFloat::try_from`] to construct from an
/// `f64`; an infallible [`From<f64>`] is intentionally absent so
/// non-finite values cannot enter the `Term` graph.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(feature = "serde", serde(into = "f64"))]
pub struct EtfFloat(pub(crate) f64);

impl EtfFloat {
    /// Returns the wrapped `f64` value.
    pub fn value(self) -> f64 {
        self.0
    }
}

impl PartialEq for EtfFloat {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_bits() == other.0.to_bits()
    }
}

impl Eq for EtfFloat {}

impl Hash for EtfFloat {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.to_bits().hash(state);
    }
}

/// Error returned when attempting to construct an [`EtfFloat`] from
/// a non-finite `f64` (NaN or Infinity).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NonFiniteFloatError;

impl core::fmt::Display for NonFiniteFloatError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("EtfFloat requires a finite f64 value (not NaN or Infinity)")
    }
}

impl core::error::Error for NonFiniteFloatError {}

impl TryFrom<f64> for EtfFloat {
    type Error = NonFiniteFloatError;

    fn try_from(f: f64) -> Result<Self, Self::Error> {
        if f.is_finite() {
            Ok(EtfFloat(f))
        } else {
            Err(NonFiniteFloatError)
        }
    }
}

impl From<EtfFloat> for f64 {
    fn from(ef: EtfFloat) -> f64 {
        ef.0
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for EtfFloat {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let f = f64::deserialize(deserializer)?;
        EtfFloat::try_from(f).map_err(serde::de::Error::custom)
    }
}

/// Error returned when attempting to construct a [`BitBinary`] with
/// an invalid `bits_in_last_byte` value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidBitCountError(pub u8);

impl core::fmt::Display for InvalidBitCountError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "bits_in_last_byte {} is invalid (must be 1..=8, or 0 only for empty bytes)",
            self.0
        )
    }
}

impl core::error::Error for InvalidBitCountError {}

/// Sign of a [`BigInt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Sign {
    /// Positive (`Sign` byte 0 in the wire format).
    Positive,
    /// Negative (`Sign` byte 1 in the wire format).
    Negative,
}

/// A bit-shaped binary (`BIT_BINARY_EXT`, tag 77).
///
/// The last byte carries `bits_in_last_byte` significant bits in its
/// most-significant positions. OTP's rule: `bits_in_last_byte` must
/// be in `1..=8` for non-empty byte buffers; 0 is valid only when
/// `bytes` is empty (empty bitstring). Use [`BitBinary::new`] to
/// construct.
/// The [`Default`] value is the empty bitstring `<<>>` (no bytes, zero
/// significant bits), which satisfies the construction rule above. It
/// exists so an owned bitstring can be moved out of a [`Term`] with
/// [`core::mem::take`]; see [`crate::into_bit_binary`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(feature = "serde", serde(into = "BitBinaryParts"))]
pub struct BitBinary {
    bytes: Vec<u8>,
    bits_in_last_byte: u8,
}

impl BitBinary {
    /// Construct a `BitBinary`, enforcing the OTP bit-count rule.
    ///
    /// `bits_in_last_byte` must be in `1..=8` for non-empty `bytes`.
    /// `bits_in_last_byte == 0` is accepted only when `bytes` is
    /// empty (empty bitstring: `<<>>`).
    pub fn new(bytes: Vec<u8>, bits_in_last_byte: u8) -> Result<Self, InvalidBitCountError> {
        let valid = if bytes.is_empty() {
            bits_in_last_byte == 0
        } else {
            (1..=8).contains(&bits_in_last_byte)
        };
        if valid {
            Ok(BitBinary {
                bytes,
                bits_in_last_byte,
            })
        } else {
            Err(InvalidBitCountError(bits_in_last_byte))
        }
    }

    /// The byte buffer.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Number of significant bits in the final byte.
    ///
    /// In the range `1..=8` for non-empty buffers; `0` only for
    /// empty bitstrings.
    pub fn bits_in_last_byte(&self) -> u8 {
        self.bits_in_last_byte
    }

    /// Consume into `(bytes, bits_in_last_byte)`.
    pub fn into_parts(self) -> (Vec<u8>, u8) {
        (self.bytes, self.bits_in_last_byte)
    }
}

/// Shadow type for serde: the flat struct form that `BitBinary`
/// serializes into and deserializes from. Construction invariants
/// on `BitBinary` are enforced by [`BitBinary::new`] on deserialize.
#[cfg(feature = "serde")]
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct BitBinaryParts {
    bytes: Vec<u8>,
    bits_in_last_byte: u8,
}

#[cfg(feature = "serde")]
impl From<BitBinary> for BitBinaryParts {
    fn from(bb: BitBinary) -> Self {
        BitBinaryParts {
            bytes: bb.bytes,
            bits_in_last_byte: bb.bits_in_last_byte,
        }
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for BitBinary {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let parts = BitBinaryParts::deserialize(deserializer)?;
        BitBinary::new(parts.bytes, parts.bits_in_last_byte).map_err(serde::de::Error::custom)
    }
}

/// A multi-precision integer in ETF wire shape.
///
/// `digits` are little-endian base-256 (`d[0]` is least significant).
/// No arithmetic operations are provided; this crate carries the wire
/// value as data. Callers that need arithmetic convert to
/// `num-bigint` (or similar) at the boundary.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BigInt {
    /// Sign of the value.
    pub sign: Sign,
    /// Little-endian base-256 digits.
    pub digits: Vec<u8>,
}

/// A native record instance, the `RECORD_EXT` (67) shape introduced
/// in OTP 29.
///
/// `fields` preserves the wire order emitted by OTP for the record
/// definition. Each entry carries the field name and its value.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct NativeRecord {
    /// Module where the native record is defined.
    pub module: Atom,
    /// Native record name.
    pub name: Atom,
    /// Whether the native record definition is exported.
    pub is_exported: bool,
    /// Field names and values, in the order the producer wrote them. OTP
    /// writes definition order; this carrier does not check the fields
    /// against any record definition.
    pub fields: Vec<(Atom, Term)>,
}

/// A `fun M:F/A` reference, the `EXPORT_EXT` (113) shape.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Export {
    /// Module the function lives in.
    pub module: Atom,
    /// Function name.
    pub function: Atom,
    /// Arity, stored as `u8` so the value is `0..=255`. erly's encoder
    /// emits this as `SMALL_INTEGER_EXT`. OTP's EXPORT_EXT decoder does
    /// not impose an upper bound beyond `is_small && arity >= 0`
    /// (external.c); the 255 cap reflects the `u8` storage, not OTP's
    /// decode path.
    pub arity: u8,
}

/// A compiled-fun reference, the `NEW_FUN_EXT` (112) shape.
///
/// All fields are wire-level; callers analysing fun semantics use
/// `module`, `index`, and `uniq` together as the canonical fun
/// identity.
///
/// `num_free` is derived from `free_vars.len()` and is not a
/// separate field: the encoder writes `free_vars.len() as u32` on
/// the wire; the decoder checks that the declared count matches the
/// number of free variables actually decoded. This eliminates the
/// inconsistency where a manually-constructed `NewFun` could carry
/// `num_free != free_vars.len()`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct NewFun {
    /// Size advertised by the encoded fun, including the size field itself.
    /// The decoder preserves it for inspection. The encoder computes the
    /// actual size from the emitted fields and captures.
    pub size: u32,
    /// Arity of the fun.
    pub arity: u8,
    /// 16-byte MD5 of the compiled fun body.
    pub uniq: [u8; 16],
    /// Index of the fun within its defining module.
    pub index: u32,
    /// Defining module's atom.
    pub module: Atom,
    /// Legacy index field (kept for round-trip parity).
    pub old_index: i32,
    /// Legacy uniq field (kept for round-trip parity).
    pub old_uniq: i32,
    /// Pid of the process that originally created the fun.
    pub pid: Pid,
    /// The captured free variables, in order. `num_free` on the wire
    /// is derived from `free_vars.len()` at encode time.
    pub free_vars: Vec<Term>,
}

impl NewFun {
    /// Number of captured free variables. Derived from
    /// `free_vars.len()`; always consistent with the slice.
    pub fn num_free(&self) -> u32 {
        self.free_vars.len() as u32
    }
}
