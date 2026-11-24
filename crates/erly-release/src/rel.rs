//! `.rel` term-shape parser.
//!
//! Accepts a `erly_etf::Term` (the single term from a `.rel` file as produced
//! by OTP's `file:consult/1`, re-encoded as ETF for offline consumption) and
//! returns a typed [`RelSpec`].
//!
//! The `.rel` grammar (from `lib/sasl/doc/references/rel.md`):
//!
//! ```text
//! {release, {RelName, Vsn}, {erts, EVsn},
//!   [{Application, AppVsn} |
//!    {Application, AppVsn, Type} |
//!    {Application, AppVsn, IncApps} |
//!    {Application, AppVsn, Type, IncApps}]}.
//! ```
//!
//! OTP requires `kernel` and `stdlib` in the application list with start type
//! `permanent`; `from_rel_term` enforces this and returns
//! [`ReleaseError::RelMissingCoreApp`] if either is absent or
//! [`ReleaseError::RelMandatoryAppType`] if either has a non-permanent type.

use crate::appup::ApplicationStartType;
use erly_etf::Term;
use erly_symbols::Atom;

use crate::error::ReleaseError;
use crate::types::{RelApplication, RelSpec, RelWarning};

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Parse a [`erly_etf::Term`] into a typed [`RelSpec`].
///
/// The input must be the single top-level term of a `.rel` file:
/// `{release, {Name, Vsn}, {erts, EVsn}, [Applications]}`.
///
/// Enforces the OTP requirement that `kernel` and `stdlib` appear in the
/// application list with start type `permanent`; returns
/// [`ReleaseError::RelMissingCoreApp`] if either is absent, or
/// [`ReleaseError::RelMandatoryAppType`] if either is present with a
/// non-permanent start type.
pub fn from_rel_term(term: &Term) -> Result<RelSpec, ReleaseError> {
    // Top-level must be a 4-tuple {release, {Name, Vsn}, {erts, EVsn}, Apps}.
    let elems = as_tuple(term).ok_or_else(|| ReleaseError::RelMalformed {
        detail: "expected a tuple".into(),
    })?;

    if elems.len() != 4 {
        return Err(ReleaseError::RelMalformed {
            detail: format!("expected 4-tuple, got {}-tuple", elems.len()),
        });
    }

    // Element 0: atom `release`.
    match &elems[0] {
        Term::Atom(a) if a.as_str() == "release" => {}
        other => {
            return Err(ReleaseError::RelMalformed {
                detail: format!(
                    "element 0 must be atom `release`, got {}",
                    term_type_name(other)
                ),
            });
        }
    }

    // Element 1: {RelName, Vsn} -- 2-tuple of strings.
    let name_vsn = as_tuple(&elems[1]).ok_or_else(|| ReleaseError::RelMalformed {
        detail: "element 1 must be a tuple".into(),
    })?;
    if name_vsn.len() != 2 {
        return Err(ReleaseError::RelMalformed {
            detail: format!(
                "element 1 must be a 2-tuple {{Name, Vsn}}, got {}-tuple",
                name_vsn.len()
            ),
        });
    }
    let name = parse_string_term(&name_vsn[0]).ok_or_else(|| ReleaseError::RelMalformed {
        detail: "release name (element 1 field 1) must be a string".into(),
    })?;
    let vsn = parse_string_term(&name_vsn[1]).ok_or_else(|| ReleaseError::RelMalformed {
        detail: "release version (element 1 field 2) must be a string".into(),
    })?;

    // Element 2: {erts, EVsn} -- 2-tuple.
    let erts_tuple = as_tuple(&elems[2]).ok_or_else(|| ReleaseError::RelMalformed {
        detail: "element 2 must be a tuple".into(),
    })?;
    if erts_tuple.len() != 2 {
        return Err(ReleaseError::RelMalformed {
            detail: format!(
                "element 2 must be a 2-tuple {{erts, EVsn}}, got {}-tuple",
                erts_tuple.len()
            ),
        });
    }
    match &erts_tuple[0] {
        Term::Atom(a) if a.as_str() == "erts" => {}
        other => {
            return Err(ReleaseError::RelMalformed {
                detail: format!(
                    "element 2 field 1 must be atom `erts`, got {}",
                    term_type_name(other)
                ),
            });
        }
    }
    let erts_vsn = parse_string_term(&erts_tuple[1]).ok_or_else(|| ReleaseError::RelMalformed {
        detail: "ERTS version (element 2 field 2) must be a string".into(),
    })?;

    // Element 3: list of application entries.
    let app_terms = as_proper_list(&elems[3]).ok_or_else(|| ReleaseError::RelMalformed {
        detail: "element 3 (application list) must be a proper list".into(),
    })?;

    let mut applications = Vec::with_capacity(app_terms.len());
    for (i, app_term) in app_terms.iter().enumerate() {
        let app = parse_rel_application(app_term).map_err(|detail| ReleaseError::RelMalformed {
            detail: format!("application entry {i}: {detail}"),
        })?;
        applications.push(app);
    }

    // OTP mandates kernel and stdlib with start type permanent.
    // systools_make:mandatory_applications/4 (systools_make.erl:547-550) throws
    // {error, {mandatory_app, App, Type}} when the resolved type is not permanent,
    // and {error, {missing_mandatory_app, App}} when the app is absent entirely.
    for required in &["kernel", "stdlib"] {
        let atom =
            Atom::from_utf8(required.as_bytes()).expect("'kernel' and 'stdlib' are valid atoms");
        match applications.iter().find(|a| a.name == atom) {
            None => return Err(ReleaseError::RelMissingCoreApp { app: atom }),
            Some(app) if app.start_type != ApplicationStartType::Permanent => {
                return Err(ReleaseError::RelMandatoryAppType {
                    app: atom,
                    start_type: app.start_type,
                });
            }
            Some(_) => {}
        }
    }

    // OTP's mandatory_applications/4 (systools_make.erl:551-552) returns
    // {ok, [{warning, missing_sasl}]} when sasl is absent.  Model that as data.
    let sasl_atom = Atom::from_utf8(b"sasl").expect("'sasl' is a valid atom");
    let mut warnings = Vec::new();
    if !applications.iter().any(|a| a.name == sasl_atom) {
        warnings.push(RelWarning::MissingSasl);
    }

    Ok(RelSpec {
        name,
        vsn,
        erts_vsn,
        applications,
        warnings,
    })
}

// ---------------------------------------------------------------------------
// Application entry parser
// ---------------------------------------------------------------------------

/// Parse one element of the `.rel` application list.
///
/// Four wire forms are valid:
/// - `{App, Vsn}` -- 2-tuple; type = Permanent, included_apps = [].
/// - `{App, Vsn, Type}` -- 3-tuple with explicit type atom.
/// - `{App, Vsn, IncApps}` -- 3-tuple with included_apps list (type = Permanent).
/// - `{App, Vsn, Type, IncApps}` -- 4-tuple.
fn parse_rel_application(term: &Term) -> Result<RelApplication, String> {
    let elems = as_tuple(term).ok_or_else(|| "expected a tuple".to_string())?;

    match elems.len() {
        2 => {
            let name = parse_atom(&elems[0])
                .ok_or_else(|| "field 1 (name) must be an atom".to_string())?;
            let vsn = parse_string_term(&elems[1])
                .ok_or_else(|| "field 2 (vsn) must be a string".to_string())?;
            Ok(RelApplication {
                name,
                vsn,
                start_type: ApplicationStartType::Permanent,
                included_apps: vec![],
            })
        }
        3 => {
            let name = parse_atom(&elems[0])
                .ok_or_else(|| "field 1 (name) must be an atom".to_string())?;
            let vsn = parse_string_term(&elems[1])
                .ok_or_else(|| "field 2 (vsn) must be a string".to_string())?;
            // Field 3 is either a start_type atom or an included_apps list.
            if let Some(start_type) = try_parse_start_type(&elems[2]) {
                Ok(RelApplication {
                    name,
                    vsn,
                    start_type,
                    included_apps: vec![],
                })
            } else if let Some(inc_apps) = try_parse_atom_list(&elems[2]) {
                Ok(RelApplication {
                    name,
                    vsn,
                    start_type: ApplicationStartType::Permanent,
                    included_apps: inc_apps,
                })
            } else {
                Err("field 3 must be a start type atom or an included_apps list".to_string())
            }
        }
        4 => {
            let name = parse_atom(&elems[0])
                .ok_or_else(|| "field 1 (name) must be an atom".to_string())?;
            let vsn = parse_string_term(&elems[1])
                .ok_or_else(|| "field 2 (vsn) must be a string".to_string())?;
            let start_type = try_parse_start_type(&elems[2])
                .ok_or_else(|| "field 3 (type) must be a start type atom (permanent|transient|temporary|load|none)".to_string())?;
            let included_apps = try_parse_atom_list(&elems[3])
                .ok_or_else(|| "field 4 (included_apps) must be a list of atoms".to_string())?;
            Ok(RelApplication {
                name,
                vsn,
                start_type,
                included_apps,
            })
        }
        n => Err(format!("expected 2-, 3-, or 4-tuple, got {n}-tuple")),
    }
}

// ---------------------------------------------------------------------------
// Term-shape helpers
// ---------------------------------------------------------------------------

/// Return the elements of a `Term::Tuple`, or `None` for any other shape.
pub(crate) fn as_tuple(term: &Term) -> Option<&[Term]> {
    match term {
        Term::Tuple(elems) => Some(elems),
        _ => None,
    }
}

/// Return the elements of a proper list (`Term::List` with `tail = Nil`, or
/// `Term::Nil` for the empty list), or `None` for any other shape.
///
/// A `Term::List` already stores its elements contiguously, so the slice
/// borrows them in place rather than collecting a `Vec` of references.
pub(crate) fn as_proper_list(term: &Term) -> Option<&[Term]> {
    match term {
        Term::Nil => Some(&[]),
        Term::List { elements, tail } => {
            if matches!(tail.as_ref(), Term::Nil) {
                Some(elements)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Parse an Erlang `string()` (charlist) term into a Rust `String`.
///
/// Erlang strings are represented in ETF as proper lists of small integers.
/// `STRING_EXT` (107) is decoded by `erly-etf` into `Term::List` with
/// `Term::SmallInteger` elements -- there is no `OtpString` variant.
/// Returns `None` if the term does not decode as a valid UTF-8 string.
///
/// Out-of-range charlist elements (negative integers, `Term::Integer` values
/// outside the valid Unicode scalar range, non-integer element types) cause the
/// function to return `None`, which propagates as a typed `RelMalformed` error
/// at the call site.  Silent truncation (accepting only 0-255 and dropping the
/// rest) is not done -- a charlist that is too wide to represent as a Rust
/// string is malformed input, not silently shorter input.
pub(crate) fn parse_string_term(term: &Term) -> Option<String> {
    match term {
        // Proper charlist: list of SmallInteger / Integer values.
        // OTP's systools encodes .rel strings this way (STRING_EXT -> charlist).
        // Term::Integer(i32) can represent any Unicode scalar; char::from_u32
        // rejects values outside 0..=0x10FFFF and surrogate pairs.
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return None;
            }
            // One codepoint per element, so the element count is the exact
            // char count and at least the byte count. `collect()` cannot
            // reserve here -- `FromIterator<Option<char>> for Option<String>`
            // reports a lower size-hint bound of zero because it may stop
            // early -- so the buffer is sized up front instead.
            let mut out = String::with_capacity(elements.len());
            for e in elements {
                let c = match e {
                    Term::SmallInteger(b) => char::from(*b),
                    Term::Integer(i) if *i >= 0 => char::from_u32(*i as u32)?,
                    // ETF picks the integer variant by wire tag, not magnitude:
                    // a valid codepoint can arrive as SMALL_BIG_EXT / LARGE_BIG_EXT
                    // (`Term::BigInt`) in a programmatically-constructed charlist.
                    // Convert a non-negative bignum that fits a Unicode scalar;
                    // negative or out-of-range bignums return `None`, surfacing
                    // as `RelMalformed` (no silent coercion).
                    Term::BigInt(b) => char::from_u32(bigint_codepoint(b)?)?,
                    _ => return None,
                };
                out.push(c);
            }
            Some(out)
        }
        // Empty string.
        Term::Nil => Some(String::new()),
        // Binary-encoded string: valid when the bytes are UTF-8.
        // External ETF encoders and term-transforming callers may produce
        // BINARY_EXT (109) for ASCII fields like release names and versions.
        // `erly_etf::decode_string` accepts the same shape.
        Term::Binary(bytes) => std::str::from_utf8(bytes).ok().map(str::to_owned),
        _ => None,
    }
}

/// Convert a non-negative [`erly_etf::BigInt`] into a `u32` codepoint value.
///
/// `digits` are little-endian base-256.  Returns `None` for a negative sign or
/// a magnitude that does not fit in a `u32` (the caller then rejects the
/// charlist as malformed rather than coercing).  `char::from_u32` at the call
/// site rejects values above `0x10FFFF` and surrogate-pair codepoints.
fn bigint_codepoint(b: &erly_etf::BigInt) -> Option<u32> {
    if b.sign != erly_etf::Sign::Positive && !b.digits.iter().all(|&d| d == 0) {
        return None;
    }
    let mut value: u32 = 0;
    for (i, &digit) in b.digits.iter().enumerate() {
        if digit == 0 {
            continue;
        }
        let shift = i.checked_mul(8)?;
        let placed = u32::from(digit).checked_shl(u32::try_from(shift).ok()?)?;
        value = value.checked_add(placed)?;
    }
    Some(value)
}

/// Try to parse a term as an `ApplicationStartType` atom.
fn try_parse_start_type(term: &Term) -> Option<ApplicationStartType> {
    match term {
        Term::Atom(a) => match a.as_str() {
            "permanent" => Some(ApplicationStartType::Permanent),
            "transient" => Some(ApplicationStartType::Transient),
            "temporary" => Some(ApplicationStartType::Temporary),
            "load" => Some(ApplicationStartType::Load),
            "none" => Some(ApplicationStartType::None),
            _ => None,
        },
        _ => None,
    }
}

/// Try to parse a term as a proper list of atom terms.
fn try_parse_atom_list(term: &Term) -> Option<Vec<Atom>> {
    let items = as_proper_list(term)?;
    items.iter().map(parse_atom).collect()
}

/// Parse a term as an atom.
fn parse_atom(term: &Term) -> Option<Atom> {
    match term {
        Term::Atom(a) => Some(a.clone()),
        _ => None,
    }
}

/// Human-readable type name for a term shape (used in error messages).
fn term_type_name(term: &Term) -> &'static str {
    match term {
        Term::Atom(_) => "atom",
        Term::Tuple(_) => "tuple",
        Term::List { .. } => "list",
        Term::Nil => "nil",
        Term::SmallInteger(_) => "small_integer",
        Term::Integer(_) => "integer",
        Term::Float(_) => "float",
        Term::Binary(_) => "binary",
        Term::BigInt(_) => "big_integer",
        Term::Map(_) => "map",
        _ => "unknown",
    }
}
