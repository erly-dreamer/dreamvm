//! `from_term` and `from_source_bytes` entry points.
//!
//! Converts a `erly_etf::Term` (the `{application, Name, Properties}` 3-tuple
//! from OTP's `file:consult/1`) into a typed [`App`]. Recognised property keys
//! are decoded into typed fields; everything else flows into `App::other`.

use std::collections::HashSet;

use erly_etf::Term;
use erly_symbols::Atom;

use super::error::AppResourceError;
use super::types::{App, MaxLimit, ModCallback, StartPhase, Vsn};

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Parse a `erly_etf::Term` into a typed [`App`].
///
/// The input must be the single term from an Erlang `.app` or `.app.src`
/// file as produced by `file:consult/1`: a 3-tuple
/// `{application, Name, Properties}`.
///
/// Takes ownership so the parser can move the property values it keeps
/// rather than deep-copying them: `env` values, `start_phases` args, the
/// `mod` callback args, and everything landing in [`App::other`] are
/// arbitrary user terms. Callers who need the input term afterwards clone
/// before calling.
///
/// All recognised property keys are decoded into typed fields on [`App`];
/// unrecognised keys flow into [`App::other`] in source order.
pub fn from_term(term: Term) -> Result<App, AppResourceError> {
    // Validate the outer shape through a borrow first: `NotApplicationTuple`
    // describes the whole input term, which is no longer describable once
    // its elements have been moved out.
    match &term {
        Term::Tuple(elems)
            if elems.len() == 3
                && matches!(&elems[0], Term::Atom(a) if a.as_str() == "application") => {}
        other => {
            return Err(AppResourceError::NotApplicationTuple {
                got: erly_etf::describe_term(other),
            });
        }
    }

    let mut tuple = erly_etf::into_tuple(term, 3)
        .map_err(|got| AppResourceError::NotApplicationTuple { got })?
        .into_iter();
    // First element: the atom `application`, checked above.
    tuple.next();
    let name_term = tuple.next().expect("3-tuple has a second element");
    let props_term = tuple.next().expect("3-tuple has a third element");

    // Second element: the application name atom.
    let name = match &name_term {
        Term::Atom(a) => a.clone(),
        other => {
            return Err(AppResourceError::NameNotAtom {
                got: erly_etf::describe_term(other),
            });
        }
    };

    // Third element: property list.
    let props = erly_etf::into_list(props_term)
        .map_err(|got| AppResourceError::PropertiesNotList { got })?;

    parse_properties(name, props)
}

/// Parse raw `.app` or `.app.src` source bytes into a typed [`App`].
///
/// Composes [`erly_etf::consult::parse_term`] with [`from_term`]. Source-level
/// parse failures from the term parser surface as
/// [`AppResourceError::SourceParse`] carrying the parser's diagnostic
/// (including line/column where available).
pub fn from_source_bytes(bytes: &[u8]) -> Result<App, AppResourceError> {
    let term = erly_etf::consult::parse_term(bytes)
        .map_err(|source| AppResourceError::SourceParse { source })?;
    from_term(term)
}

// ---------------------------------------------------------------------------
// Property walker
// ---------------------------------------------------------------------------

fn parse_properties(name: Atom, props: Vec<Term>) -> Result<App, AppResourceError> {
    let mut description: Option<String> = None;
    let mut id: Option<String> = None;
    let mut vsn: Option<Vsn> = None;
    let mut modules: Vec<Atom> = Vec::new();
    let mut registered: Vec<Atom> = Vec::new();
    let mut applications: Vec<Atom> = Vec::new();
    let mut optional_applications: Vec<Atom> = Vec::new();
    let mut env: Vec<(Atom, Term)> = Vec::new();
    let mut mod_callback: Option<ModCallback> = None;
    let mut start_phases: Option<Vec<StartPhase>> = None;
    let mut included_applications: Vec<Atom> = Vec::new();
    let mut max_p: Option<MaxLimit> = None;
    let mut max_t: Option<MaxLimit> = None;
    let mut runtime_dependencies: Vec<String> = Vec::new();
    let mut other: Vec<(Atom, Term)> = Vec::new();
    let mut seen = HashSet::new();

    for prop in props {
        // `into_tuple` folds "not a tuple" and "wrong arity" into one
        // description, which is what both arms reported before.
        let mut kv = erly_etf::into_tuple(prop, 2)
            .map_err(|got| AppResourceError::PropertyNotKeyValue { got })?
            .into_iter();
        let key_term = kv.next().expect("2-tuple has a first element");
        // The property value is owned from here on: the arms that keep it
        // (`env`, `mod`, `start_phases`, `other`) move it into `App`; the
        // arms that only read it borrow.
        let val = kv.next().expect("2-tuple has a second element");

        let key = match &key_term {
            Term::Atom(a) => a.clone(),
            other => {
                return Err(AppResourceError::PropertyNotKeyValue {
                    got: erly_etf::describe_term(other),
                });
            }
        };

        match key.as_str() {
            "description" if seen.insert("description") => {
                let s =
                    parse_charlist(&val).ok_or_else(|| AppResourceError::PropertyValueShape {
                        property: "description",
                        detail: "expected a charlist (list of integer codepoints)",
                        got: erly_etf::describe_term(&val),
                    })?;
                description = Some(s);
            }
            "id" if seen.insert("id") => {
                let s =
                    parse_charlist(&val).ok_or_else(|| AppResourceError::PropertyValueShape {
                        property: "id",
                        detail: "expected a charlist (list of integer codepoints)",
                        got: erly_etf::describe_term(&val),
                    })?;
                id = Some(s);
            }
            "vsn" if seen.insert("vsn") => {
                vsn = Some(parse_vsn(val)?);
            }
            "modules" if seen.insert("modules") => {
                modules = parse_atom_list(&val, "modules")?;
            }
            "registered" if seen.insert("registered") => {
                registered = parse_atom_list(&val, "registered")?;
            }
            "applications" if seen.insert("applications") => {
                applications = parse_atom_list(&val, "applications")?;
            }
            "optional_applications" if seen.insert("optional_applications") => {
                optional_applications = parse_atom_list(&val, "optional_applications")?;
            }
            "env" if seen.insert("env") => {
                env = parse_proplist(val, "env")?;
            }
            "mod" if seen.insert("mod") => {
                mod_callback = parse_mod_callback(val)?;
            }
            "start_phases" if seen.insert("start_phases") => {
                start_phases = parse_start_phases(val)?;
            }
            "included_applications" if seen.insert("included_applications") => {
                included_applications = parse_atom_list(&val, "included_applications")?;
            }
            "maxP" if seen.insert("maxP") => {
                max_p = Some(parse_max_limit(&val, "maxP")?);
            }
            "maxT" if seen.insert("maxT") => {
                max_t = Some(parse_max_limit(&val, "maxT")?);
            }
            "runtime_dependencies" if seen.insert("runtime_dependencies") => {
                runtime_dependencies = parse_charlist_list(&val, "runtime_dependencies")?;
            }
            "description"
            | "id"
            | "vsn"
            | "modules"
            | "registered"
            | "applications"
            | "optional_applications"
            | "env"
            | "mod"
            | "start_phases"
            | "included_applications"
            | "maxP"
            | "maxT"
            | "runtime_dependencies" => {}
            _ => {
                other.push((key, val));
            }
        }
    }

    Ok(App {
        name,
        description,
        id,
        vsn,
        modules,
        registered,
        applications,
        optional_applications,
        env,
        mod_callback,
        start_phases,
        included_applications,
        max_p,
        max_t,
        runtime_dependencies,
        other,
    })
}

// ---------------------------------------------------------------------------
// Per-property decoders
// ---------------------------------------------------------------------------

/// Parse the `vsn` property.
///
/// Accepts the Mix-style charlist (e.g. `"%VSN%"`, `"1.0"`) and the
/// rebar3 directive shapes documented in rebar3's `rebar_utils:vcs_vsn_cmd/3`:
///
/// - bare VCS atom: `git`, `hg`, `semver`, ...
/// - `{cmd, ShellCommand}`: command run at build time
/// - `{file, FileName}`: file read at build time
/// - `{VCS, Args}`: arbitrary VCS resource directive (e.g.
///   `{git, short}`, `{git, long}`)
///
/// Consumes the value: `Vsn::VcsTagged` carries the `Args` slot through
/// unchanged, and that is an arbitrary term.
fn parse_vsn(mut val: Term) -> Result<Vsn, AppResourceError> {
    if let Some(s) = parse_charlist(&val) {
        return Ok(Vsn::Literal(s));
    }
    // Three-way dispatch where only one arm consumes, so `into_tuple`
    // alone cannot express it: take the tuple's elements in place.
    let mut elems = match &mut val {
        Term::Atom(a) => return Ok(Vsn::Vcs(a.clone())),
        Term::Tuple(elems) if elems.len() == 2 => std::mem::take(elems).into_iter(),
        other => {
            return Err(AppResourceError::PropertyValueShape {
                property: "vsn",
                detail: "expected charlist, atom, or `{Vcs, Args}` tuple",
                got: erly_etf::describe_term(other),
            });
        }
    };
    let head_term = elems.next().expect("2-tuple has a first element");
    let args = elems.next().expect("2-tuple has a second element");

    let head = match &head_term {
        Term::Atom(a) => a.clone(),
        other => {
            return Err(AppResourceError::PropertyValueShape {
                property: "vsn",
                detail: "expected atom in first slot of `{Vcs, Args}` tuple",
                got: erly_etf::describe_term(other),
            });
        }
    };
    match head.as_str() {
        "cmd" => parse_charlist(&args)
            .map(Vsn::Cmd)
            .ok_or(AppResourceError::PropertyValueShape {
                property: "vsn",
                detail: "expected charlist as second element of `{cmd, _}`",
                got: erly_etf::describe_term(&args),
            }),
        "file" => {
            parse_charlist(&args)
                .map(Vsn::File)
                .ok_or(AppResourceError::PropertyValueShape {
                    property: "vsn",
                    detail: "expected charlist as second element of `{file, _}`",
                    got: erly_etf::describe_term(&args),
                })
        }
        _ => Ok(Vsn::VcsTagged { vcs: head, args }),
    }
}

/// Parse an atom list property: `[Atom, ...]`.
fn parse_atom_list(val: &Term, property: &'static str) -> Result<Vec<Atom>, AppResourceError> {
    let items = as_proper_list(val).ok_or_else(|| AppResourceError::PropertyValueShape {
        property,
        detail: "expected a proper list",
        got: erly_etf::describe_term(val),
    })?;

    items
        .iter()
        .map(|item| match item {
            Term::Atom(a) => Ok(a.clone()),
            other => Err(AppResourceError::PropertyValueShape {
                property,
                detail: "expected atom in list",
                got: erly_etf::describe_term(other),
            }),
        })
        .collect()
}

/// Parse a proplist property: `[{Atom, Term}, ...]`.
///
/// Consumes the value: the `Term` half of every pair is an arbitrary user
/// term (this is how `env` is decoded) and is moved into the result.
fn parse_proplist(
    val: Term,
    property: &'static str,
) -> Result<Vec<(Atom, Term)>, AppResourceError> {
    let items = erly_etf::into_list(val).map_err(|got| AppResourceError::PropertyValueShape {
        property,
        detail: "expected a proper list",
        got,
    })?;

    items
        .into_iter()
        .map(|item| {
            let mut kv = erly_etf::into_tuple(item, 2)
                .map_err(|got| AppResourceError::PropertyValueShape {
                    property,
                    detail: "expected a {atom, term} 2-tuple in proplist",
                    got,
                })?
                .into_iter();
            let key_term = kv.next().expect("2-tuple has a first element");
            let value = kv.next().expect("2-tuple has a second element");
            let key = match &key_term {
                Term::Atom(a) => a.clone(),
                other => {
                    return Err(AppResourceError::PropertyValueShape {
                        property,
                        detail: "proplist key must be atom",
                        got: erly_etf::describe_term(other),
                    });
                }
            };
            Ok((key, value))
        })
        .collect()
}

/// Parse the `mod` property value: `{Module, Args}` 2-tuple.
///
/// Returns `None` for the degenerate library shape `[]` (empty list), which
/// some OTP applications use instead of omitting the property entirely.
///
/// Consumes the value: `ModCallback::args` is an arbitrary term and is
/// moved out of the input.
fn parse_mod_callback(val: Term) -> Result<Option<ModCallback>, AppResourceError> {
    // Degenerate library shape: {mod, []} -> None.
    if matches!(val, Term::Nil) {
        return Ok(None);
    }

    // Standard shape: {Module, Args} 2-tuple.
    let mut tuple = erly_etf::into_tuple(val, 2)
        .map_err(|got| AppResourceError::PropertyValueShape {
            property: "mod",
            detail: "expected {Module, Args} 2-tuple or []",
            got,
        })?
        .into_iter();
    let module_term = tuple.next().expect("2-tuple has a first element");
    // OTP defines StartArgs as `term()` (application_controller.erl:1579-1582
    // and systools_make.erl:717-718 only validate the module atom). Accept any
    // term in the args slot.
    let args = tuple.next().expect("2-tuple has a second element");

    let module = match &module_term {
        Term::Atom(a) => a.clone(),
        other => {
            return Err(AppResourceError::PropertyValueShape {
                property: "mod",
                detail: "Module in {Module, Args} must be atom",
                got: erly_etf::describe_term(other),
            });
        }
    };

    Ok(Some(ModCallback { module, args }))
}

/// Parse the `start_phases` property.
///
/// Value is `[{Phase, Args}]` or the atom `undefined` (which surfaces as `None`).
///
/// Consumes the value: `StartPhase::args` is an arbitrary term and is
/// moved out of the input.
fn parse_start_phases(val: Term) -> Result<Option<Vec<StartPhase>>, AppResourceError> {
    // OTP allows the atom `undefined` here -> None.
    if let Term::Atom(a) = &val
        && a.as_str() == "undefined"
    {
        return Ok(None);
    }

    let items = erly_etf::into_list(val).map_err(|got| AppResourceError::PropertyValueShape {
        property: "start_phases",
        detail: "expected a proper list or the atom `undefined`",
        got,
    })?;

    let phases = items
        .into_iter()
        .map(|item| {
            let mut kv = erly_etf::into_tuple(item, 2)
                .map_err(|got| AppResourceError::PropertyValueShape {
                    property: "start_phases",
                    detail: "expected a {Phase, Args} 2-tuple in the start_phases list",
                    got,
                })?
                .into_iter();
            let phase_term = kv.next().expect("2-tuple has a first element");
            // OTP defines PhaseArgs as `term()` (app.md:79; systools_make.erl:2164-2166
            // only validates the outer list and the phase atom). Accept any term.
            let args = kv.next().expect("2-tuple has a second element");
            let phase = match &phase_term {
                Term::Atom(a) => a.clone(),
                other => {
                    return Err(AppResourceError::PropertyValueShape {
                        property: "start_phases",
                        detail: "Phase must be atom",
                        got: erly_etf::describe_term(other),
                    });
                }
            };
            Ok(StartPhase { phase, args })
        })
        .collect::<Result<Vec<StartPhase>, AppResourceError>>()?;

    Ok(Some(phases))
}

/// Parse a `pos_integer | infinity` value (used by `maxP` and `maxT`).
///
/// Accepts:
/// - The atom `infinity` -> `MaxLimit::Infinity`
/// - A positive `SmallInteger` or `Integer` -> `MaxLimit::Limit(n as u64)`
/// - `BigInt` is out-of-domain for this slot (a `pos_integer` that does not
///   fit in u64 is not a realistic maxP/maxT value); surfaces `PropertyValueShape`.
/// - Any other shape -> `PropertyValueShape`.
fn parse_max_limit(val: &Term, property: &'static str) -> Result<MaxLimit, AppResourceError> {
    match val {
        Term::Atom(a) if a.as_str() == "infinity" => Ok(MaxLimit::Infinity),
        Term::SmallInteger(n) if *n > 0 => Ok(MaxLimit::Limit(*n as u64)),
        Term::Integer(n) if *n > 0 => Ok(MaxLimit::Limit(*n as u64)),
        _ => Err(AppResourceError::PropertyValueShape {
            property,
            detail: "expected `infinity` or a positive integer",
            got: erly_etf::describe_term(val),
        }),
    }
}

/// Parse a list of charlist strings (e.g. `runtime_dependencies`).
fn parse_charlist_list(
    val: &Term,
    property: &'static str,
) -> Result<Vec<String>, AppResourceError> {
    let items = as_proper_list(val).ok_or_else(|| AppResourceError::PropertyValueShape {
        property,
        detail: "expected a proper list",
        got: erly_etf::describe_term(val),
    })?;

    items
        .iter()
        .map(|item| {
            parse_charlist(item).ok_or_else(|| AppResourceError::PropertyValueShape {
                property,
                detail: "expected charlist string in list",
                got: erly_etf::describe_term(item),
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Low-level helpers
// ---------------------------------------------------------------------------

/// Interpret a `Term` as a proper list and return its elements as a slice.
/// Returns `None` for improper lists and non-list terms.
///
/// A `Term::List` already stores its elements contiguously, so the slice
/// borrows them in place rather than collecting a `Vec` of references --
/// this runs once per property list on every `.app` parse.
pub(crate) fn as_proper_list(term: &Term) -> Option<&[Term]> {
    match term {
        Term::Nil => Some(&[]),
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return None;
            }
            Some(elements)
        }
        _ => None,
    }
}

/// Decode an Erlang charlist (proper list of integer codepoints) or an ETF
/// binary into a Rust `String`. Returns `None` if the term is not a valid
/// charlist or UTF-8 binary.
///
/// Delegates to `erly_etf::decode_string`, the workspace's charlist decoder.
/// The typed `TermDescription` it carries is dropped here because every
/// caller re-describes the offending term into its own
/// `PropertyValueShape { property, got }`, which names the property too.
pub(crate) fn parse_charlist(term: &Term) -> Option<String> {
    erly_etf::decode_string(term).ok()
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
        Term::NativeRecord(_) => "native-record",
        Term::Pid(_) => "pid",
        Term::Port(_) => "port",
        Term::Reference(_) => "reference",
        Term::Export(_) => "export",
        Term::NewFun(_) => "fun",
    }
}
