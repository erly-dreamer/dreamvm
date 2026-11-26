//! Iterative destruction, cloning, equality and formatting for
//! [`TermValue`], plus the consuming extractors that let callers take
//! payloads out of owned values despite the `Drop` impl.
//!
//! The recursive variants (`Cons`, `Tuple`, `Map`) nest through `Box`
//! and `Vec`, so the compiler-generated drop glue and the derived
//! `Clone`, `PartialEq` and `Debug` impls recurse one Rust frame per
//! nesting level. A deeply nested owned `TermValue` would then overflow
//! the thread stack when dropped. The text-format reader never builds
//! those nested owned shapes -- it keeps composite terms as separately
//! addressed heap entries and leaves `HeapPointer` resolution to the
//! caller -- so the deep values these impls guard against come from
//! callers resolving pointers into owned subterms or from structured
//! inputs. The impls here walk the same shapes on explicit work stacks,
//! mirroring the `erly-etf` `Term` implementation that solved this for
//! ETF terms. Serde stays derived (recursive) and is out of scope here.

use std::fmt;

use crate::types::TermValue;

impl Drop for TermValue {
    fn drop(&mut self) {
        drain_term_value(self);
    }
}

impl Clone for TermValue {
    fn clone(&self) -> Self {
        clone_term_value(self)
    }
}

impl TermValue {
    /// Take the elements out of a tuple term without copying the
    /// subtrees.
    ///
    /// Return the tuple's elements, or hand the term back unchanged
    /// when it is not a `Tuple`.
    ///
    /// Because this type implements [`Drop`] for iterative destruction,
    /// moving fields out of an owned value does not compile; this
    /// method empties the elements out in place, so a caller holding an
    /// owned term gets them by value without a copy. The `Err` side
    /// carries the original term so fallthrough control flow keeps
    /// ownership without cloning.
    ///
    /// # Errors
    ///
    /// Returns `Err(self)` unchanged when `self` is not a [`TermValue::Tuple`].
    pub fn into_tuple(mut self) -> Result<Vec<TermValue>, TermValue> {
        match take_tuple(&mut self) {
            Some(elements) => Ok(elements),
            None => Err(self),
        }
    }

    /// Take the head and tail out of a cons cell without copying the
    /// subtrees.
    ///
    /// Same role as [`TermValue::into_tuple`]: the boxes are emptied in
    /// place and their contents returned by value, and a shape
    /// mismatch hands the original term back.
    ///
    /// # Errors
    ///
    /// Returns `Err(self)` unchanged when `self` is not a [`TermValue::Cons`].
    pub fn into_cons(mut self) -> Result<(TermValue, TermValue), TermValue> {
        match take_cons(&mut self) {
            Some(pair) => Ok(pair),
            None => Err(self),
        }
    }
}

fn take_tuple(term: &mut TermValue) -> Option<Vec<TermValue>> {
    let TermValue::Tuple(elements) = term else {
        return None;
    };
    Some(std::mem::take(elements))
}

fn take_cons(term: &mut TermValue) -> Option<(TermValue, TermValue)> {
    let TermValue::Cons(head, tail) = term else {
        return None;
    };
    Some((
        std::mem::replace(head.as_mut(), TermValue::Nil),
        std::mem::replace(tail.as_mut(), TermValue::Nil),
    ))
}

enum DropFrame {
    Terms(std::vec::IntoIter<TermValue>),
    Cons {
        head: Option<TermValue>,
        tail: Option<TermValue>,
    },
    Map {
        pairs: std::vec::IntoIter<(TermValue, TermValue)>,
        value: Option<TermValue>,
    },
}

impl DropFrame {
    fn next(&mut self) -> Option<TermValue> {
        match self {
            Self::Terms(terms) => terms.next(),
            Self::Cons { head, tail } => head.take().or_else(|| tail.take()),
            Self::Map { pairs, value } => {
                if let Some(value) = value.take() {
                    Some(value)
                } else {
                    let (key, next_value) = pairs.next()?;
                    *value = Some(next_value);
                    Some(key)
                }
            }
        }
    }
}

/// Move a cons child into an owning drop frame unless it is `Nil`.
///
/// `Nil` needs no destruction, so it stays in the shell: the shell's
/// field drop glue releases it as a leaf without another owning
/// continuation (and without growing this walk's frame vector).
fn take_drop_child(slot: &mut TermValue) -> Option<TermValue> {
    match slot {
        TermValue::Nil => None,
        _ => Some(std::mem::replace(slot, TermValue::Nil)),
    }
}

fn take_drop_frame(term: &mut TermValue) -> Option<DropFrame> {
    match term {
        TermValue::Cons(head, tail) => {
            let head = take_drop_child(head);
            let tail = take_drop_child(tail);
            (head.is_some() || tail.is_some()).then_some(DropFrame::Cons { head, tail })
        }
        TermValue::Tuple(elements) => Some(DropFrame::Terms(std::mem::take(elements).into_iter())),
        TermValue::Map(pairs) => Some(DropFrame::Map {
            pairs: std::mem::take(pairs).into_iter(),
            value: None,
        }),
        TermValue::Atom(_)
        | TermValue::SmallInt(_)
        | TermValue::BigInt(_)
        | TermValue::Float(_)
        | TermValue::Nil
        | TermValue::Pid { .. }
        | TermValue::Port { .. }
        | TermValue::Binary(_)
        | TermValue::ExternalFormat(_)
        | TermValue::HeapPointer(_)
        | TermValue::InfoString(_) => None,
    }
}

fn next_drop_child(frames: &mut Vec<DropFrame>) -> Option<TermValue> {
    while let Some(frame) = frames.last_mut() {
        if let Some(term) = frame.next() {
            return Some(term);
        }
        frames.pop();
    }
    None
}

fn descend_drop(term: &mut TermValue, frames: &mut Vec<DropFrame>) -> Option<TermValue> {
    let mut frame = take_drop_frame(term)?;
    let child = frame.next();
    if child.is_some() {
        frames.push(frame);
    }
    child
}

fn drain_term_value(term: &mut TermValue) {
    let mut frames = Vec::new();
    let mut current = descend_drop(term, &mut frames);

    while let Some(mut term) = current {
        current = descend_drop(&mut term, &mut frames).or_else(|| next_drop_child(&mut frames));
        // Every recursive field has been replaced or moved into an owning
        // continuation before `term` is dropped, so this invocation is shallow.
    }

    // On unwind, each frame still owns the original child allocation through
    // its IntoIter. Its remaining TermValues are independently safe to drop.
}

enum CloneFrame<'a> {
    Tuple {
        source: &'a [TermValue],
        next: usize,
        output: Vec<TermValue>,
    },
    Cons {
        head_source: &'a TermValue,
        tail_source: &'a TermValue,
        next: usize,
        head: Option<TermValue>,
        tail: Option<TermValue>,
    },
    Map {
        source: &'a [(TermValue, TermValue)],
        next: usize,
        key: Option<TermValue>,
        output: Vec<(TermValue, TermValue)>,
    },
}

impl<'a> CloneFrame<'a> {
    fn new(term: &'a TermValue) -> Self {
        match term {
            TermValue::Tuple(source) => Self::Tuple {
                source,
                next: 0,
                output: Vec::with_capacity(source.len()),
            },
            TermValue::Cons(head_source, tail_source) => Self::Cons {
                head_source,
                tail_source,
                next: 0,
                head: None,
                tail: None,
            },
            TermValue::Map(source) => Self::Map {
                source,
                next: 0,
                key: None,
                output: Vec::with_capacity(source.len()),
            },
            _ => unreachable!("clone frames are only created for compound terms"),
        }
    }

    fn next_source(&mut self) -> Option<&'a TermValue> {
        match self {
            Self::Tuple { source, next, .. } => {
                let term = source.get(*next)?;
                *next += 1;
                Some(term)
            }
            Self::Cons {
                head_source,
                tail_source,
                next,
                ..
            } => {
                let source = match *next {
                    0 => {
                        *next = 1;
                        head_source
                    }
                    1 => {
                        *next = 2;
                        tail_source
                    }
                    _ => return None,
                };
                Some(source)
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
        }
    }

    fn accept(&mut self, term: TermValue) {
        match self {
            Self::Tuple { output, .. } => output.push(term),
            Self::Cons { head, tail, .. } => {
                if head.is_none() {
                    *head = Some(term);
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
        }
    }

    fn finish(self) -> TermValue {
        match self {
            Self::Tuple { source, output, .. } => {
                debug_assert_eq!(output.len(), source.len());
                TermValue::Tuple(output)
            }
            Self::Cons { head, tail, .. } => TermValue::Cons(
                Box::new(head.expect("clone continuation visits the cons head")),
                Box::new(tail.expect("clone continuation visits the cons tail")),
            ),
            Self::Map {
                source,
                key,
                output,
                ..
            } => {
                debug_assert!(key.is_none());
                debug_assert_eq!(output.len(), source.len());
                TermValue::Map(output)
            }
        }
    }
}

fn clone_term_value(term: &TermValue) -> TermValue {
    if let Some(cloned) = clone_leaf(term) {
        return cloned;
    }

    // Frames borrow the unchanged source and own only already-cloned pieces of
    // their eventual output node. If cloning or allocation unwinds, the source
    // remains intact and those partial TermValues use the iterative destructor.
    let mut frames = Vec::new();
    let mut current = term;

    loop {
        let mut completed = if let Some(cloned) = clone_leaf(current) {
            cloned
        } else {
            let mut frame = CloneFrame::new(current);
            if let Some(child) = frame.next_source() {
                frames.push(frame);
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

fn clone_leaf(term: &TermValue) -> Option<TermValue> {
    Some(match term {
        TermValue::Atom(value) => TermValue::Atom(value.clone()),
        TermValue::SmallInt(value) => TermValue::SmallInt(*value),
        TermValue::BigInt(value) => TermValue::BigInt(value.clone()),
        TermValue::Float(value) => TermValue::Float(value.clone()),
        TermValue::Nil => TermValue::Nil,
        TermValue::Pid { node, id, serial } => TermValue::Pid {
            node: *node,
            id: *id,
            serial: *serial,
        },
        TermValue::Port { node, id } => TermValue::Port {
            node: *node,
            id: *id,
        },
        TermValue::Binary(value) => TermValue::Binary(value.clone()),
        TermValue::ExternalFormat(value) => TermValue::ExternalFormat(value.clone()),
        TermValue::HeapPointer(value) => TermValue::HeapPointer(*value),
        TermValue::InfoString(value) => TermValue::InfoString(value.clone()),
        TermValue::Cons(..) | TermValue::Tuple(_) | TermValue::Map(_) => return None,
    })
}

impl PartialEq for TermValue {
    fn eq(&self, other: &Self) -> bool {
        term_values_equal(self, other)
    }
}

enum EqFrame<'a> {
    Terms {
        left: &'a [TermValue],
        right: &'a [TermValue],
        next: usize,
    },
    Cons {
        left_head: &'a TermValue,
        left_tail: &'a TermValue,
        right_head: &'a TermValue,
        right_tail: &'a TermValue,
        next: usize,
    },
    Map {
        left: &'a [(TermValue, TermValue)],
        right: &'a [(TermValue, TermValue)],
        next: usize,
        value: bool,
    },
}

enum EqStep<'a> {
    Pair(&'a TermValue, &'a TermValue),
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
            Self::Cons {
                left_head,
                left_tail,
                right_head,
                right_tail,
                next,
            } => {
                let (left, right) = match *next {
                    0 => (*left_head, *right_head),
                    1 => (*left_tail, *right_tail),
                    _ => return EqStep::Done,
                };
                *next += 1;
                EqStep::Pair(left, right)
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

fn term_values_equal(left: &TermValue, right: &TermValue) -> bool {
    let mut frames = Vec::new();
    let mut current = Some((left, right));

    while let Some((left, right)) = current {
        let equal = match (left, right) {
            (TermValue::Atom(left), TermValue::Atom(right)) => left == right,
            (TermValue::SmallInt(left), TermValue::SmallInt(right)) => left == right,
            (TermValue::BigInt(left), TermValue::BigInt(right)) => left == right,
            (TermValue::Float(left), TermValue::Float(right)) => left == right,
            (TermValue::Nil, TermValue::Nil) => true,
            (TermValue::Cons(left_head, left_tail), TermValue::Cons(right_head, right_tail)) => {
                frames.push(EqFrame::Cons {
                    left_head,
                    left_tail,
                    right_head,
                    right_tail,
                    next: 0,
                });
                true
            }
            (TermValue::Tuple(left), TermValue::Tuple(right)) => {
                if left.len() != right.len() {
                    false
                } else if left.is_empty() {
                    // Empty containers have no descendants to compare, so
                    // they need no continuation.
                    true
                } else {
                    frames.push(EqFrame::Terms {
                        left,
                        right,
                        next: 0,
                    });
                    true
                }
            }
            (TermValue::Map(left), TermValue::Map(right)) => {
                if left.len() != right.len() {
                    false
                } else if left.is_empty() {
                    true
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
            (
                TermValue::Pid {
                    node: left_node,
                    id: left_id,
                    serial: left_serial,
                },
                TermValue::Pid {
                    node: right_node,
                    id: right_id,
                    serial: right_serial,
                },
            ) => left_node == right_node && left_id == right_id && left_serial == right_serial,
            (
                TermValue::Port {
                    node: left_node,
                    id: left_id,
                },
                TermValue::Port {
                    node: right_node,
                    id: right_id,
                },
            ) => left_node == right_node && left_id == right_id,
            (TermValue::Binary(left), TermValue::Binary(right)) => left == right,
            (TermValue::ExternalFormat(left), TermValue::ExternalFormat(right)) => left == right,
            (TermValue::HeapPointer(left), TermValue::HeapPointer(right)) => left == right,
            (TermValue::InfoString(left), TermValue::InfoString(right)) => left == right,
            _ => false,
        };

        if !equal {
            return false;
        }
        current = match next_eq_pair(&mut frames) {
            EqStep::Pair(left, right) => Some((left, right)),
            EqStep::Done => None,
        };
    }

    true
}

impl fmt::Debug for TermValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        format_term_value(self, f)
    }
}

enum DebugFrame<'a> {
    Cons {
        head: &'a TermValue,
        tail: &'a TermValue,
        next: usize,
    },
    Tuple {
        elements: &'a [TermValue],
        next: usize,
    },
    Map {
        pairs: &'a [(TermValue, TermValue)],
        next: usize,
        phase: PairPhase,
    },
}

#[derive(Clone, Copy)]
enum PairPhase {
    Key,
    Value,
    Close,
}

impl<'a> DebugFrame<'a> {
    fn next_child(
        &mut self,
        f: &mut fmt::Formatter<'_>,
    ) -> Result<Option<&'a TermValue>, fmt::Error> {
        match self {
            Self::Cons { head, tail, next } => match *next {
                0 => {
                    *next = 1;
                    Ok(Some(*head))
                }
                1 => {
                    *next = 2;
                    f.write_str(", ")?;
                    Ok(Some(*tail))
                }
                _ => {
                    f.write_str(")")?;
                    Ok(None)
                }
            },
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
        }
    }
}

fn write_compact_debug<T: fmt::Debug + ?Sized>(
    f: &mut fmt::Formatter<'_>,
    value: &T,
) -> fmt::Result {
    // A nested formatting argument has its own flags. In particular, it keeps
    // leaf carriers compact when the outer TermValue was requested with `{:#?}`.
    write!(f, "{value:?}")
}

fn begin_debug_term<'a>(
    term: &'a TermValue,
    f: &mut fmt::Formatter<'_>,
) -> Result<Option<DebugFrame<'a>>, fmt::Error> {
    match term {
        TermValue::Atom(value) => {
            f.write_str("Atom(")?;
            write_compact_debug(f, value)?;
            f.write_str(")")?;
            Ok(None)
        }
        TermValue::SmallInt(value) => {
            f.write_str("SmallInt(")?;
            write_compact_debug(f, value)?;
            f.write_str(")")?;
            Ok(None)
        }
        TermValue::BigInt(value) => {
            f.write_str("BigInt(")?;
            write_compact_debug(f, value)?;
            f.write_str(")")?;
            Ok(None)
        }
        TermValue::Float(value) => {
            f.write_str("Float(")?;
            write_compact_debug(f, value)?;
            f.write_str(")")?;
            Ok(None)
        }
        TermValue::Nil => {
            f.write_str("Nil")?;
            Ok(None)
        }
        TermValue::Cons(head, tail) => {
            f.write_str("Cons(")?;
            Ok(Some(DebugFrame::Cons {
                head,
                tail,
                next: 0,
            }))
        }
        TermValue::Tuple(elements) => {
            f.write_str("Tuple([")?;
            Ok(Some(DebugFrame::Tuple { elements, next: 0 }))
        }
        TermValue::Map(pairs) => {
            f.write_str("Map([")?;
            Ok(Some(DebugFrame::Map {
                pairs,
                next: 0,
                phase: PairPhase::Key,
            }))
        }
        TermValue::Pid { node, id, serial } => {
            f.write_str("Pid { node: ")?;
            write_compact_debug(f, node)?;
            f.write_str(", id: ")?;
            write_compact_debug(f, id)?;
            f.write_str(", serial: ")?;
            write_compact_debug(f, serial)?;
            f.write_str(" }")?;
            Ok(None)
        }
        TermValue::Port { node, id } => {
            f.write_str("Port { node: ")?;
            write_compact_debug(f, node)?;
            f.write_str(", id: ")?;
            write_compact_debug(f, id)?;
            f.write_str(" }")?;
            Ok(None)
        }
        TermValue::Binary(value) => {
            f.write_str("Binary(")?;
            write_compact_debug(f, value)?;
            f.write_str(")")?;
            Ok(None)
        }
        TermValue::ExternalFormat(value) => {
            f.write_str("ExternalFormat(")?;
            write_compact_debug(f, value)?;
            f.write_str(")")?;
            Ok(None)
        }
        TermValue::HeapPointer(value) => {
            f.write_str("HeapPointer(")?;
            write_compact_debug(f, value)?;
            f.write_str(")")?;
            Ok(None)
        }
        TermValue::InfoString(value) => {
            f.write_str("InfoString(")?;
            write_compact_debug(f, value)?;
            f.write_str(")")?;
            Ok(None)
        }
    }
}

fn format_term_value(root: &TermValue, f: &mut fmt::Formatter<'_>) -> fmt::Result {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn into_tuple_moves_the_elements() {
        let elements = vec![TermValue::Atom("k".to_string()), TermValue::Nil];
        let term = TermValue::Tuple(elements.clone());
        assert_eq!(term.into_tuple(), Ok(elements));
    }

    #[test]
    fn into_tuple_wrong_shape_hands_the_term_back() {
        let term = TermValue::Atom("x".to_string());
        assert_eq!(term.into_tuple(), Err(TermValue::Atom("x".to_string())));
    }

    #[test]
    fn into_cons_moves_head_and_tail() {
        let term = TermValue::Cons(Box::new(TermValue::SmallInt(1)), Box::new(TermValue::Nil));
        assert_eq!(
            term.into_cons(),
            Ok((TermValue::SmallInt(1), TermValue::Nil))
        );
    }

    #[test]
    fn into_cons_wrong_shape_hands_the_term_back() {
        let term = TermValue::Tuple(vec![]);
        assert_eq!(term.into_cons(), Err(TermValue::Tuple(vec![])));
    }
}
