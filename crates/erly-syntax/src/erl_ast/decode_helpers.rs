//! `pub(crate)` helper utilities shared across every form / expression
//! parser.  Nothing in here is part of the public surface.

use erly_etf::Term;
use erly_symbols::Atom;

use crate::erl_ast::anno::{Anno, AnnoError, EndLocation};
use crate::erl_ast::error::{ParseError, TermDescription};
use crate::erl_ast::expr::{RecordFieldInitName, RecordName};

// ---------------------------------------------------------------------------
// Term shape summary
// ---------------------------------------------------------------------------

/// Return a compact description of a term's top-level shape.  Used in
/// error messages so we don't embed the full term.
pub(crate) fn describe(term: &Term) -> TermDescription {
    match term {
        Term::Atom(a) => TermDescription::Atom(a.as_str().to_owned()),
        Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_) => TermDescription::Integer,
        Term::Float(_) => TermDescription::Float,
        Term::Tuple(elems) => TermDescription::Tuple { arity: elems.len() },
        Term::List { elements, .. } => TermDescription::List {
            length: elements.len(),
        },
        Term::Nil => TermDescription::Nil,
        Term::Map(pairs) => TermDescription::Map {
            entries: pairs.len(),
        },
        Term::NativeRecord(record) => TermDescription::NativeRecord {
            fields: record.fields.len(),
        },
        Term::Binary(b) => TermDescription::Binary { bytes: b.len() },
        Term::BitBinary(bb) => TermDescription::BitBinary {
            bytes: bb.bytes().len(),
            bits_in_last_byte: bb.bits_in_last_byte(),
        },
        Term::Pid(_) => TermDescription::Pid,
        Term::Port(_) => TermDescription::Port,
        Term::Reference(_) => TermDescription::Reference,
        Term::Export(_) => TermDescription::Export,
        Term::NewFun(_) => TermDescription::NewFun,
    }
}

// ---------------------------------------------------------------------------
// Scalar extractors
// ---------------------------------------------------------------------------

/// Consume a term and return the atom, or `ParseError::ExpectedAtom`.
///
/// The atom is cloned because `Term` carries a custom `Drop` impl, so
/// its fields cannot be partially moved out; the clone is one `Arc`
/// refcount bump.
pub(crate) fn expect_atom(term: Term) -> Result<Atom, ParseError> {
    match &term {
        Term::Atom(a) => Ok(a.clone()),
        other => Err(ParseError::ExpectedAtom {
            got: describe(other),
        }),
    }
}

/// Borrow a term and return its integer value as `i64`, or
/// `ParseError::ExpectedInteger`. `BigInt` values that exceed `i64`
/// surface as `ParseError::BadIntegerWidth` rather than
/// `ExpectedInteger`; a big integer is still an integer, but the
/// caller asked for a narrower width than it carries.
pub(crate) fn expect_integer_i64(term: &Term, context: &'static str) -> Result<i64, ParseError> {
    match term {
        Term::SmallInteger(n) => Ok(i64::from(*n)),
        Term::Integer(n) => Ok(i64::from(*n)),
        Term::BigInt(big) => {
            // Reconstruct the magnitude from little-endian base-256 digits
            // and check it fits. `checked_shl` only guards the shift count,
            // so the accumulation itself must detect magnitude overflow;
            // an oversized value must surface as `BadIntegerWidth`, never
            // as a silently wrapped result.
            let significant = big
                .digits
                .iter()
                .rposition(|&d| d != 0)
                .map_or(0, |i| i + 1);
            let mut mag: u128 = 0;
            for (i, digit) in big.digits[..significant].iter().enumerate() {
                let shifted = u128::from(*digit)
                    .checked_shl((i * 8) as u32)
                    .ok_or_else(|| make_bad_width(context))?;
                mag = mag
                    .checked_add(shifted)
                    .ok_or_else(|| make_bad_width(context))?;
            }
            // Bound the magnitude before applying the sign so the
            // negation is total and the narrowing below cannot miss.
            let fits = match big.sign {
                erly_etf::Sign::Negative => mag <= (i64::MAX as u128) + 1,
                erly_etf::Sign::Positive => mag <= i64::MAX as u128,
            };
            if !fits {
                return Err(make_bad_width(context));
            }
            let acc = match big.sign {
                erly_etf::Sign::Negative => -(mag as i128),
                erly_etf::Sign::Positive => mag as i128,
            };
            i64::try_from(acc).map_err(|_| make_bad_width(context))
        }
        other => Err(ParseError::ExpectedInteger {
            got: describe(other),
        }),
    }
}

/// Construct a `BadIntegerWidth` for a position that overflowed during
/// magnitude reconstruction.
fn make_bad_width(context: &'static str) -> ParseError {
    ParseError::BadIntegerWidth { context }
}

/// Borrow a term and return its value as `u32` (for arity, line, etc.).
/// Returns `ParseError::BadIntegerWidth` on overflow.
pub(crate) fn expect_u32_arity(term: &Term, context: &'static str) -> Result<u32, ParseError> {
    let n = expect_integer_i64(term, context)?;
    u32::try_from(n).map_err(|_| ParseError::BadIntegerWidth { context })
}

/// Owning cursor over tuple fields whose total arity was already validated.
pub(crate) struct TupleFields(std::vec::IntoIter<Term>);

impl TupleFields {
    pub(crate) fn from_iter(fields: std::vec::IntoIter<Term>) -> Self {
        Self(fields)
    }

    /// Consume the next field.
    ///
    /// Tuple helpers validate exact arity before constructing this cursor, so
    /// callers consume a statically known number of fields.
    pub(crate) fn next_field(&mut self) -> Term {
        self.next()
            .expect("validated tuple contains the next field")
    }
}

impl Iterator for TupleFields {
    type Item = Term;

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl ExactSizeIterator for TupleFields {}

/// Consume an untagged tuple of a known arity, returning its elements.
///
/// Distinguishes "not a tuple" (`ExpectedTuple`) from "tuple of the
/// wrong size" (`WrongArity { form, .. }`); both have happened in
/// review and conflating them gives confusing error messages.
pub(crate) fn expect_tuple_arity(
    mut term: Term,
    expected_arity: usize,
    form: &'static str,
) -> Result<TupleFields, ParseError> {
    match &mut term {
        Term::Tuple(elems) => {
            if elems.len() != expected_arity {
                Err(ParseError::WrongArity {
                    expected: expected_arity,
                    expected_alt: None,
                    got: elems.len(),
                    form,
                })
            } else {
                Ok(TupleFields::from_iter(std::mem::take(elems).into_iter()))
            }
        }
        other => Err(ParseError::ExpectedTuple {
            got: describe(other),
        }),
    }
}

/// Consume a term and produce a UTF-8 `String`.
///
/// Accepted shapes:
/// - `Term::Binary`: decoded as UTF-8 bytes.
/// - `Term::List` (proper) of `SmallInteger` / `Integer(>=0)` codepoints.
/// - `Term::Nil`: empty string.
///
/// Returns `ParseError::ExpectedString` on any shape mismatch or invalid
/// UTF-8 binary; a charlist carrying an integer that is not a Unicode
/// scalar surfaces as `ParseError::InvalidCodepoint` instead.
pub(crate) fn expect_string(mut term: Term) -> Result<String, ParseError> {
    match &mut term {
        Term::Binary(bytes) => String::from_utf8(std::mem::take(bytes)).map_err(|e| {
            let len = e.as_bytes().len();
            ParseError::ExpectedString {
                got: TermDescription::Binary { bytes: len },
            }
        }),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(ParseError::ExpectedString {
                    got: TermDescription::List {
                        length: elements.len(),
                    },
                });
            }
            let mut result = String::with_capacity(elements.len());
            for elem in elements.iter() {
                let raw: u32 = match elem {
                    // SmallInteger is u8 (0..=255); always fits u32.
                    Term::SmallInteger(n) => u32::from(*n),
                    // Integer is i32; the >= 0 guard makes the u32 cast lossless.
                    Term::Integer(n) if *n >= 0 => *n as u32,
                    other => {
                        return Err(ParseError::ExpectedString {
                            got: describe(other),
                        });
                    }
                };
                let c = char::from_u32(raw).ok_or(ParseError::InvalidCodepoint { value: raw })?;
                result.push(c);
            }
            Ok(result)
        }
        Term::Nil => Ok(String::new()),
        other => Err(ParseError::ExpectedString {
            got: describe(other),
        }),
    }
}

/// Consume a `Term::List` (proper) or `Term::Nil` and return the
/// elements as a `Vec<Term>`.  Rejects improper lists with
/// `ParseError::ExpectedList`.
pub(crate) fn expect_list_proper(mut term: Term) -> Result<Vec<Term>, ParseError> {
    match &mut term {
        Term::Nil => Ok(Vec::new()),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(ParseError::ExpectedList {
                    got: TermDescription::List {
                        length: elements.len(),
                    },
                });
            }
            Ok(std::mem::take(elements))
        }
        other => Err(ParseError::ExpectedList {
            got: describe(other),
        }),
    }
}

// ---------------------------------------------------------------------------
// Atom-name wrapper
// ---------------------------------------------------------------------------

/// Extract the atom name from a `{atom, ANNO, Name}` or `{var, ANNO, '_'}` term.
///
/// Used wherever the absform wraps a bare name in an `atom` expression
/// node rather than using an untagged atom: record field names in
/// declaration defaults and field-access forms, record names in
/// `record_index`, native-record module/name positions, and similar
/// positions.
///
/// OTP also emits `{var, ANNO, '_'}` for the wildcard field position in
/// `record_field` init forms (`#r{_ = P}`), per `erl_parse.yrl` line 490
/// and confirmed by `erl_lint.erl` line 3690. Field *initialisers* must
/// keep that shape distinct from a field named `'_'`, so they go through
/// [`parse_record_field_init_name`] instead; this helper maps the var
/// shape onto the `_` atom unchanged for the atom-only positions.
///
/// A `{var, ANNO, Name}` whose `Name` is not `_` reports
/// [`ParseError::ExpectedWildcard`] naming the variable.
pub(crate) fn parse_atom_name_term(term: Term) -> Result<Atom, ParseError> {
    let mut elems = expect_tuple_arity(term, 3, "atom or var")?;
    let tag = expect_atom(elems.next_field())?;
    match tag.as_str() {
        "atom" => {
            elems.next_field(); // discard ANNO
            expect_atom(elems.next_field())
        }
        "var" => {
            elems.next_field(); // discard ANNO
            let name = expect_atom(elems.next_field())?;
            if name.as_str() != "_" {
                // Only the wildcard var is valid in a name position.
                return Err(ParseError::ExpectedWildcard { got: name });
            }
            Ok(name)
        }
        _ => Err(ParseError::UnknownFormTag { tag }),
    }
}

/// Extract a record field initialiser's target: `{atom, ANNO, Name}` for
/// a named field, or `{var, ANNO, '_'}` for the multi-field wildcard.
///
/// The two shapes are distinct grammar roles (`erl_parse.yrl`
/// `record_field -> atom '=' expr` vs `record_field -> var '=' expr`),
/// and `erl_lint` expands the wildcard over the record's remaining
/// fields while a field named `'_'` is an ordinary declared field. The
/// AST keeps the distinction so printing a wildcard does not turn it
/// into a quoted atom field.
///
/// A `{var, ANNO, Name}` whose `Name` is not `_` reports
/// [`ParseError::ExpectedWildcard`] naming the variable.
pub(crate) fn parse_record_field_init_name(term: Term) -> Result<RecordFieldInitName, ParseError> {
    let mut elems = expect_tuple_arity(term, 3, "atom or var")?;
    let tag = expect_atom(elems.next_field())?;
    match tag.as_str() {
        "atom" => {
            elems.next_field(); // discard ANNO
            Ok(RecordFieldInitName::Named(expect_atom(elems.next_field())?))
        }
        "var" => {
            elems.next_field(); // discard ANNO
            let name = expect_atom(elems.next_field())?;
            if name.as_str() != "_" {
                // Only the wildcard var is valid in a name position.
                return Err(ParseError::ExpectedWildcard { got: name });
            }
            Ok(RecordFieldInitName::Wildcard)
        }
        _ => Err(ParseError::UnknownFormTag { tag }),
    }
}

/// Extract a record identity from OTP 29 record-name positions.
///
/// Accepted abstract forms:
/// - `Name`
/// - `{Module, Name}`
/// - `[]`
///
/// Any other shape reports [`ParseError::ExpectedRecordName`] naming
/// the rejected term's top-level shape; tuples of the wrong arity
/// report `ParseError::WrongArity` with form `record_name`.
pub(crate) fn parse_record_name_term(mut term: Term) -> Result<RecordName, ParseError> {
    // Matched by reference with a clone: `Term` has a custom `Drop`
    // impl, so the name atom cannot be moved out of the matched enum.
    match &mut term {
        Term::Atom(name) => Ok(RecordName::Local { name: name.clone() }),
        Term::Tuple(parts) => {
            if parts.len() != 2 {
                return Err(ParseError::WrongArity {
                    expected: 2,
                    expected_alt: None,
                    got: parts.len(),
                    form: "record_name",
                });
            }
            let mut parts = std::mem::take(parts).into_iter();
            let module = expect_atom(parts.next().expect("record module field"))?;
            let name = expect_atom(parts.next().expect("record name field"))?;
            Ok(RecordName::Remote { module, name })
        }
        Term::Nil => Ok(RecordName::Wildcard),
        other => Err(ParseError::ExpectedRecordName {
            got: describe(other),
        }),
    }
}

// ---------------------------------------------------------------------------
// Tuple helpers
// ---------------------------------------------------------------------------

/// Return a reference to the first element of a tuple as an `Atom`, if and
/// only if the term is a non-empty tuple whose head is an atom.
pub(crate) fn tuple_tag(term: &Term) -> Option<&Atom> {
    if let Term::Tuple(elems) = term
        && let Some(Term::Atom(a)) = elems.first()
    {
        return Some(a);
    }
    None
}

/// Consume a tuple, verify its first element is an atom matching
/// `expected_tag`, verify total element count equals `expected_arity`, and
/// return the remaining elements (tag stripped).
///
/// Error map (checked in this order):
/// - Not a tuple                     -> `ParseError::ExpectedTuple`
/// - Empty tuple                     -> `ParseError::ExpectedTuple`
/// - First element not an atom       -> `ParseError::ExpectedAtom`
/// - Tag atom doesn't match          -> `ParseError::UnknownFormTag`
/// - Wrong element count             -> `ParseError::WrongArity`
pub(crate) fn expect_tagged_tuple(
    mut term: Term,
    expected_tag: &'static str,
    expected_arity: usize,
) -> Result<TupleFields, ParseError> {
    match &mut term {
        Term::Tuple(elems) => {
            match elems.first() {
                Some(Term::Atom(a)) if a.as_str() == expected_tag => {}
                Some(Term::Atom(a)) => {
                    let tag = a.clone();
                    return Err(ParseError::UnknownFormTag { tag });
                }
                Some(other) => {
                    return Err(ParseError::ExpectedAtom {
                        got: describe(other),
                    });
                }
                None => {
                    return Err(ParseError::ExpectedTuple {
                        got: TermDescription::Tuple { arity: 0 },
                    });
                }
            }
            if elems.len() != expected_arity {
                return Err(ParseError::WrongArity {
                    expected: expected_arity,
                    expected_alt: None,
                    got: elems.len(),
                    form: expected_tag,
                });
            }
            let mut fields = std::mem::take(elems).into_iter();
            let _ = fields.next();
            Ok(TupleFields::from_iter(fields))
        }
        other => Err(ParseError::ExpectedTuple {
            got: describe(other),
        }),
    }
}

// ---------------------------------------------------------------------------
// ANNO decoder
// ---------------------------------------------------------------------------

/// Decode an absform ANNO term into an [`Anno`].
///
/// Handles the three shapes `erl_anno:from_term/1` emits:
/// - A bare integer (line number).
/// - A `{Line, Column}` 2-tuple.
/// - A property list of `{atom_key, value}` 2-tuples.
pub(crate) fn decode_anno(term: Term) -> Result<Anno, ParseError> {
    match &term {
        Term::SmallInteger(n) => decode_anno_line(i64::from(*n)).map(Anno::new),
        Term::Integer(n) => decode_anno_line(i64::from(*n)).map(Anno::new),
        Term::BigInt(_) => decode_anno_line(expect_integer_i64(&term, "line")?).map(Anno::new),
        Term::Tuple(elems) if elems.len() == 2 => {
            let elems = expect_tuple_arity(term, 2, "annotation")?;
            let mut it = elems.into_iter();
            let line = decode_anno_line_term(it.next().unwrap())?;
            let col = decode_anno_column_term(it.next().unwrap())?;
            Ok(Anno::new(line).with_column(col))
        }
        Term::List { .. } | Term::Nil => {
            // An improper list is an unrecognised annotation shape, not
            // a generic list error: report it through the annotation
            // error like every other malformed ANNO shape.
            let pairs = expect_list_proper(term).map_err(|_| ParseError::BadAnnotation {
                source: AnnoError::UnrecognisedShape,
            })?;
            decode_anno_proplist(pairs)
        }
        _ => Err(ParseError::BadAnnotation {
            source: AnnoError::UnrecognisedShape,
        }),
    }
}

/// Validate a line number value: must be non-negative and fit in `u32`.
fn decode_anno_line(value: i64) -> Result<u32, ParseError> {
    if value < 0 {
        return Err(ParseError::BadAnnotation {
            source: AnnoError::NegativeLine { value },
        });
    }
    u32::try_from(value).map_err(|_| ParseError::BadAnnotation {
        source: AnnoError::LineOutOfRange { value },
    })
}

/// Extract a line number from an integer-shaped term.
fn decode_anno_line_term(term: Term) -> Result<u32, ParseError> {
    let value = match &term {
        Term::SmallInteger(n) => i64::from(*n),
        Term::Integer(n) => i64::from(*n),
        Term::BigInt(_) => expect_integer_i64(&term, "line")?,
        _ => {
            return Err(ParseError::BadAnnotation {
                source: AnnoError::BadProperty { key: "line" },
            });
        }
    };
    decode_anno_line(value)
}

/// Extract a column number from an integer-shaped term; columns are
/// positive integers per `erl_anno`.
fn decode_anno_column_term(term: Term) -> Result<u32, ParseError> {
    let value = match &term {
        Term::SmallInteger(n) => i64::from(*n),
        Term::Integer(n) => i64::from(*n),
        Term::BigInt(_) => expect_integer_i64(&term, "column")?,
        _ => {
            return Err(ParseError::BadAnnotation {
                source: AnnoError::BadProperty { key: "column" },
            });
        }
    };
    decode_anno_column(value)
}

/// Validate a column value: must be positive and fit in `u32`.
fn decode_anno_column(value: i64) -> Result<u32, ParseError> {
    if value <= 0 {
        return Err(ParseError::BadAnnotation {
            source: AnnoError::BadColumn { value },
        });
    }
    u32::try_from(value).map_err(|_| ParseError::BadAnnotation {
        source: AnnoError::BadColumn { value },
    })
}

/// One decoded `location` entry: the line and, for a `{Line, Column}`
/// location, the column.
struct LocationUnit {
    line: u32,
    column: Option<u32>,
}

/// Decode one `location` property value into a [`LocationUnit`].
///
/// A scalar location carries no column; per `erl_anno`, `column/1` is
/// `undefined` for such locations.
fn decode_location_unit(val: &Term) -> Result<LocationUnit, ParseError> {
    match &val {
        Term::SmallInteger(n) => Ok(LocationUnit {
            line: decode_anno_line(i64::from(*n))?,
            column: None,
        }),
        Term::Integer(n) => Ok(LocationUnit {
            line: decode_anno_line(i64::from(*n))?,
            column: None,
        }),
        Term::BigInt(_) => Ok(LocationUnit {
            line: decode_anno_line(expect_integer_i64(val, "line")?)?,
            column: None,
        }),
        Term::Tuple(lc) if lc.len() == 2 => {
            let lc = expect_tuple_arity(val.clone(), 2, "annotation location")?;
            let mut it = lc.into_iter();
            Ok(LocationUnit {
                line: decode_anno_line_term(it.next().unwrap())?,
                column: Some(decode_anno_column_term(it.next().unwrap())?),
            })
        }
        _ => Err(ParseError::BadAnnotation {
            source: AnnoError::BadProperty { key: "location" },
        }),
    }
}

/// Decode a property-list ANNO.
fn decode_anno_proplist(pairs: Vec<Term>) -> Result<Anno, ParseError> {
    let mut line: u32 = 0;
    let mut column: Option<u32> = None;
    let mut end_location: Option<EndLocation> = None;
    let mut file: Option<String> = None;
    let mut generated = false;
    let mut record = false;
    let mut text: Option<String> = None;
    let mut location_seen = false;

    for pair in pairs {
        let (key, val) = extract_proplist_pair(pair)?;
        match key.as_str() {
            "location" => {
                // OTP reads the location with `lists:keyfind` (the first
                // entry wins: `erl_anno:location/1` on `[{location, {4, 9}},
                // {location, 7}]` is `{4, 9}`) but validates every entry
                // (`is_anno2/2`). Each location is therefore decoded, later
                // ones only for validity, and the first is retained as a
                // unit.
                let selected = decode_location_unit(&val)?;
                if !location_seen {
                    location_seen = true;
                    line = selected.line;
                    column = selected.column;
                }
            }
            "column" => {
                column = Some(decode_anno_column_term(val)?);
            }
            "file" => {
                file = Some(decode_anno_filename(val)?);
            }
            "generated" => {
                generated = decode_bool_atom(val, "generated")?;
            }
            "record" => {
                record = decode_bool_atom(val, "record")?;
            }
            "text" => {
                text = Some(decode_anno_text(val)?);
            }
            "end_location" => {
                end_location = Some(decode_end_location(val)?);
            }
            // Unknown keys are dropped: this reader imports annotations
            // permissively. That is DREAM's own import policy, not
            // `erl_anno` validation semantics: `from_term/1` stores a
            // property list unchanged, while `is_anno/1` rejects any key
            // outside its vocabulary (`is_anno2/2`).
            _ => {}
        }
    }

    let mut anno = Anno::new(line);
    if let Some(col) = column {
        anno = anno.with_column(col);
    }
    if let Some(el) = end_location {
        anno = anno.with_end_location(el);
    }
    if let Some(f) = file {
        anno = anno.with_file(f);
    }
    if generated {
        anno = anno.with_generated(true);
    }
    if record {
        anno = anno.with_record(true);
    }
    if let Some(t) = text {
        anno = anno.with_text(t);
    }
    Ok(anno)
}

/// Pull a `{Atom, Value}` pair out of a property-list element.
fn extract_proplist_pair(mut pair: Term) -> Result<(Atom, Term), ParseError> {
    match &mut pair {
        Term::Tuple(elems) if elems.len() == 2 => {
            let mut fields = std::mem::take(elems).into_iter();
            let key_term = fields.next().expect("property key field");
            let val = fields.next().expect("property value field");
            let key = expect_atom(key_term).map_err(|_| ParseError::BadAnnotation {
                source: AnnoError::UnrecognisedShape,
            })?;
            Ok((key, val))
        }
        _ => Err(ParseError::BadAnnotation {
            source: AnnoError::UnrecognisedShape,
        }),
    }
}

/// Decode a boolean atom (`true` | `false`).
fn decode_bool_atom(term: Term, key: &'static str) -> Result<bool, ParseError> {
    match &term {
        Term::Atom(a) if a.as_str() == "true" => Ok(true),
        Term::Atom(a) if a.as_str() == "false" => Ok(false),
        _ => Err(ParseError::BadAnnotation {
            source: AnnoError::BadProperty { key },
        }),
    }
}

/// Decode an `end_location` value: bare line or `{line, column}`.
fn decode_end_location(term: Term) -> Result<EndLocation, ParseError> {
    match &term {
        Term::SmallInteger(n) => {
            let line = decode_anno_line(i64::from(*n))?;
            Ok(EndLocation { line, column: None })
        }
        Term::Integer(n) => {
            let line = decode_anno_line(i64::from(*n))?;
            Ok(EndLocation { line, column: None })
        }
        Term::BigInt(_) => {
            let line = decode_anno_line(expect_integer_i64(&term, "line")?)?;
            Ok(EndLocation { line, column: None })
        }
        Term::Tuple(lc) if lc.len() == 2 => {
            let lc = expect_tuple_arity(term, 2, "end_location")?;
            let mut it = lc.into_iter();
            let l = decode_anno_line_term(it.next().unwrap())?;
            let c = decode_anno_column_term(it.next().unwrap())?;
            Ok(EndLocation {
                line: l,
                column: Some(c),
            })
        }
        _ => Err(ParseError::BadAnnotation {
            source: AnnoError::BadProperty {
                key: "end_location",
            },
        }),
    }
}

/// Decode a `file` property value.
///
/// OTP's filename domain is `file:name_all()`: a charlist or a binary
/// (`erl_anno:is_filename/1`). The stored DTO field is a UTF-8 `String`,
/// so a binary carrying non-UTF-8 bytes surfaces as the property's typed
/// error rather than a lossy path; charlists convert codepoint-wise like
/// OTP. Every failure reports the `file` property label.
fn decode_anno_filename(term: Term) -> Result<String, ParseError> {
    expect_string(term).map_err(|_| ParseError::BadAnnotation {
        source: AnnoError::BadProperty { key: "file" },
    })
}

/// Decode a `text` property value.
///
/// OTP's text domain is a charlist only (`erl_anno:is_string/1` is
/// `is_list/1`); the binary screen below rejects it before the shared
/// conversion runs. Every failure reports the `text` property label.
fn decode_anno_text(term: Term) -> Result<String, ParseError> {
    if matches!(term, Term::Binary(_)) {
        return Err(ParseError::BadAnnotation {
            source: AnnoError::BadProperty { key: "text" },
        });
    }
    expect_string(term).map_err(|_| ParseError::BadAnnotation {
        source: AnnoError::BadProperty { key: "text" },
    })
}
