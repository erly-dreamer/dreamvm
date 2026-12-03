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
use crate::appup::parse::term_type_name;
use erly_etf::{Term, decode_string};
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
///
/// As a host-side normalization for predecoded terms, the string fields
/// (release name, release version, ERTS version, application versions)
/// may be `Term::Binary`; the source-text paths (`from_rel_source_bytes`
/// and the tarball walker) require charlists, as OTP's
/// `systools_make:check_rel1/1` does.
pub fn from_rel_term(term: &Term) -> Result<RelSpec, ReleaseError> {
    parse_rel_term(term, false)
}

/// [`from_rel_term`] over a `.rel` term decoded from source text.
///
/// OTP validates the release fields with `string_p/1`
/// (`systools_make.erl` `check_name`/`check_vsn`), so a binary release
/// name or version is rejected; `erly_etf::consult` never produces a
/// binary where the source spelled a charlist, but it does accept binary
/// literals, and those must fail here as they fail in `systools`.
pub(crate) fn from_rel_source_term(term: &Term) -> Result<RelSpec, ReleaseError> {
    parse_rel_term(term, true)
}

/// Parse a `.rel` term, optionally requiring charlists for the four
/// string fields (release name, release version, ERTS version,
/// application version).
fn parse_rel_term(term: &Term, charlist_only: bool) -> Result<RelSpec, ReleaseError> {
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
    let name = decode_string_field(&name_vsn[0], charlist_only).ok_or_else(|| {
        ReleaseError::RelMalformed {
            detail: "release name (element 1 field 1) must be a string".into(),
        }
    })?;
    let vsn = decode_string_field(&name_vsn[1], charlist_only).ok_or_else(|| {
        ReleaseError::RelMalformed {
            detail: "release version (element 1 field 2) must be a string".into(),
        }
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
    let erts_vsn = decode_string_field(&erts_tuple[1], charlist_only).ok_or_else(|| {
        ReleaseError::RelMalformed {
            detail: "ERTS version (element 2 field 2) must be a string".into(),
        }
    })?;

    // Element 3: list of application entries.
    let app_terms = as_proper_list(&elems[3]).ok_or_else(|| ReleaseError::RelMalformed {
        detail: "element 3 (application list) must be a proper list".into(),
    })?;

    let mut applications = Vec::with_capacity(app_terms.len());
    for (i, app_term) in app_terms.iter().enumerate() {
        let app = parse_rel_application(app_term, charlist_only).map_err(|detail| {
            ReleaseError::RelMalformed {
                detail: format!("application entry {i}: {detail}"),
            }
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
/// - `{App, Vsn}` -- 2-tuple; type = Permanent, no included_apps list.
/// - `{App, Vsn, Type}` -- 3-tuple with explicit type atom.
/// - `{App, Vsn, IncApps}` -- 3-tuple with included_apps list (type = Permanent).
/// - `{App, Vsn, Type, IncApps}` -- 4-tuple.
fn parse_rel_application(term: &Term, charlist_only: bool) -> Result<RelApplication, String> {
    let elems = as_tuple(term).ok_or_else(|| "expected a tuple".to_string())?;
    match elems.len() {
        2..=4 => {}
        n => return Err(format!("expected 2-, 3-, or 4-tuple, got {n}-tuple")),
    }
    let name = parse_atom(&elems[0]).ok_or_else(|| "field 1 (name) must be an atom".to_string())?;
    let vsn = decode_string_field(&elems[1], charlist_only)
        .ok_or_else(|| "field 2 (vsn) must be a string".to_string())?;

    match elems.len() {
        2 => Ok(RelApplication {
            name,
            vsn,
            start_type: ApplicationStartType::Permanent,
            included_apps: None,
        }),
        3 => {
            // Field 3 is either a start_type atom or an included_apps list.
            if let Some(start_type) = try_parse_start_type(&elems[2]) {
                Ok(RelApplication {
                    name,
                    vsn,
                    start_type,
                    included_apps: None,
                })
            } else if let Some(inc_apps) = try_parse_atom_list(&elems[2]) {
                Ok(RelApplication {
                    name,
                    vsn,
                    start_type: ApplicationStartType::Permanent,
                    included_apps: Some(inc_apps),
                })
            } else {
                Err("field 3 must be a start type atom or an included_apps list".to_string())
            }
        }
        _ => {
            let start_type = try_parse_start_type(&elems[2])
                .ok_or_else(|| "field 3 (type) must be a start type atom (permanent|transient|temporary|load|none)".to_string())?;
            let included_apps = try_parse_atom_list(&elems[3])
                .ok_or_else(|| "field 4 (included_apps) must be a list of atoms".to_string())?;
            Ok(RelApplication {
                name,
                vsn,
                start_type,
                included_apps: Some(included_apps),
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Term-shape helpers
// ---------------------------------------------------------------------------

/// Decode one of the four `.rel` string fields (release name, release
/// version, ERTS version, application version).
///
/// With `charlist_only` (the `.rel` source paths) a binary is rejected:
/// OTP's `systools_make:string_p/1` accepts only `string()` there, while
/// the predecoded-term path keeps accepting binaries as a host-side
/// normalization.
fn decode_string_field(term: &Term, charlist_only: bool) -> Option<String> {
    if charlist_only && matches!(term, Term::Binary(_)) {
        return None;
    }
    decode_string(term).ok()
}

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
