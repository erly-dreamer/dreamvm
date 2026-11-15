//! Iterative destruction and cloning for [`TermValue`].
//!
//! The recursive variants (`Cons`, `Tuple`, `Map`) nest through `Box`
//! and `Vec`, so the compiler-generated drop glue, `Clone` and (in the
//! sibling trait impls) equality and formatting recurse one Rust frame
//! per nesting level. A crafted or genuinely deep crash dump then
//! overflows the thread stack and aborts the process. The impls here
//! walk the same shapes on explicit work stacks, mirroring the
//! `erly-etf` `Term` implementation that solved this for ETF terms.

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

fn take_drop_frame(term: &mut TermValue) -> Option<DropFrame> {
    match term {
        TermValue::Cons(head, tail) => Some(DropFrame::Cons {
            head: Some(std::mem::replace(head.as_mut(), TermValue::Nil)),
            tail: Some(std::mem::replace(tail.as_mut(), TermValue::Nil)),
        }),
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
