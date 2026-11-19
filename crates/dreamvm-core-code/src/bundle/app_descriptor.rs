//! OTP `.app` resource loading and `application_controller:start/1` ETF
//! descriptor packing over [`crate::CodePath`] and `erly-app-resource`.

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

fn make_atom_term(name: &str) -> Result<Term, AppKeysLoadError> {
    Atom::from_utf8(name.as_bytes())
        .map(Term::Atom)
        .map_err(|err| AppKeysLoadError::Term(err.to_string()))
}

fn charlist(value: &str) -> Term {
    list(value.chars().map(|ch| Term::Integer(ch as i32)).collect())
}

fn list(elements: Vec<Term>) -> Term {
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

/// Build the external `{application, Name, Properties}` ETF tuple expected by
/// OTP's `application_controller:start/1` (`systools_make:pack_app/1`).
pub fn pack_app_descriptor_etf(name: &str, keys: &AppKeys) -> Result<Term, AppKeysLoadError> {
    let atom_list = |items: &[String]| -> Result<Term, AppKeysLoadError> {
        items
            .iter()
            .map(|item| make_atom_term(item))
            .collect::<Result<Vec<_>, _>>()
            .map(list)
    };
    let pair = |key: &str, value: Term| -> Result<Term, AppKeysLoadError> {
        Ok(Term::Tuple(vec![make_atom_term(key)?, value]))
    };
    let limit = |value| -> Result<Term, AppKeysLoadError> {
        match value {
            MaxLimit::Limit(v) => Ok(Term::BigInt(erly_etf::BigInt {
                sign: erly_etf::Sign::Positive,
                digits: v.to_le_bytes().to_vec(),
            })),
            MaxLimit::Infinity => make_atom_term("infinity"),
        }
    };

    let mut properties = vec![
        pair(
            "description",
            charlist(keys.description.as_deref().unwrap_or_default()),
        )?,
        pair("vsn", charlist(keys.vsn.as_deref().unwrap_or_default()))?,
        pair("id", charlist(keys.id.as_deref().unwrap_or_default()))?,
        pair("modules", atom_list(&keys.modules)?)?,
        pair("registered", atom_list(&keys.registered)?)?,
        pair("applications", atom_list(&keys.dependencies)?)?,
        pair(
            "optional_applications",
            atom_list(&keys.optional_applications)?,
        )?,
        pair(
            "included_applications",
            atom_list(&keys.included_applications)?,
        )?,
        pair(
            "env",
            list(
                keys.env
                    .iter()
                    .map(|(k, v)| Term::Tuple(vec![k.clone(), v.clone()]))
                    .collect(),
            ),
        )?,
        pair("maxT", limit(keys.max_t)?)?,
        pair("maxP", limit(keys.max_p)?)?,
    ];
    if let Some(phases) = &keys.start_phases {
        let phases = phases
            .iter()
            .map(|(phase, args)| Ok(Term::Tuple(vec![make_atom_term(phase)?, args.clone()])))
            .collect::<Result<Vec<_>, AppKeysLoadError>>()?;
        properties.push(pair("start_phases", list(phases))?);
    }
    if let Some(cb) = &keys.callback {
        properties.push(pair(
            "mod",
            Term::Tuple(vec![Term::Atom(cb.module.clone()), cb.start_args.clone()]),
        )?);
    }
    Ok(Term::Tuple(vec![
        make_atom_term("application")?,
        make_atom_term(name)?,
        list(properties),
    ]))
}

/// Parse an OTP `.app` or `.app.src` byte slice into `(app_name, AppKeys)`.
pub fn load_app_keys_from_bytes(bytes: &[u8]) -> Result<(String, AppKeys), AppKeysLoadError> {
    let app = erly_app_resource::from_source_bytes(bytes)
        .map_err(|err| AppKeysLoadError::Parse(err.to_string()))?;
    let atom_names = |items: &[Atom]| items.iter().map(|a| a.as_str().to_owned()).collect();
    let max_limit = |v| match v {
        Some(erly_app_resource::MaxLimit::Limit(n)) => MaxLimit::Limit(n),
        None | Some(erly_app_resource::MaxLimit::Infinity) => MaxLimit::Infinity,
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
    Ok((
        app.name.as_str().to_owned(),
        AppKeys {
            description: app.description,
            id: app.id,
            vsn: match app.vsn {
                Some(erly_app_resource::Vsn::Literal(v)) => Some(v),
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
            start_phases: None,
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
    fn packed_descriptor_matches_otp_application_tuple_shape() {
        let keys = AppKeys {
            description: Some("Example".to_owned()),
            dependencies: vec!["kernel".to_owned()],
            ..AppKeys::default()
        };
        let packed = pack_app_descriptor_etf("sample", &keys).expect("pack sample app");
        let Term::Tuple(elements) = &packed else {
            panic!("descriptor must be a tuple");
        };
        assert_eq!(elements.len(), 3);
        assert!(matches!(&elements[0], Term::Atom(a) if a.as_str() == "application"));
        assert!(matches!(&elements[1], Term::Atom(a) if a.as_str() == "sample"));
        assert!(matches!(&elements[2], Term::List { .. }));
    }
}
