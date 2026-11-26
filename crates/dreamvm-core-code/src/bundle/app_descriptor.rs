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

/// Startup keys projected from an OTP `.app` resource for descriptor packing.
///
/// The projection carries description, id, literal vsn, modules, registered
/// names, required, optional and included applications, env, mod, start_phases,
/// maxP, and maxT. Use [`crate::parse_app_resource`] to retain release metadata,
/// nonliteral version tags, and other authored keys.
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
    /// Environment entries with atom keys, in source order.
    pub env: Vec<(Atom, Term)>,
    pub callback: Option<AppCallback>,
    pub start_phases: Option<Vec<(String, Term)>>,
}

/// Errors surfaced while reading or packing an OTP `.app` resource.
#[derive(Debug, Error)]
pub enum AppKeysLoadError {
    /// A resource could not be read or admitted as an application descriptor.
    #[error("invalid `.app` resource: {0}")]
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
/// [`erly_release::app_resource::App::to_packed_term`]. Environment keys must
/// be atoms, as required by the controller.
pub fn pack_app_descriptor_etf(name: &str, keys: &AppKeys) -> Result<Term, AppKeysLoadError> {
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
        env: keys.env.clone(),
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
    Ok(app.to_packed_term())
}

/// Parse an OTP `.app` or `.app.src` into its declared name and [`AppKeys`]
/// startup projection.
pub fn load_app_keys_from_bytes(bytes: &[u8]) -> Result<(String, AppKeys), AppKeysLoadError> {
    let app = erly_release::app_resource::from_source_bytes(bytes)
        .map_err(|err| AppKeysLoadError::Parse(err.to_string()))?;
    Ok((app.name.as_str().to_owned(), project_startup_keys(app)))
}

fn project_startup_keys(app: erly_release::app_resource::App) -> AppKeys {
    let atom_names = |items: &[Atom]| items.iter().map(|a| a.as_str().to_owned()).collect();
    let max_limit = |v| match v {
        Some(erly_release::app_resource::MaxLimit::Limit(n)) => MaxLimit::Limit(n),
        None | Some(erly_release::app_resource::MaxLimit::Infinity) => MaxLimit::Infinity,
    };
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
        env: app.env,
        callback,
        start_phases,
    }
}

/// Read the first `kernel.app` from the ordered code path's embedded roots
/// and host directories. An embedded root owns its namespace, including misses.
///
/// The resource must declare `kernel` and fit [`crate::MAX_APP_RESOURCE_BYTES`].
/// A selected resource's read, parse, or identity failure reports its path.
pub fn kernel_app_keys_from_code_path(
    code_path: &crate::CodePath,
) -> Result<AppKeys, AppKeysLoadError> {
    use std::io::ErrorKind;

    use super::code_path::read_host_file;

    for directory in code_path.get_path() {
        let path = directory.join("kernel.app");
        let invalid =
            |reason: &str| AppKeysLoadError::Parse(format!("{}: {reason}", path.display()));
        let bytes = if code_path.embedded_owns(&path) {
            let Some(metadata) = code_path.embedded_metadata(&path) else {
                continue;
            };
            if metadata.size > crate::MAX_APP_RESOURCE_BYTES as u64 {
                return Err(invalid(
                    "resource exceeds the application resource byte limit",
                ));
            }
            code_path
                .embedded_read_file_cow(&path)
                .ok_or_else(|| invalid("could not read embedded resource"))?
        } else {
            match read_host_file(&path, crate::MAX_APP_RESOURCE_BYTES as u64) {
                Ok(bytes) => std::borrow::Cow::Owned(bytes),
                Err(error)
                    if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
                {
                    continue;
                }
                Err(error) => return Err(invalid(&error.to_string())),
            }
        };
        let app = erly_release::app_resource::from_source_bytes(&bytes)
            .map_err(|error| invalid(&error.to_string()))?;
        if app.name.as_str() != "kernel" {
            return Err(invalid(&format!(
                "expected application kernel, found {}",
                app.name
            )));
        }
        return Ok(project_startup_keys(app));
    }
    Err(AppKeysLoadError::NotOnPath("kernel".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kernel_resource_skips_host_files_below_an_embedded_root() {
        let dir = tempfile::tempdir().unwrap();
        let embedded = dir.path().join("embedded");
        let later = dir.path().join("later");
        for path in [&embedded, &later] {
            std::fs::create_dir(path).unwrap();
        }
        std::fs::write(
            embedded.join("kernel.app"),
            br#"{application, kernel, [{description, "host overlay"}]}."#,
        )
        .unwrap();
        std::fs::write(later.join("kernel.app"), b"{application, kernel, []}.").unwrap();
        let mut path = crate::CodePath::from_dirs([embedded.clone(), later]);
        let zip = super::super::ez_archive::tests::make_ez_bytes("other", "test", b"");
        path.add_embedded_archive(crate::EmbeddedArchive::from_zip_bytes(
            zip,
            embedded.to_str().unwrap(),
        ));
        assert_eq!(
            kernel_app_keys_from_code_path(&path).unwrap(),
            AppKeys::default()
        );
    }

    #[test]
    fn kernel_resource_rejects_the_wrong_identity_at_the_selected_path() {
        let dir = tempfile::tempdir().unwrap();
        let filename = dir.path().join("kernel.app");
        std::fs::write(&filename, b"{application, other, []}.").unwrap();
        let path = crate::CodePath::from_dirs([dir.path().to_owned()]);
        let error = kernel_app_keys_from_code_path(&path)
            .unwrap_err()
            .to_string();
        assert!(error.contains(filename.to_str().unwrap()), "{error}");
        assert!(error.contains("other"), "{error}");
    }

    #[test]
    fn kernel_resource_reports_read_failure_at_the_selected_path() {
        let broken = tempfile::tempdir().unwrap();
        let healthy = tempfile::tempdir().unwrap();
        let filename = broken.path().join("kernel.app");
        std::fs::create_dir(&filename).unwrap();
        std::fs::write(
            healthy.path().join("kernel.app"),
            b"{application, kernel, []}.",
        )
        .unwrap();
        let path =
            crate::CodePath::from_dirs([broken.path().to_owned(), healthy.path().to_owned()]);
        let error = kernel_app_keys_from_code_path(&path)
            .unwrap_err()
            .to_string();
        assert!(error.contains(filename.to_str().unwrap()), "{error}");
    }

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
        let atom = |name| Term::Atom(parse_atom(name).unwrap());
        let expected = [
            (
                "migrate".to_owned(),
                Term::List {
                    elements: vec![atom("up")],
                    tail: Box::new(Term::Nil),
                },
            ),
            ("warm".to_owned(), atom("ok")),
        ];
        assert_eq!(keys.start_phases.as_deref(), Some(expected.as_slice()));
        let packed = pack_app_descriptor_etf(&name, &keys).expect("pack sample app");
        let reparsed =
            erly_release::app_resource::from_term(packed).expect("reparse packed descriptor");
        assert_eq!(reparsed.name.as_str(), "sample");
        let actual: Vec<_> = reparsed
            .start_phases
            .unwrap()
            .into_iter()
            .map(|phase| (phase.phase.as_str().to_owned(), phase.args))
            .collect();
        assert_eq!(actual, expected);
    }
}
