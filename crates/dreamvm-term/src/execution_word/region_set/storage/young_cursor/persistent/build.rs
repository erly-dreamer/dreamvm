//! Sequential construction events filled by the common iterative writer.

use super::*;
use std::cell::RefCell;

/// One pre-order construction event. Children follow in their declared order.
/// Borrowed payload bytes belong to the reader, independently of this heap.
#[doc(hidden)]
pub enum YoungBuildEvent<'bytes> {
    /// Canonical nil.
    Nil,
    /// A canonical Small integer.
    Small(i64),
    /// A canonical atom already admitted by the destination authority.
    Atom(crate::AtomIndex),
    /// One qualified immediate or previously completed value.
    Word(ExecutionWord),
    /// One finite float.
    Float(f64),
    /// Whole-byte payload copied into its final binary representation.
    Binary(&'bytes [u8]),
    /// Byte characters encoded as a proper list.
    String(&'bytes [u8]),
    /// Tuple fields follow in ascending ordinal order.
    Tuple(usize),
    /// List heads follow, then one tail, including for an empty prefix.
    List(usize),
}

/// Source of one synchronous construction transaction.
#[doc(hidden)]
pub trait YoungBuildSource {
    /// Read one event at its actual compound nesting depth.
    /// # Errors
    /// Rejects malformed input or refused source admission.
    fn next(&mut self, depth: u32) -> Result<YoungBuildEvent<'_>, YoungAllocError>;
}

pub(super) type BuildSource<'a> = &'a RefCell<dyn YoungBuildSource + 'a>;

struct SourceLoan<'a>(&'a mut dyn YoungBuildSource);
impl YoungBuildSource for SourceLoan<'_> {
    fn next(&mut self, depth: u32) -> Result<YoungBuildEvent<'_>, YoungAllocError> {
        self.0.next(depth)
    }
}

impl YoungCursor<'_> {
    /// Fill one complete pre-order value without staging its child words.
    ///
    /// The cursor owns unfinished fields and the fallible traversal stack.
    /// The reader supplies only the next event; no reservation handle escapes.
    /// # Errors
    /// A source rejection or capacity miss leaves the transaction unpublished.
    #[doc(hidden)]
    pub fn build_from_source(
        &mut self,
        source: &mut dyn YoungBuildSource,
    ) -> Result<ExecutionWord, YoungAllocError> {
        let source = RefCell::new(SourceLoan(source));
        self.copy_cursor_value(CopyValue::Build {
            source: &source,
            depth: 0,
        })
    }

    pub(super) fn begin_stream_build<'a>(
        &mut self,
        source: BuildSource<'a>,
        mut depth: u32,
    ) -> Result<CopyStep<'a>, YoungAllocError> {
        let mut reader = source.borrow_mut();
        let (destination, count) = loop {
            break match reader.next(depth)? {
                YoungBuildEvent::List(0) => {
                    depth = depth
                        .checked_add(1)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    continue;
                }
                YoungBuildEvent::Nil => return Ok(CopyStep::Value(ExecutionWord::nil())),
                YoungBuildEvent::Small(value) => return self.small(value).map(CopyStep::Value),
                YoungBuildEvent::Atom(atom) => {
                    return self
                        .owner
                        .atom_word(&atom)
                        .map(CopyStep::Value)
                        .map_err(invalid);
                }
                YoungBuildEvent::Word(word) => {
                    self.qualify(&[word])?;
                    return Ok(CopyStep::Value(word));
                }
                YoungBuildEvent::Float(value) => {
                    return self.alloc_float(value).map(CopyStep::Value);
                }
                YoungBuildEvent::Binary(bytes) => {
                    return self.alloc_heap_binary(bytes).map(CopyStep::Value);
                }
                YoungBuildEvent::String(bytes) => {
                    let mut tail = ExecutionWord::nil();
                    for byte in bytes.iter().rev() {
                        let head = self.small(i64::from(*byte))?;
                        tail = self.alloc_cons(head, tail)?;
                    }
                    return Ok(CopyStep::Value(tail));
                }
                YoungBuildEvent::Tuple(arity) => {
                    let word = self.alloc_tuple_with(arity, |_, _| Ok(ExecutionWord::nil()))?;
                    if arity == 0 {
                        return Ok(CopyStep::Value(word));
                    }
                    (
                        CopyDestination::Direct {
                            word,
                            first: self.fresh_copy_index(word)? + 1,
                        },
                        arity,
                    )
                }
                YoungBuildEvent::List(length) => {
                    let count = length
                        .checked_add(1)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    let mut root = ExecutionWord::nil();
                    let mut first = 0;
                    let mut previous = None;
                    for index in 0..length {
                        let word = self.alloc_cons(ExecutionWord::nil(), ExecutionWord::nil())?;
                        let start = self.fresh_copy_index(word)?;
                        if index == 0 {
                            root = word;
                            first = start;
                        }
                        if let Some(previous) = previous {
                            self.core_mut().young.words[previous + 1] =
                                ObjectStorageWord::execution(word);
                        }
                        previous = Some(start);
                    }
                    (
                        CopyDestination::List {
                            word: root,
                            first,
                            length,
                        },
                        count,
                    )
                }
            };
        };
        let depth = depth
            .checked_add(1)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        Ok(CopyStep::Frame(CopyFrame {
            children: CopyChildren::Build { source, depth },
            destination,
            count,
            next: 0,
        }))
    }
}
