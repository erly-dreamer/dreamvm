//! Frame parser, item classifier, and streaming iterator.
//!
//! The framing is defined by `cover.erl::write/2`
//! in `lib/tools/src/cover.erl`:
//!
//! ```text
//! Bin = term_to_binary(Element, [compressed]),
//! case byte_size(Bin) of
//!     Size when Size > 255 ->
//!         SizeBin = term_to_binary({'$size', Size}),
//!         file:write(Fd, <<(byte_size(SizeBin)):8, SizeBin/binary, Bin/binary>>);
//!     Size ->
//!         file:write(Fd, <<Size:8, Bin/binary>>)
//! end.
//! ```
//!
//! The reader (`get_term/1`) inverts this:
//!
//! ```text
//! 1. Read 1 byte = Size1.
//! 2. Read Size1 bytes = Bin1; decode as ETF.
//! 3. If decoded term is {'$size', Size2}: read Size2 more bytes
//!    and decode again.
//! 4. Otherwise the first decode is the actual item.
//! ```

use erly_etf::{Sign, Term};
use erly_symbols::Atom;

use crate::cover::error::CoverError;
use crate::cover::types::{Bump, CoverData, CoverItem};

/// Parse `.coverdata` bytes into a fully-materialised [`CoverData`].
pub(crate) fn parse_bytes(bytes: &[u8]) -> Result<CoverData, CoverError> {
    let iter = parse_iter_bytes(bytes);
    let mut items = Vec::new();
    for result in iter {
        items.push(result?);
    }
    Ok(CoverData { path: None, items })
}

/// Build a streaming iterator over the framed items.
pub(crate) fn parse_iter_bytes(bytes: &[u8]) -> CoverItemIter<'_> {
    CoverItemIter {
        bytes,
        cursor: 0,
        item_index: 0,
        done: false,
    }
}

/// Streaming iterator over `.coverdata` items.
///
/// Yields one [`CoverItem`] per framed entry, or the first error.
/// Once an error is yielded the iterator stops; subsequent calls to
/// [`Iterator::next`] return `None`.
#[derive(Debug)]
pub struct CoverItemIter<'a> {
    bytes: &'a [u8],
    cursor: usize,
    item_index: usize,
    done: bool,
}

impl Iterator for CoverItemIter<'_> {
    type Item = Result<CoverItem, CoverError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        if self.cursor >= self.bytes.len() {
            // Clean EOF on a frame boundary.
            self.done = true;
            return None;
        }

        let result = self.read_one();
        if result.is_err() {
            self.done = true;
        }
        self.item_index += 1;
        Some(result)
    }
}

impl CoverItemIter<'_> {
    fn read_one(&mut self) -> Result<CoverItem, CoverError> {
        // Step 1: read the 1-byte size prefix.
        let prefix_offset = self.cursor;
        let size1 = match self.bytes.get(self.cursor) {
            Some(&b) => b as usize,
            None => {
                // The cursor-before-EOF check in `next` should have
                // caught this. Belt and suspenders.
                return Err(CoverError::Framing {
                    offset: prefix_offset,
                    detail: "unexpected EOF reading size prefix".to_string(),
                });
            }
        };
        self.cursor += 1;

        // Step 2: read Size1 bytes as Bin1 and decode.
        let bin1_start = self.cursor;
        let bin1_end = bin1_start
            .checked_add(size1)
            .ok_or_else(|| CoverError::Framing {
                offset: prefix_offset,
                detail: format!("size1 overflow: {size1}"),
            })?;
        if bin1_end > self.bytes.len() {
            return Err(CoverError::Framing {
                offset: prefix_offset,
                detail: format!(
                    "size1 = {size1} would read past EOF ({} bytes remain after prefix)",
                    self.bytes.len() - bin1_start
                ),
            });
        }
        let bin1 = &self.bytes[bin1_start..bin1_end];
        self.cursor = bin1_end;

        let term1 = erly_etf::decode_with_prefix(bin1).map_err(|source| CoverError::Etf {
            item_index: self.item_index,
            source,
        })?;

        // Step 3: check for {'$size', Size2} indirection.
        let item_term = match decode_size_indirection(&term1, prefix_offset)? {
            Some(size2) => {
                let bin2_start = self.cursor;
                let bin2_end =
                    bin2_start
                        .checked_add(size2)
                        .ok_or_else(|| CoverError::Framing {
                            offset: prefix_offset,
                            detail: format!("$size indirection size2 overflow: {size2}"),
                        })?;
                if bin2_end > self.bytes.len() {
                    return Err(CoverError::Framing {
                        offset: prefix_offset,
                        detail: format!(
                            "$size indirection: size2 = {size2} would read past EOF ({} bytes remain)",
                            self.bytes.len() - bin2_start
                        ),
                    });
                }
                let bin2 = &self.bytes[bin2_start..bin2_end];
                self.cursor = bin2_end;
                erly_etf::decode_with_prefix(bin2).map_err(|source| CoverError::Etf {
                    item_index: self.item_index,
                    source,
                })?
            }
            None => term1,
        };

        // Step 4: classify the decoded term.
        classify_item(item_term, self.item_index)
    }
}

/// Detect the `{'$size', N}` indirection wrapper. Returns `Some(N)`
/// when `term` is exactly that 2-tuple shape with `N` a non-negative
/// integer fitting `usize`; `None` otherwise.
///
/// The arity check has to be exact: we do not want to misclassify
/// a future cover-extension item that happens to start with the atom
/// `'$size'` followed by something else.
///
/// `prefix_offset` is the byte offset of the first-stage 1-byte
/// prefix in the input; threaded through so framing errors carry
/// a real, useful position.
fn decode_size_indirection(term: &Term, prefix_offset: usize) -> Result<Option<usize>, CoverError> {
    let elems = match term {
        Term::Tuple(v) if v.len() == 2 => v,
        _ => return Ok(None),
    };
    let Term::Atom(a) = &elems[0] else {
        return Ok(None);
    };
    if a.as_str() != "$size" {
        return Ok(None);
    }
    let n = term_to_usize(&elems[1]).ok_or_else(|| CoverError::Framing {
        offset: prefix_offset,
        detail: format!(
            "$size indirection: second element is not a non-negative integer: {:?}",
            elems[1]
        ),
    })?;
    Ok(Some(n))
}

/// Classify a decoded item term as a [`CoverItem`].
///
/// Two shapes are accepted:
/// - `{file, Module, FilePath}` (3-tuple)
/// - `{{bump, Module, Function, Arity, Clause, Line}, Count}` (the
///   on-the-wire form of `{#bump{...}, Count}`)
///
/// A third shape, `{Module, Clauses}`, was written by OTP 26's
/// `cover.erl::write_module_data/2` (backed by
/// `COLLECTION_CLAUSE_TABLE`) and removed in OTP 27. OTP 27+
/// `cover:import/1` itself crashes with `case_clause` on
/// OTP 26 files (`do_import_to_table/4` has no arm for the legacy
/// shape); the parser matches that decision and surfaces
/// [`CoverError::Otp26ClauseDataNotSupported`] when a 2-tuple has an
/// atom head and a proper list of five-field clause tuples (see
/// [`is_otp26_clause_shape`]). Detecting it before
/// [`decode_bump_pair`] runs avoids a misleading
/// `InvalidInteger { field: "bump.count", .. }` (the bump-pair
/// decoder would otherwise try to read the clauses list as a
/// non-negative integer count). An atom-led 2-tuple without that
/// shape is neither recognized shape and surfaces as
/// [`CoverError::InvalidItemShape`].
///
/// Everything else is an `InvalidItemShape` error.
fn classify_item(mut term: Term, item_index: usize) -> Result<CoverItem, CoverError> {
    let outer = match &mut term {
        Term::Tuple(v) => std::mem::take(v),
        other => {
            return Err(CoverError::InvalidItemShape {
                item_index,
                detail: format!("decoded term is not a tuple: {other:?}"),
            });
        }
    };

    match outer.len() {
        3 => decode_file_decl(outer, item_index),
        2 => {
            // The canonical bump-pair shape always has a tuple
            // (`{bump, M, F, A, C, L}`) as its first element. An atom
            // first element with a clauses *list* of five-field
            // tuples identifies the OTP 26 clause-data shape
            // (`{Module, Clauses}`; OTP-26 cover.erl wrote clause
            // rows `{Module, Function, Arity, Clause, Lines}` via
            // write_module_data/2); reject it with a typed error
            // rather than coercing the second element as a bump
            // count. An atom-led 2-tuple without that shape is
            // neither recognized shape and surfaces as the generic
            // invalid-item error instead of being labeled legacy
            // clause data.
            if is_otp26_clause_shape(&outer) {
                return Err(CoverError::Otp26ClauseDataNotSupported { item_index });
            }
            if matches!(outer.first(), Some(Term::Atom(_))) {
                return Err(CoverError::InvalidItemShape {
                    item_index,
                    detail: format!(
                        "2-tuple leads with atom but the second element ({:?}) is neither a clauses list nor a bump pair",
                        outer.get(1)
                    ),
                });
            }
            decode_bump_pair(outer, item_index)
        }
        n => Err(CoverError::InvalidItemShape {
            item_index,
            detail: format!("outer tuple arity {n} is neither 2 (bump) nor 3 (file)"),
        }),
    }
}

/// Whether a 2-tuple has the OTP 26 clause-data shape: an atom head
/// and a proper list of five-field clause tuples. OTP 26's
/// `cover.erl` collected clause rows
/// `{Module, Function, Arity, Clause, Lines}`
/// (OTP-26 cover.erl:1986-1991) and wrote them as `{Module, Clauses}`
/// through `write_module_data/2` (:3018-3026); OTP 27 removed the
/// write and the matching import case.
fn is_otp26_clause_shape(outer: &[Term]) -> bool {
    if !matches!(outer.first(), Some(Term::Atom(_))) {
        return false;
    }
    match outer.get(1) {
        // The proper empty clause list.
        Some(Term::Nil) => true,
        Some(Term::List { elements, tail }) => {
            matches!(tail.as_ref(), Term::Nil)
                && elements
                    .iter()
                    .all(|el| matches!(el, Term::Tuple(v) if v.len() == 5))
        }
        _ => false,
    }
}

fn decode_file_decl(mut outer: Vec<Term>, item_index: usize) -> Result<CoverItem, CoverError> {
    let path_term = outer.pop().expect("len == 3");
    let module_term = outer.pop().expect("len == 3");
    let tag_term = outer.pop().expect("len == 3");

    let tag = match &tag_term {
        Term::Atom(a) => a.clone(),
        other => {
            return Err(CoverError::InvalidItemShape {
                item_index,
                detail: format!("FileDecl tag is not an atom: {other:?}"),
            });
        }
    };
    if tag.as_str() != "file" {
        return Err(CoverError::InvalidItemShape {
            item_index,
            detail: format!("3-tuple tag is `{}`, expected `file`", tag.as_str()),
        });
    }

    let module = atom_or_invalid(module_term, "FileDecl module", item_index)?;
    let source_path = string_from_term(path_term).ok_or_else(|| CoverError::InvalidItemShape {
        item_index,
        detail: "FileDecl path is neither a string nor a list of bytes".to_string(),
    })?;

    Ok(CoverItem::FileDecl {
        module,
        source_path,
    })
}

fn decode_bump_pair(mut outer: Vec<Term>, item_index: usize) -> Result<CoverItem, CoverError> {
    let count_term = outer.pop().expect("len == 2");
    let mut bump_record = outer.pop().expect("len == 2");

    let count = term_to_u64(&count_term).ok_or_else(|| CoverError::InvalidInteger {
        field: "bump.count",
        detail: format!("not a non-negative u64-range integer: {count_term:?}"),
    })?;

    let inner = match &mut bump_record {
        Term::Tuple(v) => std::mem::take(v),
        other => {
            return Err(CoverError::InvalidItemShape {
                item_index,
                detail: format!("bump record is not a tuple: {other:?}"),
            });
        }
    };
    if inner.len() != 6 {
        return Err(CoverError::InvalidItemShape {
            item_index,
            detail: format!("bump record arity is {}, expected 6", inner.len()),
        });
    }
    let mut iter = inner.into_iter();
    let tag = iter.next().expect("len == 6");
    let module_term = iter.next().expect("len == 6");
    let function_term = iter.next().expect("len == 6");
    let arity_term = iter.next().expect("len == 6");
    let clause_term = iter.next().expect("len == 6");
    let line_term = iter.next().expect("len == 6");

    let tag_atom = match &tag {
        Term::Atom(a) => a.clone(),
        other => {
            return Err(CoverError::InvalidItemShape {
                item_index,
                detail: format!("bump record tag is not an atom: {other:?}"),
            });
        }
    };
    if tag_atom.as_str() != "bump" {
        return Err(CoverError::InvalidItemShape {
            item_index,
            detail: format!(
                "bump record tag is `{}`, expected `bump`",
                tag_atom.as_str()
            ),
        });
    }

    let module = atom_or_invalid(module_term, "bump.module", item_index)?;
    let function = atom_or_invalid(function_term, "bump.function", item_index)?;
    let arity = term_to_u32(&arity_term, "bump.arity")?;
    let clause = term_to_u32(&clause_term, "bump.clause")?;
    let line = term_to_u32(&line_term, "bump.line")?;

    Ok(CoverItem::Bump(Bump {
        module,
        function,
        arity,
        clause,
        line,
        count,
    }))
}

fn atom_or_invalid(term: Term, field: &str, item_index: usize) -> Result<Atom, CoverError> {
    match &term {
        Term::Atom(a) => Ok(a.clone()),
        other => Err(CoverError::InvalidItemShape {
            item_index,
            detail: format!("{field} is not an atom: {other:?}"),
        }),
    }
}

/// Decode an Erlang string-or-list-of-bytes term to a Rust `String`.
///
/// `STRING_EXT` (ETF tag 107) decodes in erly-etf to `Term::List` of
/// `Term::SmallInteger`; there is no `Term::String` variant. Paths
/// therefore arrive as `Term::Nil` (empty) or a proper `Term::List` of
/// small integers. Returns `None` on any other shape.
fn string_from_term(mut term: Term) -> Option<String> {
    match &mut term {
        Term::Binary(_) => None, // cover doesn't emit binaries here
        Term::Nil => Some(String::new()),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return None;
            }
            let mut s = String::with_capacity(elements.len());
            for elem in elements.iter() {
                let cp = match elem {
                    Term::SmallInteger(n) => u32::from(*n),
                    Term::Integer(n) if *n >= 0 => u32::try_from(*n).ok()?,
                    Term::Integer(_) => return None,
                    _ => return None,
                };
                s.push(char::from_u32(cp)?);
            }
            Some(s)
        }
        _ => None,
    }
}

/// Convert a numeric term to `u64`. Handles `SmallInteger`, `Integer`
/// (non-negative), and `BigInt` (positive, fits in 8 bytes).
fn term_to_u64(term: &Term) -> Option<u64> {
    match term {
        Term::SmallInteger(n) => Some(u64::from(*n)),
        Term::Integer(n) => u64::try_from(*n).ok(),
        Term::BigInt(b) => {
            if b.sign == Sign::Negative {
                return None;
            }
            if b.digits.len() > 8 {
                return None;
            }
            let mut val: u64 = 0;
            for (i, &byte) in b.digits.iter().enumerate() {
                val |= (u64::from(byte)) << (i * 8);
            }
            Some(val)
        }
        _ => None,
    }
}

/// Same as [`term_to_u64`] but coerces to `usize` (used for the
/// `$size` indirection length).
fn term_to_usize(term: &Term) -> Option<usize> {
    let n = term_to_u64(term)?;
    usize::try_from(n).ok()
}

/// Same as [`term_to_u64`] but bounded to `u32`. Returns
/// `CoverError::InvalidInteger` rather than `Option` so the caller
/// can attribute the failure to a named field.
fn term_to_u32(term: &Term, field: &'static str) -> Result<u32, CoverError> {
    let n = term_to_u64(term).ok_or_else(|| CoverError::InvalidInteger {
        field,
        detail: format!("not a non-negative integer: {term:?}"),
    })?;
    u32::try_from(n).map_err(|_| CoverError::InvalidInteger {
        field,
        detail: format!("value {n} exceeds u32::MAX"),
    })
}
