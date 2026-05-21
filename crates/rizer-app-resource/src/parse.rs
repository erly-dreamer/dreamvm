//! `from_term` and `from_source_bytes` entry points.
//!
//! Converts a `rizer_etf::Term` (the `{application, Name, Properties}` 3-tuple
//! from OTP's `file:consult/1`) into a typed [`App`]. Recognised property keys
//! are decoded into typed fields; everything else flows into `App::other`.

use rizer_etf::Term;
use rizer_symbols::Atom;

use crate::error::AppResourceError;
use crate::types::{ApiSurface, App, ModCallback, StartPhase, Vsn};

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Parse a `rizer_etf::Term` into a typed [`App`].
///
/// The input must be the single term from an Erlang `.app` or `.app.src`
/// file as produced by `file:consult/1` -- a 3-tuple
/// `{application, Name, Properties}`.
///
/// All recognised property keys are decoded into typed fields on [`App`];
/// unrecognised keys flow into [`App::other`] in source order.
pub fn from_term(term: &Term) -> Result<App, AppResourceError> {
    let tuple = as_tuple(term).ok_or(AppResourceError::NotApplicationTuple)?;

    if tuple.len() != 3 {
        return Err(AppResourceError::NotApplicationTuple);
    }

    // First element: atom `application`.
    match &tuple[0] {
        Term::Atom(a) if a.as_str() == "application" => {}
        _ => return Err(AppResourceError::NotApplicationTuple),
    }

    // Second element: the application name atom.
    let name = match &tuple[1] {
        Term::Atom(a) => a.clone(),
        _ => return Err(AppResourceError::NameNotAtom),
    };

    // Third element: property list.
    let props = as_proper_list(&tuple[2]).ok_or(AppResourceError::PropertiesNotList)?;

    parse_properties(name, props)
}

/// Parse raw `.app` or `.app.src` source bytes into a typed [`App`].
///
/// Composes [`rizer_erl_term::parse_term`] with [`from_term`]. Source-level
/// parse failures from the term parser surface as
/// [`AppResourceError::SourceParse`] carrying the parser's diagnostic
/// (including line/column where available).
pub fn from_source_bytes(bytes: &[u8]) -> Result<App, AppResourceError> {
    let term = rizer_erl_term::parse_term(bytes).map_err(|e| AppResourceError::SourceParse {
        detail: e.to_string(),
    })?;
    from_term(&term)
}

// ---------------------------------------------------------------------------
// Property walker
// ---------------------------------------------------------------------------

fn parse_properties(name: Atom, props: Vec<&Term>) -> Result<App, AppResourceError> {
    let mut description: Option<String> = None;
    let mut vsn: Option<Vsn> = None;
    let mut modules: Vec<Atom> = Vec::new();
    let mut registered: Vec<Atom> = Vec::new();
    let mut applications: Vec<Atom> = Vec::new();
    let mut env: Vec<(Atom, Term)> = Vec::new();
    let mut mod_callback: Option<ModCallback> = None;
    let mut start_phases: Option<Vec<StartPhase>> = None;
    let mut included_applications: Vec<Atom> = Vec::new();
    let mut runtime_dependencies: Vec<String> = Vec::new();
    let mut api_funs_pairs: Vec<(Atom, u8)> = Vec::new();
    let mut other: Vec<(Atom, Term)> = Vec::new();

    for prop in props {
        let kv = as_tuple(prop).ok_or(AppResourceError::PropertyNotKeyValue)?;
        if kv.len() != 2 {
            return Err(AppResourceError::PropertyNotKeyValue);
        }

        let key = match &kv[0] {
            Term::Atom(a) => a.clone(),
            _ => return Err(AppResourceError::PropertyNotKeyValue),
        };
        let val = &kv[1];

        match key.as_str() {
            "description" => {
                let s =
                    parse_charlist(val).ok_or_else(|| AppResourceError::PropertyValueShape {
                        property: "description",
                        detail: "expected a charlist (list of integer codepoints)".to_string(),
                    })?;
                description = Some(s);
            }
            "vsn" => {
                vsn = Some(parse_vsn(val)?);
            }
            "modules" => {
                modules = parse_atom_list(val, "modules")?;
            }
            "registered" => {
                registered = parse_atom_list(val, "registered")?;
            }
            "applications" => {
                applications = parse_atom_list(val, "applications")?;
            }
            "env" => {
                env = parse_proplist(val, "env")?;
            }
            "mod" => {
                mod_callback = parse_mod_callback(val)?;
            }
            "start_phases" => {
                start_phases = parse_start_phases(val)?;
            }
            "included_applications" => {
                included_applications = parse_atom_list(val, "included_applications")?;
            }
            "runtime_dependencies" => {
                runtime_dependencies = parse_charlist_list(val, "runtime_dependencies")?;
            }
            "api_funs" => {
                api_funs_pairs = parse_api_funs(val)?;
            }
            _ => {
                other.push((key, val.clone()));
            }
        }
    }

    Ok(App {
        name,
        description,
        vsn,
        modules,
        registered,
        applications,
        env,
        mod_callback,
        start_phases,
        included_applications,
        runtime_dependencies,
        api_funs: ApiSurface::new(api_funs_pairs),
        other,
    })
}

// ---------------------------------------------------------------------------
// Per-property decoders
// ---------------------------------------------------------------------------

/// Parse the `vsn` property.
///
/// Accepts the Mix-style charlist (e.g. `"%VSN%"`, `"1.0"`) and the
/// rebar3 directive shapes documented in
/// `~/github/erlang/rebar3/apps/rebar/src/rebar_utils.erl::vcs_vsn_cmd/3`:
///
/// - bare VCS atom: `git`, `hg`, `semver`, ...
/// - `{cmd, ShellCommand}`: command run at build time
/// - `{file, FileName}`: file read at build time
/// - `{VCS, Args}`: arbitrary VCS resource directive (e.g.
///   `{git, short}`, `{git, long}`)
fn parse_vsn(val: &Term) -> Result<Vsn, AppResourceError> {
    if let Some(s) = parse_charlist(val) {
        return Ok(Vsn::Literal(s));
    }
    match val {
        Term::Atom(a) => Ok(Vsn::Vcs(a.clone())),
        Term::Tuple(elems) if elems.len() == 2 => {
            let head = match &elems[0] {
                Term::Atom(a) => a,
                _ => {
                    return Err(AppResourceError::PropertyValueShape {
                        property: "vsn",
                        detail: "expected atom in first slot of `{Vcs, Args}` tuple".to_string(),
                    });
                }
            };
            match head.as_str() {
                "cmd" => parse_charlist(&elems[1]).map(Vsn::Cmd).ok_or(
                    AppResourceError::PropertyValueShape {
                        property: "vsn",
                        detail: "expected charlist as second element of `{cmd, _}`".to_string(),
                    },
                ),
                "file" => parse_charlist(&elems[1]).map(Vsn::File).ok_or(
                    AppResourceError::PropertyValueShape {
                        property: "vsn",
                        detail: "expected charlist as second element of `{file, _}`".to_string(),
                    },
                ),
                _ => Ok(Vsn::VcsTagged {
                    vcs: head.clone(),
                    args: elems[1].clone(),
                }),
            }
        }
        _ => Err(AppResourceError::PropertyValueShape {
            property: "vsn",
            detail: format!(
                "expected charlist, atom, or `{{Vcs, Args}}` tuple, found {}",
                term_type_name(val)
            ),
        }),
    }
}

/// Parse an atom list property: `[Atom, ...]`.
fn parse_atom_list(val: &Term, property: &'static str) -> Result<Vec<Atom>, AppResourceError> {
    let items = as_proper_list(val).ok_or_else(|| AppResourceError::PropertyValueShape {
        property,
        detail: "expected a proper list".to_string(),
    })?;

    items
        .into_iter()
        .map(|item| match item {
            Term::Atom(a) => Ok(a.clone()),
            other => Err(AppResourceError::PropertyValueShape {
                property,
                detail: format!("expected atom in list, found {}", term_type_name(other)),
            }),
        })
        .collect()
}

/// Parse a proplist property: `[{Atom, Term}, ...]`.
fn parse_proplist(
    val: &Term,
    property: &'static str,
) -> Result<Vec<(Atom, Term)>, AppResourceError> {
    let items = as_proper_list(val).ok_or_else(|| AppResourceError::PropertyValueShape {
        property,
        detail: "expected a proper list".to_string(),
    })?;

    items
        .into_iter()
        .map(|item| {
            let kv = as_tuple(item).ok_or_else(|| AppResourceError::PropertyValueShape {
                property,
                detail: "expected {{atom, term}} 2-tuple in proplist".to_string(),
            })?;
            if kv.len() != 2 {
                return Err(AppResourceError::PropertyValueShape {
                    property,
                    detail: format!("expected 2-tuple in proplist, got {}-tuple", kv.len()),
                });
            }
            let key = match &kv[0] {
                Term::Atom(a) => a.clone(),
                other => {
                    return Err(AppResourceError::PropertyValueShape {
                        property,
                        detail: format!(
                            "proplist key must be atom, found {}",
                            term_type_name(other)
                        ),
                    });
                }
            };
            Ok((key, kv[1].clone()))
        })
        .collect()
}

/// Parse the `mod` property value: `{Module, Args}` 2-tuple.
///
/// Returns `None` for the degenerate library shape `[]` (empty list), which
/// some OTP applications use instead of omitting the property entirely.
fn parse_mod_callback(val: &Term) -> Result<Option<ModCallback>, AppResourceError> {
    // Degenerate library shape: {mod, []} -> None.
    if matches!(val, Term::Nil) {
        return Ok(None);
    }

    // Standard shape: {Module, Args} 2-tuple.
    let tuple = as_tuple(val).ok_or_else(|| AppResourceError::PropertyValueShape {
        property: "mod",
        detail: "expected {{Module, Args}} 2-tuple or []".to_string(),
    })?;

    if tuple.len() != 2 {
        return Err(AppResourceError::PropertyValueShape {
            property: "mod",
            detail: format!("expected 2-tuple, got {}-tuple", tuple.len()),
        });
    }

    let module = match &tuple[0] {
        Term::Atom(a) => a.clone(),
        other => {
            return Err(AppResourceError::PropertyValueShape {
                property: "mod",
                detail: format!(
                    "Module in {{Module, Args}} must be atom, found {}",
                    term_type_name(other)
                ),
            });
        }
    };

    let args = as_proper_list(&tuple[1]).ok_or_else(|| AppResourceError::PropertyValueShape {
        property: "mod",
        detail: "Args in {Module, Args} must be a proper list".to_string(),
    })?;

    // Degenerate library shape: {mod, {SomeMod, []}} where args is empty
    // is NOT treated as None -- only the bare `[]` top-level is.
    // A {Mod, []} with a real module name IS a valid mod callback.

    Ok(Some(ModCallback {
        module,
        args: args.into_iter().cloned().collect(),
    }))
}

/// Parse the `start_phases` property.
///
/// Value is `[{Phase, Args}]` or the atom `undefined` (which surfaces as `None`).
fn parse_start_phases(val: &Term) -> Result<Option<Vec<StartPhase>>, AppResourceError> {
    // OTP allows the atom `undefined` here -> None.
    if let Term::Atom(a) = val
        && a.as_str() == "undefined"
    {
        return Ok(None);
    }

    let items = as_proper_list(val).ok_or_else(|| AppResourceError::PropertyValueShape {
        property: "start_phases",
        detail: "expected a proper list or the atom `undefined`".to_string(),
    })?;

    let phases = items
        .into_iter()
        .map(|item| {
            let kv = as_tuple(item).ok_or_else(|| AppResourceError::PropertyValueShape {
                property: "start_phases",
                detail: "expected {{Phase, Args}} 2-tuple".to_string(),
            })?;
            if kv.len() != 2 {
                return Err(AppResourceError::PropertyValueShape {
                    property: "start_phases",
                    detail: format!(
                        "expected 2-tuple in start_phases list, got {}-tuple",
                        kv.len()
                    ),
                });
            }
            let phase = match &kv[0] {
                Term::Atom(a) => a.clone(),
                other => {
                    return Err(AppResourceError::PropertyValueShape {
                        property: "start_phases",
                        detail: format!("Phase must be atom, found {}", term_type_name(other)),
                    });
                }
            };
            let args =
                as_proper_list(&kv[1]).ok_or_else(|| AppResourceError::PropertyValueShape {
                    property: "start_phases",
                    detail: "Args in {Phase, Args} must be a proper list".to_string(),
                })?;
            Ok(StartPhase {
                phase,
                args: args.into_iter().cloned().collect(),
            })
        })
        .collect::<Result<Vec<StartPhase>, AppResourceError>>()?;

    Ok(Some(phases))
}

/// Parse a list of charlist strings (e.g. `runtime_dependencies`).
fn parse_charlist_list(
    val: &Term,
    property: &'static str,
) -> Result<Vec<String>, AppResourceError> {
    let items = as_proper_list(val).ok_or_else(|| AppResourceError::PropertyValueShape {
        property,
        detail: "expected a proper list".to_string(),
    })?;

    items
        .into_iter()
        .map(|item| {
            parse_charlist(item).ok_or_else(|| AppResourceError::PropertyValueShape {
                property,
                detail: format!(
                    "expected charlist string in list, found {}",
                    term_type_name(item)
                ),
            })
        })
        .collect()
}

/// Parse `api_funs`: `[{Name, Arity}]` where Arity fits in u8.
fn parse_api_funs(val: &Term) -> Result<Vec<(Atom, u8)>, AppResourceError> {
    let items = as_proper_list(val).ok_or_else(|| AppResourceError::PropertyValueShape {
        property: "api_funs",
        detail: "expected a proper list".to_string(),
    })?;

    items
        .into_iter()
        .map(|item| {
            let kv = as_tuple(item).ok_or_else(|| AppResourceError::PropertyValueShape {
                property: "api_funs",
                detail: "expected {{Name, Arity}} 2-tuple".to_string(),
            })?;
            if kv.len() != 2 {
                return Err(AppResourceError::PropertyValueShape {
                    property: "api_funs",
                    detail: format!("expected 2-tuple in api_funs, got {}-tuple", kv.len()),
                });
            }
            let name = match &kv[0] {
                Term::Atom(a) => a.clone(),
                other => {
                    return Err(AppResourceError::PropertyValueShape {
                        property: "api_funs",
                        detail: format!(
                            "Name in {{Name, Arity}} must be atom, found {}",
                            term_type_name(other)
                        ),
                    });
                }
            };
            let arity = match &kv[1] {
                Term::SmallInteger(n) => *n,
                Term::Integer(n) if (0..=255).contains(n) => *n as u8,
                Term::Integer(n) => {
                    return Err(AppResourceError::PropertyValueShape {
                        property: "api_funs",
                        detail: format!("Arity {n} does not fit in u8 (0..=255)"),
                    });
                }
                other => {
                    return Err(AppResourceError::PropertyValueShape {
                        property: "api_funs",
                        detail: format!(
                            "Arity must be a non-negative integer, found {}",
                            term_type_name(other)
                        ),
                    });
                }
            };
            Ok((name, arity))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Low-level helpers
// ---------------------------------------------------------------------------

/// Interpret a `Term` as a proper list and return references to its elements.
/// Returns `None` for improper lists, non-list terms.
pub(crate) fn as_proper_list(term: &Term) -> Option<Vec<&Term>> {
    match term {
        Term::Nil => Some(Vec::new()),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return None;
            }
            Some(elements.iter().collect())
        }
        _ => None,
    }
}

/// Interpret a `Term` as a tuple and return references to its elements.
pub(crate) fn as_tuple(term: &Term) -> Option<&[Term]> {
    match term {
        Term::Tuple(elems) => Some(elems.as_slice()),
        _ => None,
    }
}

/// Decode an Erlang charlist (proper list of integer codepoints) or an ETF
/// binary into a Rust `String`. Returns `None` if the term is not a valid
/// charlist or UTF-8 binary.
pub(crate) fn parse_charlist(term: &Term) -> Option<String> {
    match term {
        Term::Nil => Some(String::new()),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return None;
            }
            let chars: Option<String> = elements
                .iter()
                .map(|e| match e {
                    Term::SmallInteger(b) => char::from_u32(u32::from(*b)),
                    Term::Integer(i) if *i >= 0 => char::from_u32(*i as u32),
                    _ => None,
                })
                .collect();
            chars
        }
        Term::Binary(bytes) => std::str::from_utf8(bytes).ok().map(str::to_string),
        _ => None,
    }
}

/// Human-readable name for a `Term` variant, for error messages.
pub(crate) fn term_type_name(term: &Term) -> &'static str {
    match term {
        Term::Atom(_) => "atom",
        Term::SmallInteger(_) => "integer",
        Term::Integer(_) => "integer",
        Term::BigInt(_) => "bigint",
        Term::Float(_) => "float",
        Term::Nil => "[]",
        Term::List { .. } => "list",
        Term::Tuple(_) => "tuple",
        Term::Binary(_) => "binary",
        Term::BitBinary(_) => "bitstring",
        Term::Map(_) => "map",
        Term::Pid(_) => "pid",
        Term::Port(_) => "port",
        Term::Reference(_) => "reference",
        Term::Export(_) => "export",
        Term::NewFun(_) => "fun",
        // Distribution-layer artifact: rizer_etf::decode rejects tag 82 with
        // UnknownTag, so this variant cannot appear in terms read from disk.
        Term::AtomCacheRef(_) => {
            unreachable!("Term::AtomCacheRef in .app.src ETF")
        }
    }
}
