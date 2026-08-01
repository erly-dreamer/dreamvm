//! Application resource parsing and boot descriptor packing.
//!
//! OTP's interpreted `application_controller.beam` owns application lifecycle
//! state. This module converts `.app` resources into the descriptor shape the
//! controller consumes during boot.

use dreamvm_atom_table::AtomTable;
use dreamvm_term::{AtomIndex, Term};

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

/// Build the `{application, Name, Properties}` descriptor accepted by
/// `application_controller:start/1`.
///
/// The property list matches `systools_make:pack_app/1`. The `mod` and
/// `start_phases` properties are omitted when the application does not define
/// them, matching OTP's `behave/1` filter.
///
/// # Panics
///
/// Panics if interning any atom this function builds fails: the fixed
/// property-name and `"application"`/`"infinity"` literals, `name`, every
/// entry of `keys.modules`/`registered`/`dependencies`/
/// `optional_applications`/`included_applications`, and every start-phase
/// name in `keys.start_phases`. Every one of those strings can originate
/// from a parsed `.app` resource ([`load_app_keys_from_bytes`]) or from a
/// caller-built [`AppKeys`], so a name longer than 255 characters
/// (`dreamvm_atom_table::AtomTableError::NameTooLong`) or an atom table
/// already at its configured cap
/// (`dreamvm_atom_table::AtomTableError::CapExceeded`) both reach this
/// panic rather than a typed error -- a hostile or malformed `.app` file can
/// crash the VM here instead of failing packing gracefully.
pub fn pack_app_descriptor_term(name: &str, keys: &AppKeys, atoms: &AtomTable) -> Term {
    // NOTE: `name` here ranges over caller- and `.app`-sourced strings (see
    // this function's `# Panics`); an intern failure (name too long, or the
    // atom table at cap) panics instead of returning a typed error.
    let atom = |name: &str| {
        Term::atom_indexed(atoms.intern(name).expect("application descriptor atom cap"))
    };
    let atom_list = |items: &[String]| list(items.iter().map(|item| atom(item)).collect());
    let pair = |key: &str, value: Term| Term::tuple2(atom(key), value);
    let limit = |value| match value {
        MaxLimit::Limit(value) => Term::from(value as i64),
        MaxLimit::Infinity => atom("infinity"),
    };

    let mut properties = vec![
        pair(
            "description",
            charlist(keys.description.as_deref().unwrap_or_default()),
        ),
        pair("vsn", charlist(keys.vsn.as_deref().unwrap_or_default())),
        pair("id", charlist(keys.id.as_deref().unwrap_or_default())),
        pair("modules", atom_list(&keys.modules)),
        pair("registered", atom_list(&keys.registered)),
        pair("applications", atom_list(&keys.dependencies)),
        pair(
            "optional_applications",
            atom_list(&keys.optional_applications),
        ),
        pair(
            "included_applications",
            atom_list(&keys.included_applications),
        ),
        pair(
            "env",
            list(
                keys.env
                    .iter()
                    .map(|(key, value)| Term::tuple2(key.clone(), value.clone()))
                    .collect(),
            ),
        ),
        pair("maxT", limit(keys.max_t)),
        pair("maxP", limit(keys.max_p)),
    ];

    if let Some(phases) = &keys.start_phases {
        properties.push(pair(
            "start_phases",
            list(
                phases
                    .iter()
                    .map(|(phase, args)| Term::tuple2(atom(phase), args.clone()))
                    .collect(),
            ),
        ));
    }
    if let Some(callback) = &keys.callback {
        properties.push(pair(
            "mod",
            Term::tuple2(
                Term::atom_indexed(callback.module.clone()),
                callback.start_args.clone(),
            ),
        ));
    }

    Term::tuple(vec![atom("application"), atom(name), list(properties)])
}

/// Build the ETF form of [`pack_app_descriptor_term`].
///
/// # Panics
///
/// Inherits every panic condition of [`pack_app_descriptor_term`] (atom
/// interning on caller- or `.app`-sourced strings). Additionally panics if
/// the built descriptor contains a shape [`dreamvm_etf::dream_to_etf`]
/// cannot serialise -- in practice a `Repr::Resource` or other internal-only
/// leaf reached through `keys.env`'s values or `keys.callback`'s
/// `start_args`, both caller-supplied `Term`s that an `AppKeys` built by
/// hand (rather than via [`load_app_keys_from_bytes`]) could populate with
/// an unencodable term.
pub fn pack_app_descriptor_etf(name: &str, keys: &AppKeys, atoms: &AtomTable) -> erly_etf::Term {
    dreamvm_etf::dream_to_etf(&pack_app_descriptor_term(name, keys, atoms))
        .expect("application descriptors contain only ETF-encodable terms")
}

/// Parse an OTP `.app` or `.app.src` source byte stream.
///
/// # Errors
///
/// Returns [`AppKeysLoadError::Parse`] when `bytes` is not a valid `.app`
/// resource, wrapping whatever [`erly_app_resource::from_source_bytes`]
/// reports. Returns [`AppKeysLoadError::Term`] when an environment key, an
/// environment value, or the `mod` callback's start argument cannot be
/// interned or converted -- an atom-table failure from
/// [`AtomTable::intern`] or an [`dreamvm_etf::EtfError`] from
/// [`dreamvm_etf::etf_to_dream`], both stringified into the variant.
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
            let key = Term::atom_indexed(
                atoms
                    .intern(key.as_str())
                    .map_err(|error| AppKeysLoadError::Term(error.to_string()))?,
            );
            let value = dreamvm_etf::etf_to_dream(value, atoms)
                .map_err(|error| AppKeysLoadError::Term(error.to_string()))?;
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
            let start_args = dreamvm_etf::etf_to_dream(&callback.args, atoms)
                .map_err(|error| AppKeysLoadError::Term(error.to_string()))?;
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
            .map(|character| Term::int(character as i64))
            .collect(),
    )
}

fn list(items: Vec<Term>) -> Term {
    items
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, head| Term::cons(head, tail))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::ReprView;

    #[test]
    fn packed_descriptor_uses_the_otp_application_shape() {
        let atoms = AtomTable::default();
        let keys = AppKeys {
            description: Some("Example".to_owned()),
            dependencies: vec!["kernel".to_owned()],
            ..AppKeys::default()
        };

        let packed = pack_app_descriptor_term("sample", &keys, &atoms);
        let ReprView::Tuple(elements) = packed.view() else {
            panic!("descriptor must be a tuple");
        };
        assert_eq!(elements.len(), 3);
        assert!(
            matches!(elements[0].view(), ReprView::Atom(atom) if atom.atom().as_str() == "application")
        );
        assert!(
            matches!(elements[1].view(), ReprView::Atom(atom) if atom.atom().as_str() == "sample")
        );
        assert!(matches!(elements[2].view(), ReprView::Cons(_, _)));
    }

    #[test]
    fn packed_descriptor_omits_absent_callback_and_start_phases() {
        let atoms = AtomTable::default();
        let packed = pack_app_descriptor_term("sample", &AppKeys::default(), &atoms);
        let ReprView::Tuple(elements) = packed.view() else {
            panic!("descriptor must be a tuple");
        };
        let mut properties = &elements[2];
        let mut names = Vec::new();
        while let ReprView::Cons(property, tail) = properties.view() {
            if let ReprView::Tuple(fields) = property.view()
                && let ReprView::Atom(name) = fields[0].view()
            {
                names.push(name.atom().as_str());
            }
            properties = tail;
        }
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
