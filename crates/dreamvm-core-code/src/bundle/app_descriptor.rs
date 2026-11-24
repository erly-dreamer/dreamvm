//! OTP `.app` resource loading and `application_controller:start/1` ETF
//! descriptor packing over [`crate::CodePath`] and [`erly_release::app_resource`].

use erly_etf::Term;
use erly_symbols::Atom;
use thiserror::Error;

/// Upper bound (`maxT` / `maxP`) carried in an OTP `.app` descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MaxLimit {
    /// Explicit positive upper bound.
    Limit(u64),
    /// Unbounded (`infinity`).
    #[default]
    Infinity,
}

/// Optional `{Mod, StartArgs}` application callback entry in an OTP `.app` descriptor.
#[derive(Debug, Clone, PartialEq)]
pub struct AppCallback {
    /// Callback module atom.
    pub module: Atom,
    /// Start argument term passed to `Module:start(normal, StartArgs)`.
    pub start_args: Term,
}

/// Parsed OTP `.app` keys ready for `application_controller:start/1` packing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppKeys {
    pub description: Option<String>,
    pub id: Option<String>,
    pub vsn: Option<String>,
    pub modules: Vec<String>,
    pub max_p: MaxLimit,
    pub max_t: MaxLimit,
    pub registered: Vec<String>,
    pub included_applications: Vec<String>,
    pub optional_applications: Vec<String>,
    pub dependencies: Vec<String>,
    pub env: Vec<(Term, Term)>,
    pub callback: Option<AppCallback>,
    pub start_phases: Option<Vec<(String, Term)>>,
}

/// Errors surfaced while reading or packing an OTP `.app` resource.
#[derive(Debug, Error)]
pub enum AppKeysLoadError {
    /// `.app` source bytes failed `erly-app-resource` parsing.
    #[error("failed to parse `.app` resource: {0}")]
    Parse(String),
    /// An authored atom name violated OTP atom encoding bounds.
    #[error("invalid atom in `.app` resource: {0}")]
    Term(String),
    /// Requested `<name>.app` was not found on any configured code-path entry.
    #[error("`{0}.app` not found on the code path")]
    NotOnPath(String),
}

fn parse_atom(name: &str) -> Result<Atom, AppKeysLoadError> {
    Atom::from_utf8(name.as_bytes()).map_err(|err| AppKeysLoadError::Term(err.to_string()))
}

fn parse_atoms(items: &[String]) -> Result<Vec<Atom>, AppKeysLoadError> {
    items.iter().map(|item| parse_atom(item)).collect()
}

const fn to_erly_limit(limit: MaxLimit) -> erly_release::app_resource::MaxLimit {
    match limit {
        MaxLimit::Limit(v) => erly_release::app_resource::MaxLimit::Limit(v),
        MaxLimit::Infinity => erly_release::app_resource::MaxLimit::Infinity,
    }
}

/// Build the external `{application, Name, Properties}` ETF tuple expected by
/// OTP's `application_controller:start/1` (`systools_make:pack_app/1`) via
/// [`erly_release::app_resource::App::to_packed_term`].
pub fn pack_app_descriptor_etf(name: &str, keys: &AppKeys) -> Result<Term, AppKeysLoadError> {
    let mut env = Vec::with_capacity(keys.env.len());
    let mut non_atom_env = Vec::new();
    for (k, v) in &keys.env {
        match k {
            Term::Atom(atom) => env.push((atom.clone(), v.clone())),
            other => non_atom_env.push(Term::Tuple(vec![other.clone(), v.clone()])),
        }
    }
    let start_phases = keys
        .start_phases
        .as_ref()
        .map(|phases| {
            phases
                .iter()
                .map(|(phase, args)| {
                    Ok(erly_release::app_resource::StartPhase {
                        phase: parse_atom(phase)?,
                        args: args.clone(),
                    })
                })
                .collect::<Result<Vec<_>, AppKeysLoadError>>()
        })
        .transpose()?;
    let app = erly_release::app_resource::App {
        name: parse_atom(name)?,
        description: keys.description.clone(),
        id: keys.id.clone(),
        vsn: keys
            .vsn
            .clone()
            .map(erly_release::app_resource::Vsn::Literal),
        modules: parse_atoms(&keys.modules)?,
        registered: parse_atoms(&keys.registered)?,
        applications: parse_atoms(&keys.dependencies)?,
        optional_applications: parse_atoms(&keys.optional_applications)?,
        included_applications: parse_atoms(&keys.included_applications)?,
        env,
        mod_callback: keys
            .callback
            .as_ref()
            .map(|cb| erly_release::app_resource::ModCallback {
                module: cb.module.clone(),
                args: cb.start_args.clone(),
            }),
        start_phases,
        max_p: Some(to_erly_limit(keys.max_p)),
        max_t: Some(to_erly_limit(keys.max_t)),
        runtime_dependencies: Vec::new(),
        other: Vec::new(),
    };
    let mut packed = app.to_packed_term();
    if !non_atom_env.is_empty()
        && let Term::Tuple(ref mut top) = packed
        && let Some(Term::List {
            elements: props, ..
        }) = top.get_mut(2)
    {
        for prop in props {
            if let Term::Tuple(kv) = prop
                && matches!(kv.first(), Some(Term::Atom(a)) if a.as_str() == "env")
                && let Some(env_slot) = kv.get_mut(1)
            {
                match env_slot {
                    Term::Nil => {
                        *env_slot = Term::List {
                            elements: non_atom_env,
                            tail: Box::new(Term::Nil),
                        };
                    }
                    Term::List { elements, .. } => elements.extend(non_atom_env),
                    _ => {}
                }
                break;
            }
        }
    }
    Ok(packed)
}

/// Parse an OTP `.app` or `.app.src` byte slice into `(app_name, AppKeys)`.
pub fn load_app_keys_from_bytes(bytes: &[u8]) -> Result<(String, AppKeys), AppKeysLoadError> {
    let app = erly_release::app_resource::from_source_bytes(bytes)
        .map_err(|err| AppKeysLoadError::Parse(err.to_string()))?;
    let atom_names = |items: &[Atom]| items.iter().map(|a| a.as_str().to_owned()).collect();
    let max_limit = |v| match v {
        Some(erly_release::app_resource::MaxLimit::Limit(n)) => MaxLimit::Limit(n),
        None | Some(erly_release::app_resource::MaxLimit::Infinity) => MaxLimit::Infinity,
    };
    let env = app
        .env
        .into_iter()
        .map(|(k, v)| (Term::Atom(k), v))
        .collect();
    let callback = app.mod_callback.map(|cb| AppCallback {
        module: cb.module,
        start_args: cb.args,
    });
    let start_phases = app.start_phases.map(|phases| {
        phases
            .into_iter()
            .map(|sp| (sp.phase.as_str().to_owned(), sp.args))
            .collect()
    });
    Ok((
        app.name.as_str().to_owned(),
        AppKeys {
            description: app.description,
            id: app.id,
            vsn: match app.vsn {
                Some(erly_release::app_resource::Vsn::Literal(v)) => Some(v),
                _ => None,
            },
            modules: atom_names(&app.modules),
            max_p: max_limit(app.max_p),
            max_t: max_limit(app.max_t),
            registered: atom_names(&app.registered),
            included_applications: atom_names(&app.included_applications),
            optional_applications: atom_names(&app.optional_applications),
            dependencies: atom_names(&app.applications),
            env,
            callback,
            start_phases,
        },
    ))
}

/// Read and parse the first `kernel.app` found on `code_path` (embedded archives checked first).
pub fn kernel_app_keys_from_code_path(
    code_path: &crate::CodePath,
) -> Result<AppKeys, AppKeysLoadError> {
    for directory in code_path.get_path() {
        let path = directory.join("kernel.app");
        let bytes = match code_path.embedded_read_file(&path) {
            Some(bytes) => bytes,
            None => match std::fs::read(path) {
                Ok(bytes) => bytes,
                Err(_) => continue,
            },
        };
        return load_app_keys_from_bytes(&bytes).map(|(_, keys)| keys);
    }
    Err(AppKeysLoadError::NotOnPath("kernel".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_descriptor_preserves_start_phases_and_roundtrips() {
        let src = br#"{application, sample,
 [{description, "Example"},
  {vsn, "0.1.0"},
  {applications, [kernel]},
  {start_phases, [{migrate, [up]}, {warm, ok}]},
  {mod, {sample_app, []}}]}.
"#;
        let (name, keys) = load_app_keys_from_bytes(src).expect("parse sample .app");
        assert_eq!(name, "sample");
        assert_eq!(keys.start_phases.as_ref().map(Vec::len), Some(2));
        let packed = pack_app_descriptor_etf(&name, &keys).expect("pack sample app");
        let reparsed =
            erly_release::app_resource::from_term(packed).expect("reparse packed descriptor");
        assert_eq!(reparsed.name.as_str(), "sample");
        assert_eq!(reparsed.start_phases.as_ref().map(Vec::len), Some(2));
    }
}
