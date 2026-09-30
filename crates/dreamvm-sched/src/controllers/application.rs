//! Application resource parsing and boot descriptor packing.
//!
//! OTP's interpreted `application_controller.beam` owns application lifecycle
//! state. This module converts `.app` resources into the descriptor shape the
//! controller consumes during boot.

use dreamvm_atom_table::AtomTable;
use dreamvm_term::AtomIndex;
use erly_etf::Term;

/// The parsed contents of an OTP `.app` resource.
#[derive(Debug, Clone, Default)]
pub struct AppKeys {
    /// Application description.
    pub description: Option<String>,
    /// Application identifier.
    pub id: Option<String>,
    /// Application version.
    pub vsn: Option<String>,
    /// Modules supplied by the application.
    pub modules: Vec<String>,
    /// Maximum process count.
    pub max_p: MaxLimit,
    /// Maximum lifetime in milliseconds.
    pub max_t: MaxLimit,
    /// Registered names supplied by the application.
    pub registered: Vec<String>,
    /// Applications included in this application.
    pub included_applications: Vec<String>,
    /// Dependencies that may be absent.
    pub optional_applications: Vec<String>,
    /// Applications that must start first.
    pub dependencies: Vec<String>,
    /// Initial application environment entries.
    pub env: Vec<(Term, Term)>,
    /// Application callback module and its start argument.
    pub callback: Option<AppCallback>,
    /// Optional application start phases.
    pub start_phases: Option<Vec<(String, Term)>>,
}

/// An OTP `pos_integer() | infinity` limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MaxLimit {
    /// A positive integer limit.
    Limit(u64),
    /// No finite limit.
    #[default]
    Infinity,
}

/// The callback from an application's `mod` key.
#[derive(Debug, Clone)]
pub struct AppCallback {
    /// Module implementing the `application` behaviour.
    pub module: AtomIndex,
    /// Argument passed to `Module:start/2`.
    pub start_args: Term,
}

/// Error produced while loading an application resource.
#[derive(Debug, thiserror::Error)]
pub enum AppKeysLoadError {
    /// The bytes are not a valid OTP application resource.
    #[error("parse .app source: {0}")]
    Parse(String),
    /// A value in the resource cannot be represented as a DREAM term.
    #[error("term conversion: {0}")]
    Term(String),
    /// The application resource was not found on the configured code path.
    #[error("`{0}.app` not found on the code path")]
    NotOnPath(String),
}

/// Build the external boot descriptor accepted by `application_controller:start/1`.
///
/// Environment values and callback arguments remain external-format artifacts
/// until the selected boot executor imports them into its process heap. The
/// property list follows OTP's `systools_make:pack_app/1`; absent `mod` and
/// `start_phases` properties are omitted.
///
/// # Errors
///
/// Returns [`AppKeysLoadError::Term`] if an authored name cannot be admitted
/// to the VM's atom table. No intermediate owning VM term is constructed.
pub fn pack_app_descriptor_etf(
    name: &str,
    keys: &AppKeys,
    atoms: &AtomTable,
) -> Result<Term, AppKeysLoadError> {
    let atom = |name: &str| -> Result<Term, AppKeysLoadError> {
        atoms
            .intern(name)
            .map(|atom| Term::Atom(atom.atom().clone()))
            .map_err(|error| AppKeysLoadError::Term(error.to_string()))
    };
    let atom_list = |items: &[String]| -> Result<Term, AppKeysLoadError> {
        items
            .iter()
            .map(|item| atom(item))
            .collect::<Result<Vec<_>, _>>()
            .map(list)
    };
    let pair = |key: &str, value: Term| -> Result<Term, AppKeysLoadError> {
        Ok(Term::Tuple(vec![atom(key)?, value]))
    };
    let limit = |value| -> Result<Term, AppKeysLoadError> {
        match value {
            MaxLimit::Limit(value) => Ok(Term::BigInt(erly_etf::BigInt {
                sign: erly_etf::Sign::Positive,
                digits: value.to_le_bytes().to_vec(),
            })),
            MaxLimit::Infinity => atom("infinity"),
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
                    .map(|(key, value)| Term::Tuple(vec![key.clone(), value.clone()]))
                    .collect(),
            ),
        )?,
        pair("maxT", limit(keys.max_t)?)?,
        pair("maxP", limit(keys.max_p)?)?,
    ];
    if let Some(phases) = &keys.start_phases {
        let phases = phases
            .iter()
            .map(|(phase, args)| Ok(Term::Tuple(vec![atom(phase)?, args.clone()])))
            .collect::<Result<Vec<_>, AppKeysLoadError>>()?;
        properties.push(pair("start_phases", list(phases))?);
    }
    if let Some(callback) = &keys.callback {
        properties.push(pair(
            "mod",
            Term::Tuple(vec![
                Term::Atom(callback.module.atom().clone()),
                callback.start_args.clone(),
            ]),
        )?);
    }
    Ok(Term::Tuple(vec![
        atom("application")?,
        atom(name)?,
        list(properties),
    ]))
}

/// Parse an OTP `.app` or `.app.src` source byte stream.
///
/// # Errors
///
/// Returns [`AppKeysLoadError::Parse`] when `bytes` is not a valid `.app`
/// resource, wrapping whatever [`erly_app_resource::from_source_bytes`]
/// reports. Returns [`AppKeysLoadError::Term`] when an environment key, an
/// environment value, or the `mod` callback's start argument cannot be
/// admitted to the atom table. Parsed values remain external artifacts until
/// the boot executor imports them with the complete process root inventory.
pub fn load_app_keys_from_bytes(
    bytes: &[u8],
    atoms: &AtomTable,
) -> Result<(String, AppKeys), AppKeysLoadError> {
    let app = erly_app_resource::from_source_bytes(bytes)
        .map_err(|error| AppKeysLoadError::Parse(error.to_string()))?;
    let atom_names =
        |items: &[erly_symbols::Atom]| items.iter().map(|atom| atom.as_str().to_owned()).collect();
    let max_limit = |value| match value {
        Some(erly_app_resource::MaxLimit::Limit(value)) => MaxLimit::Limit(value),
        None | Some(erly_app_resource::MaxLimit::Infinity) => MaxLimit::Infinity,
    };

    let env = app
        .env
        .iter()
        .map(|(key, value)| {
            let key = Term::Atom(
                atoms
                    .intern(key.as_str())
                    .map_err(|error| AppKeysLoadError::Term(error.to_string()))?
                    .atom()
                    .clone(),
            );
            let value = value.clone();
            Ok((key, value))
        })
        .collect::<Result<Vec<_>, AppKeysLoadError>>()?;

    let callback = app
        .mod_callback
        .as_ref()
        .map(|callback| {
            let module = atoms
                .intern(callback.module.as_str())
                .map_err(|error| AppKeysLoadError::Term(error.to_string()))?;
            let start_args = callback.args.clone();
            Ok(AppCallback { module, start_args })
        })
        .transpose()?;

    Ok((
        app.name.as_str().to_owned(),
        AppKeys {
            description: app.description.clone(),
            id: app.id.clone(),
            vsn: match &app.vsn {
                Some(erly_app_resource::Vsn::Literal(value)) => Some(value.clone()),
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

/// Read the first `kernel.app` on the configured code path.
///
/// Embedded code-path entries are checked before the filesystem so a bundled
/// OTP runtime does not require an installation on the host.
///
/// # Errors
///
/// Returns [`AppKeysLoadError::NotOnPath`] when no `kernel.app` is found
/// (embedded or on disk) across every directory in `code_path`. Returns
/// whatever [`load_app_keys_from_bytes`] returns
/// (`AppKeysLoadError::Parse`/`Term`) for the first `kernel.app` this finds,
/// even if a later code-path directory holds a valid one -- a filesystem
/// read error (permissions, races) other than "not found" is treated the
/// same as "absent" and the search continues to the next directory.
pub fn kernel_app_keys_from_code_path(
    code_path: &dreamvm_code_server::CodePath,
    atoms: &AtomTable,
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
        return load_app_keys_from_bytes(&bytes, atoms).map(|(_, keys)| keys);
    }
    Err(AppKeysLoadError::NotOnPath("kernel".to_owned()))
}

fn charlist(value: &str) -> Term {
    list(
        value
            .chars()
            .map(|character| Term::Integer(character as i32))
            .collect(),
    )
}

fn list(elements: Vec<Term>) -> Term {
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_descriptor_uses_the_otp_application_shape() {
        let atoms = AtomTable::default();
        let keys = AppKeys {
            description: Some("Example".to_owned()),
            dependencies: vec!["kernel".to_owned()],
            ..AppKeys::default()
        };

        let packed = pack_app_descriptor_etf("sample", &keys, &atoms).unwrap();
        let Term::Tuple(elements) = &packed else {
            panic!("descriptor must be a tuple");
        };
        assert_eq!(elements.len(), 3);
        assert!(matches!(&elements[0], Term::Atom(atom) if atom.as_str() == "application"));
        assert!(matches!(&elements[1], Term::Atom(atom) if atom.as_str() == "sample"));
        assert!(matches!(&elements[2], Term::List { .. }));
    }

    #[test]
    fn packed_descriptor_omits_absent_callback_and_start_phases() {
        let atoms = AtomTable::default();
        let packed = pack_app_descriptor_etf("sample", &AppKeys::default(), &atoms).unwrap();
        let Term::Tuple(elements) = &packed else {
            panic!("descriptor must be a tuple");
        };
        let Term::List {
            elements: properties,
            tail,
        } = &elements[2]
        else {
            panic!("properties must be a proper list");
        };
        assert!(matches!(tail.as_ref(), Term::Nil));
        let names: Vec<_> = properties
            .iter()
            .map(|property| {
                let Term::Tuple(fields) = property else {
                    panic!("property pair");
                };
                let Term::Atom(name) = &fields[0] else {
                    panic!("property name");
                };
                name.as_str()
            })
            .collect();
        assert!(!names.contains(&"start_phases"));
        assert!(!names.contains(&"mod"));
    }

    #[test]
    fn parses_minimal_application_source() {
        let atoms = AtomTable::default();
        let (name, keys) = load_app_keys_from_bytes(
            b"{application, sample, [{vsn, \"1.2.3\"}, {applications, [kernel]}]}.",
            &atoms,
        )
        .unwrap();

        assert_eq!(name, "sample");
        assert_eq!(keys.vsn.as_deref(), Some("1.2.3"));
        assert_eq!(keys.dependencies, ["kernel"]);
    }

    #[test]
    fn reports_invalid_application_source() {
        let error =
            load_app_keys_from_bytes(b"not an application", &AtomTable::default()).unwrap_err();
        assert!(matches!(error, AppKeysLoadError::Parse(_)));
    }

    #[test]
    fn reports_atom_cap_exhaustion_instead_of_panicking() {
        // A `.app` whose env keys need new atoms, against a table with no room
        // to intern them. Interning the key must degrade to a typed error (the
        // same graceful path the env *values* already take) rather than panic
        // the VM -- this is a `pub fn` an embedder can hand untrusted bytes.
        let atoms = AtomTable::new(0);
        let error = load_app_keys_from_bytes(
            b"{application, sample, [{env, [{some_env_key, 1}]}]}.",
            &atoms,
        )
        .unwrap_err();
        assert!(matches!(error, AppKeysLoadError::Term(_)));
    }
}
