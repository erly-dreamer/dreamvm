//! Assemble a self-contained DREAM executable from `dream.build.toml`.
//!
//! The manifest selects minimal, OTP, or Elixir runtime contents and may add
//! ordered BEAM projects, already-built applications, and native Rust crates.
//! `dreamvm build` validates those inputs, emits a small Cargo binary around the shared CLI,
//! resolves and records its dependency lockfile, and stamps runtime profile,
//! application, and native-crate provenance into the executable. Generated
//! application binaries contain only their selected runtime archives; the
//! assembly source bundle remains a build input, not runtime payload.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use dreamvm_build::pack_application;

use crate::{EXIT_SUCCESS, EXIT_USAGE};

mod beam_project;

pub(super) fn maybe_run_internal_producer_supervisor() -> Option<ExitCode> {
    beam_project::maybe_run_internal_producer_supervisor()
}

/// Exit 5: the generated `cargo build` failed (a native crate did not compile,
/// or the toolchain is missing). Distinct from a manifest/usage error (2) so CI
/// can tell "you wrote the manifest wrong" from "the build broke."
const EXIT_BUILD_FAILED: u8 = 5;

/// Maximum application archives carried by one generated executable.
pub const MAX_BUNDLED_APPLICATIONS: usize = 256;
/// Maximum aggregate compressed archive bytes carried by one executable.
pub const MAX_APPLICATION_BUNDLE_ARCHIVE_BYTES: u64 = 1024 * 1024 * 1024;
/// Maximum aggregate uncompressed bytes across all application archives.
pub const MAX_APPLICATION_BUNDLE_UNCOMPRESSED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Maximum aggregate ZIP entries across every application archive.
pub const MAX_APPLICATION_BUNDLE_FILES: usize = 65_536;
/// Default deadline for each command run by a BEAM project producer.
const DEFAULT_PRODUCER_TIMEOUT_SECONDS: u64 = 30 * 60;

// ---------------------------------------------------------------------------
// The build manifest (dream.build.toml)
// ---------------------------------------------------------------------------

/// The parsed `dream.build.toml`. Strict: an unknown top-level key is a loud
/// error, pointing a confused operator at the runtime/`dream.toml` split.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildManifest {
    /// Runtime contents selected for the generated executable.
    pub runtime: RuntimeSection,
    /// Already-built OTP applications, in deterministic code-path order.
    #[serde(default)]
    pub applications: Vec<ApplicationSection>,
    /// BEAM-language projects that produce already-built OTP application trees.
    #[serde(default)]
    pub beam_projects: Vec<BeamProjectSection>,
    /// The `[native]` section.
    #[serde(default)]
    pub native: NativeSection,
}

/// A build-tool adapter. Producers only create application trees; the
/// canonical DREAM application packer still owns validation and embedding.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum BeamProjectSection {
    /// A Mix project compiled with `MIX_ENV=prod`.
    Mix(MixProjectSection),
    /// A rebar3 project compiled under its selected profile.
    Rebar3(Rebar3ProjectSection),
    /// A Gleam project exported as a production Erlang shipment.
    Gleam(GleamProjectSection),
}

/// One production Mix project.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MixProjectSection {
    /// Project directory containing `mix.exs`, relative to the build manifest.
    /// Defaults to the manifest directory.
    #[serde(default = "default_mix_project")]
    pub project: PathBuf,
    /// Optional Mix executable override. A relative path containing a separator
    /// is resolved from the build manifest; a bare name is resolved through
    /// PATH. When omitted, DREAM runs the current executable's `mix` command.
    #[serde(default)]
    pub tool: Option<PathBuf>,
    /// Deadline for each Mix command run by this producer.
    #[serde(default = "default_producer_timeout_seconds")]
    pub timeout_seconds: u64,
}

fn default_mix_project() -> PathBuf {
    PathBuf::from(".")
}

fn default_producer_timeout_seconds() -> u64 {
    DEFAULT_PRODUCER_TIMEOUT_SECONDS
}

/// One rebar3 project.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rebar3ProjectSection {
    /// Project directory containing `rebar.config`, relative to the build
    /// manifest. Defaults to the manifest directory.
    #[serde(default = "default_beam_project")]
    pub project: PathBuf,
    /// Optional rebar3 executable override. When omitted, DREAM acquires the
    /// repository-pinned version from the build host or its checked official
    /// download, then reuses the verified object from its persistent cache.
    #[serde(default)]
    pub tool: Option<PathBuf>,
    /// rebar3 profile to compile. The default profile invokes `rebar3 compile`
    /// without an `as` clause.
    #[serde(default = "default_rebar3_profile")]
    pub profile: String,
    /// Deadline for each rebar3 command run by this producer.
    #[serde(default = "default_producer_timeout_seconds")]
    pub timeout_seconds: u64,
}

fn default_rebar3_profile() -> String {
    "default".to_string()
}

/// One Gleam project exported for the Erlang target.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GleamProjectSection {
    /// Project directory containing `gleam.toml`, relative to the build
    /// manifest. Defaults to the manifest directory.
    #[serde(default = "default_beam_project")]
    pub project: PathBuf,
    /// Optional Gleam executable override. When omitted, DREAM acquires the
    /// repository-pinned version from the build host or its checked official
    /// download, then reuses the verified object from its persistent cache.
    #[serde(default)]
    pub tool: Option<PathBuf>,
    /// Deadline for each Gleam command run by this producer.
    #[serde(default = "default_producer_timeout_seconds")]
    pub timeout_seconds: u64,
}

fn default_beam_project() -> PathBuf {
    PathBuf::from(".")
}

/// Runtime selection for an assembled executable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeSection {
    /// `minimal`, `otp`, or `elixir`.
    pub profile: ManifestRuntimeProfile,
}

/// Strict manifest spelling for [`dreamvm_code_server::RuntimeProfile`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ManifestRuntimeProfile {
    /// No bundled OTP or Elixir; may carry a self-contained application.
    Minimal,
    /// OTP and optional application payloads.
    Otp,
    /// OTP, Elixir, and optional application payloads.
    Elixir,
}

impl ManifestRuntimeProfile {
    fn runtime_profile(self) -> dreamvm_code_server::RuntimeProfile {
        match self {
            Self::Minimal => dreamvm_code_server::RuntimeProfile::Minimal,
            Self::Otp => dreamvm_code_server::RuntimeProfile::Otp,
            Self::Elixir => dreamvm_code_server::RuntimeProfile::Elixir,
        }
    }
}

/// One already-built OTP application tree.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationSection {
    /// OTP application atom name.
    pub name: String,
    /// Application version used in its virtual library directory.
    pub version: String,
    /// Directory containing `ebin/` and optional `priv/`, relative to the
    /// build manifest unless absolute.
    pub path: PathBuf,
}

/// The `[native]` section: the crate list to compile in.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct NativeSection {
    /// `crates = [ { name = "...", version = "..." }, ... ]`.
    pub crates: Vec<CrateEntry>,
}

/// One native crate declaration. Exactly one source must be given: a registry
/// `version`, a `git` URL, or a local `path`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CrateEntry {
    /// The crate name (the Rust crate that carries the `#[bif]`/inventory
    /// registrations linked in via `use <name> as _;`).
    pub name: String,
    /// A registry version requirement (`"1.3.0"`), written to the generated
    /// `Cargo.toml` verbatim.
    #[serde(default)]
    pub version: Option<String>,
    /// A git source URL, mutually exclusive with `version`.
    #[serde(default)]
    pub git: Option<String>,
    /// A local crate directory, relative to `dream.build.toml` unless absolute.
    #[serde(default)]
    pub path: Option<PathBuf>,
    /// A git revision to pin (only meaningful with `git`).
    #[serde(default)]
    pub rev: Option<String>,
    /// Cargo features enabled for this native crate.
    #[serde(default)]
    pub features: Vec<String>,
    /// Whether Cargo enables the crate's default feature set.
    #[serde(default = "default_cargo_features_enabled")]
    pub default_features: bool,
    /// Whether this crate is an unmodified Rustler NIF crate that should build
    /// against DREAM's `rustler` drop-in shim. When set, the generator injects a
    /// `[patch.crates-io] rustler = { path = <bundled shim> }` so the crate's
    /// `rustler = "..."` dependency resolves to the shim (a hand-written
    /// `[patch]` in the source crate is ignored; it must be in the generated
    /// manifest). See `docs/crates/dreamvm-rustler-shim.md`.
    #[serde(default)]
    pub rustler_shim: bool,
}

const fn default_cargo_features_enabled() -> bool {
    true
}

impl CrateEntry {
    /// The human-readable provenance string stamped into `dreamvm:build_info/0`:
    /// the version requirement, or a `git:<url>[#<rev>]` pin.
    fn source_label(&self) -> String {
        match (&self.version, &self.git, &self.path, &self.rev) {
            (Some(v), _, _, _) => v.clone(),
            (None, Some(git), _, Some(rev)) => format!("git:{git}#{rev}"),
            (None, Some(git), _, None) => format!("git:{git}"),
            (None, None, Some(path), _) => format!("path:{}", path.display()),
            (None, None, None, _) => String::new(),
        }
    }

    /// The generated `Cargo.toml` dependency line body (right of `name = `).
    fn cargo_dep_value(&self, manifest_dir: &Path, generated_dir: &Path) -> String {
        let default_features = if self.default_features {
            String::new()
        } else {
            ", default-features = false".to_string()
        };
        let features = if self.features.is_empty() {
            String::new()
        } else {
            let values = self
                .features
                .iter()
                .map(|feature| toml_string(feature))
                .collect::<Vec<_>>()
                .join(", ");
            format!(", features = [{values}]")
        };
        match (&self.version, &self.git, &self.path, &self.rev) {
            (Some(v), _, _, _) => {
                format!(
                    "{{ version = {}{default_features}{features} }}",
                    toml_string(v)
                )
            }
            (None, Some(git), _, Some(rev)) => {
                format!(
                    "{{ git = {}, rev = {}{default_features}{features} }}",
                    toml_string(git),
                    toml_string(rev)
                )
            }
            (None, Some(git), _, None) => {
                format!(
                    "{{ git = {}{default_features}{features} }}",
                    toml_string(git)
                )
            }
            (None, None, Some(path), _) => {
                let path = if path.is_absolute() {
                    path.clone()
                } else {
                    manifest_dir.join(path)
                };
                // A native crate from DREAM's own workspace must use the copy
                // carried inside the assembled project. Leaving it pointed at
                // the generator checkout gives Cargo two sources for each
                // DREAM package: the bundled runtime used by dreamvm-cli and
                // the original workspace reached through the native crate's
                // path dependencies. Besides breaking copied/ejected builds,
                // that can make lockfile generation fail on duplicate package
                // identities.
                let relative_source = path.canonicalize().unwrap_or_else(|_| path.clone());
                let path = bundled_dream_workspace_path(&path)
                    .or_else(|| relative_path(generated_dir, &relative_source))
                    .unwrap_or(path);
                format!(
                    "{{ path = {}{default_features}{features} }}",
                    toml_string(&path.display().to_string())
                )
            }
            (None, None, None, _) => String::new(),
        }
    }

    fn rust_name(&self) -> String {
        self.name.replace('-', "_")
    }
}

fn bundled_dream_workspace_path(path: &Path) -> Option<PathBuf> {
    let relative = dream_workspace_relative(path)?;
    Some(Path::new(".dreamvm/source/dreamvm").join(relative))
}

fn dream_workspace_relative(path: &Path) -> Option<PathBuf> {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .ok()?;
    let source = path.canonicalize().ok()?;
    let relative = source.strip_prefix(workspace).ok()?;

    // Native entries are crates, not arbitrary workspace files. Keeping this
    // narrow also avoids surprising remaps for an application directory that
    // merely happens to sit inside a DREAM checkout.
    if relative.components().next()?.as_os_str() != "crates" {
        return None;
    }

    Some(relative.to_path_buf())
}

fn relative_path(from: &Path, to: &Path) -> Option<PathBuf> {
    let from: Vec<_> = from.components().collect();
    let to: Vec<_> = to.components().collect();
    let common = from
        .iter()
        .zip(&to)
        .take_while(|(left, right)| left == right)
        .count();
    if common == 0 {
        return None;
    }
    let mut relative = PathBuf::new();
    for _ in common..from.len() {
        relative.push("..");
    }
    for component in &to[common..] {
        relative.push(component.as_os_str());
    }
    Some(relative)
}

/// A `dreamvm build` failure.
#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    /// The manifest did not parse or carried an unknown key.
    #[error("dream.build.toml parse error: {0}")]
    Toml(#[from] toml::de::Error),
    /// A `[native] crates` entry has an invalid source declaration.
    #[error("dream.build.toml [native]: {0}")]
    BadEntry(String),
    /// The manifest omitted the required runtime selection.
    #[error(
        "dream.build.toml requires an explicit [runtime] section; add `profile = \"minimal\"`, `profile = \"otp\"`, or `profile = \"elixir\"`"
    )]
    MissingRuntime,
    /// The runtime section omitted its required profile.
    #[error(
        "dream.build.toml [runtime] requires `profile = \"minimal\"`, `profile = \"otp\"`, or `profile = \"elixir\"`"
    )]
    MissingRuntimeProfile,
    /// The retired one-application manifest shape was used.
    #[error(
        "dream.build.toml no longer accepts [application]; use one or more [[applications]] entries"
    )]
    RetiredApplicationShape,
    /// An assembled OTP application declaration or tree is invalid.
    #[error("dream.build.toml [[applications]]: {0}")]
    BadApplication(String),
    /// A declared build producer could not create a normalized application
    /// graph.
    #[error("dream.build.toml [[beam_projects]]: {0}")]
    BadProducer(String),
    /// A generated-project static native artifact could not be produced or
    /// materialized exactly.
    #[error("generated AOT artifact assembly: {0}")]
    AotArtifact(String),
    /// The build environment forces `panic = "abort"`, which breaks the native
    /// panic contract (a Rust panic must unwind to the catch at the call
    /// boundary, not abort the whole VM).
    #[error(
        "dreamvm build refuses panic=abort: {0}\n\
         the native panic contract requires unwinding (05-lifecycle.md); \
         remove `-C panic=abort` from RUSTFLAGS / your cargo profile"
    )]
    PanicAbort(String),
}

impl BuildManifest {
    /// Parse + validate a `dream.build.toml`. Every entry must name exactly one
    /// source.
    pub fn parse(text: &str) -> Result<Self, BuildError> {
        // Deserialize the document straight into a `toml::Table` rather than a
        // `toml::Value` that is then asserted to be a table: a manifest whose
        // top level is not a table is then a `BuildError::Toml` from the
        // parser, not a panic.
        let table: toml::Table = toml::from_str(text)?;
        if table.contains_key("application") {
            return Err(BuildError::RetiredApplicationShape);
        }
        let Some(runtime) = table.get("runtime") else {
            return Err(BuildError::MissingRuntime);
        };
        if runtime
            .as_table()
            .is_some_and(|runtime| !runtime.contains_key("profile"))
        {
            return Err(BuildError::MissingRuntimeProfile);
        }
        let manifest: BuildManifest = toml::from_str(text)?;
        enforce_application_bundle_limits(manifest.applications.len(), 0, 0, 0)?;
        for producer in &manifest.beam_projects {
            match producer {
                BeamProjectSection::Mix(producer) => {
                    validate_beam_project_project("Mix", &producer.project)?;
                    if let Some(tool) = &producer.tool {
                        validate_beam_project_tool("Mix", tool)?;
                    }
                    validate_producer_timeout("Mix", producer.timeout_seconds)?;
                }
                BeamProjectSection::Rebar3(producer) => {
                    validate_beam_project_project("rebar3", &producer.project)?;
                    if let Some(tool) = &producer.tool {
                        validate_beam_project_tool("rebar3", tool)?;
                    }
                    if !valid_application_identity(&producer.profile) {
                        return Err(BuildError::BadProducer(format!(
                            "invalid rebar3 profile {:?}; use a simple profile name such as `default` or `prod`",
                            producer.profile
                        )));
                    }
                    validate_producer_timeout("rebar3", producer.timeout_seconds)?;
                }
                BeamProjectSection::Gleam(producer) => {
                    validate_beam_project_project("Gleam", &producer.project)?;
                    if let Some(tool) = &producer.tool {
                        validate_beam_project_tool("Gleam", tool)?;
                    }
                    validate_producer_timeout("Gleam", producer.timeout_seconds)?;
                }
            }
        }
        let mut application_names = std::collections::BTreeSet::new();
        for application in &manifest.applications {
            if !valid_application_identity(&application.name) {
                return Err(BuildError::BadApplication(format!(
                    "invalid name {:?}",
                    application.name
                )));
            }
            if !valid_application_identity(&application.version) {
                return Err(BuildError::BadApplication(format!(
                    "invalid version {:?}",
                    application.version
                )));
            }
            if application.path.as_os_str().is_empty() {
                return Err(BuildError::BadApplication(
                    "path must not be empty".to_string(),
                ));
            }
            if !application_names.insert(application.name.clone()) {
                return Err(BuildError::BadApplication(format!(
                    "application name {:?} is declared more than once",
                    application.name
                )));
            }
        }
        for entry in &manifest.native.crates {
            if entry.name.trim().is_empty() {
                return Err(BuildError::BadEntry(
                    "a crate entry has an empty name".to_string(),
                ));
            }
            let source_count = usize::from(entry.version.is_some())
                + usize::from(entry.git.is_some())
                + usize::from(entry.path.is_some());
            match source_count {
                1 => {}
                0 => {
                    return Err(BuildError::BadEntry(format!(
                        "{:?} names no source (need `version`, `git`, or `path`)",
                        entry.name
                    )));
                }
                _ => {
                    return Err(BuildError::BadEntry(format!(
                        "{:?} names multiple sources (pick one of `version`, `git`, or `path`)",
                        entry.name
                    )));
                }
            }
            if entry.rev.is_some() && entry.git.is_none() {
                return Err(BuildError::BadEntry(format!(
                    "{:?} sets `rev` without a `git` source",
                    entry.name
                )));
            }
            if entry
                .version
                .as_ref()
                .is_some_and(|value| value.trim().is_empty())
            {
                return Err(BuildError::BadEntry(format!(
                    "{:?} has an empty `version`",
                    entry.name
                )));
            }
            if entry
                .git
                .as_ref()
                .is_some_and(|value| value.trim().is_empty())
            {
                return Err(BuildError::BadEntry(format!(
                    "{:?} has an empty `git` URL",
                    entry.name
                )));
            }
            if entry
                .path
                .as_ref()
                .is_some_and(|value| value.as_os_str().is_empty())
            {
                return Err(BuildError::BadEntry(format!(
                    "{:?} has an empty `path`",
                    entry.name
                )));
            }
            if entry
                .rev
                .as_ref()
                .is_some_and(|value| value.trim().is_empty())
            {
                return Err(BuildError::BadEntry(format!(
                    "{:?} has an empty `rev`",
                    entry.name
                )));
            }
            let mut features = std::collections::BTreeSet::new();
            for feature in &entry.features {
                if feature.trim().is_empty() {
                    return Err(BuildError::BadEntry(format!(
                        "{:?} has an empty Cargo feature",
                        entry.name
                    )));
                }
                if !features.insert(feature) {
                    return Err(BuildError::BadEntry(format!(
                        "{:?} repeats Cargo feature {:?}",
                        entry.name, feature
                    )));
                }
            }
        }
        Ok(manifest)
    }
}

fn validate_beam_project_project(label: &str, project: &Path) -> Result<(), BuildError> {
    if project.as_os_str().is_empty() {
        return Err(BuildError::BadProducer(format!(
            "{label} project must not be empty"
        )));
    }
    Ok(())
}

fn validate_beam_project_tool(label: &str, tool: &Path) -> Result<(), BuildError> {
    if tool.as_os_str().is_empty() {
        return Err(BuildError::BadProducer(format!(
            "{label} tool must not be empty; name the executable to use"
        )));
    }
    Ok(())
}

fn validate_producer_timeout(label: &str, timeout_seconds: u64) -> Result<(), BuildError> {
    if timeout_seconds == 0 {
        return Err(BuildError::BadProducer(format!(
            "{label} timeout_seconds must be at least 1"
        )));
    }
    Ok(())
}

fn valid_application_identity(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        && value != "."
        && value != ".."
}

// ---------------------------------------------------------------------------
// panic=abort refusal
// ---------------------------------------------------------------------------

/// Refuse a build environment that forces `panic = "abort"`.
///
/// The generated `Cargo.toml` pins `panic = "unwind"` in its release profile,
/// but a `-C panic=abort` in `RUSTFLAGS` / `CARGO_BUILD_RUSTFLAGS` overrides
/// the profile, so it is checked explicitly. `rustflags` is the concatenation
/// of those env vars (empty when neither is set).
pub fn refuse_panic_abort(rustflags: &str) -> Result<(), BuildError> {
    // Match `panic=abort` and `panic="abort"`, with or without surrounding
    // whitespace: `-C panic=abort`, `-Cpanic="abort"`.
    let normalized: String = rustflags.chars().filter(|c| !c.is_whitespace()).collect();
    if normalized.contains("panic=abort") || normalized.contains("panic=\"abort\"") {
        return Err(BuildError::PanicAbort(format!(
            "found in RUSTFLAGS/CARGO_BUILD_RUSTFLAGS: {rustflags:?}"
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Hashing
// ---------------------------------------------------------------------------

/// Lowercase-hex SHA-256 of `bytes` -- the manifest / lockfile provenance
/// stamp.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

// ---------------------------------------------------------------------------
// Code generation (pure -- the golden-test surface)
// ---------------------------------------------------------------------------

fn toml_string(value: &str) -> String {
    toml::Value::String(value.to_owned()).to_string()
}

/// The `dreamvm-cli` version the generated crate pins. The generated bin MUST
/// link the SAME CLI the generator ships, so this is an exact `=` pin.
fn cli_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// The `dreamvm-cli` dependency line the generated crate carries.
///
/// DREAM's crates are not published yet, so the distributed CLI carries a
/// source bundle and extracts it into the generated project. The relative path
/// is deliberate: `--eject` output can be copied or checked into another
/// repository without retaining a path to the generator's build machine.
/// Once the crates are published this becomes a bare exact registry pin.
fn cli_dep_line(profile: ManifestRuntimeProfile) -> String {
    let runtime_features = match profile {
        ManifestRuntimeProfile::Minimal => "",
        ManifestRuntimeProfile::Otp => ", \"embedded-otp\"",
        ManifestRuntimeProfile::Elixir => ", \"embedded-otp\", \"embedded-elixir\"",
    };
    let observation_feature = if cfg!(feature = "test-observability") {
        ", \"test-observability\""
    } else {
        ""
    };
    format!(
        "dreamvm-cli = {{ version = \"={}\", path = \".dreamvm/source/dreamvm/crates/dreamvm-cli\", default-features = false, features = [\"unsafe-arena\", \"unsafe-jit\", \"alloc-jemalloc\"{runtime_features}{observation_feature}] }}\n\
         dreamvm-native-code = {{ version = \"={}\", path = \".dreamvm/source/dreamvm/crates/dreamvm-native-code\" }}\n",
        cli_version(),
        cli_version(),
    )
}

fn native_facade_patch() -> String {
    format!(
        "dreamvm-native = {{ version = \"={}\", path = \".dreamvm/source/dreamvm/crates/dreamvm-native\" }}\n",
        cli_version()
    )
}

fn native_liveview_patch() -> String {
    format!(
        "dreamvm-liveview = {{ version = \"={}\", path = \".dreamvm/source/dreamvm/crates/dreamvm-liveview\" }}\n",
        cli_version()
    )
}

fn external_path_native_depends_on(entry: &CrateEntry, manifest_dir: &Path, package: &str) -> bool {
    let Some(path) = &entry.path else {
        return false;
    };
    let path = if path.is_absolute() {
        path.clone()
    } else {
        manifest_dir.join(path)
    };
    if dream_workspace_relative(&path).is_some() {
        return false;
    }

    let Ok(manifest) = std::fs::read_to_string(path.join("Cargo.toml")) else {
        return false;
    };
    let Ok(manifest) = toml::from_str::<toml::Value>(&manifest) else {
        return false;
    };
    manifest
        .get("dependencies")
        .and_then(toml::Value::as_table)
        .is_some_and(|dependencies| {
            dependencies.iter().any(|(name, dependency)| {
                name == package
                    || dependency
                        .get("package")
                        .and_then(toml::Value::as_str)
                        .is_some_and(|declared| declared == package)
            })
        })
}

/// The `[patch.crates-io]` line that redirects `rustler` to DREAM's drop-in
/// shim, injected when a native crate sets `rustler_shim = true`.
///
/// No version is written here: the shim's own crate version (the Rustler
/// release it mirrors) must already satisfy the consuming crate's `rustler`
/// requirement for the patch to bind, exactly like a normal Cargo patch.
fn rustler_shim_patch() -> String {
    "rustler = { path = \".dreamvm/source/dreamvm/crates/dreamvm-rustler-shim\" }\n".to_string()
}

static EMBEDDED_SOURCE_ZIP: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/embedded_source.zip"));

pub(crate) fn materialize_runtime_source(crate_dir: &Path) -> Result<(), String> {
    materialize_runtime_source_from(crate_dir, EMBEDDED_SOURCE_ZIP)
}

fn materialize_runtime_source_from(crate_dir: &Path, archive_bytes: &[u8]) -> Result<(), String> {
    if archive_bytes.is_empty() {
        return Err(
            "this dreamvm executable was built without the `embedded-source` feature; install a distribution build that includes project-generation sources"
                .to_string(),
        );
    }

    let source_dir = crate_dir.join(".dreamvm/source");
    let archive_hash = sha256_hex(archive_bytes);
    let hash_marker = source_dir.join(".bundle-sha256");
    ensure_generated_subdirectory(crate_dir, &[".dreamvm", "source"]).map_err(|error| {
        format!(
            "cannot create bundled source directory {}: {error}",
            source_dir.display()
        )
    })?;

    let cursor = std::io::Cursor::new(archive_bytes);
    let mut archive = zip::ZipArchive::new(cursor)
        .map_err(|error| format!("invalid embedded source archive: {error}"))?;
    let mut files = std::collections::BTreeMap::new();
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| format!("cannot read embedded source entry {index}: {error}"))?;
        let relative = entry
            .enclosed_name()
            .ok_or_else(|| format!("unsafe path in embedded source archive: {}", entry.name()))?
            .to_path_buf();
        if entry.is_dir() {
            continue;
        }
        if relative == Path::new(".bundle-sha256") {
            return Err(
                "embedded source archive contains reserved path .bundle-sha256".to_string(),
            );
        }
        let mut bytes = Vec::with_capacity(entry.size() as usize);
        std::io::Read::read_to_end(&mut entry, &mut bytes).map_err(|error| {
            format!(
                "cannot read embedded source entry {}: {error}",
                relative.display()
            )
        })?;
        if files.insert(relative.clone(), bytes).is_some() {
            return Err(format!(
                "embedded source archive contains duplicate path {}",
                relative.display()
            ));
        }
    }

    let expected: std::collections::BTreeSet<_> = files.keys().cloned().collect();
    prune_generated_source_tree(&source_dir, &source_dir, &expected)?;
    for (relative, bytes) in files {
        let output = source_dir.join(relative);
        if let Some(parent) = output.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
        write_bytes_if_changed(&output, &bytes)
            .map_err(|error| format!("cannot extract {}: {error}", output.display()))?;
    }
    write_bytes_if_changed(&hash_marker, format!("{archive_hash}\n").as_bytes())
        .map_err(|error| format!("cannot write {}: {error}", hash_marker.display()))?;
    Ok(())
}

fn prune_generated_source_tree(
    source_dir: &Path,
    directory: &Path,
    expected: &std::collections::BTreeSet<PathBuf>,
) -> Result<(), String> {
    let entries = std::fs::read_dir(directory).map_err(|error| {
        format!(
            "cannot inspect bundled source directory {}: {error}",
            directory.display()
        )
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "cannot inspect bundled source directory {}: {error}",
                directory.display()
            )
        })?;
        let path = entry.path();
        let relative = path
            .strip_prefix(source_dir)
            .expect("bundled source entry is below its root");
        if relative == Path::new(".bundle-sha256") {
            continue;
        }
        let file_type = entry
            .file_type()
            .map_err(|error| format!("cannot inspect {}: {error}", path.display()))?;
        if file_type.is_dir() {
            prune_generated_source_tree(source_dir, &path, expected)?;
            if std::fs::read_dir(&path)
                .map_err(|error| format!("cannot inspect {}: {error}", path.display()))?
                .next()
                .is_none()
            {
                remove_generated_entry(&path)
                    .map_err(|error| format!("cannot remove stale {}: {error}", path.display()))?;
            }
        } else if !expected.contains(relative) {
            remove_generated_entry(&path)
                .map_err(|error| format!("cannot remove stale {}: {error}", path.display()))?;
        }
    }
    Ok(())
}

fn materialize_runtime_archives(
    crate_dir: &Path,
    profile: ManifestRuntimeProfile,
) -> Result<MaterializedRuntimeArchives, String> {
    materialize_runtime_archives_from(
        crate_dir,
        profile,
        crate::embedded_otp::embedded_otp_zip(),
        crate::embedded_otp::embedded_otp_boot_image(),
        crate::embedded_elixir::embedded_elixir_zip(),
    )
}

fn materialize_runtime_archives_from(
    crate_dir: &Path,
    profile: ManifestRuntimeProfile,
    otp_archive: Option<&[u8]>,
    otp_boot_image: Option<&[u8]>,
    elixir_archive: Option<&[u8]>,
) -> Result<MaterializedRuntimeArchives, String> {
    let runtime_dir = crate_dir.join(".dreamvm/runtime");
    ensure_generated_subdirectory(crate_dir, &[".dreamvm", "runtime"]).map_err(|error| {
        format!(
            "cannot create generated runtime directory {}: {error}",
            runtime_dir.display()
        )
    })?;

    let otp_path = runtime_dir.join("otp.zip");
    let otp_boot_image_path = runtime_dir.join("otp.boot-image");
    let elixir_path = runtime_dir.join("elixir.zip");
    let provenance = match profile {
        ManifestRuntimeProfile::Minimal => {
            remove_generated_file(&otp_path)?;
            remove_generated_file(&otp_boot_image_path)?;
            remove_generated_file(&elixir_path)?;
            MaterializedRuntimeArchives::default()
        }
        ManifestRuntimeProfile::Otp => {
            let otp_sha256 = write_carried_archive(&otp_path, otp_archive, "OTP", "embedded-otp")?;
            write_carried_archive(
                &otp_boot_image_path,
                otp_boot_image,
                "OTP boot image",
                "embedded-otp",
            )?;
            remove_generated_file(&elixir_path)?;
            MaterializedRuntimeArchives {
                otp_sha256: Some(otp_sha256),
                elixir_sha256: None,
            }
        }
        ManifestRuntimeProfile::Elixir => {
            let otp_sha256 = write_carried_archive(&otp_path, otp_archive, "OTP", "embedded-otp")?;
            write_carried_archive(
                &otp_boot_image_path,
                otp_boot_image,
                "OTP boot image",
                "embedded-otp",
            )?;
            let elixir_sha256 =
                write_carried_archive(&elixir_path, elixir_archive, "Elixir", "embedded-elixir")?;
            MaterializedRuntimeArchives {
                otp_sha256: Some(otp_sha256),
                elixir_sha256: Some(elixir_sha256),
            }
        }
    };

    let cargo_dir = crate_dir.join(".cargo");
    ensure_generated_subdirectory(crate_dir, &[".cargo"]).map_err(|error| {
        format!(
            "cannot create generated Cargo configuration directory {}: {error}",
            cargo_dir.display()
        )
    })?;
    let mut config = String::from(
        "# GENERATED by `dreamvm build` -- do not edit.\n\
         [env]\n",
    );
    if matches!(
        profile,
        ManifestRuntimeProfile::Otp | ManifestRuntimeProfile::Elixir
    ) {
        config.push_str(
            "DREAM_EMBED_OTP_ARCHIVE = { value = \".dreamvm/runtime/otp.zip\", relative = true, force = true }\n",
        );
        config.push_str(
            "DREAM_EMBED_OTP_BOOT_IMAGE = { value = \".dreamvm/runtime/otp.boot-image\", relative = true, force = true }\n",
        );
    }
    if profile == ManifestRuntimeProfile::Elixir {
        config.push_str(
            "DREAM_EMBED_ELIXIR_ARCHIVE = { value = \".dreamvm/runtime/elixir.zip\", relative = true, force = true }\n",
        );
    }
    write_bytes_if_changed(&cargo_dir.join("config.toml"), config.as_bytes()).map_err(|error| {
        format!(
            "cannot write generated Cargo runtime configuration {}: {error}",
            cargo_dir.join("config.toml").display()
        )
    })?;
    Ok(provenance)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MaterializedRuntimeArchives {
    otp_sha256: Option<String>,
    elixir_sha256: Option<String>,
}

fn write_carried_archive(
    path: &Path,
    bytes: Option<&[u8]>,
    runtime_name: &str,
    feature: &str,
) -> Result<String, String> {
    let bytes = bytes.ok_or_else(|| {
        format!(
            "the selected runtime needs {runtime_name}, but this distribution executable was built without `{feature}`; use a DREAM distribution that carries the selected runtime"
        )
    })?;
    write_bytes_if_changed(path, bytes).map_err(|error| {
        format!(
            "cannot write carried runtime archive {}: {error}",
            path.display()
        )
    })?;
    Ok(sha256_hex(bytes))
}

fn remove_generated_file(path: &Path) -> Result<(), String> {
    match remove_generated_entry(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "cannot remove stale generated runtime archive {}: {error}",
            path.display()
        )),
    }
}

/// Generate the `Cargo.toml` for the thin bin crate.
///
/// Pins `dreamvm-cli` to an exact `=X.Y.Z` (ABI lockstep with the generator),
/// writes registry and git native sources verbatim, rebases local paths
/// relative to the generated crate, and pins `panic = "unwind"` in the release
/// profile so a workspace-inherited abort cannot apply.
pub fn generate_cargo_toml(
    manifest: &BuildManifest,
    manifest_dir: &Path,
    generated_dir: &Path,
) -> String {
    let mut deps = cli_dep_line(manifest.runtime.profile);
    for entry in &manifest.native.crates {
        deps.push_str(&format!(
            "{} = {}\n",
            entry.name,
            entry.cargo_dep_value(manifest_dir, generated_dir)
        ));
    }
    let needs_facade_patch = manifest
        .native
        .crates
        .iter()
        // A `rustler_shim` crate resolves its `rustler` dependency through the
        // shim patch (below), not the `dreamvm-native` facade, so it does not
        // pull the facade patch in on its own -- injecting an unused one would
        // warn.
        .filter(|entry| !entry.rustler_shim)
        .any(|entry| match &entry.path {
            Some(path) => {
                let path = if path.is_absolute() {
                    path.clone()
                } else {
                    manifest_dir.join(path)
                };
                dream_workspace_relative(&path).is_none()
            }
            None => true,
        });
    let needs_rustler_patch = manifest
        .native
        .crates
        .iter()
        .any(|entry| entry.rustler_shim);
    let needs_liveview_patch = manifest
        .native
        .crates
        .iter()
        .any(|entry| external_path_native_depends_on(entry, manifest_dir, "dreamvm-liveview"));
    let mut patch_body = String::new();
    if needs_facade_patch {
        patch_body.push_str(&native_facade_patch());
    }
    if needs_liveview_patch {
        patch_body.push_str(&native_liveview_patch());
    }
    if needs_rustler_patch {
        patch_body.push_str(&rustler_shim_patch());
    }
    let facade_patch = if patch_body.is_empty() {
        String::new()
    } else {
        format!(
            "# Until DREAM's crates are published, external native crates resolve\n\
             # public SDK packages (and the `rustler` shim) from the same\n\
             # compilation bundle as the CLI.\n\
             [patch.crates-io]\n\
             {patch_body}"
        )
    };
    format!(
        "# GENERATED by `dreamvm build` -- do not edit.\n\
         # Regenerate from dream.build.toml. See docs/reference/rust-sdk/assembly.md.\n\
         [workspace]\n\
         exclude = [\".dreamvm/source/dreamvm\", \".dreamvm/source/erly\"]\n\
         \n\
         [package]\n\
         name = \"dreamvm-assembled\"\n\
         version = \"0.0.0\"\n\
         edition = \"2024\"\n\
         publish = false\n\
         build = \"build.rs\"\n\
         \n\
         [[bin]]\n\
         name = \"dreamvm\"\n\
         path = \"src/main.rs\"\n\
         \n\
         [dependencies]\n\
         {deps}\n\
         {facade_patch}\n\
         # The native panic contract rides unwinding (05-lifecycle.md); pinned\n\
         # explicitly so a workspace-inherited `panic = \"abort\"` cannot apply.\n\
         [profile.release]\n\
         panic = \"unwind\"\n"
    )
}

fn generate_static_build_rs() -> &'static str {
    r#"//! GENERATED by `dreamvm build`. Regenerate from dream.build.toml.

use std::path::Path;

const LINK_PLAN_MAGIC: &str = "DREAM_AOT_LINK_PLAN_V1";

fn valid_object_path(value: &str) -> bool {
    value
        .strip_prefix("objects/")
        .and_then(|file| file.strip_suffix(".o"))
        .is_some_and(|digest| {
            digest.len() == 64
                && digest
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
}

fn valid_symbol(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

fn main() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let artifact_root = manifest_dir.join(".dreamvm/aot");
    let plan_path = artifact_root.join("link-plan.txt");
    println!("cargo::rerun-if-changed={}", plan_path.display());
    let plan = std::fs::read_to_string(&plan_path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", plan_path.display()));
    let mut lines = plan.lines();
    assert_eq!(
        lines.next(),
        Some(LINK_PLAN_MAGIC),
        "{} has an invalid header",
        plan_path.display()
    );
    for (index, line) in lines.enumerate() {
        let (kind, value) = line.split_once('\t').unwrap_or_else(|| {
            panic!(
                "{} line {} has no tab separator",
                plan_path.display(),
                index + 2
            )
        });
        match kind {
            "object" if valid_object_path(value) => {
                let object = artifact_root.join(value);
                assert!(object.is_file(), "{} is not a file", object.display());
                println!("cargo::rerun-if-changed={}", object.display());
                println!("cargo::rustc-link-arg-bin=dreamvm={}", object.display());
            }
            "retain" if valid_symbol(value) => {
                println!("cargo::rustc-link-arg-bin=dreamvm=-Wl,-u,{value}");
            }
            _ => panic!(
                "{} line {} is invalid",
                plan_path.display(),
                index + 2
            ),
        }
    }
}
"#
}

/// Generate `src/main.rs` for the thin bin crate: the `use <crate> as _;` link
/// lines, the `register_build_info` stamp, and the delegation to
/// `dreamvm_cli::run()`.
///
/// The selected Rust target and the manifest and lockfile hashes are threaded
/// in here so the running binary reports its own provenance.
pub fn generate_main_rs(
    manifest: &BuildManifest,
    rust_target: &str,
    manifest_sha256: &str,
    lockfile_sha256: &str,
    runtime_archives: &MaterializedRuntimeArchives,
    application_provenance: &[dreamvm_resources::ApplicationBuildInfo],
    application_bundle_sha256: Option<&str>,
) -> String {
    let mut uses = String::new();
    for entry in &manifest.native.crates {
        // Link the crate purely for its inventory/`#[bif]` registrations.
        uses.push_str(&format!("use {} as _;\n", entry.rust_name()));
    }

    let mut natives = String::new();
    for entry in &manifest.native.crates {
        natives.push_str(&format!(
            "        dreamvm_cli::NativeCrate {{ name: {:?}.to_string(), source: {:?}.to_string(), rustler_shim: {} }},\n",
            entry.name,
            entry.source_label(),
            entry.rustler_shim,
        ));
    }

    let applications = if manifest.applications.is_empty() {
        "    let applications = dreamvm_cli::ApplicationBundle::empty()".to_string()
    } else {
        let mut source =
            "    let applications = dreamvm_cli::ApplicationBundle::new([\n".to_string();
        for application in &manifest.applications {
            let archive = format!("{}-{}.zip", application.name, application.version);
            source.push_str(&format!(
                "        dreamvm_cli::EmbeddedApplication::from_zip_bytes({:?}, {:?}, include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), {:?}))).expect(\"generated application payload must be valid\"),\n",
                application.name,
                application.version,
                format!("/.dreamvm/applications/{archive}")
            ));
        }
        source.push_str("    ]).expect(\"generated application identities must be unique\")");
        source
    };
    let profile = match manifest.runtime.profile {
        ManifestRuntimeProfile::Minimal => "Minimal",
        ManifestRuntimeProfile::Otp => "Otp",
        ManifestRuntimeProfile::Elixir => "Elixir",
    };
    let run_call = format!(
        "{applications};\n    let bundle = dreamvm_cli::compiled_runtime_bundle(\n        dreamvm_cli::RuntimeProfile::{profile},\n        applications,\n    ).expect(\"generated runtime profile must match compiled archives\");\n    dreamvm_cli::run_with_bundle_and_runtime_identity(bundle, runtime_identity)"
    );
    let application_bundle_sha256 = match application_bundle_sha256 {
        Some(digest) => format!("Some({digest:?}.to_string())"),
        None => "None".to_string(),
    };
    let otp_archive_sha256 = option_string(runtime_archives.otp_sha256.as_deref());
    let elixir_archive_sha256 = option_string(runtime_archives.elixir_sha256.as_deref());
    let mut application_build_info = String::new();
    for application in application_provenance {
        application_build_info.push_str(&format!(
            "            dreamvm_cli::ApplicationBuildInfo {{ name: {:?}.to_string(), version: {:?}.to_string(), sha256: {:?}.to_string() }},\n",
            application.name, application.version, application.sha256
        ));
    }

    format!(
        "//! GENERATED by `dreamvm build` -- do not edit.\n\
         //! Regenerate from dream.build.toml. See docs/reference/rust-sdk/assembly.md.\n\
         \n\
         mod aot {{\n\
         \x20   include!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/.dreamvm/aot/catalog.rs\"));\n\
         }}\n\
         \n\
         {uses}\n\
         fn main() -> std::process::ExitCode {{\n\
         \x20   let runtime_identity = aot::runtime_identity();\n\
         \x20   if let Err(error) = dreamvm_cli::register_static_artifacts(\n\
         \x20       aot::linked_artifacts(),\n\
         \x20       runtime_identity.clone(),\n\
         \x20   ) {{\n\
         \x20       eprintln!(\"dreamvm: invalid linked static artifact: {{error}}\");\n\
         \x20       return std::process::ExitCode::FAILURE;\n\
         \x20   }}\n\
         \x20   dreamvm_cli::register_build_info(dreamvm_cli::BuildInfo {{\n\
         \x20       runtime_profile: {runtime_profile:?}.to_string(),\n\
         \x20       otp_archive_sha256: {otp_archive_sha256},\n\
         \x20       elixir_archive_sha256: {elixir_archive_sha256},\n\
         \x20       rust_target: {rust_target:?}.to_string(),\n\
         \x20       manifest_sha256: {manifest_sha256:?}.to_string(),\n\
         \x20       lockfile_sha256: {lockfile_sha256:?}.to_string(),\n\
         \x20       applications: vec![\n\
         {application_build_info}\
         \x20       ],\n\
         \x20       application_bundle_sha256: {application_bundle_sha256},\n\
         \x20       natives: vec![\n\
         {natives}\
         \x20       ],\n\
         \x20   }});\n\
         {run_call}\n\
         }}\n",
        runtime_profile = manifest.runtime.profile.runtime_profile().as_str(),
    )
}

fn option_string(value: Option<&str>) -> String {
    match value {
        Some(value) => format!("Some({value:?}.to_string())"),
        None => "None".to_string(),
    }
}

// ---------------------------------------------------------------------------
// The subcommand (orchestration -- IO + cargo shell-out)
// ---------------------------------------------------------------------------

/// `dreamvm build` arguments.
#[derive(Debug, clap::Args)]
#[command(after_long_help = r#"BEAM project producers:
  `[[beam_projects]] kind = "mix"` compiles a Mix project for production.
  `[[beam_projects]] kind = "rebar3"` compiles a rebar3 project.
  `[[beam_projects]] kind = "gleam"` runs `gleam export erlang-shipment`.

An omitted Mix tool uses this executable's `mix` command. Omitted rebar3 and
Gleam tools use the versions pinned by DREAM. The first build imports a matching
host executable or downloads a checked official release into a persistent
content-addressed cache. Later builds reuse the verified object. An explicit
`tool` remains a build-host override. The distribution executable supplies
standard Erlang and Elixir commands used by those producers. Other programs
started by project tasks must be on the build-host PATH. The resulting
executable contains the produced OTP applications, not the producer tools."#)]
pub struct BuildArgs {
    /// The build manifest. Default: `dream.build.toml` in the current
    /// directory.
    #[arg(
        long = "manifest",
        value_name = "FILE",
        default_value = "dream.build.toml"
    )]
    manifest: PathBuf,
    /// Keep the generated Rust binary crate at DIR for inspection or
    /// customization instead of using a self-cleaning build workspace.
    #[arg(long = "eject", value_name = "DIR")]
    eject: Option<PathBuf>,
    /// Parent directory for the self-cleaning generated build workspace.
    /// Overrides DREAM_BUILD_SCRATCH_DIR and the user cache directory.
    #[arg(long = "scratch-dir", value_name = "DIR", conflicts_with = "eject")]
    scratch_dir: Option<PathBuf>,
    /// Persistent package-object cache shared by BEAM project producers.
    /// Overrides DREAM_BUILD_PACKAGE_CACHE. Mix stores Hex objects here,
    /// rebar3 uses its package cache here, and Gleam receives this as its XDG
    /// cache root. The directory is a build-host input, not artifact content.
    #[arg(long = "package-cache", value_name = "DIR")]
    package_cache: Option<PathBuf>,
    /// Copy the assembled release binary to FILE. By default DREAM uses the
    /// name `dreamvm` with the target's executable suffix, beside the manifest.
    #[arg(long = "output", value_name = "FILE")]
    output: Option<PathBuf>,
    /// Rust target triple for the assembled executable. The target and its
    /// linker must already be installed for the active Rust toolchain.
    #[arg(long = "target", value_name = "TRIPLE", value_parser = parse_target_triple)]
    target: Option<String>,
    /// Require an existing dream.build.lock and refuse Cargo dependency
    /// changes. BEAM producers already require their native lockfiles to stay
    /// unchanged.
    #[arg(long)]
    locked: bool,
}

fn parse_target_triple(value: &str) -> Result<String, String> {
    if value.is_empty()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        || value == "."
        || value == ".."
    {
        return Err(format!(
            "{value:?} is not a Rust target triple; use a name such as x86_64-unknown-linux-musl"
        ));
    }
    Ok(value.to_string())
}

/// Run the `dreamvm build` subcommand.
pub fn run(args: BuildArgs) -> ExitCode {
    let manifest_bytes = match std::fs::read(&args.manifest) {
        Ok(b) => b,
        Err(e) => {
            eprintln!(
                "dreamvm build: cannot read {}: {e}",
                args.manifest.display()
            );
            return ExitCode::from(EXIT_USAGE);
        }
    };
    let manifest_text = match std::str::from_utf8(&manifest_bytes) {
        Ok(t) => t,
        Err(e) => {
            eprintln!(
                "dreamvm build: {} is not UTF-8: {e}",
                args.manifest.display()
            );
            return ExitCode::from(EXIT_USAGE);
        }
    };
    let manifest = match BuildManifest::parse(manifest_text) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("dreamvm build: {e}");
            return ExitCode::from(EXIT_USAGE);
        }
    };

    // panic=abort refusal: check the effective RUSTFLAGS before generating.
    let rustflags = [
        std::env::var("RUSTFLAGS").unwrap_or_default(),
        std::env::var("CARGO_BUILD_RUSTFLAGS").unwrap_or_default(),
    ]
    .join(" ");
    if let Err(e) = refuse_panic_abort(&rustflags) {
        eprintln!("dreamvm build: {e}");
        return ExitCode::from(EXIT_USAGE);
    }

    let options = BuildOptions {
        eject: args.eject.as_deref(),
        scratch_dir: args.scratch_dir.as_deref(),
        package_cache: args.package_cache.as_deref(),
        output: args.output.as_deref(),
        target: args.target.as_deref(),
        locked: args.locked,
    };
    match generate_and_build(&manifest, &manifest_bytes, &args.manifest, options) {
        Ok(()) => ExitCode::from(EXIT_SUCCESS),
        Err(code) => ExitCode::from(code),
    }
}

/// Output and dependency policy for one build invocation.
#[derive(Debug, Clone, Copy)]
struct BuildOptions<'a> {
    eject: Option<&'a Path>,
    scratch_dir: Option<&'a Path>,
    package_cache: Option<&'a Path>,
    output: Option<&'a Path>,
    target: Option<&'a str>,
    locked: bool,
}

/// Emit the crate, resolve the lockfile, re-emit `main.rs` with the hashes, run
/// the release build, and commit or verify the lockfile beside the manifest.
///
/// The cargo shell-outs are the non-thin-generator's only privilege: it never
/// links cargo, it drives it. Returns the exit code to surface on failure.
fn generate_and_build(
    manifest: &BuildManifest,
    manifest_bytes: &[u8],
    manifest_path: &Path,
    options: BuildOptions<'_>,
) -> Result<(), u8> {
    let target = resolve_rust_target(options.target)?;
    let manifest_dir = manifest_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let manifest_dir = if manifest_dir.is_absolute() {
        manifest_dir.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| {
                eprintln!("dreamvm build: cannot resolve the current directory: {error}");
                EXIT_BUILD_FAILED
            })?
            .join(manifest_dir)
    };
    // The committed lockfile sits beside the manifest and mirrors its stem:
    // `dream.build.toml` -> `dream.build.lock`, `dream.build.rustler.toml` ->
    // `dream.build.rustler.lock`. Deriving it from the manifest name lets one
    // directory carry several manifests (e.g. a DREAM-native and a
    // Rustler-through-shim assembly of the same app) without their locks
    // colliding.
    let committed_lock = manifest_path.with_file_name(committed_lock_name(manifest_path));
    let locked_seed = if options.locked {
        match std::fs::read(&committed_lock) {
            Ok(bytes) => Some(bytes),
            Err(error) => {
                eprintln!(
                    "dreamvm build: --locked requires a readable {}: {error}. Run `dreamvm build` once to create it, review and commit it, then retry with --locked",
                    committed_lock.display()
                );
                return Err(EXIT_BUILD_FAILED);
            }
        }
    } else {
        None
    };
    let crate_dir = match resolve_crate_dir(options.eject, options.scratch_dir) {
        Ok(directory) => directory,
        Err(error) => {
            eprintln!("dreamvm build: {error}");
            return Err(EXIT_BUILD_FAILED);
        }
    };

    let mut effective_manifest = manifest.clone();
    let produced = beam_project::produce(
        &manifest.beam_projects,
        &manifest_dir,
        crate_dir.path(),
        options.package_cache,
    )
    .map_err(|error| {
        eprintln!("dreamvm build: {error}");
        EXIT_BUILD_FAILED
    })?;
    effective_manifest
        .applications
        .extend(produced.applications().iter().cloned());
    validate_effective_application_identities(&effective_manifest.applications).map_err(
        |error| {
            eprintln!("dreamvm build: {error}");
            EXIT_BUILD_FAILED
        },
    )?;
    enforce_application_bundle_limits(effective_manifest.applications.len(), 0, 0, 0).map_err(
        |error| {
            eprintln!("dreamvm build: {error}");
            EXIT_BUILD_FAILED
        },
    )?;

    let src_dir = crate_dir.path().join("src");
    if let Err(e) = ensure_generated_subdirectory(crate_dir.path(), &["src"]) {
        eprintln!("dreamvm build: cannot create {}: {e}", src_dir.display());
        return Err(EXIT_BUILD_FAILED);
    }
    if let Err(error) = materialize_runtime_source(crate_dir.path()) {
        eprintln!("dreamvm build: cannot prepare distributable runtime sources: {error}");
        return Err(EXIT_BUILD_FAILED);
    }
    let runtime_archives =
        match materialize_runtime_archives(crate_dir.path(), effective_manifest.runtime.profile) {
            Ok(provenance) => provenance,
            Err(error) => {
                eprintln!("dreamvm build: cannot prepare runtime archives: {error}");
                return Err(EXIT_BUILD_FAILED);
            }
        };

    let generated_dir = std::path::absolute(crate_dir.path()).map_err(|error| {
        eprintln!(
            "dreamvm build: cannot resolve generated directory {}: {error}",
            crate_dir.path().display()
        );
        EXIT_BUILD_FAILED
    })?;
    let application_bundle = match materialize_application_bundle(
        &effective_manifest,
        &manifest_dir,
        crate_dir.path(),
    ) {
        Ok(bundle) => bundle,
        Err(error) => {
            eprintln!("dreamvm build: {error}");
            return Err(EXIT_BUILD_FAILED);
        }
    };
    if let Err(error) = materialize_static_application_artifacts(
        crate_dir.path(),
        &application_bundle.applications,
        effective_manifest.runtime.profile,
        &runtime_archives,
        &target,
    ) {
        eprintln!("dreamvm build: {error}");
        return Err(EXIT_BUILD_FAILED);
    }
    write_file(
        &crate_dir.path().join("build.rs"),
        generate_static_build_rs().as_bytes(),
    )?;
    let cargo_toml = generate_cargo_toml(&effective_manifest, &manifest_dir, &generated_dir);
    write_file(&crate_dir.path().join("Cargo.toml"), cargo_toml.as_bytes())?;

    // Phase 1: a placeholder main so `cargo generate-lockfile` can resolve.
    let manifest_sha = sha256_hex(manifest_bytes);
    let placeholder = generate_main_rs(
        &effective_manifest,
        &target,
        &manifest_sha,
        "pending",
        &runtime_archives,
        &application_bundle.applications,
        application_bundle.bundle_sha256.as_deref(),
    );
    let main_rs = src_dir.join("main.rs");
    if !main_rs.is_file() {
        write_file(&main_rs, placeholder.as_bytes())?;
    }

    let bundled_lock = crate_dir.path().join(".dreamvm/source/dreamvm/Cargo.lock");
    if let Some(seed_lock) = locked_seed.as_deref() {
        write_file(&crate_dir.path().join("Cargo.lock"), seed_lock)?;
    } else if let Ok(seed_lock) =
        std::fs::read(&committed_lock).or_else(|_| std::fs::read(&bundled_lock))
    {
        write_file(&crate_dir.path().join("Cargo.lock"), &seed_lock)?;
    }
    // `cargo fetch` resolves and writes the lock while preserving compatible
    // versions from the seed. `cargo generate-lockfile` would discard the seed
    // and silently upgrade the distribution's pinned dependency graph.
    let fetch_args = cargo_fetch_args(&target, options.locked);
    run_cargo(crate_dir.path(), &fetch_args)?;

    // Commit the resolved lockfile beside the manifest and hash it.
    let lockfile_src = crate_dir.path().join("Cargo.lock");
    let lockfile_bytes = match std::fs::read(&lockfile_src) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("dreamvm build: cargo produced no Cargo.lock: {e}");
            return Err(EXIT_BUILD_FAILED);
        }
    };
    if let Some(expected) = locked_seed.as_deref() {
        if lockfile_bytes != expected {
            eprintln!(
                "dreamvm build: Cargo changed {} despite --locked",
                committed_lock.display()
            );
            return Err(EXIT_BUILD_FAILED);
        }
    } else {
        write_file(&committed_lock, &lockfile_bytes)?;
    }
    let lockfile_sha = sha256_hex(&lockfile_bytes);

    // Phase 2: re-emit main.rs with both hashes now known, then build.
    let stamped = generate_main_rs(
        &effective_manifest,
        &target,
        &manifest_sha,
        &lockfile_sha,
        &runtime_archives,
        &application_bundle.applications,
        application_bundle.bundle_sha256.as_deref(),
    );
    write_file(&main_rs, stamped.as_bytes())?;

    // Pin the generated crate's target directory so a caller-level
    // CARGO_TARGET_DIR cannot move the artifact away from the path below.
    let built_binary = run_cargo_build(crate_dir.path(), &target, options.locked)?;
    let output = options
        .output
        .map(Path::to_path_buf)
        .unwrap_or_else(|| default_output_path(manifest_path, &built_binary));
    publish_artifact(&built_binary, &output)?;

    // Tier-A lint warn hook (E6, docs/reference/native-lints.md): scan each
    // named native crate's source for the footgun catalog. Warn-only and
    // best-effort -- a metadata/scan failure never fails a build that compiled.
    let native_srcs = locate_native_sources(crate_dir.path(), &effective_manifest);
    crate::lint_cmd::build_warn_scan(&native_srcs);

    let lock_action = if options.locked {
        "verified"
    } else {
        "committed"
    };
    eprintln!(
        "dreamvm build: ok -- {} native crate(s), binary written to {}, lockfile {lock_action} at {}",
        manifest.native.crates.len(),
        output.display(),
        committed_lock.display()
    );
    Ok(())
}

/// The committed lockfile name for a build manifest: its file name with the
/// `.toml` extension replaced by `.lock` (falling back to `dream.build.lock`
/// for a name that does not end in `.toml`).
fn committed_lock_name(manifest_path: &Path) -> String {
    manifest_path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".toml"))
        .map(|stem| format!("{stem}.lock"))
        .unwrap_or_else(|| "dream.build.lock".to_string())
}

fn parse_cargo_host(output: &str) -> Option<&str> {
    output
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .filter(|target| !target.is_empty())
}

fn default_output_path(manifest_path: &Path, built_binary: &Path) -> PathBuf {
    let file_name = built_binary
        .file_name()
        .unwrap_or_else(|| std::ffi::OsStr::new("dreamvm"));
    manifest_path.with_file_name(file_name)
}

fn resolve_rust_target(requested: Option<&str>) -> Result<String, u8> {
    if let Some(target) = requested {
        return Ok(target.to_string());
    }

    let output = std::process::Command::new("cargo").arg("-vV").output();
    let output = match output {
        Ok(output) if output.status.success() => output,
        Ok(output) => {
            eprintln!(
                "dreamvm build: `cargo -vV` failed with {}; pass --target explicitly",
                output.status
            );
            return Err(EXIT_BUILD_FAILED);
        }
        Err(error) => {
            eprintln!("dreamvm build: cannot run `cargo -vV` to select the host target: {error}");
            return Err(EXIT_BUILD_FAILED);
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_cargo_host(&stdout)
        .map(str::to_string)
        .ok_or_else(|| {
            eprintln!(
                "dreamvm build: `cargo -vV` did not report a host target; pass --target explicitly"
            );
            EXIT_BUILD_FAILED
        })
}

fn validate_effective_application_identities(
    applications: &[ApplicationSection],
) -> Result<(), BuildError> {
    let mut names = std::collections::BTreeSet::new();
    for application in applications {
        if !valid_application_identity(&application.name)
            || !valid_application_identity(&application.version)
        {
            return Err(BuildError::BadApplication(format!(
                "invalid produced application identity {:?}-{:?}",
                application.name, application.version
            )));
        }
        if !names.insert(application.name.as_str()) {
            return Err(BuildError::BadApplication(format!(
                "application name {:?} is supplied more than once across explicit payloads and BEAM projects",
                application.name
            )));
        }
    }
    Ok(())
}

#[derive(Debug, Default)]
struct MaterializedApplicationBundle {
    applications: Vec<dreamvm_resources::ApplicationBuildInfo>,
    bundle_sha256: Option<String>,
}

fn enforce_application_bundle_limits(
    application_count: usize,
    archive_bytes: u64,
    uncompressed_bytes: u64,
    archive_entries: usize,
) -> Result<(), BuildError> {
    if application_count > MAX_BUNDLED_APPLICATIONS {
        return Err(BuildError::BadApplication(format!(
            "bundle declares {application_count} applications; limit is {MAX_BUNDLED_APPLICATIONS}"
        )));
    }
    if archive_bytes > MAX_APPLICATION_BUNDLE_ARCHIVE_BYTES {
        return Err(BuildError::BadApplication(format!(
            "bundle archives total {archive_bytes} bytes; limit is {MAX_APPLICATION_BUNDLE_ARCHIVE_BYTES} bytes"
        )));
    }
    if uncompressed_bytes > MAX_APPLICATION_BUNDLE_UNCOMPRESSED_BYTES {
        return Err(BuildError::BadApplication(format!(
            "bundle contents total {uncompressed_bytes} uncompressed bytes; limit is {MAX_APPLICATION_BUNDLE_UNCOMPRESSED_BYTES} bytes"
        )));
    }
    if archive_entries > MAX_APPLICATION_BUNDLE_FILES {
        return Err(BuildError::BadApplication(format!(
            "bundle archives contain {archive_entries} files; limit is {MAX_APPLICATION_BUNDLE_FILES}"
        )));
    }
    Ok(())
}

fn materialize_application_bundle(
    manifest: &BuildManifest,
    manifest_dir: &Path,
    crate_dir: &Path,
) -> Result<MaterializedApplicationBundle, BuildError> {
    ensure_generated_subdirectory(crate_dir, &[".dreamvm"]).map_err(|error| {
        BuildError::BadApplication(format!(
            "cannot prepare generated application root {}: {error}",
            crate_dir.join(".dreamvm").display()
        ))
    })?;
    if manifest.applications.is_empty() {
        remove_generated_directory(&crate_dir.join(".dreamvm/applications"))?;
        return Ok(MaterializedApplicationBundle::default());
    }
    let destination_dir = crate_dir.join(".dreamvm/applications");
    ensure_generated_subdirectory(crate_dir, &[".dreamvm", "applications"]).map_err(|error| {
        BuildError::BadApplication(format!(
            "cannot create {}: {error}",
            destination_dir.display()
        ))
    })?;
    let bundled_names: std::collections::BTreeSet<_> = manifest
        .applications
        .iter()
        .map(|application| application.name.as_str())
        .collect();
    let mut roots = Vec::<(PathBuf, &str)>::new();
    let mut applications = Vec::with_capacity(manifest.applications.len());
    let mut archive_bytes = 0_u64;
    let mut uncompressed_bytes = 0_u64;
    let mut archive_entries = 0_usize;
    let mut expected_archives = std::collections::BTreeSet::new();
    for application in &manifest.applications {
        let root = if application.path.is_absolute() {
            application.path.clone()
        } else {
            manifest_dir.join(&application.path)
        };
        let canonical_root = std::fs::canonicalize(&root).map_err(|error| {
            BuildError::BadApplication(format!("cannot resolve {}: {error}", root.display()))
        })?;
        if !canonical_root.is_dir() {
            return Err(BuildError::BadApplication(format!(
                "{} is not a directory",
                root.display()
            )));
        }
        if let Some((other_root, other_name)) = roots.iter().find(|(other_root, _)| {
            canonical_root == *other_root
                || canonical_root.starts_with(other_root)
                || other_root.starts_with(&canonical_root)
        }) {
            return Err(BuildError::BadApplication(format!(
                "archive roots for {:?} ({}) and {:?} ({}) overlap",
                other_name,
                other_root.display(),
                application.name,
                canonical_root.display()
            )));
        }
        roots.push((canonical_root.clone(), application.name.as_str()));
        validate_application_resource(
            application,
            manifest.runtime.profile,
            &canonical_root,
            &bundled_names,
        )?;
        beam_project::reject_unsupported_native_assets(
            &canonical_root.join("ebin"),
            "explicit",
            false,
        )
        .map_err(producer_error_as_application_error)?;
        beam_project::reject_unsupported_native_assets(
            &canonical_root.join("priv"),
            "explicit",
            true,
        )
        .map_err(producer_error_as_application_error)?;
        let bytes = pack_application(&application.name, &application.version, &canonical_root)
            .map_err(|error| {
                BuildError::BadApplication(format!(
                    "cannot pack {}: {error}",
                    canonical_root.display()
                ))
            })?;
        let digest = sha256_hex(&bytes);
        archive_bytes = archive_bytes
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| {
                BuildError::BadApplication("bundle archive byte count overflow".to_string())
            })?;
        let mut archive =
            zip::ZipArchive::new(std::io::Cursor::new(bytes.as_slice())).map_err(|error| {
                BuildError::BadApplication(format!(
                    "cannot inspect packed archive for {:?}: {error}",
                    application.name
                ))
            })?;
        let entry_count = archive.len();
        for index in 0..entry_count {
            let file = archive.by_index(index).map_err(|error| {
                BuildError::BadApplication(format!(
                    "cannot inspect packed archive entry for {:?}: {error}",
                    application.name
                ))
            })?;
            uncompressed_bytes = uncompressed_bytes.checked_add(file.size()).ok_or_else(|| {
                BuildError::BadApplication("bundle uncompressed byte count overflow".to_string())
            })?;
        }
        archive_entries = archive_entries.checked_add(entry_count).ok_or_else(|| {
            BuildError::BadApplication("bundle archive file count overflow".to_string())
        })?;
        enforce_application_bundle_limits(
            manifest.applications.len(),
            archive_bytes,
            uncompressed_bytes,
            archive_entries,
        )?;
        let destination =
            destination_dir.join(format!("{}-{}.zip", application.name, application.version));
        write_bytes_if_changed(&destination, &bytes).map_err(|error| {
            BuildError::BadApplication(format!("cannot write {}: {error}", destination.display()))
        })?;
        expected_archives.insert(destination);
        applications.push(dreamvm_resources::ApplicationBuildInfo {
            name: application.name.clone(),
            version: application.version.clone(),
            sha256: digest,
        });
    }
    remove_stale_generated_entries(&destination_dir, &expected_archives)?;
    let mut identity = String::from("DREAM_APPLICATION_BUNDLE_PROVENANCE_V1\n");
    for application in &applications {
        identity.push_str(&format!(
            "{}\t{}\t{}\n",
            application.name, application.version, application.sha256
        ));
    }
    Ok(MaterializedApplicationBundle {
        bundle_sha256: Some(sha256_hex(identity.as_bytes())),
        applications,
    })
}

const STATIC_ARTIFACT_TARGET: &str = "x86_64-unknown-linux-gnu";
const STATIC_ARTIFACT_PROVENANCE_MAGIC: &[u8] = b"DREAM_AOT_ASSEMBLY_V3";
const STATIC_ARTIFACT_LINK_PLAN_MAGIC: &str = "DREAM_AOT_LINK_PLAN_V1";

#[derive(Debug, Clone, PartialEq, Eq)]
struct StaticArtifactProvenance {
    application: String,
    version: String,
    module: String,
    beam: [u8; 32],
    artifact: [u8; 32],
    object: [u8; 32],
    manifest: [u8; 32],
    catalog: String,
    entries: Vec<StaticEntryProvenance>,
    materials: Vec<StaticMaterialProvenance>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StaticEntryProvenance {
    definition: dreamvm_native_code::NativeFunctionIdentity,
    ordinal: u32,
    symbol: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StaticMaterialProvenance {
    definition: dreamvm_native_code::NativeFunctionIdentity,
    ordinal: u32,
    symbol: String,
    byte_len: u64,
    sha256: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StaticLinkedArtifact {
    artifact: [u8; 32],
    manifest: [u8; 32],
    catalog: String,
    entries: Vec<StaticEntryProvenance>,
    materials: Vec<StaticMaterialProvenance>,
}

fn materialize_static_application_artifacts(
    crate_dir: &Path,
    applications: &[dreamvm_resources::ApplicationBuildInfo],
    profile: ManifestRuntimeProfile,
    runtime_archives: &MaterializedRuntimeArchives,
    rust_target: &str,
) -> Result<(), BuildError> {
    let destination = crate_dir.join(".dreamvm/aot");

    let dreamvm_dir = ensure_generated_subdirectory(crate_dir, &[".dreamvm"]).map_err(|error| {
        BuildError::AotArtifact(format!(
            "cannot prepare generated artifact root {}: {error}",
            crate_dir.join(".dreamvm").display()
        ))
    })?;
    let staging = tempfile::Builder::new()
        .prefix(".aot-stage-")
        .tempdir_in(&dreamvm_dir)
        .map_err(|error| {
            BuildError::AotArtifact(format!(
                "cannot create artifact staging directory in {}: {error}",
                dreamvm_dir.display()
            ))
        })?;
    let object_dir = staging.path().join("objects");
    let manifest_dir = staging.path().join("manifests");
    std::fs::create_dir(&object_dir).map_err(|error| {
        BuildError::AotArtifact(format!("cannot create {}: {error}", object_dir.display()))
    })?;
    std::fs::create_dir(&manifest_dir).map_err(|error| {
        BuildError::AotArtifact(format!("cannot create {}: {error}", manifest_dir.display()))
    })?;

    let bif_table = crate::build_bif_table();
    let runtime = static_artifact_runtime_identity(profile, runtime_archives, &bif_table)?;
    let mut provenance = Vec::new();
    if !applications.is_empty() && rust_target == STATIC_ARTIFACT_TARGET {
        for application in applications {
            let archive_path = crate_dir.join(format!(
                ".dreamvm/applications/{}-{}.zip",
                application.name, application.version
            ));
            let archive_file = std::fs::File::open(&archive_path).map_err(|error| {
                BuildError::AotArtifact(format!("cannot open {}: {error}", archive_path.display()))
            })?;
            let mut archive = zip::ZipArchive::new(archive_file).map_err(|error| {
                BuildError::AotArtifact(format!(
                    "cannot inspect {}: {error}",
                    archive_path.display()
                ))
            })?;
            for index in 0..archive.len() {
                let mut entry = archive.by_index(index).map_err(|error| {
                    BuildError::AotArtifact(format!(
                        "cannot inspect entry {index} in {}: {error}",
                        archive_path.display()
                    ))
                })?;
                let entry_path = entry
                    .enclosed_name()
                    .map(Path::to_path_buf)
                    .ok_or_else(|| {
                        BuildError::AotArtifact(format!(
                            "{} contains unsafe entry name {:?}",
                            archive_path.display(),
                            entry.name()
                        ))
                    })?;
                if !is_application_beam_path(&entry_path) {
                    continue;
                }
                let bytes = read_static_beam_entry(&mut entry).map_err(|error| {
                    BuildError::AotArtifact(format!(
                        "cannot read {} from {}: {error}",
                        entry_path.display(),
                        archive_path.display()
                    ))
                })?;
                let repr = dreamvm_loader::parse_beam(&bytes).map_err(|error| {
                    BuildError::AotArtifact(format!(
                        "{} in {} is not a valid BEAM module: {error}",
                        entry_path.display(),
                        archive_path.display()
                    ))
                })?;
                let module_name = repr.name.as_str().to_owned();
                let atoms = dreamvm_atom_table::AtomTable::default();
                for atom in &repr.atoms {
                    atoms.intern(atom.as_str()).map_err(|error| {
                        BuildError::AotArtifact(format!(
                            "cannot admit atom {:?} from {} in {}: {error}",
                            atom.as_str(),
                            entry_path.display(),
                            archive_path.display()
                        ))
                    })?;
                }
                let module = dreamvm_ir::lower(&repr, &crate::IrAtomLowerer(&atoms), &bif_table)
                    .map_err(|error| {
                        BuildError::AotArtifact(format!(
                            "cannot lower {} from {}: {error}",
                            module_name,
                            archive_path.display()
                        ))
                    })?;
                let key = dreamvm_jit_cranelift::static_artifact_key(
                    module.metadata.source_identity,
                    runtime.clone(),
                )
                .map_err(|error| {
                    BuildError::AotArtifact(format!(
                        "cannot key {} from {}: {error}",
                        module_name,
                        archive_path.display()
                    ))
                })?;
                let Some(product) =
                    dreamvm_jit_cranelift::emit_static_module_artifact(&module, &key, &bif_table)
                        .map_err(|error| {
                        BuildError::AotArtifact(format!(
                            "cannot emit {} from {}: {error}",
                            module_name,
                            archive_path.display()
                        ))
                    })?
                else {
                    continue;
                };
                let (object, manifest) = product.into_parts();
                manifest.validate_object(&object).map_err(|error| {
                    BuildError::AotArtifact(format!(
                        "emitter returned an inconsistent object for {}: {error}",
                        module_name
                    ))
                })?;
                let manifest_bytes = manifest.canonical_bytes();
                let artifact = manifest.artifact();
                let basename = artifact.to_string();
                write_exact_artifact_file(&object_dir.join(format!("{basename}.o")), &object)?;
                write_exact_artifact_file(
                    &manifest_dir.join(format!("{basename}.manifest")),
                    &manifest_bytes,
                )?;

                let registration =
                    dreamvm_native_code::StaticArtifactRegistrationPlan::from_manifest(&manifest);
                provenance.push(StaticArtifactProvenance {
                    application: application.name.clone(),
                    version: application.version.clone(),
                    module: module_name,
                    beam: *manifest.key().beam().as_bytes(),
                    artifact: *registration.artifact().as_bytes(),
                    object: *manifest.object().sha256().as_bytes(),
                    manifest: Sha256::digest(&manifest_bytes).into(),
                    catalog: registration.catalog_linker_name(),
                    entries: registration
                        .entries()
                        .iter()
                        .map(|entry| StaticEntryProvenance {
                            definition: entry.symbol().function(),
                            ordinal: entry.ordinal().get(),
                            symbol: entry.symbol().linker_name(),
                        })
                        .collect(),
                    materials: registration
                        .materials()
                        .iter()
                        .map(|material| StaticMaterialProvenance {
                            definition: material.definition(),
                            ordinal: material.ordinal().get(),
                            symbol: material.linker_name(registration.artifact()),
                            byte_len: material.identity().byte_len(),
                            sha256: *material.identity().sha256().as_bytes(),
                        })
                        .collect(),
                });
            }
        }
    }

    let provenance_bytes = encode_static_artifact_provenance(&provenance)?;
    write_exact_artifact_file(&staging.path().join("provenance.bin"), &provenance_bytes)?;
    let link_plan = encode_static_artifact_link_plan(&provenance)?;
    write_exact_artifact_file(&staging.path().join("link-plan.txt"), link_plan.as_bytes())?;
    let catalog = generate_static_artifact_catalog(&provenance, &runtime)?;
    write_exact_artifact_file(&staging.path().join("catalog.rs"), catalog.as_bytes())?;

    if generated_directories_match(staging.path(), &destination).map_err(|error| {
        BuildError::AotArtifact(format!(
            "cannot compare generated artifact directory {}: {error}",
            destination.display()
        ))
    })? {
        return Ok(());
    }
    remove_generated_directory(&destination)?;
    let staged = staging.keep();
    std::fs::rename(&staged, &destination).map_err(|error| {
        BuildError::AotArtifact(format!(
            "cannot install generated artifact directory {}: {error}",
            destination.display()
        ))
    })?;
    Ok(())
}

fn generated_directories_match(expected: &Path, actual: &Path) -> std::io::Result<bool> {
    let actual_metadata = match std::fs::symlink_metadata(actual) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if !actual_metadata.file_type().is_dir() {
        return Ok(false);
    }

    let entries = |directory: &Path| -> std::io::Result<
        std::collections::BTreeMap<std::ffi::OsString, PathBuf>,
    > {
        std::fs::read_dir(directory)?
            .map(|entry| {
                let entry = entry?;
                Ok((entry.file_name(), entry.path()))
            })
            .collect()
    };
    let expected_entries = entries(expected)?;
    let actual_entries = entries(actual)?;
    if expected_entries.keys().ne(actual_entries.keys()) {
        return Ok(false);
    }

    for (name, expected_path) in expected_entries {
        let actual_path = &actual_entries[&name];
        let expected_metadata = std::fs::symlink_metadata(&expected_path)?;
        let actual_metadata = std::fs::symlink_metadata(actual_path)?;
        let expected_type = expected_metadata.file_type();
        let actual_type = actual_metadata.file_type();
        if expected_type.is_dir() && actual_type.is_dir() {
            if !generated_directories_match(&expected_path, actual_path)? {
                return Ok(false);
            }
        } else if expected_type.is_file() && actual_type.is_file() {
            if expected_metadata.len() != actual_metadata.len()
                || std::fs::read(&expected_path)? != std::fs::read(actual_path)?
            {
                return Ok(false);
            }
        } else {
            return Ok(false);
        }
    }
    Ok(true)
}

fn is_application_beam_path(path: &Path) -> bool {
    let mut components = path.components();
    matches!(
        (
            components.next(),
            components.next(),
            components.next(),
        ),
        (
            Some(std::path::Component::Normal(root)),
            Some(std::path::Component::Normal(file)),
            None,
        ) if root == "ebin" && Path::new(file).extension().is_some_and(|extension| extension == "beam")
    )
}

fn read_static_beam_entry(reader: &mut impl std::io::Read) -> std::io::Result<Vec<u8>> {
    let limit = dreamvm_code_server::MAX_ARCHIVE_ENTRY_BYTES;
    let mut bytes = Vec::new();
    let mut bounded = std::io::Read::take(reader, limit + 1);
    std::io::Read::read_to_end(&mut bounded, &mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("BEAM entry exceeds the {limit}-byte archive entry limit"),
        ));
    }
    Ok(bytes)
}

fn write_exact_artifact_file(path: &Path, bytes: &[u8]) -> Result<(), BuildError> {
    match std::fs::read(path) {
        Ok(existing) if existing == bytes => return Ok(()),
        Ok(_) => {
            return Err(BuildError::AotArtifact(format!(
                "artifact identity collision at {}",
                path.display()
            )));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(BuildError::AotArtifact(format!(
                "cannot inspect {}: {error}",
                path.display()
            )));
        }
    }
    std::fs::write(path, bytes).map_err(|error| {
        BuildError::AotArtifact(format!("cannot write {}: {error}", path.display()))
    })
}

fn static_artifact_runtime_identity(
    profile: ManifestRuntimeProfile,
    archives: &MaterializedRuntimeArchives,
    bif_table: &dreamvm_bif_erlang::BifTable,
) -> Result<dreamvm_native_code::RuntimeIdentity, BuildError> {
    let mut runtime_archives = std::collections::BTreeMap::new();
    if let Some(digest) = archives.otp_sha256.as_deref() {
        runtime_archives.insert("otp".to_owned(), parse_artifact_fingerprint("OTP", digest)?);
    }
    if let Some(digest) = archives.elixir_sha256.as_deref() {
        runtime_archives.insert(
            "elixir".to_owned(),
            parse_artifact_fingerprint("Elixir", digest)?,
        );
    }
    let mut features = std::collections::BTreeSet::from([
        "alloc-jemalloc".to_owned(),
        "unsafe-arena".to_owned(),
        "unsafe-jit".to_owned(),
    ]);
    match profile {
        ManifestRuntimeProfile::Minimal => {}
        ManifestRuntimeProfile::Otp => {
            features.insert("embedded-otp".to_owned());
        }
        ManifestRuntimeProfile::Elixir => {
            features.insert("embedded-otp".to_owned());
            features.insert("embedded-elixir".to_owned());
        }
    }
    if cfg!(feature = "test-observability") {
        features.insert("test-observability".to_owned());
    }
    Ok(dreamvm_native_code::RuntimeIdentity {
        otp_release: env!("DREAM_SUPPORTED_OTP_RELEASE").to_owned(),
        runtime_profile: profile.runtime_profile().as_str().to_owned(),
        runtime_archives,
        features,
        capabilities: std::collections::BTreeSet::new(),
        helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
        bif_abi: dreamvm_jit_cranelift::static_bif_abi_fingerprint(bif_table)
            .map_err(|error| BuildError::AotArtifact(error.to_string()))?,
    })
}

fn parse_artifact_fingerprint(
    label: &str,
    digest: &str,
) -> Result<dreamvm_native_code::Fingerprint, BuildError> {
    if digest.len() != 64 {
        return Err(BuildError::AotArtifact(format!(
            "{label} archive digest has {} hexadecimal characters, expected 64",
            digest.len()
        )));
    }
    let mut bytes = [0_u8; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        let offset = index * 2;
        *byte = u8::from_str_radix(&digest[offset..offset + 2], 16).map_err(|_| {
            BuildError::AotArtifact(format!(
                "{label} archive digest contains non-hexadecimal bytes"
            ))
        })?;
    }
    Ok(dreamvm_native_code::Fingerprint::new(bytes))
}

fn encode_static_artifact_provenance(
    records: &[StaticArtifactProvenance],
) -> Result<Vec<u8>, BuildError> {
    let count = u32::try_from(records.len()).map_err(|_| {
        BuildError::AotArtifact("too many static artifact provenance records".to_owned())
    })?;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(STATIC_ARTIFACT_PROVENANCE_MAGIC);
    bytes.extend_from_slice(&count.to_le_bytes());
    for record in records {
        encode_artifact_string(&mut bytes, &record.application)?;
        encode_artifact_string(&mut bytes, &record.version)?;
        encode_artifact_string(&mut bytes, &record.module)?;
        bytes.extend_from_slice(&record.beam);
        bytes.extend_from_slice(&record.artifact);
        bytes.extend_from_slice(&record.object);
        bytes.extend_from_slice(&record.manifest);
        encode_artifact_string(&mut bytes, &record.catalog)?;
        let entry_count = u32::try_from(record.entries.len()).map_err(|_| {
            BuildError::AotArtifact(format!(
                "module {:?} has too many static catalog entries",
                record.module
            ))
        })?;
        bytes.extend_from_slice(&entry_count.to_le_bytes());
        for entry in &record.entries {
            bytes.extend_from_slice(&entry.definition.entry_label().to_le_bytes());
            bytes.push(entry.definition.role().code());
            bytes.extend_from_slice(&entry.ordinal.to_le_bytes());
            encode_artifact_string(&mut bytes, &entry.symbol)?;
        }
        let material_count = u32::try_from(record.materials.len()).map_err(|_| {
            BuildError::AotArtifact(format!(
                "module {:?} has too many static materials",
                record.module
            ))
        })?;
        bytes.extend_from_slice(&material_count.to_le_bytes());
        for material in &record.materials {
            bytes.extend_from_slice(&material.definition.entry_label().to_le_bytes());
            bytes.push(material.definition.role().code());
            bytes.extend_from_slice(&material.ordinal.to_le_bytes());
            encode_artifact_string(&mut bytes, &material.symbol)?;
            bytes.extend_from_slice(&material.byte_len.to_le_bytes());
            bytes.extend_from_slice(&material.sha256);
        }
    }
    Ok(bytes)
}

fn linked_static_artifacts(
    records: &[StaticArtifactProvenance],
) -> Result<Vec<StaticLinkedArtifact>, BuildError> {
    let mut artifacts = std::collections::BTreeMap::new();
    for record in records {
        let linked = StaticLinkedArtifact {
            artifact: record.artifact,
            manifest: record.manifest,
            catalog: record.catalog.clone(),
            entries: record.entries.clone(),
            materials: record.materials.clone(),
        };
        match artifacts.entry(record.artifact) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(linked);
            }
            std::collections::btree_map::Entry::Occupied(_) => {
                return Err(BuildError::AotArtifact(format!(
                    "artifact {} has duplicate exact-current static registration plans",
                    static_artifact_digest(&record.artifact)
                )));
            }
        }
    }
    Ok(artifacts.into_values().collect())
}

fn encode_static_artifact_link_plan(
    records: &[StaticArtifactProvenance],
) -> Result<String, BuildError> {
    let mut plan = String::from(STATIC_ARTIFACT_LINK_PLAN_MAGIC);
    plan.push('\n');
    for artifact in linked_static_artifacts(records)? {
        let digest = static_artifact_digest(&artifact.artifact);
        plan.push_str(&format!("object\tobjects/{digest}.o\n"));
        plan.push_str(&format!("retain\t{}\n", artifact.catalog));
        for entry in artifact.entries {
            plan.push_str(&format!("retain\t{}\n", entry.symbol));
        }
    }
    Ok(plan)
}

fn generate_static_artifact_catalog(
    records: &[StaticArtifactProvenance],
    runtime: &dreamvm_native_code::RuntimeIdentity,
) -> Result<String, BuildError> {
    let artifacts = linked_static_artifacts(records)?;
    let mut source = String::from("// GENERATED by `dreamvm build`.\n");
    source.push_str("use dreamvm_native_code::StaticArtifactRegistration;\n");
    if !artifacts.is_empty() {
        source.push_str(
            "use dreamvm_native_code::{\n\
             \x20   ArtifactEntryOrdinal, ArtifactKeyDigest, CodeCtx,\n\
             \x20   NativeFrame, NativeFunctionIdentity, NativeFunctionRole,\n\
             \x20   StaticEntryDescriptor, StaticMaterialDescriptor,\n\
             };\n\n",
        );
    }
    if artifacts
        .iter()
        .any(|artifact| !artifact.materials.is_empty())
    {
        source.push_str("use dreamvm_native_code::ArtifactMaterialOrdinal;\n\n");
    }
    for artifact in &artifacts {
        let digest = static_artifact_digest(&artifact.artifact);
        let static_suffix = digest.to_ascii_uppercase();
        source.push_str("unsafe extern \"C\" {\n");
        for entry in &artifact.entries {
            source.push_str(&format!(
                "\x20   #[link_name = {:?}]\n\
                 \x20   fn dream_aot_entry_{digest}_{}(\n\
                 \x20       frame: *mut NativeFrame,\n\
                 \x20       code: *const CodeCtx,\n\
                 \x20   ) -> u64;\n",
                entry.symbol, entry.ordinal,
            ));
        }
        for (index, material) in artifact.materials.iter().enumerate() {
            source.push_str(&format!(
                "\x20   #[link_name = {:?}]\n\
                 \x20   static dream_aot_material_{digest}_{index}: [u8; {}];\n",
                material.symbol, material.byte_len
            ));
        }
        source.push_str("}\n\n");
        source.push_str(&format!(
            "static DREAM_AOT_MANIFEST_{static_suffix}: &[u8] = include_bytes!(concat!(\n\
             \x20   env!(\"CARGO_MANIFEST_DIR\"),\n\
             \x20   \"/.dreamvm/aot/manifests/{digest}.manifest\"\n\
             ));\n\n"
        ));
        source.push_str(&format!(
            "static DREAM_AOT_MATERIALS_{static_suffix}: &[StaticMaterialDescriptor] = &[\n"
        ));
        for (index, material) in artifact.materials.iter().enumerate() {
            source.push_str(&format!(
                "\x20   StaticMaterialDescriptor::new(\n\
                 \x20       NativeFunctionIdentity::new({}, {}),\n\
                 \x20       ArtifactMaterialOrdinal::new({}),\n\
                 \x20       unsafe {{ &dream_aot_material_{digest}_{index} }},\n\
                 \x20   ),\n",
                material.definition.entry_label(),
                rust_native_function_role(material.definition.role()),
                material.ordinal,
            ));
        }
        source.push_str("];\n\n");
        source.push_str(&format!(
            "static DREAM_AOT_ENTRIES_{static_suffix}: &[StaticEntryDescriptor] = &[\n"
        ));
        for entry in &artifact.entries {
            source.push_str(&format!(
                "\x20   StaticEntryDescriptor::new(\n\
                 \x20       dream_aot_entry_{digest}_{},\n\
                 \x20       NativeFunctionIdentity::new({}, {}),\n\
                 \x20       ArtifactEntryOrdinal::new({}),\n\
                 \x20   ),\n",
                entry.ordinal,
                entry.definition.entry_label(),
                rust_native_function_role(entry.definition.role()),
                entry.ordinal,
            ));
        }
        source.push_str("];\n\n");
        source.push_str(&format!(
            "#[used]\n\
             #[unsafe(export_name = {:?})]\n\
             static DREAM_AOT_CATALOG_{static_suffix}: StaticArtifactRegistration =\n\
             \x20   StaticArtifactRegistration::new(\n\
             \x20       ArtifactKeyDigest::new({}),\n\
             \x20       DREAM_AOT_MANIFEST_{static_suffix},\n\
             \x20       DREAM_AOT_MATERIALS_{static_suffix},\n\
             \x20       DREAM_AOT_ENTRIES_{static_suffix},\n\
             \x20   );\n\n",
            artifact.catalog,
            rust_byte_array(&artifact.artifact),
        ));
    }
    source.push_str("static DREAM_AOT_LINKED_ARTIFACTS: &[&StaticArtifactRegistration] = &[\n");
    for artifact in &artifacts {
        let static_suffix = static_artifact_digest(&artifact.artifact).to_ascii_uppercase();
        source.push_str(&format!("\x20   &DREAM_AOT_CATALOG_{static_suffix},\n",));
    }
    source.push_str("];\n\n");
    source.push_str(
        "#[allow(dead_code)]\n\
         pub(crate) fn runtime_identity() -> dreamvm_native_code::RuntimeIdentity {\n\
         \x20   let runtime_archives = std::collections::BTreeMap::from([\n",
    );
    for (name, fingerprint) in &runtime.runtime_archives {
        source.push_str(&format!(
            "\x20       ({name:?}.to_owned(), dreamvm_native_code::Fingerprint::new({})),\n",
            rust_byte_array(fingerprint.as_bytes()),
        ));
    }
    source.push_str("    ]);\n    let features = std::collections::BTreeSet::from([\n");
    for feature in &runtime.features {
        source.push_str(&format!("\x20       {feature:?}.to_owned(),\n"));
    }
    source.push_str("    ]);\n    let capabilities = std::collections::BTreeSet::from([\n");
    for capability in &runtime.capabilities {
        source.push_str(&format!("\x20       {capability:?}.to_owned(),\n"));
    }
    source.push_str("    ]);\n");
    source.push_str(&format!(
        "    dreamvm_native_code::RuntimeIdentity {{\n\
         \x20       otp_release: {:?}.to_owned(),\n\
         \x20       runtime_profile: {:?}.to_owned(),\n\
         \x20       runtime_archives,\n\
         \x20       features,\n\
         \x20       capabilities,\n\
         \x20       helper_abi: dreamvm_native_code::Fingerprint::new({}),\n\
         \x20       bif_abi: dreamvm_native_code::Fingerprint::new({}),\n\
         \x20   }}\n\
         }}\n\n",
        runtime.otp_release,
        runtime.runtime_profile,
        rust_byte_array(runtime.helper_abi.as_bytes()),
        rust_byte_array(runtime.bif_abi.as_bytes()),
    ));
    source.push_str(
        "#[inline(never)]\n\
         pub(crate) fn linked_artifacts() ->\n\
         \x20   &'static [&'static StaticArtifactRegistration]\n\
         {\n\
         \x20   std::hint::black_box(include_bytes!(concat!(\n\
         \x20       env!(\"CARGO_MANIFEST_DIR\"),\n\
         \x20       \"/.dreamvm/aot/provenance.bin\"\n\
         \x20   )));\n\
         \x20   DREAM_AOT_LINKED_ARTIFACTS\n\
         }\n",
    );
    Ok(source)
}

fn rust_native_function_role(role: dreamvm_native_code::NativeFunctionRole) -> &'static str {
    match role {
        dreamvm_native_code::NativeFunctionRole::Entry => "NativeFunctionRole::Entry",
        dreamvm_native_code::NativeFunctionRole::TailBody => "NativeFunctionRole::TailBody",
        dreamvm_native_code::NativeFunctionRole::TailEntry => "NativeFunctionRole::TailEntry",
        dreamvm_native_code::NativeFunctionRole::FusedCall => "NativeFunctionRole::FusedCall",
        dreamvm_native_code::NativeFunctionRole::FusedBody => "NativeFunctionRole::FusedBody",
        dreamvm_native_code::NativeFunctionRole::FusedEntry => "NativeFunctionRole::FusedEntry",
        dreamvm_native_code::NativeFunctionRole::FusedTail => "NativeFunctionRole::FusedTail",
    }
}

fn rust_byte_array(bytes: &[u8; 32]) -> String {
    let mut source = String::from("[");
    for (index, byte) in bytes.iter().enumerate() {
        if index != 0 {
            source.push_str(", ");
        }
        source.push_str(&format!("0x{byte:02x}"));
    }
    source.push(']');
    source
}

fn static_artifact_digest(bytes: &[u8; 32]) -> String {
    dreamvm_native_code::ArtifactKeyDigest::new(*bytes).to_string()
}

fn encode_artifact_string(bytes: &mut Vec<u8>, value: &str) -> Result<(), BuildError> {
    let len = u32::try_from(value.len()).map_err(|_| {
        BuildError::AotArtifact("artifact provenance string exceeds u32 length".to_owned())
    })?;
    bytes.extend_from_slice(&len.to_le_bytes());
    bytes.extend_from_slice(value.as_bytes());
    Ok(())
}

fn remove_generated_directory(path: &Path) -> Result<(), BuildError> {
    match remove_generated_entry(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(BuildError::BadApplication(format!(
            "cannot remove stale generated directory {}: {error}",
            path.display()
        ))),
    }
}

fn remove_stale_generated_entries(
    directory: &Path,
    expected: &std::collections::BTreeSet<PathBuf>,
) -> Result<(), BuildError> {
    let entries = std::fs::read_dir(directory).map_err(|error| {
        BuildError::BadApplication(format!(
            "cannot inspect generated application directory {}: {error}",
            directory.display()
        ))
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| {
            BuildError::BadApplication(format!(
                "cannot inspect generated application directory {}: {error}",
                directory.display()
            ))
        })?;
        let path = entry.path();
        if expected.contains(&path) {
            continue;
        }
        remove_generated_entry(&path).map_err(|error| {
            BuildError::BadApplication(format!(
                "cannot remove stale generated application {}: {error}",
                path.display()
            ))
        })?;
    }
    Ok(())
}

fn producer_error_as_application_error(error: BuildError) -> BuildError {
    match error {
        BuildError::BadProducer(detail) => BuildError::BadApplication(detail),
        error => error,
    }
}

fn validate_application_resource(
    application: &ApplicationSection,
    profile: ManifestRuntimeProfile,
    root: &Path,
    bundled_names: &std::collections::BTreeSet<&str>,
) -> Result<(), BuildError> {
    let resource_path = root.join("ebin").join(format!("{}.app", application.name));
    let bytes = read_bounded_file(
        &resource_path,
        dreamvm_code_server::MAX_APP_RESOURCE_BYTES as u64,
        ".app resource limit",
    )
    .map_err(|error| {
        BuildError::BadApplication(format!("cannot read {}: {error}", resource_path.display()))
    })?;
    let resource = erly_app_resource::from_source_bytes(&bytes).map_err(|error| {
        BuildError::BadApplication(format!("{}: {error}", resource_path.display()))
    })?;
    if resource.name.as_str() != application.name {
        return Err(BuildError::BadApplication(format!(
            "manifest name {:?} does not match .app name {:?}",
            application.name,
            resource.name.as_str()
        )));
    }
    if profile == ManifestRuntimeProfile::Otp
        && resource
            .applications
            .iter()
            .chain(&resource.included_applications)
            .any(|dependency| dependency.as_str() == "elixir")
    {
        return Err(BuildError::BadApplication(
            ".app requires the elixir application, but [runtime].profile is \"otp\"; use profile = \"elixir\""
                .to_string(),
        ));
    }
    if profile == ManifestRuntimeProfile::Minimal
        && let Some(dependency) = resource
            .applications
            .iter()
            .chain(&resource.included_applications)
            .find(|dependency| !bundled_names.contains(dependency.as_str()))
    {
        return Err(BuildError::BadApplication(format!(
            "{} requires application {:?}, but the minimal profile contains only declared [[applications]] payloads",
            application.name,
            dependency.as_str()
        )));
    }
    match resource.vsn {
        Some(erly_app_resource::Vsn::Literal(ref version)) if version == &application.version => {
            Ok(())
        }
        Some(erly_app_resource::Vsn::Literal(version)) => Err(BuildError::BadApplication(format!(
            "manifest version {:?} does not match .app version {version:?}",
            application.version
        ))),
        _ => Err(BuildError::BadApplication(
            ".app must contain the manifest's literal version".to_string(),
        )),
    }
}

fn read_bounded_file(path: &Path, limit: u64, limit_name: &str) -> std::io::Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let metadata_size = file.metadata()?.len();
    if metadata_size > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "{} is {metadata_size} bytes; {limit_name} is {limit} bytes",
                path.display()
            ),
        ));
    }

    let mut bytes = Vec::with_capacity(metadata_size as usize);
    let mut bounded = std::io::Read::take(file, limit + 1);
    std::io::Read::read_to_end(&mut bounded, &mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "{} grew beyond the {limit_name} of {limit} bytes while being read",
                path.display()
            ),
        ));
    }
    Ok(bytes)
}

fn publish_artifact(built_binary: &Path, output: &Path) -> Result<(), u8> {
    let parent = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|error| {
        eprintln!(
            "dreamvm build: cannot create output directory {}: {error}",
            parent.display()
        );
        EXIT_BUILD_FAILED
    })?;
    let staged = tempfile::Builder::new()
        .prefix(".dreamvm-build-")
        .tempfile_in(parent)
        .map_err(|error| {
            eprintln!(
                "dreamvm build: cannot stage binary in {}: {error}",
                parent.display()
            );
            EXIT_BUILD_FAILED
        })?;
    std::fs::copy(built_binary, staged.path()).map_err(|error| {
        eprintln!(
            "dreamvm build: cannot stage assembled binary from {} for {}: {error}",
            built_binary.display(),
            output.display()
        );
        EXIT_BUILD_FAILED
    })?;
    staged.persist(output).map_err(|error| {
        eprintln!(
            "dreamvm build: cannot publish assembled binary to {}: {}",
            output.display(),
            error.error
        );
        EXIT_BUILD_FAILED
    })?;
    Ok(())
}

/// Locate the on-disk source directory of each manifest-named native crate via
/// `cargo metadata` on the generated crate, so the lint warn hook can scan it.
/// Best-effort: any failure (no cargo, bad JSON, a crate not in the graph)
/// yields an empty list and the build proceeds unscanned rather than failing.
fn locate_native_sources(crate_dir: &Path, manifest: &BuildManifest) -> Vec<(String, PathBuf)> {
    let names: std::collections::HashSet<&str> = manifest
        .native
        .crates
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    if names.is_empty() {
        return Vec::new();
    }
    let output = std::process::Command::new("cargo")
        .args(["metadata", "--format-version", "1"])
        .current_dir(crate_dir)
        .output();
    let stdout = match output {
        Ok(o) if o.status.success() => o.stdout,
        _ => return Vec::new(),
    };
    let meta: serde_json::Value = match serde_json::from_slice(&stdout) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    let mut result = Vec::new();
    if let Some(packages) = meta.get("packages").and_then(|p| p.as_array()) {
        for pkg in packages {
            let name = pkg.get("name").and_then(|n| n.as_str()).unwrap_or("");
            if !names.contains(name) {
                continue;
            }
            if let Some(dir) = pkg
                .get("manifest_path")
                .and_then(|m| m.as_str())
                .and_then(|mp| Path::new(mp).parent())
            {
                result.push((name.to_string(), dir.to_path_buf()));
            }
        }
    }
    result
}

const BUILD_SCRATCH_ENV: &str = "DREAM_BUILD_SCRATCH_DIR";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BuildScratchSource {
    Cli,
    Environment,
    XdgCache,
    HomeCache,
}

impl std::fmt::Display for BuildScratchSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Cli => "--scratch-dir",
            Self::Environment => BUILD_SCRATCH_ENV,
            Self::XdgCache => "XDG_CACHE_HOME",
            Self::HomeCache => "HOME",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BuildScratchSelection {
    root: PathBuf,
    source: BuildScratchSource,
}

/// A generated-crate directory: either a caller-owned `--eject` path or a
/// self-cleaning workspace under the user's build scratch root.
enum CrateDir {
    Ejected(PathBuf),
    Temp(tempfile::TempDir),
}

impl CrateDir {
    fn path(&self) -> &Path {
        match self {
            CrateDir::Ejected(p) => p,
            CrateDir::Temp(t) => t.path(),
        }
    }
}

fn select_build_scratch_root(
    explicit: Option<&Path>,
    configured: Option<&std::ffi::OsStr>,
    xdg_cache_home: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> Result<BuildScratchSelection, String> {
    if let Some(root) = explicit {
        if root.as_os_str().is_empty() {
            return Err("--scratch-dir requires a non-empty path".to_string());
        }
        return Ok(BuildScratchSelection {
            root: root.to_path_buf(),
            source: BuildScratchSource::Cli,
        });
    }
    if let Some(root) = configured {
        if root.is_empty() {
            return Err(format!(
                "{BUILD_SCRATCH_ENV} is empty; set it to a directory or remove it"
            ));
        }
        return Ok(BuildScratchSelection {
            root: PathBuf::from(root),
            source: BuildScratchSource::Environment,
        });
    }
    if let Some(root) = xdg_cache_home.filter(|root| !root.is_empty()) {
        let root = PathBuf::from(root);
        if !root.is_absolute() {
            return Err(format!(
                "XDG_CACHE_HOME must be an absolute path, got {}; pass --scratch-dir DIR or set {BUILD_SCRATCH_ENV}",
                root.display()
            ));
        }
        return Ok(BuildScratchSelection {
            root: root.join("dreamvm/build"),
            source: BuildScratchSource::XdgCache,
        });
    }
    if let Some(root) = home.filter(|root| !root.is_empty()) {
        let root = PathBuf::from(root);
        if !root.is_absolute() {
            return Err(format!(
                "HOME must be an absolute path, got {}; pass --scratch-dir DIR or set {BUILD_SCRATCH_ENV}",
                root.display()
            ));
        }
        return Ok(BuildScratchSelection {
            root: root.join(".cache/dreamvm/build"),
            source: BuildScratchSource::HomeCache,
        });
    }
    Err(format!(
        "cannot choose a build scratch directory because XDG_CACHE_HOME and HOME are unset; pass --scratch-dir DIR or set {BUILD_SCRATCH_ENV}"
    ))
}

fn configured_build_scratch_root(explicit: Option<&Path>) -> Result<BuildScratchSelection, String> {
    let configured = std::env::var_os(BUILD_SCRATCH_ENV);
    let xdg_cache_home = std::env::var_os("XDG_CACHE_HOME");
    let home = std::env::var_os("HOME");
    select_build_scratch_root(
        explicit,
        configured.as_deref(),
        xdg_cache_home.as_deref(),
        home.as_deref(),
    )
}

fn resolve_crate_dir(eject: Option<&Path>, scratch: Option<&Path>) -> Result<CrateDir, String> {
    match eject {
        Some(dir) => {
            match std::fs::symlink_metadata(dir) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(format!(
                        "ejected build directory {} is a symlink; choose a real directory",
                        dir.display()
                    ));
                }
                Ok(metadata) if !metadata.is_dir() => {
                    return Err(format!(
                        "ejected build path {} is not a directory",
                        dir.display()
                    ));
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    std::fs::create_dir_all(dir).map_err(|error| {
                        format!(
                            "cannot create ejected build directory {}: {error}",
                            dir.display()
                        )
                    })?;
                }
                Err(error) => {
                    return Err(format!(
                        "cannot inspect ejected build directory {}: {error}",
                        dir.display()
                    ));
                }
            }
            Ok(CrateDir::Ejected(dir.to_path_buf()))
        }
        None => {
            let selection = configured_build_scratch_root(scratch)?;
            let root = std::path::absolute(&selection.root).map_err(|error| {
                format!(
                    "cannot resolve build scratch directory {} selected by {}: {error}",
                    selection.root.display(),
                    selection.source
                )
            })?;
            std::fs::create_dir_all(&root).map_err(|error| {
                format!(
                    "cannot create build scratch directory {} selected by {}: {error}",
                    root.display(),
                    selection.source
                )
            })?;
            tempfile::Builder::new()
                .prefix("dreamvm-build-")
                .tempdir_in(&root)
                .map(CrateDir::Temp)
                .map_err(|error| {
                    format!(
                        "cannot create build workspace in {} selected by {}: {error}",
                        root.display(),
                        selection.source
                    )
                })
        }
    }
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), u8> {
    write_bytes_if_changed(path, bytes).map_err(|e| {
        eprintln!("dreamvm build: cannot write {}: {e}", path.display());
        EXIT_BUILD_FAILED
    })
}

/// Ensure generated directory components are real directories.
///
/// Ejected trees are caller-owned and may survive many builds. Replacing a
/// symlinked generated component keeps later writes and stale-file pruning
/// inside that tree instead of following the link to an unrelated directory.
fn ensure_generated_subdirectory(root: &Path, components: &[&str]) -> std::io::Result<PathBuf> {
    match std::fs::symlink_metadata(root) {
        Ok(metadata) if metadata.file_type().is_dir() => {}
        Ok(_) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("generated root {} is not a real directory", root.display()),
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(root)?;
        }
        Err(error) => return Err(error),
    }
    let mut directory = root.to_path_buf();
    for component in components {
        directory.push(component);
        match std::fs::symlink_metadata(&directory) {
            Ok(metadata) if metadata.file_type().is_dir() => continue,
            Ok(_) => remove_generated_entry(&directory)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        std::fs::create_dir(&directory)?;
    }
    Ok(directory)
}

fn make_generated_entry_writable(path: &Path, metadata: &std::fs::Metadata) -> std::io::Result<()> {
    if !metadata.permissions().readonly() {
        return Ok(());
    }
    let mut permissions = metadata.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let required = if metadata.is_dir() { 0o700 } else { 0o200 };
        permissions.set_mode(permissions.mode() | required);
    }
    #[cfg(not(unix))]
    permissions.set_readonly(false);
    std::fs::set_permissions(path, permissions)
}

/// Remove one generated entry without following symlinks.
fn remove_generated_entry(path: &Path) -> std::io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        if !metadata.file_type().is_symlink() {
            make_generated_entry_writable(path, &metadata)?;
        }
        return std::fs::remove_file(path);
    }

    make_generated_entry_writable(path, &metadata)?;
    for entry in std::fs::read_dir(path)? {
        remove_generated_entry(&entry?.path())?;
    }
    std::fs::remove_dir(path)
}

fn write_bytes_if_changed(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let existing = match std::fs::symlink_metadata(path) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    if existing
        .as_ref()
        .is_some_and(|metadata| metadata.file_type().is_file())
        && std::fs::read(path)?.as_slice() == bytes
    {
        return Ok(());
    }

    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("generated path {} has no parent", path.display()),
        )
    })?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    std::io::Write::write_all(&mut staged, bytes)?;
    set_generated_replacement_permissions(staged.path(), existing.as_ref())?;

    if let Some(metadata) = existing.as_ref()
        && metadata.file_type().is_file()
    {
        make_generated_entry_writable(path, metadata)?;
        #[cfg(not(unix))]
        std::fs::remove_file(path)?;
    } else if existing.is_some() {
        remove_generated_entry(path)?;
    }
    staged.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn set_generated_replacement_permissions(
    path: &Path,
    existing: Option<&std::fs::Metadata>,
) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = existing
            .filter(|metadata| metadata.file_type().is_file())
            .map_or(0o644, |metadata| metadata.permissions().mode() | 0o200);
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        if let Some(metadata) = existing {
            let mut permissions = metadata.permissions();
            permissions.set_readonly(false);
            std::fs::set_permissions(path, permissions)?;
        }
        Ok(())
    }
}

/// Shell out to cargo in `dir`. The generator never links cargo -- it drives
/// it, streaming cargo's own diagnostics to the operator's stderr.
fn run_cargo(dir: &Path, args: &[&str]) -> Result<(), u8> {
    let status = std::process::Command::new("cargo")
        .args(args)
        .current_dir(dir)
        .status();
    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => {
            eprintln!("dreamvm build: `cargo {}` failed with {s}", args.join(" "));
            Err(EXIT_BUILD_FAILED)
        }
        Err(e) => {
            eprintln!(
                "dreamvm build: cannot run `cargo {}` (is the Rust toolchain installed?): {e}",
                args.join(" ")
            );
            Err(EXIT_BUILD_FAILED)
        }
    }
}

/// Build the generated executable and return Cargo's reported artifact path.
///
/// Reading the `compiler-artifact` message avoids guessing platform suffixes
/// such as `.exe` or `.wasm`, and remains correct for targets whose output
/// layout differs from the host.
fn cargo_fetch_args(target: &str, locked: bool) -> Vec<&str> {
    let mut args = vec!["fetch"];
    if locked {
        args.push("--locked");
    }
    args.extend(["--target", target]);
    args
}

#[cfg(test)]
fn cargo_build_args(target: &str, locked: bool) -> Vec<&str> {
    let mut args = vec!["build", "--release"];
    if locked {
        args.push("--locked");
    }
    args.extend([
        "--target-dir",
        "target",
        "--target",
        target,
        "--message-format=json-render-diagnostics",
    ]);
    args
}

fn run_cargo_build(dir: &Path, target: &str, locked: bool) -> Result<PathBuf, u8> {
    run_cargo_build_in_target(dir, target, locked, Path::new("target"))
}

fn run_cargo_build_in_target(
    dir: &Path,
    target: &str,
    locked: bool,
    target_dir: &Path,
) -> Result<PathBuf, u8> {
    use std::io::BufRead as _;
    use std::process::Stdio;

    let mut command = std::process::Command::new("cargo");
    command.arg("build").arg("--release");
    if locked {
        command.arg("--locked");
    }
    let mut child = command
        .arg("--target-dir")
        .arg(target_dir)
        .arg("--target")
        .arg(target)
        .arg("--message-format=json-render-diagnostics")
        .current_dir(dir)
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| {
            eprintln!(
                "dreamvm build: cannot run `cargo build` (is the Rust toolchain installed?): {error}"
            );
            EXIT_BUILD_FAILED
        })?;
    let stdout = child
        .stdout
        .take()
        .expect("piped cargo stdout must be available");
    let mut executable = None;
    for line in std::io::BufReader::new(stdout).lines() {
        let line = line.map_err(|error| {
            eprintln!("dreamvm build: cannot read Cargo build output: {error}");
            EXIT_BUILD_FAILED
        })?;
        let Ok(message) = serde_json::from_str::<serde_json::Value>(&line) else {
            println!("{line}");
            continue;
        };
        match message.get("reason").and_then(serde_json::Value::as_str) {
            Some("compiler-message") => {
                if let Some(rendered) = message
                    .get("message")
                    .and_then(|message| message.get("rendered"))
                    .and_then(serde_json::Value::as_str)
                {
                    eprint!("{rendered}");
                }
            }
            Some("compiler-artifact") if is_generated_binary_artifact(&message) => {
                executable = message
                    .get("executable")
                    .and_then(serde_json::Value::as_str)
                    .map(PathBuf::from);
            }
            _ => {}
        }
    }
    let status = child.wait().map_err(|error| {
        eprintln!("dreamvm build: cannot wait for `cargo build`: {error}");
        EXIT_BUILD_FAILED
    })?;
    if !status.success() {
        eprintln!("dreamvm build: `cargo build --target {target}` failed with {status}");
        return Err(EXIT_BUILD_FAILED);
    }
    executable.ok_or_else(|| {
        eprintln!(
            "dreamvm build: Cargo completed without reporting the generated dreamvm executable"
        );
        EXIT_BUILD_FAILED
    })
}

fn is_generated_binary_artifact(message: &serde_json::Value) -> bool {
    message.get("target").is_some_and(|target| {
        target.get("name").and_then(serde_json::Value::as_str) == Some("dreamvm")
            && target
                .get("kind")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|kinds| kinds.iter().any(|kind| kind.as_str() == Some("bin")))
    }) && message
        .get("executable")
        .is_some_and(|path| !path.is_null())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_target_root() -> PathBuf {
        std::env::current_exe()
            .expect("test executable")
            .ancestors()
            .nth(3)
            .expect("Cargo target root")
            .to_path_buf()
    }

    fn cargo_test_tempdir() -> std::io::Result<tempfile::TempDir> {
        let scratch = test_target_root().join("dreamvm-cli-test-scratch");
        std::fs::create_dir_all(&scratch)?;
        tempfile::Builder::new()
            .prefix("build-cmd-")
            .tempdir_in(scratch)
    }

    fn run_generated_cargo_build(dir: &Path, target: &str, locked: bool) -> Result<PathBuf, u8> {
        let target_dir = test_target_root().join("generated-cargo-builds");
        std::fs::create_dir_all(&target_dir).map_err(|error| {
            eprintln!(
                "dreamvm build test: cannot create generated Cargo target {}: {error}",
                target_dir.display()
            );
            EXIT_BUILD_FAILED
        })?;
        run_cargo_build_in_target(dir, target, locked, &target_dir)
    }

    const SAMPLE: &str = r#"
        [runtime]
        profile = "elixir"

        [native]
        crates = [
          { name = "ex_tokenize_native", version = "1.3.0", default_features = false, features = ["unicode"] },
          { name = "acme_hsm", git = "https://example.com/acme_hsm.git", rev = "abc123" },
        ]
    "#;

    #[test]
    fn manifest_parses_both_source_shapes() {
        let m = BuildManifest::parse(SAMPLE).expect("parses");
        assert_eq!(m.runtime.profile, ManifestRuntimeProfile::Elixir);
        assert_eq!(m.native.crates.len(), 2);
        assert_eq!(m.native.crates[0].name, "ex_tokenize_native");
        assert_eq!(m.native.crates[0].features, ["unicode"]);
        assert!(!m.native.crates[0].default_features);
        assert_eq!(m.native.crates[0].source_label(), "1.3.0");
        assert_eq!(
            m.native.crates[1].source_label(),
            "git:https://example.com/acme_hsm.git#abc123"
        );
    }

    #[test]
    fn runtime_profiles_generate_exact_archive_features() {
        for (profile, present, absent) in [
            ("minimal", vec![], vec!["embedded-otp", "embedded-elixir"]),
            ("otp", vec!["embedded-otp"], vec!["embedded-elixir"]),
            ("elixir", vec!["embedded-otp", "embedded-elixir"], vec![]),
        ] {
            let manifest =
                BuildManifest::parse(&format!("[runtime]\nprofile = {profile:?}\n")).unwrap();
            let generated = generate_cargo_toml(&manifest, Path::new("/tmp"), Path::new("/tmp"));
            let dependency = generated
                .lines()
                .find(|line| line.starts_with("dreamvm-cli ="))
                .unwrap();
            for feature in present {
                assert!(
                    dependency.contains(&format!("\"{feature}\"")),
                    "{dependency}"
                );
            }
            for feature in absent {
                assert!(
                    !dependency.contains(&format!("\"{feature}\"")),
                    "{dependency}"
                );
            }
            assert!(!dependency.contains("embedded-source"), "{dependency}");
        }
    }

    #[test]
    fn build_target_is_a_triple_not_a_path() {
        assert_eq!(
            parse_target_triple("x86_64-unknown-linux-musl"),
            Ok("x86_64-unknown-linux-musl".to_string())
        );
        assert_eq!(
            parse_target_triple("thumbv8m.main-none-eabi"),
            Ok("thumbv8m.main-none-eabi".to_string())
        );
        assert!(parse_target_triple("../target.json").is_err());
        assert!(parse_target_triple("x86_64/unknown").is_err());
        assert!(parse_target_triple("").is_err());
    }

    #[test]
    fn build_scratch_defaults_to_the_user_cache_directory() {
        let xdg = select_build_scratch_root(
            None,
            None,
            Some(std::ffi::OsStr::new("/var/cache/alice")),
            Some(std::ffi::OsStr::new("/home/alice")),
        )
        .unwrap();
        assert_eq!(xdg.root, Path::new("/var/cache/alice/dreamvm/build"));
        assert_eq!(xdg.source, BuildScratchSource::XdgCache);

        let home =
            select_build_scratch_root(None, None, None, Some(std::ffi::OsStr::new("/home/alice")))
                .unwrap();
        assert_eq!(home.root, Path::new("/home/alice/.cache/dreamvm/build"));
        assert_eq!(home.source, BuildScratchSource::HomeCache);
    }

    #[test]
    fn build_scratch_override_precedence_is_cli_then_environment() {
        let cli = select_build_scratch_root(
            Some(Path::new("build/scratch")),
            Some(std::ffi::OsStr::new("/env/scratch")),
            Some(std::ffi::OsStr::new("/xdg")),
            Some(std::ffi::OsStr::new("/home/alice")),
        )
        .unwrap();
        assert_eq!(cli.root, Path::new("build/scratch"));
        assert_eq!(cli.source, BuildScratchSource::Cli);

        let environment = select_build_scratch_root(
            None,
            Some(std::ffi::OsStr::new("/env/scratch")),
            Some(std::ffi::OsStr::new("/xdg")),
            Some(std::ffi::OsStr::new("/home/alice")),
        )
        .unwrap();
        assert_eq!(environment.root, Path::new("/env/scratch"));
        assert_eq!(environment.source, BuildScratchSource::Environment);
    }

    #[test]
    fn generated_build_workspace_is_removed_when_its_owner_drops() {
        let scratch = cargo_test_tempdir().unwrap();
        let workspace = resolve_crate_dir(None, Some(scratch.path())).unwrap();
        let workspace_path = workspace.path().to_path_buf();

        assert_eq!(workspace_path.parent(), Some(scratch.path()));
        assert!(workspace_path.is_dir());
        drop(workspace);
        assert!(!workspace_path.exists());
        assert!(scratch.path().is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn ejected_build_rejects_a_symlink_root_without_touching_its_target() {
        use std::os::unix::fs::symlink;

        let temp = cargo_test_tempdir().unwrap();
        let outside = temp.path().join("outside");
        let eject = temp.path().join("ejected");
        std::fs::create_dir(&outside).unwrap();
        let sentinel = outside.join("keep-me");
        std::fs::write(&sentinel, b"outside").unwrap();
        symlink(&outside, &eject).unwrap();

        let error = match resolve_crate_dir(Some(&eject), None) {
            Ok(_) => panic!("symlinked eject root must be rejected"),
            Err(error) => error,
        };
        assert!(error.contains("is a symlink"), "{error}");
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"outside");
    }

    #[test]
    fn build_scratch_errors_explain_how_to_configure_it() {
        let error = select_build_scratch_root(None, None, None, None).unwrap_err();
        assert!(error.contains("--scratch-dir"));
        assert!(error.contains(BUILD_SCRATCH_ENV));

        let error = select_build_scratch_root(
            None,
            None,
            Some(std::ffi::OsStr::new("relative/cache")),
            None,
        )
        .unwrap_err();
        assert!(error.contains("XDG_CACHE_HOME must be an absolute path"));
    }

    #[test]
    fn cargo_artifact_message_identifies_the_generated_binary() {
        let message = serde_json::json!({
            "reason": "compiler-artifact",
            "target": {"name": "dreamvm", "kind": ["bin"]},
            "executable": "/tmp/generated/target/wasm32-wasip1/release/dreamvm.wasm"
        });
        assert!(is_generated_binary_artifact(&message));

        let library = serde_json::json!({
            "reason": "compiler-artifact",
            "target": {"name": "dreamvm", "kind": ["lib"]},
            "executable": null
        });
        assert!(!is_generated_binary_artifact(&library));
    }

    #[test]
    fn default_output_keeps_the_targets_executable_suffix() {
        let manifest = Path::new("/workspace/app/dream.build.toml");
        assert_eq!(
            default_output_path(manifest, Path::new("target/release/dreamvm")),
            Path::new("/workspace/app/dreamvm")
        );
        assert_eq!(
            default_output_path(manifest, Path::new("target/release/dreamvm.exe")),
            Path::new("/workspace/app/dreamvm.exe")
        );
        assert_eq!(
            default_output_path(manifest, Path::new("target/release/dreamvm.wasm")),
            Path::new("/workspace/app/dreamvm.wasm")
        );
        assert_eq!(
            default_output_path(
                Path::new("dream.build.toml"),
                Path::new("target/release/dreamvm")
            ),
            Path::new("dreamvm")
        );
    }

    #[test]
    fn cargo_verbose_version_reports_the_default_host_target() {
        assert_eq!(
            parse_cargo_host("cargo 1.94.0\nrelease: 1.94.0\nhost: x86_64-unknown-linux-gnu\n"),
            Some("x86_64-unknown-linux-gnu")
        );
        assert_eq!(parse_cargo_host("cargo 1.94.0\n"), None);
    }

    #[test]
    fn locked_builds_enforce_the_generated_cargo_lock() {
        assert_eq!(
            cargo_fetch_args("x86_64-unknown-linux-gnu", true),
            ["fetch", "--locked", "--target", "x86_64-unknown-linux-gnu"]
        );
        assert_eq!(
            cargo_build_args("x86_64-unknown-linux-gnu", true),
            [
                "build",
                "--release",
                "--locked",
                "--target-dir",
                "target",
                "--target",
                "x86_64-unknown-linux-gnu",
                "--message-format=json-render-diagnostics",
            ]
        );
    }

    #[test]
    fn cargo_reports_the_completed_target_executable() {
        let dir = cargo_test_tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[workspace]\n\n[package]\nname = \"artifact-probe\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[[bin]]\nname = \"dreamvm\"\npath = \"src/main.rs\"\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();

        let target = resolve_rust_target(None).expect("Cargo reports its host target");
        let executable =
            run_generated_cargo_build(dir.path(), &target, false).expect("tiny binary builds");

        assert!(executable.is_file(), "{}", executable.display());
        assert_eq!(
            executable.file_stem().and_then(std::ffi::OsStr::to_str),
            Some("dreamvm")
        );
    }

    #[test]
    fn minimal_profile_accepts_a_self_contained_beam_application() {
        let manifest = BuildManifest::parse(
            "[runtime]\nprofile = \"minimal\"\n[[applications]]\nname = \"probe\"\nversion = \"1\"\npath = \"probe\"\n",
        )
        .unwrap();
        assert_eq!(manifest.applications.len(), 1);
    }

    #[test]
    fn manifest_requires_an_explicit_runtime_profile() {
        assert!(matches!(
            BuildManifest::parse(""),
            Err(BuildError::MissingRuntime)
        ));
        assert!(matches!(
            BuildManifest::parse("[runtime]\n"),
            Err(BuildError::MissingRuntimeProfile)
        ));
    }

    #[test]
    fn manifest_rejects_the_retired_single_application_shape() {
        let error = BuildManifest::parse(
            "[runtime]\nprofile = \"otp\"\n[application]\nname = \"probe\"\nversion = \"1\"\npath = \"probe\"\n",
        )
        .unwrap_err();
        assert!(matches!(error, BuildError::RetiredApplicationShape));
    }

    #[test]
    fn manifest_unknown_key_is_a_loud_error() {
        // A build-time key in the wrong file (or a typo) fails loud.
        let err = BuildManifest::parse(
            "[runtime]\nprofile = \"minimal\"\n[native]\nverified_against = {}\n",
        )
        .unwrap_err();
        assert!(matches!(err, BuildError::Toml(_)));
    }

    #[test]
    fn manifest_parses_explicit_application_identity() {
        let manifest = BuildManifest::parse(
            "[runtime]\nprofile = \"otp\"\n[[applications]]\nname = \"probe\"\nversion = \"1.0.0\"\npath = \"build/probe\"\n",
        )
        .unwrap();
        let application = &manifest.applications[0];
        assert_eq!(application.name, "probe");
        assert_eq!(application.version, "1.0.0");
        assert_eq!(application.path, Path::new("build/probe"));
    }

    #[test]
    fn manifest_parses_beam_project_producers() {
        let common = BuildManifest::parse(
            "[runtime]\nprofile = \"elixir\"\n[[beam_projects]]\nkind = \"mix\"\n",
        )
        .unwrap();
        assert_eq!(
            common.beam_projects,
            vec![BeamProjectSection::Mix(MixProjectSection {
                project: PathBuf::from("."),
                tool: None,
                timeout_seconds: DEFAULT_PRODUCER_TIMEOUT_SECONDS,
            })]
        );

        let manifest = BuildManifest::parse(
            "[runtime]\nprofile = \"elixir\"\n[[beam_projects]]\nkind = \"mix\"\nproject = \".\"\ntool = \".mise/shims/mix\"\ntimeout_seconds = 42\n",
        )
        .unwrap();
        assert_eq!(
            manifest.beam_projects,
            vec![BeamProjectSection::Mix(MixProjectSection {
                project: PathBuf::from("."),
                tool: Some(PathBuf::from(".mise/shims/mix")),
                timeout_seconds: 42,
            })]
        );

        let error = BuildManifest::parse(
            "[runtime]\nprofile = \"elixir\"\n[[beam_projects]]\nkind = \"mix\"\nproject = \".\"\ntool = \"\"\n",
        )
        .unwrap_err();
        assert!(error.to_string().contains("Mix tool must not be empty"));

        let error = BuildManifest::parse(
            "[runtime]\nprofile = \"otp\"\n[[beam_projects]]\nkind = \"gleam\"\ntimeout_seconds = 0\n",
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("timeout_seconds must be at least 1")
        );

        let manifest = BuildManifest::parse(
            "[runtime]\nprofile = \"otp\"\n[[beam_projects]]\nkind = \"rebar3\"\n[[beam_projects]]\nkind = \"gleam\"\nproject = \"rules\"\n",
        )
        .unwrap();
        assert_eq!(
            manifest.beam_projects,
            vec![
                BeamProjectSection::Rebar3(Rebar3ProjectSection {
                    project: PathBuf::from("."),
                    tool: None,
                    profile: "default".to_string(),
                    timeout_seconds: DEFAULT_PRODUCER_TIMEOUT_SECONDS,
                }),
                BeamProjectSection::Gleam(GleamProjectSection {
                    project: PathBuf::from("rules"),
                    tool: None,
                    timeout_seconds: DEFAULT_PRODUCER_TIMEOUT_SECONDS,
                }),
            ]
        );

        let error = BuildManifest::parse(
            "[runtime]\nprofile = \"otp\"\n[[beam_projects]]\nkind = \"rebar3\"\nprofile = \"../prod\"\n",
        )
        .unwrap_err();
        assert!(error.to_string().contains("invalid rebar3 profile"));
    }

    #[test]
    fn produced_and_explicit_application_names_must_be_unique() {
        let applications = vec![
            ApplicationSection {
                name: "probe".into(),
                version: "1".into(),
                path: "explicit".into(),
            },
            ApplicationSection {
                name: "probe".into(),
                version: "2".into(),
                path: "produced".into(),
            },
        ];
        let error = validate_effective_application_identities(&applications).unwrap_err();
        assert!(error.to_string().contains("supplied more than once"));
    }

    #[test]
    fn manifest_preserves_application_order_and_rejects_duplicate_names() {
        let manifest = BuildManifest::parse(
            "[runtime]\nprofile = \"otp\"\n[[applications]]\nname = \"app_a\"\nversion = \"1\"\npath = \"a\"\n[[applications]]\nname = \"app_b\"\nversion = \"2\"\npath = \"b\"\n",
        )
        .unwrap();
        assert_eq!(manifest.applications[0].name, "app_a");
        assert_eq!(manifest.applications[1].name, "app_b");

        let duplicate = BuildManifest::parse(
            "[runtime]\nprofile = \"otp\"\n[[applications]]\nname = \"app_a\"\nversion = \"1\"\npath = \"a\"\n[[applications]]\nname = \"app_a\"\nversion = \"2\"\npath = \"b\"\n",
        )
        .unwrap_err();
        assert!(duplicate.to_string().contains("declared more than once"));
    }

    #[test]
    fn application_bundle_aggregate_limits_fail_loudly() {
        assert!(
            enforce_application_bundle_limits(MAX_BUNDLED_APPLICATIONS + 1, 0, 0, 0)
                .unwrap_err()
                .to_string()
                .contains("applications; limit")
        );
        assert!(
            enforce_application_bundle_limits(1, MAX_APPLICATION_BUNDLE_ARCHIVE_BYTES + 1, 0, 1,)
                .unwrap_err()
                .to_string()
                .contains("bytes; limit")
        );
        assert!(
            enforce_application_bundle_limits(
                1,
                1,
                MAX_APPLICATION_BUNDLE_UNCOMPRESSED_BYTES + 1,
                1,
            )
            .unwrap_err()
            .to_string()
            .contains("uncompressed bytes; limit")
        );
        assert!(
            enforce_application_bundle_limits(1, 1, 1, MAX_APPLICATION_BUNDLE_FILES + 1)
                .unwrap_err()
                .to_string()
                .contains("files; limit")
        );

        let mut manifest = String::from("[runtime]\nprofile = \"minimal\"\n");
        for index in 0..=MAX_BUNDLED_APPLICATIONS {
            manifest.push_str(&format!(
                "[[applications]]\nname = \"app_{index}\"\nversion = \"1\"\npath = \"app_{index}\"\n"
            ));
        }
        assert!(
            BuildManifest::parse(&manifest)
                .unwrap_err()
                .to_string()
                .contains("applications; limit")
        );
    }

    #[test]
    fn manifest_entry_needs_exactly_one_source() {
        let none = BuildManifest::parse(
            "[runtime]\nprofile = \"minimal\"\n[native]\ncrates = [{ name = \"x\" }]\n",
        )
        .unwrap_err();
        assert!(matches!(none, BuildError::BadEntry(_)));

        let both = BuildManifest::parse(
            "[runtime]\nprofile = \"minimal\"\n[native]\ncrates = [{ name = \"x\", version = \"1.0\", git = \"g\" }]\n",
        )
        .unwrap_err();
        assert!(matches!(both, BuildError::BadEntry(_)));

        let stray_rev = BuildManifest::parse(
            "[runtime]\nprofile = \"minimal\"\n[native]\ncrates = [{ name = \"x\", version = \"1.0\", rev = \"abc\" }]\n",
        )
        .unwrap_err();
        assert!(matches!(stray_rev, BuildError::BadEntry(_)));

        let empty_path =
            BuildManifest::parse("[runtime]\nprofile = \"minimal\"\n[native]\ncrates = [{ name = \"x\", path = \"\" }]\n")
                .unwrap_err();
        assert!(matches!(empty_path, BuildError::BadEntry(_)));

        let empty_feature = BuildManifest::parse(
            "[runtime]\nprofile = \"minimal\"\n[native]\ncrates = [{ name = \"x\", version = \"1\", features = [\"\"] }]\n",
        )
        .unwrap_err();
        assert!(matches!(empty_feature, BuildError::BadEntry(_)));

        let repeated_feature = BuildManifest::parse(
            "[runtime]\nprofile = \"minimal\"\n[native]\ncrates = [{ name = \"x\", version = \"1\", features = [\"a\", \"a\"] }]\n",
        )
        .unwrap_err();
        assert!(matches!(repeated_feature, BuildError::BadEntry(_)));
    }

    #[test]
    fn local_path_sources_are_resolved_from_the_build_manifest() {
        let manifest = BuildManifest::parse(
            "[runtime]\nprofile = \"minimal\"\n[native]\ncrates = [{ name = \"local-worker\", path = \"native/worker\" }]\n",
        )
        .expect("local path manifest");

        let toml = generate_cargo_toml(
            &manifest,
            Path::new("/srv/my_app"),
            Path::new("/srv/my_app/build/dreamvm"),
        );
        assert!(toml.contains("local-worker = { path = \"../../native/worker\" }"));
        assert_eq!(
            manifest.native.crates[0].source_label(),
            "path:native/worker"
        );

        let main = generate_main_rs(
            &manifest,
            "x86_64-unknown-linux-gnu",
            "aa",
            "bb",
            &MaterializedRuntimeArchives::default(),
            &[],
            None,
        );
        assert!(main.contains("use local_worker as _;"));
    }

    #[test]
    fn external_path_liveview_consumer_uses_the_bundled_public_companion() {
        let app = cargo_test_tempdir().expect("application directory");
        let native = app.path().join("native/counter");
        std::fs::create_dir_all(&native).expect("native crate directory");
        std::fs::write(
            native.join("Cargo.toml"),
            "[package]\nname = \"counter\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
             [dependencies]\nview = { package = \"dreamvm-liveview\", version = \"=0.8.0-dev\" }\n\
             dreamvm-native = \"=0.8.0-dev\"\n",
        )
        .expect("native manifest");
        let manifest = BuildManifest::parse(
            "[runtime]\nprofile = \"elixir\"\n[native]\ncrates = [{ name = \"counter\", path = \"native/counter\" }]\n",
        )
        .expect("build manifest");

        let toml = generate_cargo_toml(&manifest, app.path(), &app.path().join("build/assembled"));

        assert!(toml.contains(
            "dreamvm-native = { version = \"=0.8.0-dev\", path = \".dreamvm/source/dreamvm/crates/dreamvm-native\" }"
        ));
        assert!(toml.contains(
            "dreamvm-liveview = { version = \"=0.8.0-dev\", path = \".dreamvm/source/dreamvm/crates/dreamvm-liveview\" }"
        ));
    }

    #[test]
    fn unrelated_external_path_native_does_not_patch_liveview() {
        let app = cargo_test_tempdir().expect("application directory");
        let native = app.path().join("native/worker");
        std::fs::create_dir_all(&native).expect("native crate directory");
        std::fs::write(
            native.join("Cargo.toml"),
            "[package]\nname = \"worker\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
             [dependencies]\ndreamvm-native = \"=0.8.0-dev\"\n",
        )
        .expect("native manifest");
        let manifest = BuildManifest::parse(
            "[runtime]\nprofile = \"minimal\"\n[native]\ncrates = [{ name = \"worker\", path = \"native/worker\" }]\n",
        )
        .expect("build manifest");

        let toml = generate_cargo_toml(&manifest, app.path(), &app.path().join("build/assembled"));

        assert!(toml.contains("dreamvm-native = {"));
        assert!(!toml.contains("dreamvm-liveview = {"));
    }

    #[test]
    fn rustler_shim_crate_injects_the_shim_patch_and_not_the_facade() {
        let manifest = BuildManifest::parse(
            "[runtime]\nprofile = \"elixir\"\n[native]\ncrates = [{ name = \"ported-nif-rustler\", path = \"native/rustler\", rustler_shim = true }]\n",
        )
        .expect("rustler-shim manifest");
        assert!(manifest.native.crates[0].rustler_shim);

        let toml = generate_cargo_toml(
            &manifest,
            Path::new("/srv/app"),
            Path::new("/srv/app/build/dreamvm"),
        );
        assert!(toml.contains("[patch.crates-io]"));
        assert!(toml.contains(
            "rustler = { path = \".dreamvm/source/dreamvm/crates/dreamvm-rustler-shim\" }"
        ));
        // A rustler-shim crate resolves rustler through the shim, not the
        // dreamvm-native facade, so no facade patch is emitted for it alone.
        assert!(!toml.contains("dreamvm-native = {"));
        assert!(toml.contains("ported-nif-rustler = { path = \"../../native/rustler\" }"));

        let main = generate_main_rs(
            &manifest,
            "x86_64-unknown-linux-gnu",
            "manifest",
            "lock",
            &MaterializedRuntimeArchives::default(),
            &[],
            None,
        );
        assert!(main.contains(
            "dreamvm_cli::NativeCrate { name: \"ported-nif-rustler\".to_string(), source: \"path:native/rustler\".to_string(), rustler_shim: true }"
        ));
    }

    #[test]
    fn committed_lock_name_mirrors_the_manifest_stem() {
        assert_eq!(
            committed_lock_name(Path::new("examples/app/dream.build.toml")),
            "dream.build.lock"
        );
        assert_eq!(
            committed_lock_name(Path::new("examples/app/dream.build.rustler.toml")),
            "dream.build.rustler.lock"
        );
        assert_eq!(
            committed_lock_name(Path::new("weird-name")),
            "dream.build.lock"
        );
    }

    #[test]
    fn example_native_crates_use_the_external_facade_patch() {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .expect("workspace root");
        let manifest = BuildManifest::parse(
            "[runtime]\nprofile = \"elixir\"\n[native]\ncrates = [{ name = \"dreamvm-tokenboard\", path = \"../examples/tokenboard/native/services\" }]\n",
        )
        .expect("example native manifest");

        let toml = generate_cargo_toml(
            &manifest,
            &workspace.join("acceptance"),
            &workspace.join("target/assembled"),
        );

        assert!(
            toml.contains(
                "dreamvm-tokenboard = { path = \"../../examples/tokenboard/native/services\" }"
            ),
            "{toml}"
        );
        assert!(toml.contains("[patch.crates-io]"));
        assert!(toml.contains(
            "dreamvm-native = { version = \"=0.8.0-dev\", path = \".dreamvm/source/dreamvm/crates/dreamvm-native\" }"
        ));
    }

    #[test]
    fn example_liveview_native_adds_facade_and_liveview_patches() {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .expect("workspace root");
        let manifest = BuildManifest::parse(
            "[runtime]\nprofile = \"elixir\"\n[native]\ncrates = [{ name = \"dreamvm-tokenboard-liveview\", path = \"../examples/tokenboard/native/liveview\" }]\n",
        )
        .expect("example native manifest");

        let toml = generate_cargo_toml(
            &manifest,
            &workspace.join("acceptance"),
            &workspace.join("target/assembled"),
        );

        assert!(toml.contains(
            "dreamvm-tokenboard-liveview = { path = \"../../examples/tokenboard/native/liveview\" }"
        ), "{toml}");
        assert!(toml.contains("[patch.crates-io]"));
        assert!(toml.contains(
            "dreamvm-native = { version = \"=0.8.0-dev\", path = \".dreamvm/source/dreamvm/crates/dreamvm-native\" }"
        ));
        assert!(toml.contains(
            "dreamvm-liveview = { version = \"=0.8.0-dev\", path = \".dreamvm/source/dreamvm/crates/dreamvm-liveview\" }"
        ));
    }

    #[test]
    fn native_crate_features_are_written_to_the_generated_dependency() {
        let manifest = BuildManifest::parse(
            "[runtime]\nprofile = \"elixir\"\n[native]\ncrates = [{ name = \"dreamvm-tokenboard\", path = \"../examples/tokenboard/native/services\", features = [\"rule-v1-3\"] }]\n",
        )
        .expect("native feature manifest");
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .expect("workspace root");
        let toml = generate_cargo_toml(
            &manifest,
            &workspace.join("acceptance"),
            &workspace.join("target/assembled"),
        );

        assert!(toml.contains(
            "dreamvm-tokenboard = { path = \"../../examples/tokenboard/native/services\", features = [\"rule-v1-3\"] }"
        ));
    }

    #[test]
    fn native_crate_default_features_can_be_disabled() {
        let manifest = BuildManifest::parse(
            "[runtime]\nprofile = \"minimal\"\n[native]\ncrates = [{ name = \"lean_component\", version = \"1.0\", default_features = false, features = [\"runtime\"] }]\n",
        )
        .expect("native feature manifest");
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let toml = generate_cargo_toml(
            &manifest,
            &workspace.join("acceptance"),
            &workspace.join("target/assembled"),
        );

        assert!(toml.contains(
            "lean_component = { version = \"1.0\", default-features = false, features = [\"runtime\"] }"
        ));
    }

    #[test]
    fn panic_abort_is_refused_in_any_spelling() {
        assert!(refuse_panic_abort("-C panic=abort").is_err());
        assert!(refuse_panic_abort("-Cpanic=\"abort\"").is_err());
        assert!(refuse_panic_abort("--cfg foo -C panic=abort -C opt-level=3").is_err());
        // The healthy cases pass.
        assert!(refuse_panic_abort("").is_ok());
        assert!(refuse_panic_abort("-C panic=unwind").is_ok());
        assert!(refuse_panic_abort("-C target-cpu=native").is_ok());
    }

    #[test]
    fn sha256_matches_the_known_empty_vector() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn generated_cargo_toml_pins_cli_and_natives_and_unwind() {
        let m = BuildManifest::parse(SAMPLE).unwrap();
        let toml = generate_cargo_toml(
            &m,
            Path::new("/workspace"),
            Path::new("/workspace/build/dreamvm"),
        );
        // Exact `=` pin on the CLI: the generated bin must match the generator.
        // The CLI dep carries the exact version and the bundled relative path:
        // the workspace is publish=false, so a bare registry pin cannot resolve.
        assert!(toml.contains(&format!("version = \"={}\"", env!("CARGO_PKG_VERSION"))));
        assert!(
            toml.contains("dreamvm-cli = { version ="),
            "the CLI dep must be a path dep carrying its exact version"
        );
        assert!(
            toml.contains("path = \".dreamvm/source/"),
            "an unpublished CLI must resolve through the bundled source"
        );
        assert!(toml.contains("default-features = false"));
        assert!(
            !toml.contains("\"embedded-source\""),
            "assembled runtime binaries must not recursively carry assembly sources"
        );
        // Registry and git native entries verbatim.
        assert!(
            toml.contains("ex_tokenize_native = { version = \"1.3.0\", default-features = false, features = [\"unicode\"] }")
        );
        assert!(toml.contains(
            "acme_hsm = { git = \"https://example.com/acme_hsm.git\", rev = \"abc123\" }"
        ));
        // The panic contract is pinned to unwinding.
        assert!(toml.contains("panic = \"unwind\""));
        assert!(
            toml.contains(
                "[workspace]\nexclude = [\".dreamvm/source/dreamvm\", \".dreamvm/source/erly\"]"
            ),
            "an ejected crate must not be captured by an ancestor workspace"
        );
        assert!(toml.contains(&format!(
            "dreamvm-native = {{ version = \"={}\", path = \".dreamvm/source/dreamvm/crates/dreamvm-native\" }}",
            env!("CARGO_PKG_VERSION")
        )));
    }

    #[test]
    fn generated_cargo_toml_inherits_only_this_build_commands_observer() {
        let toml = generate_cargo_toml(
            &BuildManifest::parse("[runtime]\nprofile = \"minimal\"\n").unwrap(),
            Path::new("/workspace"),
            Path::new("/workspace/build/dreamvm"),
        );

        assert_eq!(
            toml.contains("\"test-observability\""),
            cfg!(feature = "test-observability"),
            "an assembled executable must inherit observation exactly when its generator has it"
        );
    }

    #[test]
    fn generated_cargo_toml_is_not_tied_to_the_generators_checkout() {
        let toml = generate_cargo_toml(
            &BuildManifest::parse("[runtime]\nprofile = \"minimal\"\n").unwrap(),
            Path::new("/elsewhere/app"),
            Path::new("/elsewhere/app/build/dreamvm"),
        );
        assert!(
            !toml.contains(env!("CARGO_MANIFEST_DIR")),
            "an ejected project must not retain the generator's source-checkout path"
        );
        assert!(
            toml.contains(".dreamvm/source/dreamvm/crates/dreamvm-cli"),
            "the CLI dependency must use the generated project's bundled source"
        );
    }

    #[test]
    fn missing_source_bundle_has_an_actionable_error() {
        let temp = cargo_test_tempdir().expect("tempdir");
        let error = materialize_runtime_source_from(temp.path(), &[]).unwrap_err();
        assert!(error.contains("without the `embedded-source` feature"));
        assert!(error.contains("install a distribution build"));
    }

    fn source_archive(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut archive = zip::ZipWriter::new(std::io::Cursor::new(&mut bytes));
            let options = zip::write::FileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (path, contents) in files {
                archive.start_file(*path, options).unwrap();
                std::io::Write::write_all(&mut archive, contents).unwrap();
            }
            archive.finish().unwrap();
        }
        bytes
    }

    #[test]
    fn changed_source_bundle_updates_only_changed_files_and_prunes_stale_files() {
        let temp = cargo_test_tempdir().expect("tempdir");
        let first = source_archive(&[
            ("dreamvm/Cargo.toml", b"unchanged"),
            ("dreamvm/crates/example/src/lib.rs", b"old"),
            ("erly/stale.rs", b"remove me"),
        ]);
        materialize_runtime_source_from(temp.path(), &first).unwrap();

        let unchanged = temp.path().join(".dreamvm/source/dreamvm/Cargo.toml");
        let changed = temp
            .path()
            .join(".dreamvm/source/dreamvm/crates/example/src/lib.rs");
        let stale = temp.path().join(".dreamvm/source/erly/stale.rs");
        for path in [&unchanged, &changed, &stale] {
            let mut permissions = std::fs::metadata(path).unwrap().permissions();
            permissions.set_readonly(true);
            std::fs::set_permissions(path, permissions).unwrap();
        }
        #[cfg(unix)]
        let unchanged_inode = {
            use std::os::unix::fs::MetadataExt as _;
            std::fs::metadata(&unchanged).unwrap().ino()
        };

        let second = source_archive(&[
            ("dreamvm/Cargo.toml", b"unchanged"),
            ("dreamvm/crates/example/src/lib.rs", b"new"),
            ("erly/added.rs", b"add me"),
        ]);
        materialize_runtime_source_from(temp.path(), &second).unwrap();

        let metadata = std::fs::metadata(&unchanged).unwrap();
        assert!(
            metadata.permissions().readonly(),
            "byte-identical source files must retain their metadata"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            assert_eq!(metadata.ino(), unchanged_inode);
        }
        assert_eq!(std::fs::read(&changed).unwrap(), b"new");
        assert_eq!(
            std::fs::read(temp.path().join(".dreamvm/source/erly/added.rs")).unwrap(),
            b"add me"
        );
        assert!(!temp.path().join(".dreamvm/source/erly/stale.rs").exists());
        assert_eq!(
            std::fs::read_to_string(temp.path().join(".dreamvm/source/.bundle-sha256"))
                .unwrap()
                .trim(),
            sha256_hex(&second)
        );
    }

    #[test]
    fn matching_source_marker_still_repairs_modified_missing_and_stale_files() {
        let temp = cargo_test_tempdir().expect("tempdir");
        let archive = source_archive(&[
            ("dreamvm/Cargo.toml", b"expected manifest"),
            ("dreamvm/README.md", b"unchanged"),
            ("erly/src/lib.rs", b"expected source"),
        ]);
        materialize_runtime_source_from(temp.path(), &archive).unwrap();

        let root = temp.path().join(".dreamvm/source");
        let manifest = root.join("dreamvm/Cargo.toml");
        let unchanged = root.join("dreamvm/README.md");
        let missing = root.join("erly/src/lib.rs");
        let stale = root.join("forgotten.tmp");
        std::fs::write(&manifest, b"locally modified").unwrap();
        std::fs::remove_file(&missing).unwrap();
        std::fs::write(&stale, b"stale").unwrap();
        #[cfg(unix)]
        let unchanged_identity = {
            use std::os::unix::fs::MetadataExt as _;
            let metadata = std::fs::metadata(&unchanged).unwrap();
            (metadata.dev(), metadata.ino())
        };

        // Leave the marker untouched. It records archive provenance, not proof
        // that every extracted file is still present and correct.
        materialize_runtime_source_from(temp.path(), &archive).unwrap();

        assert_eq!(std::fs::read(&manifest).unwrap(), b"expected manifest");
        assert_eq!(std::fs::read(&missing).unwrap(), b"expected source");
        assert!(!stale.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            let metadata = std::fs::metadata(&unchanged).unwrap();
            assert_eq!((metadata.dev(), metadata.ino()), unchanged_identity);
        }
        assert_eq!(
            std::fs::read_to_string(root.join(".bundle-sha256"))
                .unwrap()
                .trim(),
            sha256_hex(&archive)
        );
    }

    #[cfg(unix)]
    #[test]
    fn generated_directory_components_replace_symlinks_without_touching_targets() {
        use std::os::unix::fs::symlink;

        for components in [
            &[".dreamvm"][..],
            &[".dreamvm", "source"][..],
            &[".dreamvm", "runtime"][..],
            &[".dreamvm", "applications"][..],
            &[".cargo"][..],
            &["src"][..],
        ] {
            let temp = cargo_test_tempdir().unwrap();
            let generated = temp.path().join("generated");
            let outside = temp.path().join("outside");
            std::fs::create_dir_all(&generated).unwrap();
            std::fs::create_dir_all(&outside).unwrap();
            let sentinel = outside.join("keep-me");
            std::fs::write(&sentinel, b"outside").unwrap();

            let link = components
                .iter()
                .fold(generated.clone(), |path, component| path.join(component));
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(&outside, &link).unwrap();

            let prepared = ensure_generated_subdirectory(&generated, components).unwrap();
            assert!(prepared.is_dir());
            assert!(
                !std::fs::symlink_metadata(&prepared)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(std::fs::read(&sentinel).unwrap(), b"outside");
        }
    }

    #[test]
    fn selected_runtime_archives_are_carried_byte_for_byte() {
        let temp = cargo_test_tempdir().expect("tempdir");
        let provenance = materialize_runtime_archives_from(
            temp.path(),
            ManifestRuntimeProfile::Elixir,
            Some(b"exact-otp-archive"),
            Some(b"exact-otp-boot-image"),
            Some(b"exact-elixir-archive"),
        )
        .unwrap();

        assert_eq!(
            std::fs::read(temp.path().join(".dreamvm/runtime/otp.zip")).unwrap(),
            b"exact-otp-archive"
        );
        assert_eq!(
            std::fs::read(temp.path().join(".dreamvm/runtime/otp.boot-image")).unwrap(),
            b"exact-otp-boot-image"
        );
        assert_eq!(
            std::fs::read(temp.path().join(".dreamvm/runtime/elixir.zip")).unwrap(),
            b"exact-elixir-archive"
        );
        let config = std::fs::read_to_string(temp.path().join(".cargo/config.toml")).unwrap();
        assert!(config.contains("DREAM_EMBED_OTP_ARCHIVE"));
        assert!(config.contains("DREAM_EMBED_OTP_BOOT_IMAGE"));
        assert!(config.contains("DREAM_EMBED_ELIXIR_ARCHIVE"));
        assert_eq!(config.matches("relative = true").count(), 3);
        assert_eq!(config.matches("force = true").count(), 3);
        assert_eq!(
            provenance.otp_sha256.as_deref(),
            Some(sha256_hex(b"exact-otp-archive").as_str())
        );
        assert_eq!(
            provenance.elixir_sha256.as_deref(),
            Some(sha256_hex(b"exact-elixir-archive").as_str())
        );

        let minimal = materialize_runtime_archives_from(
            temp.path(),
            ManifestRuntimeProfile::Minimal,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(minimal, MaterializedRuntimeArchives::default());
        assert!(!temp.path().join(".dreamvm/runtime/otp.zip").exists());
        assert!(!temp.path().join(".dreamvm/runtime/otp.boot-image").exists());
        assert!(!temp.path().join(".dreamvm/runtime/elixir.zip").exists());
        let config = std::fs::read_to_string(temp.path().join(".cargo/config.toml")).unwrap();
        assert!(!config.contains("DREAM_EMBED_OTP_ARCHIVE"));
        assert!(!config.contains("DREAM_EMBED_OTP_BOOT_IMAGE"));
        assert!(!config.contains("DREAM_EMBED_ELIXIR_ARCHIVE"));
    }

    #[test]
    fn selected_runtime_requires_a_distribution_that_carries_it() {
        let temp = cargo_test_tempdir().expect("tempdir");
        let error = materialize_runtime_archives_from(
            temp.path(),
            ManifestRuntimeProfile::Otp,
            None,
            None,
            None,
        )
        .unwrap_err();

        assert!(error.contains("selected runtime needs OTP"));
        assert!(error.contains("built without `embedded-otp`"));

        let error = materialize_runtime_archives_from(
            temp.path(),
            ManifestRuntimeProfile::Otp,
            Some(b"exact-otp-archive"),
            None,
            None,
        )
        .unwrap_err();
        assert!(error.contains("selected runtime needs OTP boot image"));
    }

    /// Exercise the ejected project as an external Cargo consumer. The source
    /// directory that generated it is removed before Cargo runs, so every path
    /// needed by `cargo check` must travel inside the copied project.
    #[test]
    fn copied_away_generated_project_checks_with_bundled_sources() {
        let temp = cargo_test_tempdir().expect("tempdir");
        let original_app = temp.path().join("original-app");
        let generated = original_app.join("build/dreamvm");
        let native = original_app.join("native/local-native");
        let copied_app = temp.path().join("copied-app");
        let copied = copied_app.join("build/dreamvm");
        std::fs::create_dir_all(generated.join("src")).expect("generated src");
        std::fs::create_dir_all(native.join("src")).expect("native src");
        std::fs::write(
            native.join("Cargo.toml"),
            "[package]\nname = \"local-native\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .expect("native Cargo.toml");
        std::fs::write(native.join("src/lib.rs"), "pub fn linked() {}\n").expect("native lib.rs");
        materialize_runtime_source(&generated).expect("extract runtime source bundle");
        let runtime_archives =
            materialize_runtime_archives(&generated, ManifestRuntimeProfile::Otp)
                .expect("carry the distribution OTP archive");
        materialize_static_application_artifacts(
            &generated,
            &[],
            ManifestRuntimeProfile::Otp,
            &runtime_archives,
            STATIC_ARTIFACT_TARGET,
        )
        .expect("generate an empty static link plan");
        std::fs::write(generated.join("build.rs"), generate_static_build_rs())
            .expect("generated build script");
        let bundled_dream = generated.join(".dreamvm/source/dreamvm");
        assert!(bundled_dream.join("LICENSE").is_file());
        assert!(bundled_dream.join("NOTICE").is_file());
        assert!(bundled_dream.join("Cargo.lock").is_file());
        assert!(bundled_dream.join("rust-toolchain.toml").is_file());
        assert!(bundled_dream.join("crates/dreamvm-cli/build.rs").is_file());
        assert!(
            !bundled_dream.join("crates/dreamvm-cli/tests").exists(),
            "developer-only test trees must not inflate the compilation bundle"
        );

        let manifest = BuildManifest::parse(
            "[runtime]\nprofile = \"otp\"\n[native]\ncrates = [{ name = \"local-native\", path = \"native/local-native\" }]\n",
        )
        .expect("local native manifest");
        std::fs::write(
            generated.join("Cargo.toml"),
            generate_cargo_toml(&manifest, &original_app, &generated),
        )
        .expect("generated Cargo.toml");
        std::fs::write(
            generated.join("src/main.rs"),
            generate_main_rs(
                &manifest,
                "x86_64-unknown-linux-gnu",
                "",
                "",
                &runtime_archives,
                &[],
                None,
            ),
        )
        .expect("generated main.rs");
        std::fs::copy(
            bundled_dream.join("Cargo.lock"),
            generated.join("Cargo.lock"),
        )
        .expect("seed generated project lockfile");

        copy_dir(&original_app, &copied_app);
        std::fs::remove_dir_all(&original_app).expect("remove generator-side application");
        let copied_otp = std::fs::read(copied.join(".dreamvm/runtime/otp.zip")).unwrap();
        let copied_image = std::fs::read(copied.join(".dreamvm/runtime/otp.boot-image")).unwrap();
        assert_eq!(
            copied_image,
            crate::embedded_otp::embedded_otp_boot_image()
                .expect("distribution carries its paired OTP boot image")
        );
        assert_eq!(
            runtime_archives.otp_sha256.as_deref(),
            Some(sha256_hex(&copied_otp).as_str()),
            "copied archive bytes must retain the stamped digest"
        );
        assert!(
            std::fs::read_to_string(copied.join("src/main.rs"))
                .unwrap()
                .contains(runtime_archives.otp_sha256.as_deref().unwrap()),
            "copied generated source must retain the archive digest stamp"
        );

        let target = std::env::current_exe()
            .expect("test executable")
            .ancestors()
            .nth(3)
            .expect("Cargo target root")
            .to_path_buf();
        let output = std::process::Command::new("cargo")
            .args(["check", "--offline"])
            .current_dir(&copied)
            .env("CARGO_TARGET_DIR", target)
            .env("DREAM_OTP_ROOT", copied.join("missing-otp-root"))
            .env(
                "DREAM_EMBED_OTP_ROOT",
                copied.join("missing-embed-otp-root"),
            )
            .env(
                "DREAM_EMBED_OTP_ARCHIVE",
                copied.join("wrong-ambient-otp.zip"),
            )
            .env(
                "DREAM_EMBED_OTP_BOOT_IMAGE",
                copied.join("wrong-ambient-otp.boot-image"),
            )
            .output()
            .expect("run cargo check on copied project");
        assert!(
            output.status.success(),
            "copied generated project must check without the original checkout:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn copy_dir(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).expect("copy destination");
        for entry in std::fs::read_dir(from).expect("read copy source") {
            let entry = entry.expect("copy source entry");
            let destination = to.join(entry.file_name());
            if entry.path().is_dir() {
                copy_dir(&entry.path(), &destination);
            } else {
                std::fs::copy(entry.path(), destination).expect("copy source file");
            }
        }
    }

    #[test]
    fn generated_main_links_natives_and_stamps_build_info() {
        let m = BuildManifest::parse(SAMPLE).unwrap();
        let runtime_archives = MaterializedRuntimeArchives {
            otp_sha256: Some("otp-sha".into()),
            elixir_sha256: Some("elixir-sha".into()),
        };
        let main = generate_main_rs(
            &m,
            "x86_64-unknown-linux-gnu",
            "aa11",
            "bb22",
            &runtime_archives,
            &[],
            None,
        );
        // One link line per native crate, purely for its inventory registration.
        assert!(main.contains("use ex_tokenize_native as _;"));
        assert!(main.contains("use acme_hsm as _;"));
        // The provenance stamp carries the hashes and the source labels.
        assert!(main.contains("manifest_sha256: \"aa11\".to_string()"));
        assert!(main.contains("lockfile_sha256: \"bb22\".to_string()"));
        assert!(main.contains("rust_target: \"x86_64-unknown-linux-gnu\".to_string()"));
        assert!(main.contains("otp_archive_sha256: Some(\"otp-sha\".to_string())"));
        assert!(main.contains("elixir_archive_sha256: Some(\"elixir-sha\".to_string())"));
        assert!(main.contains("applications: vec!["));
        assert!(main.contains("application_bundle_sha256: None"));
        assert!(main.contains(
            "dreamvm_cli::NativeCrate { name: \"ex_tokenize_native\".to_string(), source: \"1.3.0\".to_string(), rustler_shim: false }"
        ));
        // Delegation to the shared entry point closes the generated main.
        assert!(main.contains("RuntimeProfile::Elixir"));
        assert!(main.contains(
            "dreamvm_cli::run_with_bundle_and_runtime_identity(bundle, runtime_identity)"
        ));
        assert!(main.contains("runtime_profile: \"elixir\".to_string()"));
    }

    #[test]
    fn application_archive_is_deterministic_and_runtime_validated() {
        let dir = cargo_test_tempdir().unwrap();
        let root = dir.path().join("probe-1.0.0");
        std::fs::create_dir_all(root.join("ebin")).unwrap();
        std::fs::create_dir_all(root.join("priv/nested")).unwrap();
        std::fs::write(
            root.join("ebin/probe.app"),
            b"{application, probe, [{vsn, \"1.0.0\"}, {modules, [probe]}]}.",
        )
        .unwrap();
        std::fs::write(root.join("ebin/probe.beam"), b"FOR1fake").unwrap();
        std::fs::write(root.join("priv/nested/message.txt"), b"hello").unwrap();
        let application = ApplicationSection {
            name: "probe".to_string(),
            version: "1.0.0".to_string(),
            path: root.clone(),
        };

        let first = pack_application(&application.name, &application.version, &root).unwrap();
        let second = pack_application(&application.name, &application.version, &root).unwrap();
        assert_eq!(first, second, "host timestamps must not affect the archive");
        let first_sha = sha256_hex(&first);
        let payload =
            dreamvm_code_server::EmbeddedApplication::from_zip_bytes("probe", "1.0.0", first)
                .unwrap();
        assert_eq!(payload.name(), "probe");
        assert_eq!(payload.version(), "1.0.0");

        std::fs::write(root.join("priv/nested/message.txt"), b"changed").unwrap();
        let changed_sha =
            sha256_hex(&pack_application(&application.name, &application.version, &root).unwrap());
        assert_ne!(
            first_sha, changed_sha,
            "payload changes must alter reported build provenance"
        );

        let manifest = BuildManifest {
            runtime: RuntimeSection {
                profile: ManifestRuntimeProfile::Minimal,
            },
            applications: vec![application],
            beam_projects: Vec::new(),
            native: NativeSection::default(),
        };
        let provenance = [dreamvm_resources::ApplicationBuildInfo {
            name: "probe".into(),
            version: "1.0.0".into(),
            sha256: changed_sha.clone(),
        }];
        let main = generate_main_rs(
            &manifest,
            "x86_64-unknown-linux-gnu",
            "manifest",
            "lock",
            &MaterializedRuntimeArchives::default(),
            &provenance,
            Some("bundle-sha"),
        );
        assert!(main.contains(&format!("sha256: {changed_sha:?}.to_string()")));
        assert!(main.contains("application_bundle_sha256: Some(\"bundle-sha\".to_string())"));
    }

    fn static_artifact_test_application(
        name: &str,
        root: &Path,
        beam: &[u8],
    ) -> ApplicationSection {
        let module = dreamvm_loader::parse_beam(beam)
            .expect("static artifact fixture parses")
            .name
            .as_str()
            .to_owned();
        std::fs::create_dir_all(root.join("ebin")).unwrap();
        std::fs::write(
            root.join("ebin").join(format!("{name}.app")),
            format!("{{application, {name}, [{{vsn, \"1.0.0\"}}, {{modules, [{module}]}}]}}."),
        )
        .unwrap();
        std::fs::write(root.join("ebin").join(format!("{module}.beam")), beam).unwrap();
        ApplicationSection {
            name: name.to_owned(),
            version: "1.0.0".to_owned(),
            path: root.to_path_buf(),
        }
    }

    fn static_artifact_test_manifest(root: &Path, beam: &[u8]) -> BuildManifest {
        BuildManifest {
            runtime: RuntimeSection {
                profile: ManifestRuntimeProfile::Minimal,
            },
            applications: vec![static_artifact_test_application("probe", root, beam)],
            beam_projects: Vec::new(),
            native: NativeSection::default(),
        }
    }

    fn with_ignored_beam_chunk(source: &[u8], id: [u8; 4], payload: &[u8]) -> Vec<u8> {
        assert_eq!(&source[..4], b"FOR1");
        let mut out = source.to_vec();
        out.extend_from_slice(&id);
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(payload);
        out.extend(std::iter::repeat_n(0, (4 - payload.len() % 4) % 4));
        let form_size = u32::try_from(out.len() - 8).expect("test BEAM fits IFF length");
        out[4..8].copy_from_slice(&form_size.to_be_bytes());
        out
    }

    fn static_artifact_files(root: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
        fn collect(
            root: &Path,
            directory: &Path,
            files: &mut std::collections::BTreeMap<String, Vec<u8>>,
        ) {
            for entry in std::fs::read_dir(directory).unwrap() {
                let entry = entry.unwrap();
                if entry.path().is_dir() {
                    collect(root, &entry.path(), files);
                } else {
                    let relative = entry
                        .path()
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    files.insert(relative, std::fs::read(entry.path()).unwrap());
                }
            }
        }

        let mut files = std::collections::BTreeMap::new();
        collect(root, root, &mut files);
        files
    }

    fn archive_static_artifact_with_gc_probe(artifact_root: &Path) -> (&'static str, &'static str) {
        const RETAINED: &str = "dream_aot_archive_retained_probe";
        const STRIPPED: &str = "dream_aot_archive_stripped_probe";

        let object_path = std::fs::read_dir(artifact_root.join("objects"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.extension().is_some_and(|extension| extension == "o"))
            .expect("one generated static object");
        let member_path = artifact_root.join("aot-object-member.o");
        std::fs::rename(&object_path, &member_path).unwrap();

        let probe_source = artifact_root.join("archive-probe.c");
        let probe_object = artifact_root.join("archive-probe.o");
        std::fs::write(
            &probe_source,
            format!(
                "__attribute__((used, noinline)) void {RETAINED}(void) {{}}\n\
                 __attribute__((used, noinline)) void {STRIPPED}(void) {{}}\n"
            ),
        )
        .unwrap();
        let compile = std::process::Command::new("cc")
            .args([
                "-c",
                "-fPIC",
                "-ffunction-sections",
                "-fdata-sections",
                "-o",
            ])
            .arg(&probe_object)
            .arg(&probe_source)
            .output()
            .expect("archive probe compiler starts");
        assert!(
            compile.status.success(),
            "archive probe compilation failed:\n{}",
            String::from_utf8_lossy(&compile.stderr)
        );
        let archive = std::process::Command::new("ar")
            .arg("crs")
            .arg(&object_path)
            .arg(&member_path)
            .arg(&probe_object)
            .output()
            .expect("static archiver starts");
        assert!(
            archive.status.success(),
            "static archive creation failed:\n{}",
            String::from_utf8_lossy(&archive.stderr)
        );
        assert!(
            std::fs::read(&object_path)
                .unwrap()
                .starts_with(b"!<arch>\n"),
            "{} must be a static archive",
            object_path.display()
        );

        let link_plan_path = artifact_root.join("link-plan.txt");
        let mut link_plan = std::fs::read_to_string(&link_plan_path).unwrap();
        link_plan.push_str(&format!("retain\t{RETAINED}\n"));
        std::fs::write(link_plan_path, link_plan).unwrap();
        (RETAINED, STRIPPED)
    }

    #[test]
    fn generated_project_materializes_exact_static_artifacts_fail_closed() {
        let dir = cargo_test_tempdir().unwrap();
        let application_root = dir.path().join("probe");
        let generated = dir.path().join("generated");
        let manifest = static_artifact_test_manifest(
            &application_root,
            dreamvm_test_fixtures::fixture_bytes("bignum_literal"),
        );
        let bundle = materialize_application_bundle(&manifest, dir.path(), &generated).unwrap();

        materialize_static_application_artifacts(
            &generated,
            &bundle.applications,
            ManifestRuntimeProfile::Minimal,
            &MaterializedRuntimeArchives::default(),
            STATIC_ARTIFACT_TARGET,
        )
        .unwrap();
        let artifact_root = generated.join(".dreamvm/aot");
        let first = static_artifact_files(&artifact_root);
        assert_eq!(
            first
                .keys()
                .filter(|path| path.starts_with("objects/"))
                .count(),
            1
        );
        assert_eq!(
            first
                .keys()
                .filter(|path| path.starts_with("manifests/"))
                .count(),
            1
        );
        let manifest_bytes = first
            .iter()
            .find_map(|(path, bytes)| path.starts_with("manifests/").then_some(bytes))
            .unwrap();
        let artifact_manifest = dreamvm_native_code::ArtifactManifest::decode(
            manifest_bytes,
            dreamvm_native_code::ArtifactManifestDecodeLimits::default(),
        )
        .unwrap();
        let object = first
            .get(&format!("objects/{}.o", artifact_manifest.artifact()))
            .unwrap();
        artifact_manifest.validate_object(object).unwrap();
        let registration =
            dreamvm_native_code::StaticArtifactRegistrationPlan::from_manifest(&artifact_manifest);
        let provenance = first.get("provenance.bin").unwrap();
        assert!(provenance.starts_with(STATIC_ARTIFACT_PROVENANCE_MAGIC));
        let link_plan = std::str::from_utf8(first.get("link-plan.txt").unwrap()).unwrap();
        assert!(link_plan.starts_with(STATIC_ARTIFACT_LINK_PLAN_MAGIC));
        assert!(link_plan.contains(&format!(
            "object\tobjects/{}.o",
            artifact_manifest.artifact()
        )));
        assert!(link_plan.contains(&format!("retain\t{}", registration.catalog_linker_name())));
        let catalog = std::str::from_utf8(first.get("catalog.rs").unwrap()).unwrap();
        assert!(catalog.contains(&registration.catalog_linker_name()));
        assert!(catalog.contains(&format!(
            "/.dreamvm/aot/manifests/{}.manifest",
            registration.artifact()
        )));
        for entry in registration.entries() {
            assert!(
                provenance
                    .windows(entry.symbol().linker_name().len())
                    .any(|window| window == entry.symbol().linker_name().as_bytes())
            );
            assert!(link_plan.contains(&format!("retain\t{}", entry.symbol().linker_name())));
            assert!(catalog.contains(&entry.symbol().linker_name()));
        }
        assert!(
            !registration.materials().is_empty(),
            "fixture must prove linked material generation"
        );
        for material in registration.materials() {
            let symbol = material.linker_name(registration.artifact());
            assert!(
                provenance
                    .windows(symbol.len())
                    .any(|window| window == symbol.as_bytes())
            );
            assert!(catalog.contains(&symbol));
            assert!(catalog.contains(&format!(
                "ArtifactMaterialOrdinal::new({})",
                material.ordinal().get()
            )));
        }

        let catalog_path = artifact_root.join("catalog.rs");
        let mut catalog_permissions = std::fs::metadata(&catalog_path).unwrap().permissions();
        catalog_permissions.set_readonly(true);
        std::fs::set_permissions(&catalog_path, catalog_permissions).unwrap();
        #[cfg(unix)]
        let original_identity = {
            use std::os::unix::fs::MetadataExt as _;
            (
                std::fs::metadata(&artifact_root).unwrap().ino(),
                std::fs::metadata(&catalog_path).unwrap().ino(),
            )
        };

        materialize_static_application_artifacts(
            &generated,
            &bundle.applications,
            ManifestRuntimeProfile::Minimal,
            &MaterializedRuntimeArchives::default(),
            STATIC_ARTIFACT_TARGET,
        )
        .unwrap();
        assert_eq!(first, static_artifact_files(&artifact_root));
        assert!(
            std::fs::metadata(&catalog_path)
                .unwrap()
                .permissions()
                .readonly(),
            "byte-identical static artifacts must retain their metadata"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            assert_eq!(
                original_identity,
                (
                    std::fs::metadata(&artifact_root).unwrap().ino(),
                    std::fs::metadata(&catalog_path).unwrap().ino(),
                )
            );
        }

        std::fs::write(
            application_root.join("ebin/bignum_literal.beam"),
            b"FOR1broken",
        )
        .unwrap();
        let broken_bundle =
            materialize_application_bundle(&manifest, dir.path(), &generated).unwrap();
        let error = materialize_static_application_artifacts(
            &generated,
            &broken_bundle.applications,
            ManifestRuntimeProfile::Minimal,
            &MaterializedRuntimeArchives::default(),
            STATIC_ARTIFACT_TARGET,
        )
        .unwrap_err();
        assert!(
            matches!(error, BuildError::AotArtifact(_)),
            "invalid BEAM must fail at the AOT boundary: {error}"
        );
        assert_eq!(
            first,
            static_artifact_files(&artifact_root),
            "a failed staging pass must preserve the last complete artifact set"
        );
    }

    #[derive(Clone, Copy)]
    enum StaticExecutionExpectation {
        Native,
        NativeGcRootCertified,
        NativeThreeModeCertified,
        NativeThreeModeReductionCertified,
        Deoptimized,
        DeoptimizedException,
        TypedFallback,
        TypedFallbackSaveCalls,
        TypedFallbackCallProfile,
        TypedFallbackLineDebugger,
    }

    #[derive(Clone, Copy)]
    enum StaticArtifactExpectation {
        RetainedEntry,
        RejectedEntry,
        NoArtifact,
    }

    #[derive(Clone, Copy)]
    enum StaticExecutionArgument {
        Integer(i64),
        Atom(&'static str),
        Binary(&'static [u8]),
        List(&'static [StaticExecutionArgument]),
        Map(&'static [(StaticExecutionArgument, StaticExecutionArgument)]),
        Tuple(&'static [StaticExecutionArgument]),
    }

    impl StaticExecutionArgument {
        fn otp_source(self) -> String {
            match self {
                Self::Integer(value) => value.to_string(),
                Self::Atom(name) => name.to_owned(),
                Self::Binary(bytes) => format!(
                    "<<{}>>",
                    bytes
                        .iter()
                        .map(u8::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                Self::List(elements) => format!(
                    "[{}]",
                    elements
                        .iter()
                        .copied()
                        .map(StaticExecutionArgument::otp_source)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                Self::Map(pairs) => format!(
                    "#{{{}}}",
                    pairs
                        .iter()
                        .copied()
                        .map(|(key, value)| format!(
                            "{} => {}",
                            key.otp_source(),
                            value.otp_source()
                        ))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                Self::Tuple(elements) => format!(
                    "{{{}}}",
                    elements
                        .iter()
                        .copied()
                        .map(StaticExecutionArgument::otp_source)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }
        }

        fn generated_source(self) -> String {
            match self {
                Self::Integer(value) => format!("dreamvm::Term::from({value}i64)"),
                Self::Atom(name) => {
                    format!("dreamvm::Term::atom({name:?}.parse().unwrap())")
                }
                Self::Binary(bytes) => {
                    format!("dreamvm::Term::binary({bytes:?}.to_vec())")
                }
                Self::List(elements) => format!(
                    "vec![{}].into_iter().rev().fold(\
                     dreamvm::Term::nil(), |tail, head| \
                     dreamvm::Term::cons(head, tail))",
                    elements
                        .iter()
                        .copied()
                        .map(StaticExecutionArgument::generated_source)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                Self::Map(pairs) => format!(
                    "dreamvm::Term::map_from_pairs(vec![{}])",
                    pairs
                        .iter()
                        .copied()
                        .map(|(key, value)| format!(
                            "({}, {})",
                            key.generated_source(),
                            value.generated_source()
                        ))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                Self::Tuple(elements) => format!(
                    "dreamvm::Term::tuple(vec![{}])",
                    elements
                        .iter()
                        .copied()
                        .map(StaticExecutionArgument::generated_source)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }
        }
    }

    #[derive(Clone, Copy)]
    struct StaticExecutionCase {
        fixture: &'static str,
        retained_function: &'static str,
        run_function: &'static str,
        args: &'static [StaticExecutionArgument],
        expected_result: &'static str,
        artifact: StaticArtifactExpectation,
        required_material_kind: Option<dreamvm_native_code::ArtifactMaterialKind>,
        entry_role: dreamvm_native_code::NativeFunctionRole,
        local_context_role: Option<dreamvm_native_code::NativeFunctionRole>,
        exact_source_fallback: bool,
        execution: StaticExecutionExpectation,
    }

    fn otp_static_fixture_output(fixture: &Path, case: StaticExecutionCase) -> Vec<u8> {
        let otp = dreamvm_test_toolchain::OtpInstallation::discover()
            .expect("discover the repository's pinned OTP installation");
        let erl = otp
            .executable("erl")
            .expect("the pinned OTP installation supplies erl");
        let args = case
            .args
            .iter()
            .copied()
            .map(StaticExecutionArgument::otp_source)
            .collect::<Vec<_>>()
            .join(", ");
        let call = format!(
            "{module}:{function}({args})",
            module = case.fixture,
            function = case.run_function,
        );
        let eval = match case.execution {
            StaticExecutionExpectation::TypedFallbackSaveCalls => format!(
                "{{ok, Bytes}} = file:read_file(os:getenv(\"DREAM_AOT_FIXTURE\")), \
                 {{module, {module}}} = code:load_binary({module}, \"fixture\", Bytes), \
                 process_flag(save_calls, 8), \
                 io:format(\"~w~n\", [{call}]), halt().",
                module = case.fixture,
            ),
            StaticExecutionExpectation::DeoptimizedException => format!(
                "{{ok, Bytes}} = file:read_file(os:getenv(\"DREAM_AOT_FIXTURE\")), \
                 {{module, {module}}} = code:load_binary({module}, \"fixture\", Bytes), \
                 try {call} of \
                     Value -> io:format(\"return|~p~n\", [Value]) \
                 catch \
                     Class:Reason -> io:format(\"~p|~p~n\", [Class, Reason]) \
                 end, halt().",
                module = case.fixture,
            ),
            _ => format!(
                "{{ok, Bytes}} = file:read_file(os:getenv(\"DREAM_AOT_FIXTURE\")), \
                 {{module, {module}}} = code:load_binary({module}, \"fixture\", Bytes), \
                 io:format(\"~w~n\", [{call}]), halt().",
                module = case.fixture,
            ),
        };
        let mut command = std::process::Command::new(erl);
        if matches!(
            case.execution,
            StaticExecutionExpectation::TypedFallbackLineDebugger
        ) {
            command.arg("+D");
        }
        let output = command
            .args(["-noshell", "-eval", &eval])
            .env("DREAM_AOT_FIXTURE", fixture)
            .output()
            .expect("run pinned C BEAM fixture oracle");
        assert!(
            output.status.success(),
            "C BEAM fixture oracle failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    fn otp_old_current_fixture_output(old: &Path, current: &Path) -> Vec<u8> {
        let otp = dreamvm_test_toolchain::OtpInstallation::discover()
            .expect("discover the repository's pinned OTP installation");
        let erl = otp
            .executable("erl")
            .expect("the pinned OTP installation supplies erl");
        let eval = "{ok, OldBytes} = file:read_file(os:getenv(\"DREAM_AOT_OLD\")), \
             {module, delete_reload_target} = \
                 code:load_binary(delete_reload_target, \"old\", OldBytes), \
             Old = delete_reload_target:version(), \
             {ok, CurrentBytes} = file:read_file(os:getenv(\"DREAM_AOT_CURRENT\")), \
             {module, delete_reload_target} = \
                 code:load_binary(delete_reload_target, \"current\", CurrentBytes), \
             Current = delete_reload_target:version(), \
             io:format(\"~p~n~p~n\", [Old, Current]), halt().";
        let output = std::process::Command::new(erl)
            .args(["-noshell", "-eval", eval])
            .env("DREAM_AOT_OLD", old)
            .env("DREAM_AOT_CURRENT", current)
            .output()
            .expect("run pinned C BEAM old-code oracle");
        assert!(
            output.status.success(),
            "C BEAM old-code oracle failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    fn generated_static_catalog_executes_case(case: StaticExecutionCase) {
        use object::{Object as _, ObjectSection as _, ObjectSymbol as _};

        let dir = cargo_test_tempdir().unwrap();
        let application_root = dir.path().join("probe");
        let generated = dir.path().join("generated");
        let manifest = static_artifact_test_manifest(
            &application_root,
            dreamvm_test_fixtures::fixture_bytes(case.fixture),
        );
        let bundle = materialize_application_bundle(&manifest, dir.path(), &generated).unwrap();
        materialize_static_application_artifacts(
            &generated,
            &bundle.applications,
            ManifestRuntimeProfile::Minimal,
            &MaterializedRuntimeArchives::default(),
            STATIC_ARTIFACT_TARGET,
        )
        .unwrap();

        std::fs::create_dir_all(generated.join("src")).unwrap();
        std::fs::write(generated.join("build.rs"), generate_static_build_rs()).unwrap();
        let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let dreamvm = workspace_root.join("crates/dreamvm");
        let cli = workspace_root.join("crates/dreamvm-cli");
        let interp = workspace_root.join("crates/dreamvm-interp");
        let jit = workspace_root.join("crates/dreamvm-jit-cranelift");
        let native_code = workspace_root.join("crates/dreamvm-native-code");
        let fixture_dir = generated.join(".dreamvm/aot-test");
        std::fs::create_dir_all(&fixture_dir).unwrap();
        let current_fixture = dreamvm_test_fixtures::fixture_path(case.fixture);
        std::fs::copy(&current_fixture, fixture_dir.join("current.beam")).unwrap();
        if case.exact_source_fallback {
            let variant_fixture = with_ignored_beam_chunk(
                dreamvm_test_fixtures::fixture_bytes(case.fixture),
                *b"DvID",
                b"generated-release-fallback",
            );
            let current_repr =
                dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(case.fixture))
                    .unwrap();
            let variant_repr = dreamvm_loader::parse_beam(&variant_fixture).unwrap();
            assert_eq!(current_repr.md5, variant_repr.md5);
            assert_ne!(
                current_repr.source_identity, variant_repr.source_identity,
                "ignored BEAM chunk must change exact raw source identity"
            );
            std::fs::write(fixture_dir.join("variant.beam"), variant_fixture).unwrap();
        }
        let repr =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(case.fixture)).unwrap();
        let atoms = dreamvm_atom_table::AtomTable::default();
        for atom in &repr.atoms {
            atoms.intern(atom.as_str()).unwrap();
        }
        let bif_table = crate::build_bif_table();
        let lowered = dreamvm_ir::lower(&repr, &crate::IrAtomLowerer(&atoms), &bif_table).unwrap();
        let invocation_arity =
            u32::try_from(case.args.len()).expect("static execution case arity fits u32");
        let retained_candidates = lowered
            .functions
            .iter()
            .filter(|function| function.name.atom().as_str() == case.retained_function)
            .collect::<Vec<_>>();
        let retained = retained_candidates
            .iter()
            .copied()
            .find(|function| function.arity == invocation_arity)
            .or(match retained_candidates.as_slice() {
                [only] => Some(*only),
                _ => None,
            })
            .unwrap_or_else(|| {
                panic!(
                    "{} must identify one retained {}; invoked arity={}, candidate arities={:?}",
                    case.fixture,
                    case.retained_function,
                    invocation_arity,
                    retained_candidates
                        .iter()
                        .map(|function| function.arity)
                        .collect::<Vec<_>>(),
                )
            });
        let arity = retained.arity;
        let artifact_root = generated.join(".dreamvm/aot");
        let manifest_directory = artifact_root.join("manifests");
        let manifest_paths = if manifest_directory.is_dir() {
            std::fs::read_dir(&manifest_directory)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let object_directory = artifact_root.join("objects");
        let object_count = if object_directory.is_dir() {
            std::fs::read_dir(&object_directory).unwrap().count()
        } else {
            0
        };
        let expected_artifact_count = usize::from(!matches!(
            case.artifact,
            StaticArtifactExpectation::NoArtifact
        ));
        assert_eq!(
            manifest_paths.len(),
            expected_artifact_count,
            "{} must produce the expected static manifest count",
            case.fixture,
        );
        assert_eq!(
            object_count, expected_artifact_count,
            "{} must produce the expected static object count",
            case.fixture,
        );
        let artifact_manifest = manifest_paths.first().map(|manifest_path| {
            dreamvm_native_code::ArtifactManifest::decode(
                &std::fs::read(manifest_path).unwrap(),
                dreamvm_native_code::ArtifactManifestDecodeLimits::default(),
            )
            .unwrap()
        });
        let catalog = std::fs::read_to_string(artifact_root.join("catalog.rs")).unwrap();
        assert_eq!(
            catalog.contains("use dreamvm_native_code::ArtifactMaterialOrdinal;"),
            artifact_manifest.as_ref().is_some_and(|manifest| {
                manifest
                    .definitions()
                    .iter()
                    .any(|definition| !definition.materials().is_empty())
            }),
            "catalog material-ordinal import must follow manifest material use"
        );
        if let Some(artifact_manifest) = &artifact_manifest {
            let bindable: Vec<_> = artifact_manifest
                .definitions()
                .iter()
                .filter(|definition| {
                    definition.identity().entry_label() == retained.entry.0
                        && definition.entry_ordinal().is_some()
                        && definition.identity().role() == case.entry_role
                        && match case.local_context_role {
                            None => definition.local_contexts().is_empty(),
                            Some(_) => !definition.local_contexts().is_empty(),
                        }
                })
                .collect();
            let matching_label: Vec<_> = artifact_manifest
                .definitions()
                .iter()
                .filter(|definition| definition.identity().entry_label() == retained.entry.0)
                .collect();
            match case.artifact {
                StaticArtifactExpectation::RetainedEntry => {
                    assert_eq!(
                        bindable.len(),
                        1,
                        "{}:{}/{} must have one bindable retained entry; label={}, matching={matching_label:?}, rejected={:?}",
                        case.fixture,
                        case.retained_function,
                        arity,
                        retained.entry.0,
                        artifact_manifest.rejected_entries(),
                    );
                    assert!(
                        !artifact_manifest
                            .rejected_entries()
                            .contains(&retained.entry.0),
                        "bindable entry was also recorded as rejected"
                    );
                    if let Some(local_context_role) = case.local_context_role {
                        assert_eq!(
                            bindable[0].local_contexts().len(),
                            1,
                            "the recursive wrapper must bind its shared body context"
                        );
                        let body_identity = bindable[0].local_contexts()[0];
                        assert_eq!(body_identity.role(), local_context_role);
                        assert!(
                            artifact_manifest
                                .definitions()
                                .iter()
                                .any(|definition| definition.identity() == body_identity),
                            "the recursive wrapper's local body must be retained"
                        );
                    }
                }
                StaticArtifactExpectation::RejectedEntry => {
                    assert!(
                        matching_label.is_empty(),
                        "{}:{}/{} must not retain a rejected static definition: {matching_label:?}",
                        case.fixture,
                        case.retained_function,
                        arity,
                    );
                    assert!(
                        artifact_manifest
                            .rejected_entries()
                            .contains(&retained.entry.0),
                        "{}:{}/{} must record its rejected entry label",
                        case.fixture,
                        case.retained_function,
                        arity,
                    );
                }
                StaticArtifactExpectation::NoArtifact => {
                    panic!("no-artifact case emitted a static manifest")
                }
            }
        } else {
            assert!(
                matches!(case.artifact, StaticArtifactExpectation::NoArtifact),
                "retained or rejected entries require an emitted static artifact"
            );
        }
        if let Some(required_material_kind) = case.required_material_kind {
            assert!(
                artifact_manifest.as_ref().is_some_and(|manifest| {
                    manifest
                        .definitions()
                        .iter()
                        .filter(|definition| {
                            definition.identity().entry_label() == retained.entry.0
                                && definition.identity().role() == case.entry_role
                        })
                        .flat_map(|definition| definition.materials())
                        .any(|material| material.kind() == required_material_kind)
                }),
                "{}:{}/{} must retain a {required_material_kind:?} material",
                case.fixture,
                case.retained_function,
                arity,
            );
        }
        std::fs::write(
            generated.join("Cargo.toml"),
            format!(
                "[workspace]\n\n\
                 [package]\n\
                 name = \"aot-link-probe\"\n\
                 version = \"0.0.0\"\n\
                 edition = \"2024\"\n\
                 build = \"build.rs\"\n\n\
                 [[bin]]\n\
                 name = \"dreamvm\"\n\
                 path = \"src/main.rs\"\n\n\
                 [dependencies]\n\
                 dreamvm = {{ path = {} }}\n\
                 dreamvm-cli = {{ path = {}, default-features = false, features = [\"unsafe-arena\", \"unsafe-jit\"] }}\n\
                 dreamvm-interp = {{ path = {}, features = [\"unsafe-jit\"] }}\n\
                 dreamvm-jit-cranelift = {{ path = {}, features = [\"unsafe-jit\", \"test-observability\"] }}\n\
                 dreamvm-native-code = {{ path = {} }}\n\
                 dreamvm-sched = {{ path = {}, features = [\"unsafe-jit\"] }}\n\n\
                 [profile.release]\n\
                 panic = \"unwind\"\n",
                toml_string(dreamvm.to_str().unwrap()),
                toml_string(cli.to_str().unwrap()),
                toml_string(interp.to_str().unwrap()),
                toml_string(jit.to_str().unwrap()),
                toml_string(native_code.to_str().unwrap()),
                toml_string(
                    workspace_root
                        .join("crates/dreamvm-sched")
                        .to_str()
                        .unwrap()
                ),
            ),
        )
        .unwrap();
        let generated_args = case
            .args
            .iter()
            .copied()
            .map(|argument| format!("\x20           {},\n", argument.generated_source()))
            .collect::<String>();
        let cold_generated_args = case
            .args
            .iter()
            .copied()
            .enumerate()
            .map(|(index, argument)| {
                let argument = if matches!(
                    case.execution,
                    StaticExecutionExpectation::NativeThreeModeReductionCertified
                ) && index == 0
                {
                    StaticExecutionArgument::Integer(0)
                } else {
                    argument
                };
                format!("\x20           {},\n", argument.generated_source())
            })
            .collect::<String>();
        let expected_result = format!("{:?}", case.expected_result);
        let exact_source_fallback_source = if case.exact_source_fallback {
            match case.execution {
                StaticExecutionExpectation::NativeThreeModeCertified => (
                    "\x20   vm.load_bytes(include_bytes!(concat!(\n\
                     \x20       env!(\"CARGO_MANIFEST_DIR\"),\n\
                     \x20       \"/.dreamvm/aot-test/variant.beam\",\n\
                     \x20   ))).unwrap();\n\
                     \x20   let fallback_attempts_before =\n\
                     \x20       dreamvm_jit_cranelift::static_entry_native_attempts();\n\
                     \x20   let fallback_completions_before =\n\
                     \x20       dreamvm_jit_cranelift::static_entry_native_completions();\n\
                     \x20   let dynamic_completions_before =\n\
                     \x20       dreamvm_jit_cranelift::dynamic_entry_native_completions();\n\
                     \x20   let insertions_before =\n\
                     \x20       dreamvm_jit_cranelift::jit_cache_insertions();\n\
                     \x20   let mut dynamic_scheduler = vm.build_persistent_scheduler();\n\
                     \x20   let dynamic_module_name = dynamic_scheduler\n\
                     \x20       .atom_table().intern(\"__MODULE__\").unwrap();\n\
                     \x20   let dynamic_function = dynamic_scheduler\n\
                     \x20       .atom_table().intern(\"__FUNCTION__\").unwrap();\n\
                     \x20   let dynamic_module = dynamic_scheduler.module_table()\n\
                     \x20       .get(&dynamic_module_name).unwrap().as_ref().clone();\n\
                     \x20   let mut run_variant = || {\n\
                     \x20       let pid = dynamic_scheduler.spawn(\n\
                     \x20           dynamic_module.clone(),\n\
                     \x20           dreamvm_sched::EntryPoint {\n\
                     \x20               function: dynamic_function.clone(),\n\
                     \x20               args: vec![\n\
                     __ARGS__\
                     \x20               ],\n\
                     \x20           },\n\
                     \x20           dreamvm_sched::SpawnOpts::default(),\n\
                     \x20       );\n\
                     \x20       dynamic_scheduler.run_entry(&pid).unwrap()\n\
                     \x20   };\n\
                     \x20   let mut interpreted = None;\n\
                     \x20   for _ in 0..3 {\n\
                     \x20       let value = run_variant();\n\
                     \x20       assert_eq!(value.to_string(), __EXPECTED_RESULT__);\n\
                     \x20       interpreted = Some(value);\n\
                     \x20   }\n\
                     \x20   assert_eq!(\n\
                     \x20       dreamvm_jit_cranelift::jit_cache_insertions(),\n\
                     \x20       insertions_before,\n\
                     \x20       \"cold interpreter calls compiled before the hotness threshold\",\n\
                     \x20   );\n\
                     \x20   assert_eq!(\n\
                     \x20       dreamvm_jit_cranelift::dynamic_entry_native_completions(),\n\
                     \x20       dynamic_completions_before,\n\
                     \x20       \"cold interpreter calls completed in dynamic native code\",\n\
                     \x20   );\n\
                     \x20   let dynamic = run_variant();\n\
                     \x20   assert_eq!(dynamic.to_string(), __EXPECTED_RESULT__);\n\
                     \x20   assert!(\n\
                     \x20       dreamvm_jit_cranelift::jit_cache_insertions() > insertions_before,\n\
                     \x20       \"hot exact-source variant did not compile dynamically\",\n\
                     \x20   );\n\
                     \x20   assert!(\n\
                     \x20       dreamvm_jit_cranelift::dynamic_entry_native_completions()\n\
                     \x20           > dynamic_completions_before,\n\
                     \x20       \"hot exact-source variant did not complete in dynamic native code\",\n\
                     \x20   );\n\
                     \x20   assert_eq!(dynamic, interpreted.unwrap());\n\
                     \x20   assert_eq!(\n\
                     \x20       dreamvm_jit_cranelift::static_entry_native_attempts(),\n\
                     \x20       fallback_attempts_before,\n\
                     \x20       \"different raw BEAM generation entered retained text\",\n\
                     \x20   );\n\
                     \x20   assert_eq!(\n\
                     \x20       dreamvm_jit_cranelift::static_entry_native_completions(),\n\
                     \x20       fallback_completions_before,\n\
                     \x20       \"different raw BEAM generation completed retained text\",\n\
                     \x20   );\n"
                )
                    .to_owned(),
                StaticExecutionExpectation::NativeThreeModeReductionCertified => (
                    "\x20   vm.load_bytes(include_bytes!(concat!(\n\
                     \x20       env!(\"CARGO_MANIFEST_DIR\"),\n\
                     \x20       \"/.dreamvm/aot-test/variant.beam\",\n\
                     \x20   ))).unwrap();\n\
                     \x20   let fallback_attempts_before =\n\
                     \x20       dreamvm_jit_cranelift::static_entry_native_attempts();\n\
                     \x20   let fallback_completions_before =\n\
                     \x20       dreamvm_jit_cranelift::static_entry_native_completions();\n\
                     \x20   let dynamic_completions_before =\n\
                     \x20       dreamvm_jit_cranelift::dynamic_entry_native_completions();\n\
                     \x20   let insertions_before =\n\
                     \x20       dreamvm_jit_cranelift::jit_cache_insertions();\n\
                     \x20   let mut dynamic_scheduler = vm.build_persistent_scheduler();\n\
                     \x20   let dynamic_module_name = dynamic_scheduler\n\
                     \x20       .atom_table().intern(\"__MODULE__\").unwrap();\n\
                     \x20   let dynamic_function = dynamic_scheduler\n\
                     \x20       .atom_table().intern(\"__FUNCTION__\").unwrap();\n\
                     \x20   let dynamic_module = dynamic_scheduler.module_table()\n\
                     \x20       .get(&dynamic_module_name).unwrap().as_ref().clone();\n\
                     \x20   let metrics = dynamic_scheduler\n\
                     \x20       .vm_registries().runtime_metrics.clone();\n\
                     \x20   let mut run_variant = |args| {\n\
                     \x20       let reductions_before = metrics.reductions_total();\n\
                     \x20       let pid = dynamic_scheduler.spawn(\n\
                     \x20           dynamic_module.clone(),\n\
                     \x20           dreamvm_sched::EntryPoint {\n\
                     \x20               function: dynamic_function.clone(),\n\
                     \x20               args,\n\
                     \x20           },\n\
                     \x20           dreamvm_sched::SpawnOpts::default(),\n\
                     \x20       );\n\
                     \x20       let result = dynamic_scheduler.run_entry(&pid).unwrap();\n\
                     \x20       let reductions_after = metrics.reductions_total();\n\
                     \x20       let reductions = reductions_after\n\
                     \x20           .checked_sub(reductions_before)\n\
                     \x20           .expect(\"runtime reduction metric must be monotonic\");\n\
                     \x20       (result, reductions)\n\
                     \x20   };\n\
                     \x20   for cold_call in 1..=7 {\n\
                     \x20       let (interpreted, interpreted_reductions) = run_variant(vec![\n\
                     __COLD_ARGS__\
                     \x20       ]);\n\
                     \x20       assert_eq!(\n\
                     \x20           interpreted,\n\
                     \x20           cold_aot_reference,\n\
                     \x20           \"cold N=0 interpreter result diverged from retained AOT\",\n\
                     \x20       );\n\
                     \x20       assert_eq!(\n\
                     \x20           interpreted_reductions,\n\
                     \x20           cold_aot_reference_reductions,\n\
                     \x20           \"cold N=0 interpreter reductions diverged from retained AOT\",\n\
                     \x20       );\n\
                     \x20       assert_eq!(\n\
                     \x20           dreamvm_jit_cranelift::jit_cache_insertions(),\n\
                     \x20           insertions_before,\n\
                     \x20           \"cold interpreter call {cold_call} compiled before the hotness threshold\",\n\
                     \x20       );\n\
                     \x20       assert_eq!(\n\
                     \x20           dreamvm_jit_cranelift::dynamic_entry_native_completions(),\n\
                     \x20           dynamic_completions_before,\n\
                     \x20           \"cold interpreter call {cold_call} completed in dynamic native code\",\n\
                     \x20       );\n\
                     \x20   }\n\
                     \x20   let (dynamic, dynamic_reductions) = run_variant(vec![\n\
                     __ARGS__\
                     \x20   ]);\n\
                     \x20   assert_eq!(\n\
                     \x20       dynamic,\n\
                     \x20       scheduler_scale_aot_reference,\n\
                     \x20       \"hot N=2000 JIT result diverged from retained AOT\",\n\
                     \x20   );\n\
                     \x20   assert_eq!(\n\
                     \x20       dynamic_reductions,\n\
                     \x20       scheduler_scale_aot_reductions,\n\
                     \x20       \"hot N=2000 JIT reductions diverged from retained AOT\",\n\
                     \x20   );\n\
                     \x20   assert!(\n\
                     \x20       dreamvm_jit_cranelift::jit_cache_insertions() > insertions_before,\n\
                     \x20       \"hot exact-source variant did not compile dynamically\",\n\
                     \x20   );\n\
                     \x20   assert!(\n\
                     \x20       dreamvm_jit_cranelift::dynamic_entry_native_completions()\n\
                     \x20           > dynamic_completions_before,\n\
                     \x20       \"hot exact-source variant did not complete in dynamic native code\",\n\
                     \x20   );\n\
                     \x20   assert_eq!(\n\
                     \x20       dreamvm_jit_cranelift::static_entry_native_attempts(),\n\
                     \x20       fallback_attempts_before,\n\
                     \x20       \"different raw BEAM generation entered retained text\",\n\
                     \x20   );\n\
                     \x20   assert_eq!(\n\
                     \x20       dreamvm_jit_cranelift::static_entry_native_completions(),\n\
                     \x20       fallback_completions_before,\n\
                     \x20       \"different raw BEAM generation completed retained text\",\n\
                     \x20   );\n"
                )
                    .to_owned(),
                _ => {
                    "\x20   vm.load_bytes(include_bytes!(concat!(\n\
                         \x20       env!(\"CARGO_MANIFEST_DIR\"),\n\
                         \x20       \"/.dreamvm/aot-test/variant.beam\",\n\
                         \x20   ))).unwrap();\n\
                         \x20   let fallback_attempts_before =\n\
                         \x20       dreamvm_jit_cranelift::static_entry_native_attempts();\n\
                         \x20   let fallback_completions_before =\n\
                         \x20       dreamvm_jit_cranelift::static_entry_native_completions();\n\
                         \x20   let fallback = vm.run_scheduled(\n\
                         \x20       \"__MODULE__\", \"__FUNCTION__\", &[\n\
                         __ARGS__\
                         \x20       ],\n\
                         \x20   ).unwrap();\n\
                         \x20   assert_eq!(fallback.to_string(), __EXPECTED_RESULT__);\n\
                         \x20   assert_eq!(\n\
                         \x20       dreamvm_jit_cranelift::static_entry_native_attempts(),\n\
                         \x20       fallback_attempts_before,\n\
                         \x20       \"different raw BEAM generation entered retained text\",\n\
                         \x20   );\n\
                         \x20   assert_eq!(\n\
                         \x20       dreamvm_jit_cranelift::static_entry_native_completions(),\n\
                         \x20       fallback_completions_before,\n\
                         \x20       \"different raw BEAM generation completed retained text\",\n\
                         \x20   );\n"
                        .to_owned()
                }
            }
        } else {
            String::new()
        };
        let execution_assertions = match case.execution {
            StaticExecutionExpectation::Native
            | StaticExecutionExpectation::NativeThreeModeCertified => {
                "\x20   assert!(attempts_after > attempts_before,\n\
                 \x20       \"retained entry was not invoked\");\n\
                 \x20   assert!(after > before,\n\
                 \x20       \"retained entry invoked but deoptimized\");\n"
            }
            StaticExecutionExpectation::NativeGcRootCertified => {
                "\x20   assert!(attempts_after > attempts_before,\n\
                 \x20       \"retained self-tail entry was not invoked\");\n\
                 \x20   assert!(after > before,\n\
                 \x20       \"retained self-tail entry did not complete natively\");\n\
                 \x20   assert!(\n\
                 \x20       gc_collections_after > gc_collections_before,\n\
                 \x20       \"allocation pressure did not complete a scheduler GC\",\n\
                 \x20   );\n"
            }
            StaticExecutionExpectation::NativeThreeModeReductionCertified => {
                "\x20   assert!(attempts_after > attempts_before,\n\
                 \x20       \"retained entry was not invoked\");\n\
                 \x20   assert!(after > before,\n\
                 \x20       \"retained entry invoked but deoptimized\");\n\
                 \x20   assert!(\n\
                 \x20       current_reductions > 4_000,\n\
                 \x20       \"retained execution must cross a scheduler slot\",\n\
                 \x20   );\n\
                 \x20   assert_eq!(\n\
                 \x20       dreamvm_jit_cranelift::jit_cache_insertions(),\n\
                 \x20       current_insertions_before,\n\
                 \x20       \"retained execution populated the dynamic JIT cache\",\n\
                 \x20   );\n\
                 \x20   assert_eq!(\n\
                 \x20       dreamvm_jit_cranelift::dynamic_entry_native_completions(),\n\
                 \x20       current_dynamic_completions_before,\n\
                 \x20       \"retained execution completed in dynamic native code\",\n\
                 \x20   );\n"
            }
            StaticExecutionExpectation::Deoptimized => {
                "\x20   assert!(attempts_after > attempts_before,\n\
                 \x20       \"retained entry was not invoked before deoptimization\");\n\
                 \x20   assert_eq!(after, before,\n\
                 \x20       \"guard-missed retained entry completed natively\");\n"
            }
            StaticExecutionExpectation::DeoptimizedException => "",
            StaticExecutionExpectation::TypedFallback
            | StaticExecutionExpectation::TypedFallbackSaveCalls
            | StaticExecutionExpectation::TypedFallbackCallProfile
            | StaticExecutionExpectation::TypedFallbackLineDebugger => {
                "\x20   assert_eq!(attempts_after, attempts_before,\n\
                 \x20       \"typed bytecode entered retained text\");\n\
                 \x20   assert_eq!(after, before,\n\
                \x20       \"typed bytecode completed retained text\");\n"
            }
        };
        let current_call_source = match case.execution {
            StaticExecutionExpectation::NativeGcRootCertified => {
                "\x20   let mut scheduler = vm.build_persistent_scheduler();\n\
                 \x20   let module_name = scheduler.atom_table()\n\
                 \x20       .intern(\"__MODULE__\").unwrap();\n\
                 \x20   let function = scheduler.atom_table()\n\
                 \x20       .intern(\"__FUNCTION__\").unwrap();\n\
                 \x20   let module = scheduler.module_table()\n\
                 \x20       .get(&module_name).unwrap().as_ref().clone();\n\
                 \x20   let gc_accounting = scheduler\n\
                 \x20       .vm_registries().gc_accounting.clone();\n\
                 \x20   let gc_collections_before = gc_accounting.totals().0;\n\
                 \x20   let pid = scheduler.spawn(\n\
                 \x20       module,\n\
                 \x20       dreamvm_sched::EntryPoint {\n\
                 \x20           function,\n\
                 \x20           args: vec![\n\
                 __ARGS__\
                 \x20           ],\n\
                 \x20       },\n\
                 \x20       dreamvm_sched::SpawnOpts::default(),\n\
                 \x20   );\n\
                 \x20   let current = scheduler.run_entry(&pid).unwrap();\n\
                 \x20   let gc_collections_after = gc_accounting.totals().0;\n"
            }
            StaticExecutionExpectation::NativeThreeModeReductionCertified => {
                "\x20   let current_insertions_before =\n\
                 \x20       dreamvm_jit_cranelift::jit_cache_insertions();\n\
                 \x20   let current_dynamic_completions_before =\n\
                 \x20       dreamvm_jit_cranelift::dynamic_entry_native_completions();\n\
                 \x20   let (cold_aot_reference, cold_aot_reference_reductions) = run_counted(\n\
                 \x20       &vm, \"__MODULE__\", \"__FUNCTION__\", vec![\n\
                 __COLD_ARGS__\
                 \x20       ],\n\
                 \x20   );\n\
                 \x20   let (scheduler_scale_aot_reference, scheduler_scale_aot_reductions) =\n\
                 \x20       run_counted(\n\
                 \x20       &vm, \"__MODULE__\", \"__FUNCTION__\", vec![\n\
                 __ARGS__\
                 \x20       ],\n\
                 \x20   );\n\
                 \x20   let current = scheduler_scale_aot_reference.clone();\n\
                 \x20   let current_reductions = scheduler_scale_aot_reductions;\n"
            }
            StaticExecutionExpectation::TypedFallbackSaveCalls => {
                "\x20   let mut scheduler = vm.build_persistent_scheduler();\n\
                 \x20   let module_name = scheduler.atom_table()\n\
                 \x20       .intern(\"__MODULE__\").unwrap();\n\
                 \x20   let function = scheduler.atom_table()\n\
                 \x20       .intern(\"__FUNCTION__\").unwrap();\n\
                 \x20   let module = scheduler.module_table()\n\
                 \x20       .get(&module_name).unwrap().as_ref().clone();\n\
                 \x20   let pid = scheduler.spawn(\n\
                 \x20       module,\n\
                 \x20       dreamvm_sched::EntryPoint {\n\
                 \x20           function,\n\
                 \x20           args: vec![\n\
                 __ARGS__\
                 \x20           ],\n\
                 \x20       },\n\
                 \x20       dreamvm_sched::SpawnOpts::default(),\n\
                 \x20   );\n\
                 \x20   scheduler.process_table_mut().get_mut(&pid).unwrap()\n\
                 \x20       .flags.save_calls_depth = Some(8);\n\
                 \x20   let current = scheduler.run_entry(&pid).unwrap();\n"
            }
            _ => {
                "\x20   let current = vm.run_scheduled(\n\
                 \x20       \"__MODULE__\", \"__FUNCTION__\", &[\n\
                 __ARGS__\
                 \x20       ],\n\
                 \x20   ).unwrap();\n"
            }
        };
        let execution_source = match case.execution {
            StaticExecutionExpectation::DeoptimizedException => "\x20   let attempts_before =\n\
                 \x20       dreamvm_jit_cranelift::static_entry_native_attempts();\n\
                 \x20   let before =\n\
                 \x20       dreamvm_jit_cranelift::static_entry_native_completions();\n\
                 \x20   let error = vm.run_scheduled(\n\
                 \x20       \"__MODULE__\", \"__FUNCTION__\", &[\n\
                 __ARGS__\
                 \x20       ],\n\
                 \x20   ).expect_err(\"guard replay must preserve the exception\");\n\
                 \x20   let attempts_after =\n\
                 \x20       dreamvm_jit_cranelift::static_entry_native_attempts();\n\
                 \x20   let after =\n\
                 \x20       dreamvm_jit_cranelift::static_entry_native_completions();\n\
                 \x20   assert!(attempts_after > attempts_before,\n\
                 \x20       \"retained entry was not invoked before the guard miss\");\n\
                 \x20   assert_eq!(after, before,\n\
                 \x20       \"raising retained entry completed natively\");\n\
                 \x20   let exception = match error {\n\
                 \x20       dreamvm::VmError::CallError(\n\
                 \x20           dreamvm_interp::InterpError::Exception(exception),\n\
                 \x20       ) => exception,\n\
                 \x20       other => panic!(\"expected a BEAM exception, got {other:?}\"),\n\
                 \x20   };\n\
                 \x20   assert_eq!(exception.class, dreamvm::Class::Error);\n\
                 \x20   assert_eq!(exception.value.to_string(), \"badarith\");\n\
                 \x20   println!(\"{}|{}\", exception.class.as_str(), exception.value);\n"
                .to_owned(),
            _ => "\x20   let attempts_before =\n\
                 \x20       dreamvm_jit_cranelift::static_entry_native_attempts();\n\
                 \x20   let before =\n\
                 \x20       dreamvm_jit_cranelift::static_entry_native_completions();\n\
                 __CURRENT_CALL__\
                 \x20   let rendered = current.to_string();\n\
                 \x20   assert_eq!(rendered, __EXPECTED_RESULT__);\n\
                 \x20   let attempts_after =\n\
                 \x20       dreamvm_jit_cranelift::static_entry_native_attempts();\n\
                 \x20   let after =\n\
                 \x20       dreamvm_jit_cranelift::static_entry_native_completions();\n\
                 __EXECUTION_ASSERTIONS__\
                 __EXACT_SOURCE_FALLBACK__\
                 \x20   let current = rendered;\n\
                 \x20   println!(\"{current}\");\n"
                .replace("__CURRENT_CALL__", current_call_source)
                .replace("__EXECUTION_ASSERTIONS__", execution_assertions)
                .replace("__EXACT_SOURCE_FALLBACK__", &exact_source_fallback_source),
        };
        let artifact_validation_source =
            if matches!(case.artifact, StaticArtifactExpectation::NoArtifact) {
                "\x20   assert!(aot::linked_artifacts().is_empty(),\n\
             \x20       \"unsupported module fabricated a static artifact\");\n"
            } else {
                "\x20   assert_eq!(aot::linked_artifacts().len(), 1);\n\
             \x20   let manifest = aot::linked_artifacts()[0].validate().unwrap();\n\
             \x20   let expected_bif = manifest.manifest().key().dimensions().runtime.bif_abi;\n\
             \x20   let live_bif = dreamvm_jit_cranelift::static_bif_abi_fingerprint(\n\
             \x20       &dreamvm_cli::build_bif_table(),\n\
             \x20   ).unwrap();\n\
             \x20   assert_eq!(expected_bif, live_bif, \"artifact BIF inventory mismatch\");\n"
            };
        let counted_execution_source = if matches!(
            case.execution,
            StaticExecutionExpectation::NativeThreeModeReductionCertified
        ) {
            "fn run_counted(\n\
             \x20   vm: &dreamvm::Vm,\n\
             \x20   module_name: &str,\n\
             \x20   function_name: &str,\n\
             \x20   args: Vec<dreamvm::Term>,\n\
             ) -> (dreamvm::Term, u64) {\n\
             \x20   let mut scheduler = vm.build_persistent_scheduler();\n\
             \x20   let module_atom = scheduler.atom_table().intern(module_name).unwrap();\n\
             \x20   let function = scheduler.atom_table().intern(function_name).unwrap();\n\
             \x20   let module = scheduler\n\
             \x20       .module_table().get(&module_atom).unwrap().as_ref().clone();\n\
             \x20   let metrics = scheduler.vm_registries().runtime_metrics.clone();\n\
             \x20   let reductions_before = metrics.reductions_total();\n\
             \x20   let pid = scheduler.spawn(\n\
             \x20       module,\n\
             \x20       dreamvm_sched::EntryPoint { function, args },\n\
             \x20       dreamvm_sched::SpawnOpts::default(),\n\
             \x20   );\n\
             \x20   let result = scheduler.run_entry(&pid).unwrap();\n\
             \x20   let reductions_after = metrics.reductions_total();\n\
             \x20   let reductions = reductions_after.checked_sub(reductions_before)\n\
             \x20       .expect(\"runtime reduction metric must be monotonic\");\n\
             \x20   (result, reductions)\n\
             }\n"
        } else {
            ""
        };
        let probe_source = "mod aot {\n\
             \x20   include!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/.dreamvm/aot/catalog.rs\"));\n\
             }\n\
             __COUNTED_EXECUTION__\
             fn main() {\n\
             \x20   for artifact in aot::linked_artifacts() {\n\
             \x20       artifact.validate().unwrap();\n\
             \x20   }\n\
             __ARTIFACT_VALIDATION__\
             \x20   dreamvm_cli::register_static_artifacts(\n\
             \x20       aot::linked_artifacts(),\n\
             \x20       aot::runtime_identity(),\n\
             \x20   ).unwrap();\n\
             \x20   dreamvm_interp::register_leaf_jit_factory(\n\
             \x20       dreamvm_jit_cranelift::leaf_jit_factory,\n\
             \x20   );\n\
             \x20   let mut vm = dreamvm::Vm::new();\n\
             \x20   vm.load_bytes(include_bytes!(concat!(\n\
             \x20       env!(\"CARGO_MANIFEST_DIR\"),\n\
             \x20       \"/.dreamvm/aot-test/current.beam\",\n\
             \x20   ))).unwrap();\n\
             __CASE_EXECUTION__\
             }\n"
            .replace("__COUNTED_EXECUTION__", counted_execution_source)
            .replace("__ARTIFACT_VALIDATION__", artifact_validation_source)
            .replace("__CASE_EXECUTION__", &execution_source)
            .replace("__MODULE__", case.fixture)
            .replace("__FUNCTION__", case.run_function)
            .replace("__COLD_ARGS__", &cold_generated_args)
            .replace("__ARGS__", &generated_args)
            .replace("__EXPECTED_RESULT__", &expected_result);
        std::fs::write(generated.join("src/main.rs"), probe_source).unwrap();
        let lock = std::process::Command::new("cargo")
            .args(["generate-lockfile", "--offline"])
            .current_dir(&generated)
            .output()
            .expect("probe lockfile generation starts");
        assert!(
            lock.status.success(),
            "probe lockfile generation failed:\n{}",
            String::from_utf8_lossy(&lock.stderr)
        );
        let executable = run_generated_cargo_build(&generated, STATIC_ARTIFACT_TARGET, true)
            .expect("probe links");
        let executable_bytes = std::fs::read(&executable).unwrap();
        let executable_object = object::File::parse(executable_bytes.as_slice()).unwrap();
        let defined_symbols: std::collections::BTreeSet<_> = executable_object
            .symbols()
            .filter(|symbol| symbol.is_definition())
            .filter_map(|symbol| symbol.name().ok().map(str::to_owned))
            .collect();

        if let Some(artifact_manifest) = &artifact_manifest {
            let registration = dreamvm_native_code::StaticArtifactRegistrationPlan::from_manifest(
                artifact_manifest,
            );
            assert!(defined_symbols.contains(&registration.catalog_linker_name()));
            for entry in registration.entries() {
                assert!(
                    defined_symbols.contains(&entry.symbol().linker_name()),
                    "{} was stripped from {}",
                    entry.symbol().linker_name(),
                    executable.display()
                );
            }
            let manifest_bytes = artifact_manifest.canonical_bytes();
            assert!(
                executable_bytes
                    .windows(manifest_bytes.len())
                    .any(|window| window == manifest_bytes),
                "canonical manifest bytes are not embedded in {}",
                executable.display()
            );
            for material in registration.materials() {
                let name = material.linker_name(registration.artifact());
                let symbol = executable_object
                    .symbol_by_name(&name)
                    .unwrap_or_else(|| panic!("{name} was stripped from {}", executable.display()));
                assert!(symbol.is_definition());
                let section = executable_object
                    .section_by_index(symbol.section_index().expect("material section"))
                    .expect("material section exists");
                let offset =
                    usize::try_from(symbol.address() - section.address()).expect("material offset");
                let size = usize::try_from(symbol.size()).expect("material size");
                let bytes = &section.data().expect("material section bytes")[offset..offset + size];
                material
                    .identity()
                    .validate_bytes(bytes)
                    .expect("linked material retains exact manifest identity");
            }
        }
        let provenance = std::fs::read(artifact_root.join("provenance.bin")).unwrap();
        assert!(
            executable_bytes
                .windows(provenance.len())
                .any(|window| window == provenance),
            "canonical artifact provenance is not embedded in {}",
            executable.display()
        );
        let output = std::process::Command::new(&executable)
            .output()
            .expect("run release validation probe");
        assert!(
            output.status.success(),
            "generated static execution probe failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let oracle = otp_static_fixture_output(&current_fixture, case);
        assert_eq!(
            output.stdout, oracle,
            "generated static result diverged from C BEAM"
        );
    }

    #[test]
    fn generated_static_catalog_certifies_interpreter_jit_aot_equivalence() {
        generated_static_catalog_executes_case(StaticExecutionCase {
            fixture: "trace_events",
            retained_function: "add",
            run_function: "call_add",
            args: &[
                StaticExecutionArgument::Integer(20),
                StaticExecutionArgument::Integer(2),
            ],
            expected_result: "42",
            artifact: StaticArtifactExpectation::RetainedEntry,
            required_material_kind: None,
            entry_role: dreamvm_native_code::NativeFunctionRole::Entry,
            local_context_role: None,
            exact_source_fallback: true,
            execution: StaticExecutionExpectation::NativeThreeModeCertified,
        });
    }

    #[test]
    fn generated_static_catalog_executes_linked_bit_syntax_material() {
        generated_static_catalog_executes_case(StaticExecutionCase {
            fixture: "bin_match",
            retained_function: "sum_words",
            run_function: "call_sum_words",
            args: &[StaticExecutionArgument::Binary(&[0, 20, 0, 22])],
            expected_result: "42",
            artifact: StaticArtifactExpectation::RetainedEntry,
            required_material_kind: Some(
                dreamvm_native_code::ArtifactMaterialKind::BitSyntaxCommands,
            ),
            entry_role: dreamvm_native_code::NativeFunctionRole::Entry,
            local_context_role: None,
            exact_source_fallback: false,
            execution: StaticExecutionExpectation::Native,
        });
    }

    #[test]
    fn generated_static_catalog_executes_linked_select_case_material() {
        generated_static_catalog_executes_case(StaticExecutionCase {
            fixture: "select_arity_test",
            retained_function: "arity",
            run_function: "call_arity",
            args: &[StaticExecutionArgument::Tuple(&[
                StaticExecutionArgument::Atom("one"),
                StaticExecutionArgument::Atom("two"),
                StaticExecutionArgument::Atom("three"),
            ])],
            expected_result: "three",
            artifact: StaticArtifactExpectation::RetainedEntry,
            required_material_kind: Some(dreamvm_native_code::ArtifactMaterialKind::SelectCases),
            entry_role: dreamvm_native_code::NativeFunctionRole::Entry,
            local_context_role: None,
            exact_source_fallback: false,
            execution: StaticExecutionExpectation::Native,
        });
    }

    #[test]
    fn generated_static_catalog_executes_linked_literal_material() {
        generated_static_catalog_executes_case(StaticExecutionCase {
            fixture: "bignum_literal",
            retained_function: "pair",
            run_function: "call_pair",
            args: &[],
            expected_result: "{1267650600228229401496703205376,-1606938044258990275541962092341162602522202993782792835301376}",
            artifact: StaticArtifactExpectation::RetainedEntry,
            required_material_kind: Some(dreamvm_native_code::ArtifactMaterialKind::LiteralEtf),
            entry_role: dreamvm_native_code::NativeFunctionRole::Entry,
            local_context_role: None,
            exact_source_fallback: false,
            execution: StaticExecutionExpectation::Native,
        });
    }

    #[test]
    fn generated_static_catalog_executes_linked_operand_material() {
        generated_static_catalog_executes_case(StaticExecutionCase {
            fixture: "jit_shared_callout_literals",
            retained_function: "wrap",
            run_function: "call_wrap",
            args: &[StaticExecutionArgument::Atom("leaf")],
            expected_result: "{tag,marker,leaf,done}",
            artifact: StaticArtifactExpectation::RetainedEntry,
            required_material_kind: Some(
                dreamvm_native_code::ArtifactMaterialKind::OperandEncoding,
            ),
            entry_role: dreamvm_native_code::NativeFunctionRole::Entry,
            local_context_role: None,
            exact_source_fallback: false,
            execution: StaticExecutionExpectation::Native,
        });
    }

    #[test]
    fn generated_static_catalog_certifies_interpreter_jit_aot_reductions_across_yield() {
        generated_static_catalog_executes_case(StaticExecutionCase {
            fixture: "callext_bif_loop",
            retained_function: "run",
            run_function: "run",
            args: &[
                StaticExecutionArgument::Integer(2_000),
                StaticExecutionArgument::List(&[StaticExecutionArgument::Atom("seed")]),
            ],
            expected_result: "[seed]",
            artifact: StaticArtifactExpectation::RetainedEntry,
            required_material_kind: None,
            entry_role: dreamvm_native_code::NativeFunctionRole::Entry,
            local_context_role: None,
            exact_source_fallback: true,
            execution: StaticExecutionExpectation::NativeThreeModeReductionCertified,
        });
    }

    #[test]
    fn generated_static_catalog_preserves_retained_x_roots_across_forced_gc() {
        generated_static_catalog_executes_case(StaticExecutionCase {
            fixture: "alloc_pressure_probe",
            retained_function: "build",
            run_function: "aot_run",
            args: &[],
            expected_result: "20000",
            artifact: StaticArtifactExpectation::RetainedEntry,
            required_material_kind: None,
            entry_role: dreamvm_native_code::NativeFunctionRole::Entry,
            local_context_role: None,
            exact_source_fallback: false,
            execution: StaticExecutionExpectation::NativeGcRootCertified,
        });
    }

    #[test]
    fn generated_static_catalog_executes_map_assoc_helper() {
        generated_static_catalog_executes_case(StaticExecutionCase {
            fixture: "map_ops_test",
            retained_function: "assoc_guarded",
            run_function: "call_assoc_key",
            args: &[
                StaticExecutionArgument::Map(&[(
                    StaticExecutionArgument::Atom("seed"),
                    StaticExecutionArgument::Integer(1),
                )]),
                StaticExecutionArgument::Atom("answer"),
                StaticExecutionArgument::Integer(42),
            ],
            expected_result: "{1,42}",
            artifact: StaticArtifactExpectation::RetainedEntry,
            required_material_kind: None,
            entry_role: dreamvm_native_code::NativeFunctionRole::Entry,
            local_context_role: None,
            exact_source_fallback: false,
            execution: StaticExecutionExpectation::Native,
        });
    }

    #[test]
    fn generated_static_catalog_runs_float_arithmetic_through_typed_bytecode() {
        generated_static_catalog_executes_case(StaticExecutionCase {
            fixture: "float_arith",
            retained_function: "fadd_repeat",
            run_function: "fadd_repeat",
            args: &[StaticExecutionArgument::Integer(10_000)],
            expected_result: "true",
            artifact: StaticArtifactExpectation::RejectedEntry,
            required_material_kind: None,
            entry_role: dreamvm_native_code::NativeFunctionRole::Entry,
            local_context_role: None,
            exact_source_fallback: false,
            execution: StaticExecutionExpectation::TypedFallback,
        });
    }

    #[test]
    fn generated_recursive_static_catalog_executes_exact_fixture() {
        generated_static_catalog_executes_case(StaticExecutionCase {
            fixture: "rec_mutual",
            retained_function: "hev",
            run_function: "hev",
            args: &[
                StaticExecutionArgument::Integer(12),
                StaticExecutionArgument::Integer(42),
            ],
            expected_result: "42",
            artifact: StaticArtifactExpectation::RetainedEntry,
            required_material_kind: None,
            entry_role: dreamvm_native_code::NativeFunctionRole::FusedEntry,
            local_context_role: Some(dreamvm_native_code::NativeFunctionRole::FusedBody),
            exact_source_fallback: false,
            execution: StaticExecutionExpectation::Native,
        });
    }

    #[test]
    fn generated_static_catalog_executes_old_generation_through_bytecode() {
        let dir = cargo_test_tempdir().unwrap();
        let application_root = dir.path().join("probe");
        let generated = dir.path().join("generated");
        let old_bytes = dreamvm_test_fixtures::fixture_bytes("delete_reload_target");
        let current_bytes = dreamvm_test_fixtures::fixture_bytes("delete_reload_target_v2");
        let manifest = static_artifact_test_manifest(&application_root, old_bytes);
        let bundle = materialize_application_bundle(&manifest, dir.path(), &generated).unwrap();
        materialize_static_application_artifacts(
            &generated,
            &bundle.applications,
            ManifestRuntimeProfile::Minimal,
            &MaterializedRuntimeArchives::default(),
            STATIC_ARTIFACT_TARGET,
        )
        .unwrap();

        let old_repr = dreamvm_loader::parse_beam(old_bytes).unwrap();
        let current_repr = dreamvm_loader::parse_beam(current_bytes).unwrap();
        assert_eq!(old_repr.name, current_repr.name);
        assert_ne!(
            old_repr.source_identity, current_repr.source_identity,
            "committed generations must carry distinct exact source identities"
        );
        let atoms = dreamvm_atom_table::AtomTable::default();
        for atom in &old_repr.atoms {
            atoms.intern(atom.as_str()).unwrap();
        }
        let lowered = dreamvm_ir::lower(
            &old_repr,
            &crate::IrAtomLowerer(&atoms),
            &crate::build_bif_table(),
        )
        .unwrap();
        let retained = lowered
            .functions
            .iter()
            .find(|function| function.name.atom().as_str() == "version" && function.arity == 0)
            .expect("old fixture contains version/0");
        let artifact_root = generated.join(".dreamvm/aot");
        let manifest_path = std::fs::read_dir(artifact_root.join("manifests"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let artifact_manifest = dreamvm_native_code::ArtifactManifest::decode(
            &std::fs::read(manifest_path).unwrap(),
            dreamvm_native_code::ArtifactManifestDecodeLimits::default(),
        )
        .unwrap();
        let bindable: Vec<_> = artifact_manifest
            .definitions()
            .iter()
            .filter(|definition| {
                definition.identity().entry_label() == retained.entry.0
                    && definition.entry_ordinal().is_some()
                    && definition.identity().role()
                        == dreamvm_native_code::NativeFunctionRole::Entry
                    && definition.local_contexts().is_empty()
            })
            .collect();
        assert_eq!(
            bindable.len(),
            1,
            "delete_reload_target:version/0 must have one retained entry; \
             label={}, rejected={:?}",
            retained.entry.0,
            artifact_manifest.rejected_entries(),
        );

        std::fs::create_dir_all(generated.join("src")).unwrap();
        std::fs::write(generated.join("build.rs"), generate_static_build_rs()).unwrap();
        let fixture_dir = generated.join(".dreamvm/aot-test");
        std::fs::create_dir_all(&fixture_dir).unwrap();
        let old_fixture = dreamvm_test_fixtures::fixture_path("delete_reload_target");
        let current_fixture = dreamvm_test_fixtures::fixture_path("delete_reload_target_v2");
        std::fs::copy(&old_fixture, fixture_dir.join("old.beam")).unwrap();
        std::fs::copy(&current_fixture, fixture_dir.join("current.beam")).unwrap();

        let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        std::fs::write(
            generated.join("Cargo.toml"),
            format!(
                "[workspace]\n\n\
                 [package]\n\
                 name = \"aot-old-code-probe\"\n\
                 version = \"0.0.0\"\n\
                 edition = \"2024\"\n\
                 build = \"build.rs\"\n\n\
                 [[bin]]\n\
                 name = \"dreamvm\"\n\
                 path = \"src/main.rs\"\n\n\
                 [dependencies]\n\
                 dreamvm = {{ path = {} }}\n\
                 dreamvm-cli = {{ path = {}, default-features = false, features = [\"unsafe-arena\", \"unsafe-jit\"] }}\n\
                 dreamvm-interp = {{ path = {}, features = [\"unsafe-jit\"] }}\n\
                 dreamvm-jit-cranelift = {{ path = {}, features = [\"unsafe-jit\"] }}\n\
                 dreamvm-native-code = {{ path = {} }}\n\
                 dreamvm-sched = {{ path = {}, features = [\"unsafe-jit\"] }}\n\n\
                 [profile.release]\n\
                 panic = \"unwind\"\n",
                toml_string(workspace_root.join("crates/dreamvm").to_str().unwrap()),
                toml_string(
                    workspace_root
                        .join("crates/dreamvm-cli")
                        .to_str()
                        .unwrap()
                ),
                toml_string(
                    workspace_root
                        .join("crates/dreamvm-interp")
                        .to_str()
                        .unwrap()
                ),
                toml_string(
                    workspace_root
                        .join("crates/dreamvm-jit-cranelift")
                        .to_str()
                        .unwrap()
                ),
                toml_string(
                    workspace_root
                        .join("crates/dreamvm-native-code")
                        .to_str()
                        .unwrap()
                ),
                toml_string(workspace_root.join("crates/dreamvm-sched").to_str().unwrap()),
            ),
        )
        .unwrap();
        std::fs::write(
            generated.join("src/main.rs"),
            "mod aot {\n\
             \x20   include!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/.dreamvm/aot/catalog.rs\"));\n\
             }\n\
             fn main() {\n\
             \x20   dreamvm_cli::register_static_artifacts(\n\
             \x20       aot::linked_artifacts(),\n\
             \x20       aot::runtime_identity(),\n\
             \x20   ).unwrap();\n\
             \x20   dreamvm_interp::register_leaf_jit_factory(\n\
             \x20       dreamvm_jit_cranelift::leaf_jit_factory,\n\
             \x20   );\n\
             \x20   let mut vm = dreamvm::Vm::new();\n\
             \x20   vm.load_bytes(include_bytes!(concat!(\n\
             \x20       env!(\"CARGO_MANIFEST_DIR\"), \"/.dreamvm/aot-test/old.beam\",\n\
             \x20   ))).unwrap();\n\
             \x20   let mut scheduler = vm.build_persistent_scheduler();\n\
             \x20   let module = scheduler.atom_table().intern(\"delete_reload_target\").unwrap();\n\
             \x20   let version = scheduler.atom_table().intern(\"version\").unwrap();\n\
             \x20   let old = scheduler.module_table().get(&module).unwrap().as_ref().clone();\n\
             \x20   let old_identity = old.metadata.source_identity;\n\
             \x20   let old_pid = scheduler.spawn(\n\
             \x20       old,\n\
             \x20       dreamvm_sched::EntryPoint { function: version.clone(), args: vec![] },\n\
             \x20       dreamvm_sched::SpawnOpts::default(),\n\
             \x20   );\n\
             \x20   vm.load_bytes(include_bytes!(concat!(\n\
             \x20       env!(\"CARGO_MANIFEST_DIR\"), \"/.dreamvm/aot-test/current.beam\",\n\
             \x20   ))).unwrap();\n\
             \x20   let current_scheduler = vm.build_persistent_scheduler();\n\
             \x20   let current = current_scheduler\n\
             \x20       .module_table().get(&module).unwrap().as_ref().clone();\n\
             \x20   assert_ne!(old_identity, current.metadata.source_identity);\n\
             \x20   scheduler.register_module(std::sync::Arc::new(current.clone()));\n\
             \x20   let attempts_before =\n\
             \x20       dreamvm_jit_cranelift::static_entry_native_attempts();\n\
             \x20   let completions_before =\n\
             \x20       dreamvm_jit_cranelift::static_entry_native_completions();\n\
             \x20   let old_result = scheduler.run_entry(&old_pid).unwrap();\n\
             \x20   assert_eq!(old_result.to_string(), \"1\");\n\
             \x20   assert_eq!(dreamvm_jit_cranelift::static_entry_native_attempts(), attempts_before,\n\
             \x20       \"old generation entered retained text\");\n\
             \x20   assert_eq!(dreamvm_jit_cranelift::static_entry_native_completions(), completions_before,\n\
             \x20       \"old generation completed retained text\");\n\
             \x20   let current_pid = scheduler.spawn(\n\
             \x20       current,\n\
             \x20       dreamvm_sched::EntryPoint { function: version, args: vec![] },\n\
             \x20       dreamvm_sched::SpawnOpts::default(),\n\
             \x20   );\n\
             \x20   let current_result = scheduler.run_entry(&current_pid).unwrap();\n\
             \x20   assert_eq!(current_result.to_string(), \"2\");\n\
             \x20   println!(\"{old_result}\\n{current_result}\");\n\
             }\n",
        )
        .unwrap();
        let lock = std::process::Command::new("cargo")
            .args(["generate-lockfile", "--offline"])
            .current_dir(&generated)
            .output()
            .expect("old-code probe lockfile generation starts");
        assert!(
            lock.status.success(),
            "old-code probe lockfile generation failed:\n{}",
            String::from_utf8_lossy(&lock.stderr)
        );
        let executable = run_generated_cargo_build(&generated, STATIC_ARTIFACT_TARGET, true)
            .expect("old-code probe links");
        let output = std::process::Command::new(executable)
            .output()
            .expect("run generated old-code probe");
        assert!(
            output.status.success(),
            "generated old-code probe failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            output.stdout,
            otp_old_current_fixture_output(&old_fixture, &current_fixture),
            "generated old-code result diverged from C BEAM"
        );
    }

    #[test]
    fn generated_traced_static_catalog_uses_typed_bytecode_fallback() {
        generated_static_catalog_executes_case(StaticExecutionCase {
            fixture: "trace_events",
            retained_function: "add",
            run_function: "traced_call_add",
            args: &[
                StaticExecutionArgument::Integer(20),
                StaticExecutionArgument::Integer(2),
            ],
            expected_result: "42",
            artifact: StaticArtifactExpectation::RetainedEntry,
            required_material_kind: None,
            entry_role: dreamvm_native_code::NativeFunctionRole::Entry,
            local_context_role: None,
            exact_source_fallback: false,
            execution: StaticExecutionExpectation::TypedFallback,
        });
    }

    #[test]
    fn generated_save_calls_static_catalog_uses_typed_bytecode_fallback() {
        generated_static_catalog_executes_case(StaticExecutionCase {
            fixture: "trace_events",
            retained_function: "add",
            run_function: "call_add",
            args: &[
                StaticExecutionArgument::Integer(20),
                StaticExecutionArgument::Integer(2),
            ],
            expected_result: "42",
            artifact: StaticArtifactExpectation::RetainedEntry,
            required_material_kind: None,
            entry_role: dreamvm_native_code::NativeFunctionRole::Entry,
            local_context_role: None,
            exact_source_fallback: false,
            execution: StaticExecutionExpectation::TypedFallbackSaveCalls,
        });
    }

    #[test]
    fn generated_profiled_static_catalog_uses_typed_bytecode_fallback() {
        generated_static_catalog_executes_case(StaticExecutionCase {
            fixture: "trace_events",
            retained_function: "add",
            run_function: "profiled_call_add",
            args: &[
                StaticExecutionArgument::Integer(20),
                StaticExecutionArgument::Integer(2),
            ],
            expected_result: "{42,{call_count,2}}",
            artifact: StaticArtifactExpectation::RetainedEntry,
            required_material_kind: None,
            entry_role: dreamvm_native_code::NativeFunctionRole::Entry,
            local_context_role: None,
            exact_source_fallback: false,
            execution: StaticExecutionExpectation::TypedFallbackCallProfile,
        });
    }

    #[test]
    fn generated_line_debugger_static_catalog_uses_typed_bytecode_fallback() {
        generated_static_catalog_executes_case(StaticExecutionCase {
            fixture: "erl_debugger_autohit_test",
            retained_function: "target",
            run_function: "run",
            args: &[],
            expected_result: "{true,{erl_debugger_autohit_test,target,1},26,suspended,43}",
            artifact: StaticArtifactExpectation::RetainedEntry,
            required_material_kind: None,
            entry_role: dreamvm_native_code::NativeFunctionRole::Entry,
            local_context_role: None,
            exact_source_fallback: false,
            execution: StaticExecutionExpectation::TypedFallbackLineDebugger,
        });
    }

    #[test]
    fn generated_static_catalog_deoptimizes_to_typed_bytecode() {
        generated_static_catalog_executes_case(StaticExecutionCase {
            fixture: "trace_events",
            retained_function: "add",
            run_function: "deopt_call_add",
            args: &[
                StaticExecutionArgument::Integer(20),
                StaticExecutionArgument::Integer(22),
            ],
            expected_result: "42",
            artifact: StaticArtifactExpectation::RetainedEntry,
            required_material_kind: None,
            entry_role: dreamvm_native_code::NativeFunctionRole::Entry,
            local_context_role: None,
            exact_source_fallback: false,
            execution: StaticExecutionExpectation::Deoptimized,
        });
    }

    #[test]
    fn generated_recursive_static_catalog_deoptimizes_to_typed_bytecode() {
        generated_static_catalog_executes_case(StaticExecutionCase {
            fixture: "rec_mutual",
            retained_function: "deopt_ev",
            run_function: "deopt_call_ev",
            args: &[
                StaticExecutionArgument::Integer(12),
                StaticExecutionArgument::Integer(42),
            ],
            expected_result: "42",
            artifact: StaticArtifactExpectation::RetainedEntry,
            required_material_kind: None,
            entry_role: dreamvm_native_code::NativeFunctionRole::FusedEntry,
            local_context_role: Some(dreamvm_native_code::NativeFunctionRole::FusedBody),
            exact_source_fallback: false,
            execution: StaticExecutionExpectation::Deoptimized,
        });
    }

    #[test]
    fn generated_recursive_static_catalog_replays_deoptimized_exception() {
        generated_static_catalog_executes_case(StaticExecutionCase {
            fixture: "rec_mutual",
            retained_function: "rev",
            run_function: "rev",
            args: &[
                StaticExecutionArgument::Integer(12),
                StaticExecutionArgument::Atom("not_a_number"),
            ],
            expected_result: "error|badarith",
            artifact: StaticArtifactExpectation::RetainedEntry,
            required_material_kind: None,
            entry_role: dreamvm_native_code::NativeFunctionRole::FusedEntry,
            local_context_role: Some(dreamvm_native_code::NativeFunctionRole::FusedBody),
            exact_source_fallback: false,
            execution: StaticExecutionExpectation::DeoptimizedException,
        });
    }

    #[test]
    fn generated_static_catalog_replays_fun_badarity_through_typed_bytecode() {
        generated_static_catalog_executes_case(StaticExecutionCase {
            fixture: "fun_call_test",
            retained_function: "apply_badarity",
            run_function: "apply_badarity",
            args: &[],
            expected_result: "badarity_caught",
            artifact: StaticArtifactExpectation::RejectedEntry,
            required_material_kind: None,
            entry_role: dreamvm_native_code::NativeFunctionRole::Entry,
            local_context_role: None,
            exact_source_fallback: false,
            execution: StaticExecutionExpectation::TypedFallback,
        });
    }

    #[test]
    fn generated_static_catalog_invokes_captured_fun_through_typed_bytecode() {
        generated_static_catalog_executes_case(StaticExecutionCase {
            fixture: "fun_call_test",
            retained_function: "make_fun_env",
            run_function: "make_fun_env",
            args: &[StaticExecutionArgument::Integer(41)],
            expected_result: "42",
            artifact: StaticArtifactExpectation::RetainedEntry,
            required_material_kind: None,
            entry_role: dreamvm_native_code::NativeFunctionRole::Entry,
            local_context_role: None,
            exact_source_fallback: false,
            execution: StaticExecutionExpectation::TypedFallback,
        });
    }

    #[test]
    fn generated_static_catalog_preserves_reraised_stacktrace_through_typed_bytecode() {
        generated_static_catalog_executes_case(StaticExecutionCase {
            fixture: "raise_reraise_test",
            retained_function: "reraise_equal",
            run_function: "reraise_equal",
            args: &[],
            expected_result: "true",
            artifact: StaticArtifactExpectation::NoArtifact,
            required_material_kind: None,
            entry_role: dreamvm_native_code::NativeFunctionRole::Entry,
            local_context_role: None,
            exact_source_fallback: false,
            execution: StaticExecutionExpectation::TypedFallback,
        });
    }

    #[test]
    fn generated_static_catalog_runs_receive_timeout_through_typed_bytecode() {
        generated_static_catalog_executes_case(StaticExecutionCase {
            fixture: "trace_events",
            retained_function: "recv_one",
            run_function: "recv_one",
            args: &[],
            expected_result: "no_message",
            artifact: StaticArtifactExpectation::RejectedEntry,
            required_material_kind: None,
            entry_role: dreamvm_native_code::NativeFunctionRole::Entry,
            local_context_role: None,
            exact_source_fallback: false,
            execution: StaticExecutionExpectation::TypedFallback,
        });
    }

    #[test]
    fn generated_empty_static_catalog_runs_matched_receive_through_typed_bytecode() {
        generated_static_catalog_executes_case(StaticExecutionCase {
            fixture: "recv_marker_test",
            retained_function: "recv_and_match",
            run_function: "recv_and_match",
            args: &[StaticExecutionArgument::Atom("matched")],
            expected_result: "matched",
            artifact: StaticArtifactExpectation::NoArtifact,
            required_material_kind: None,
            entry_role: dreamvm_native_code::NativeFunctionRole::Entry,
            local_context_role: None,
            exact_source_fallback: false,
            execution: StaticExecutionExpectation::TypedFallback,
        });
    }

    #[test]
    fn generated_traced_recursive_static_catalog_uses_typed_bytecode_fallback() {
        generated_static_catalog_executes_case(StaticExecutionCase {
            fixture: "rec_mutual",
            retained_function: "hev",
            run_function: "traced_hev",
            args: &[
                StaticExecutionArgument::Integer(20),
                StaticExecutionArgument::Integer(42),
            ],
            expected_result: "42",
            artifact: StaticArtifactExpectation::RetainedEntry,
            required_material_kind: None,
            entry_role: dreamvm_native_code::NativeFunctionRole::FusedEntry,
            local_context_role: Some(dreamvm_native_code::NativeFunctionRole::FusedBody),
            exact_source_fallback: false,
            execution: StaticExecutionExpectation::TypedFallback,
        });
    }

    #[test]
    fn generated_static_catalog_survives_release_dead_stripping() {
        use object::{Object as _, ObjectSection as _, ObjectSymbol as _};

        let dir = cargo_test_tempdir().unwrap();
        let application_root = dir.path().join("probe");
        let generated = dir.path().join("generated");
        let manifest = static_artifact_test_manifest(
            &application_root,
            dreamvm_test_fixtures::fixture_bytes("bignum_literal"),
        );
        let bundle = materialize_application_bundle(&manifest, dir.path(), &generated).unwrap();
        materialize_static_application_artifacts(
            &generated,
            &bundle.applications,
            ManifestRuntimeProfile::Minimal,
            &MaterializedRuntimeArchives::default(),
            STATIC_ARTIFACT_TARGET,
        )
        .unwrap();
        let artifact_root = generated.join(".dreamvm/aot");
        let (archive_retained, archive_stripped) =
            archive_static_artifact_with_gc_probe(&artifact_root);

        std::fs::create_dir_all(generated.join("src")).unwrap();
        std::fs::write(generated.join("build.rs"), generate_static_build_rs()).unwrap();
        let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let native_code = workspace_root.join("crates/dreamvm-native-code");
        std::fs::write(
            generated.join("Cargo.toml"),
            format!(
                "[workspace]\n\n\
                 [package]\n\
                 name = \"aot-link-probe\"\n\
                 version = \"0.0.0\"\n\
                 edition = \"2024\"\n\
                 build = \"build.rs\"\n\n\
                 [[bin]]\n\
                 name = \"dreamvm\"\n\
                 path = \"src/main.rs\"\n\n\
                 [dependencies]\n\
                 dreamvm-native-code = {{ path = {} }}\n\n\
                 [profile.release]\n\
                 panic = \"unwind\"\n",
                toml_string(native_code.to_str().unwrap())
            ),
        )
        .unwrap();
        std::fs::write(
            generated.join("src/main.rs"),
            "mod aot {\n\
             \x20   include!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/.dreamvm/aot/catalog.rs\"));\n\
             }\n\
             fn main() {\n\
             \x20   for artifact in aot::linked_artifacts() {\n\
             \x20       artifact.validate().unwrap();\n\
             \x20   }\n\
             }\n",
        )
        .unwrap();
        let lock = std::process::Command::new("cargo")
            .args(["generate-lockfile", "--offline"])
            .current_dir(&generated)
            .output()
            .expect("probe lockfile generation starts");
        assert!(
            lock.status.success(),
            "probe lockfile generation failed:\n{}",
            String::from_utf8_lossy(&lock.stderr)
        );
        let executable = run_generated_cargo_build(&generated, STATIC_ARTIFACT_TARGET, true)
            .expect("probe links");
        let executable_bytes = std::fs::read(&executable).unwrap();
        let executable_object = object::File::parse(executable_bytes.as_slice()).unwrap();
        let defined_symbols: std::collections::BTreeSet<_> = executable_object
            .symbols()
            .filter(|symbol| symbol.is_definition())
            .filter_map(|symbol| symbol.name().ok().map(str::to_owned))
            .collect();

        let manifest_path = std::fs::read_dir(artifact_root.join("manifests"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let artifact_manifest = dreamvm_native_code::ArtifactManifest::decode(
            &std::fs::read(manifest_path).unwrap(),
            dreamvm_native_code::ArtifactManifestDecodeLimits::default(),
        )
        .unwrap();
        let registration =
            dreamvm_native_code::StaticArtifactRegistrationPlan::from_manifest(&artifact_manifest);
        assert!(defined_symbols.contains(&registration.catalog_linker_name()));
        for entry in registration.entries() {
            assert!(
                defined_symbols.contains(&entry.symbol().linker_name()),
                "{} was stripped from {}",
                entry.symbol().linker_name(),
                executable.display()
            );
        }
        assert!(
            defined_symbols.contains(archive_retained),
            "the generated -u root did not extract the archive probe member"
        );
        assert!(
            !defined_symbols.contains(archive_stripped),
            "an unreferenced function section survived release dead stripping"
        );
        let manifest_bytes = artifact_manifest.canonical_bytes();
        assert!(
            executable_bytes
                .windows(manifest_bytes.len())
                .any(|window| window == manifest_bytes),
            "canonical manifest bytes are not embedded in {}",
            executable.display()
        );
        assert!(
            !registration.materials().is_empty(),
            "fixture must emit at least one material"
        );
        for material in registration.materials() {
            let name = material.linker_name(registration.artifact());
            let symbol = executable_object
                .symbol_by_name(&name)
                .unwrap_or_else(|| panic!("{name} was stripped from {}", executable.display()));
            assert!(symbol.is_definition());
            let section = executable_object
                .section_by_index(symbol.section_index().expect("material section"))
                .expect("material section exists");
            let offset =
                usize::try_from(symbol.address() - section.address()).expect("material offset");
            let size = usize::try_from(symbol.size()).expect("material size");
            let bytes = &section.data().expect("material section bytes")[offset..offset + size];
            material
                .identity()
                .validate_bytes(bytes)
                .expect("linked material retains exact manifest identity");
        }
        let provenance = std::fs::read(artifact_root.join("provenance.bin")).unwrap();
        assert!(
            executable_bytes
                .windows(provenance.len())
                .any(|window| window == provenance),
            "canonical artifact provenance is not embedded in {}",
            executable.display()
        );
        let status = std::process::Command::new(&executable)
            .status()
            .expect("run release validation probe");
        assert!(status.success(), "embedded descriptor validation failed");
    }

    #[test]
    fn generated_static_catalog_discovers_exact_descriptors() {
        use object::{Object as _, ObjectSymbol as _};

        let dir = cargo_test_tempdir().unwrap();
        let generated = dir.path().join("generated");
        let duplicate_beam = dreamvm_test_fixtures::fixture_bytes("bignum_literal");
        let manifest = BuildManifest {
            runtime: RuntimeSection {
                profile: ManifestRuntimeProfile::Minimal,
            },
            applications: vec![
                static_artifact_test_application(
                    "duplicate_z",
                    &dir.path().join("duplicate-z"),
                    duplicate_beam,
                ),
                static_artifact_test_application(
                    "distinct",
                    &dir.path().join("distinct"),
                    dreamvm_test_fixtures::fixture_bytes("trace_events"),
                ),
            ],
            beam_projects: Vec::new(),
            native: NativeSection::default(),
        };
        let bundle = materialize_application_bundle(&manifest, dir.path(), &generated).unwrap();
        materialize_static_application_artifacts(
            &generated,
            &bundle.applications,
            ManifestRuntimeProfile::Minimal,
            &MaterializedRuntimeArchives::default(),
            STATIC_ARTIFACT_TARGET,
        )
        .unwrap();

        let artifact_root = generated.join(".dreamvm/aot");
        let mut artifact_manifests: Vec<_> = std::fs::read_dir(artifact_root.join("manifests"))
            .unwrap()
            .map(|entry| {
                let bytes = std::fs::read(entry.unwrap().path()).unwrap();
                dreamvm_native_code::ArtifactManifest::decode(
                    &bytes,
                    dreamvm_native_code::ArtifactManifestDecodeLimits::default(),
                )
                .unwrap()
            })
            .collect();
        artifact_manifests.sort_by_key(|manifest| manifest.artifact());
        assert_eq!(
            artifact_manifests.len(),
            2,
            "each distinct BEAM input must produce one linked artifact"
        );
        let expected_artifacts: Vec<_> = artifact_manifests
            .iter()
            .map(|manifest| manifest.artifact().to_string())
            .collect();
        let expected_catalogs: std::collections::BTreeSet<_> = artifact_manifests
            .iter()
            .map(|manifest| {
                dreamvm_native_code::StaticArtifactRegistrationPlan::from_manifest(manifest)
                    .catalog_linker_name()
            })
            .collect();

        let provenance = std::fs::read(artifact_root.join("provenance.bin")).unwrap();
        let count_offset = STATIC_ARTIFACT_PROVENANCE_MAGIC.len();
        let provenance_count = u32::from_le_bytes(
            provenance[count_offset..count_offset + std::mem::size_of::<u32>()]
                .try_into()
                .unwrap(),
        );
        assert_eq!(
            provenance_count, 2,
            "source provenance must retain both distinct inputs"
        );
        let link_plan = std::fs::read_to_string(artifact_root.join("link-plan.txt")).unwrap();
        assert_eq!(
            link_plan
                .lines()
                .filter(|line| line.starts_with("object\t"))
                .count(),
            2,
            "the generated link plan must retain both exact artifact symbols"
        );

        std::fs::create_dir_all(generated.join("src")).unwrap();
        std::fs::write(generated.join("build.rs"), generate_static_build_rs()).unwrap();
        let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let native_code = workspace_root.join("crates/dreamvm-native-code");
        std::fs::write(
            generated.join("Cargo.toml"),
            format!(
                "[workspace]\n\n\
                 [package]\n\
                 name = \"aot-discovery-probe\"\n\
                 version = \"0.0.0\"\n\
                 edition = \"2024\"\n\
                 build = \"build.rs\"\n\n\
                 [[bin]]\n\
                 name = \"dreamvm\"\n\
                 path = \"src/main.rs\"\n\n\
                 [dependencies]\n\
                 dreamvm-native-code = {{ path = {} }}\n\n\
                 [profile.release]\n\
                 panic = \"unwind\"\n",
                toml_string(native_code.to_str().unwrap())
            ),
        )
        .unwrap();
        let expected_output = expected_artifacts.join("\n");
        std::fs::write(
            generated.join("src/main.rs"),
            format!(
                "mod aot {{\n\
                 \x20   include!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/.dreamvm/aot/catalog.rs\"));\n\
                 }}\n\
                 fn main() {{\n\
                 \x20   let artifacts = aot::linked_artifacts();\n\
                 \x20   for artifact in artifacts {{\n\
                 \x20       artifact.validate().unwrap();\n\
                 \x20   }}\n\
                 \x20   let actual: Vec<_> = artifacts.iter()\n\
                 \x20       .map(|artifact| artifact.artifact().to_string())\n\
                 \x20       .collect();\n\
                 \x20   assert_eq!(actual.join(\"\\n\"), {expected_output:?});\n\
                 \x20   println!(\"{{}}\", actual.join(\"\\n\"));\n\
                 }}\n"
            ),
        )
        .unwrap();
        let lock = std::process::Command::new("cargo")
            .args(["generate-lockfile", "--offline"])
            .current_dir(&generated)
            .output()
            .expect("probe lockfile generation starts");
        assert!(
            lock.status.success(),
            "probe lockfile generation failed:\n{}",
            String::from_utf8_lossy(&lock.stderr)
        );
        let executable = run_generated_cargo_build(&generated, STATIC_ARTIFACT_TARGET, true)
            .expect("probe links");
        let executable_bytes = std::fs::read(&executable).unwrap();
        let executable_object = object::File::parse(executable_bytes.as_slice()).unwrap();
        let discovered_catalogs: std::collections::BTreeSet<_> = executable_object
            .symbols()
            .filter(|symbol| symbol.is_definition())
            .filter_map(|symbol| symbol.name().ok())
            .filter(|name| name.starts_with("dream_aot_c01_a"))
            .map(str::to_owned)
            .collect();
        assert_eq!(
            discovered_catalogs, expected_catalogs,
            "the release ELF must expose exactly the manifest-derived descriptors"
        );
        let output = std::process::Command::new(&executable)
            .output()
            .expect("run exact descriptor probe");
        assert!(
            output.status.success(),
            "exact descriptor probe failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, format!("{expected_output}\n").as_bytes());

        let original_object = std::fs::read_dir(artifact_root.join("objects"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.extension().is_some_and(|extension| extension == "o"))
            .expect("at least one generated object");
        let duplicated_artifact = original_object.file_stem().unwrap().to_string_lossy();
        let duplicated_manifest = artifact_manifests
            .iter()
            .find(|manifest| manifest.artifact().to_string() == duplicated_artifact)
            .expect("copied object has its exact manifest");
        let duplicate_object = artifact_root
            .join("objects")
            .join(format!("{}.o", "0".repeat(64)));
        assert_ne!(original_object, duplicate_object);
        std::fs::copy(&original_object, &duplicate_object).unwrap();
        let mut duplicate_plan = link_plan;
        duplicate_plan.push_str(&format!(
            "object\tobjects/{}\n",
            duplicate_object.file_name().unwrap().to_string_lossy()
        ));
        std::fs::write(artifact_root.join("link-plan.txt"), duplicate_plan).unwrap();
        let duplicate = std::process::Command::new("cargo")
            .args(["build", "--release", "--locked"])
            .arg("--target-dir")
            .arg(test_target_root().join("generated-cargo-builds"))
            .args([
                "--target",
                STATIC_ARTIFACT_TARGET,
                "--message-format=json-render-diagnostics",
            ])
            .current_dir(&generated)
            .output()
            .expect("duplicate-symbol release build starts");
        assert!(
            !duplicate.status.success(),
            "linking the same artifact under two object paths must fail"
        );
        let diagnostics = format!(
            "{}\n{}",
            String::from_utf8_lossy(&duplicate.stdout),
            String::from_utf8_lossy(&duplicate.stderr)
        );
        let duplicate_symbol =
            dreamvm_native_code::StaticArtifactRegistrationPlan::from_manifest(duplicated_manifest)
                .entries()[0]
                .symbol()
                .linker_name();
        assert!(
            (diagnostics.contains("duplicate symbol")
                || diagnostics.contains("multiple definition"))
                && diagnostics.contains(&duplicate_symbol),
            "duplicate-symbol link failure did not name {duplicate_symbol}:\n{diagnostics}"
        );
    }

    #[test]
    fn generated_static_catalog_rejects_equal_exact_current_duplicates() {
        let record = StaticArtifactProvenance {
            application: "first".to_owned(),
            version: "1.0.0".to_owned(),
            module: "duplicate".to_owned(),
            beam: [0x11; 32],
            artifact: [0x22; 32],
            object: [0x33; 32],
            manifest: [0x44; 32],
            catalog: "dream_aot_c01_duplicate".to_owned(),
            entries: Vec::new(),
            materials: Vec::new(),
        };
        let duplicate = StaticArtifactProvenance {
            application: "second".to_owned(),
            ..record.clone()
        };

        let error = linked_static_artifacts(&[record, duplicate])
            .expect_err("equal exact-current registrations are ambiguous");
        assert!(matches!(
            error,
            BuildError::AotArtifact(message)
                if message.contains("duplicate exact-current static registration")
        ));
    }

    #[test]
    fn application_bundle_preserves_unchanged_archives_and_removes_stale_ones() {
        let dir = cargo_test_tempdir().unwrap();
        let root = dir.path().join("probe");
        std::fs::create_dir_all(root.join("ebin")).unwrap();
        std::fs::write(
            root.join("ebin/probe.app"),
            b"{application, probe, [{vsn, \"1.0.0\"}, {modules, [probe]}]}.",
        )
        .unwrap();
        std::fs::write(root.join("ebin/probe.beam"), b"FOR1fake").unwrap();
        let generated = dir.path().join("generated");
        let manifest = |version: &str| BuildManifest {
            runtime: RuntimeSection {
                profile: ManifestRuntimeProfile::Minimal,
            },
            applications: vec![ApplicationSection {
                name: "probe".to_string(),
                version: version.to_string(),
                path: root.clone(),
            }],
            beam_projects: Vec::new(),
            native: NativeSection::default(),
        };

        materialize_application_bundle(&manifest("1.0.0"), dir.path(), &generated).unwrap();
        let first = generated.join(".dreamvm/applications/probe-1.0.0.zip");
        let original_archive = std::fs::read(&first).unwrap();
        let mut permissions = std::fs::metadata(&first).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&first, permissions).unwrap();
        materialize_application_bundle(&manifest("1.0.0"), dir.path(), &generated).unwrap();
        assert!(
            std::fs::metadata(&first).unwrap().permissions().readonly(),
            "byte-identical application archives must retain their metadata"
        );

        std::fs::write(root.join("ebin/probe.beam"), b"FOR1changed").unwrap();
        materialize_application_bundle(&manifest("1.0.0"), dir.path(), &generated).unwrap();
        assert_ne!(
            std::fs::read(&first).unwrap(),
            original_archive,
            "a changed application must replace a readonly generated archive"
        );
        let mut permissions = std::fs::metadata(&first).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&first, permissions).unwrap();

        std::fs::write(
            root.join("ebin/probe.app"),
            b"{application, probe, [{vsn, \"2.0.0\"}, {modules, [probe]}]}.",
        )
        .unwrap();
        materialize_application_bundle(&manifest("2.0.0"), dir.path(), &generated).unwrap();
        assert!(!first.exists(), "old application archive must be removed");
        assert!(
            generated
                .join(".dreamvm/applications/probe-2.0.0.zip")
                .is_file()
        );

        let empty = BuildManifest {
            runtime: RuntimeSection {
                profile: ManifestRuntimeProfile::Minimal,
            },
            applications: Vec::new(),
            beam_projects: Vec::new(),
            native: NativeSection::default(),
        };
        materialize_application_bundle(&empty, dir.path(), &generated).unwrap();
        assert!(!generated.join(".dreamvm/applications").exists());
    }

    #[cfg(unix)]
    #[test]
    fn application_bundle_replaces_a_symlinked_generated_root_without_pruning_its_target() {
        use std::os::unix::fs::symlink;

        let dir = cargo_test_tempdir().unwrap();
        let application = dir.path().join("probe");
        std::fs::create_dir_all(application.join("ebin")).unwrap();
        std::fs::write(
            application.join("ebin/probe.app"),
            b"{application, probe, [{vsn, \"1.0.0\"}, {modules, [probe]}]}.",
        )
        .unwrap();
        std::fs::write(application.join("ebin/probe.beam"), b"FOR1fake").unwrap();

        let generated = dir.path().join("generated");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(generated.join(".dreamvm")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let sentinel = outside.join("keep-me");
        let unrelated = outside.join("stale-looking.zip");
        std::fs::write(&sentinel, b"outside").unwrap();
        std::fs::write(&unrelated, b"also outside").unwrap();
        symlink(&outside, generated.join(".dreamvm/applications")).unwrap();

        let manifest = BuildManifest {
            runtime: RuntimeSection {
                profile: ManifestRuntimeProfile::Minimal,
            },
            applications: vec![ApplicationSection {
                name: "probe".to_owned(),
                version: "1.0.0".to_owned(),
                path: application,
            }],
            beam_projects: Vec::new(),
            native: NativeSection::default(),
        };
        materialize_application_bundle(&manifest, dir.path(), &generated).unwrap();

        assert_eq!(std::fs::read(&sentinel).unwrap(), b"outside");
        assert_eq!(std::fs::read(&unrelated).unwrap(), b"also outside");
        let applications = generated.join(".dreamvm/applications");
        assert!(
            !std::fs::symlink_metadata(&applications)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(applications.join("probe-1.0.0.zip").is_file());
    }

    #[test]
    fn application_bundle_rejects_overlapping_archive_roots() {
        let dir = cargo_test_tempdir().unwrap();
        let root = dir.path().join("shared");
        std::fs::create_dir_all(root.join("ebin")).unwrap();
        std::fs::write(
            root.join("ebin/app_a.app"),
            b"{application, app_a, [{vsn, \"1\"}, {applications, [kernel, stdlib]}]}.",
        )
        .unwrap();
        let manifest = BuildManifest::parse(&format!(
            "[runtime]\nprofile = \"otp\"\n[[applications]]\nname = \"app_a\"\nversion = \"1\"\npath = {:?}\n[[applications]]\nname = \"app_b\"\nversion = \"2\"\npath = {:?}\n",
            root.display().to_string(),
            root.display().to_string()
        ))
        .unwrap();
        let generated = dir.path().join("generated");
        let error = materialize_application_bundle(&manifest, dir.path(), &generated).unwrap_err();
        assert!(error.to_string().contains("archive roots"));
        assert!(error.to_string().contains("overlap"));
    }

    #[cfg(unix)]
    #[test]
    fn explicit_application_rejects_an_executable_port() {
        use std::os::unix::fs::PermissionsExt;

        let dir = cargo_test_tempdir().unwrap();
        let root = dir.path().join("probe");
        std::fs::create_dir_all(root.join("ebin")).unwrap();
        std::fs::create_dir_all(root.join("priv")).unwrap();
        std::fs::write(
            root.join("ebin/probe.app"),
            b"{application, probe, [{vsn, \"1.0.0\"}] }.",
        )
        .unwrap();
        std::fs::write(root.join("priv/worker"), b"#!/bin/sh\n").unwrap();
        let mut permissions = std::fs::metadata(root.join("priv/worker"))
            .unwrap()
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(root.join("priv/worker"), permissions).unwrap();

        let manifest = BuildManifest::parse(&format!(
            "[runtime]\nprofile = \"minimal\"\n[[applications]]\nname = \"probe\"\nversion = \"1.0.0\"\npath = {:?}\n",
            root.display().to_string()
        ))
        .unwrap();
        let error = materialize_application_bundle(&manifest, dir.path(), &dir.path().join("out"))
            .unwrap_err();

        assert!(matches!(&error, BuildError::BadApplication(_)));
        assert!(
            error
                .to_string()
                .contains("unsupported native asset or executable port")
        );
        assert!(error.to_string().contains("priv/worker"));
    }

    #[test]
    fn application_packer_rejects_an_oversized_file_before_reading_it() {
        let dir = cargo_test_tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("ebin")).unwrap();
        let oversized = std::fs::File::create(dir.path().join("ebin/huge.beam")).unwrap();
        oversized
            .set_len(dreamvm_code_server::MAX_APPLICATION_FILE_BYTES + 1)
            .unwrap();
        let application = ApplicationSection {
            name: "probe".to_string(),
            version: "1.0.0".to_string(),
            path: dir.path().to_path_buf(),
        };

        let error =
            pack_application(&application.name, &application.version, dir.path()).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("huge.beam"));
        assert!(message.contains("limit"));
    }

    #[test]
    fn application_resource_rejects_an_oversized_file_before_reading_it() {
        let dir = cargo_test_tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("ebin")).unwrap();
        let resource = std::fs::File::create(dir.path().join("ebin/probe.app")).unwrap();
        resource
            .set_len(dreamvm_code_server::MAX_APP_RESOURCE_BYTES as u64 + 1)
            .unwrap();
        let application = ApplicationSection {
            name: "probe".to_string(),
            version: "1.0.0".to_string(),
            path: dir.path().to_path_buf(),
        };

        let error = validate_application_resource(
            &application,
            ManifestRuntimeProfile::Elixir,
            dir.path(),
            &std::collections::BTreeSet::from(["probe"]),
        )
        .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("probe.app"));
        assert!(message.contains(".app resource limit"));
    }

    #[cfg(unix)]
    #[test]
    fn bounded_file_read_rejects_content_larger_than_reported_metadata() {
        let error = read_bounded_file(Path::new("/dev/zero"), 32, "test limit").unwrap_err();
        let message = error.to_string();
        assert!(message.contains("grew beyond"), "{message}");
        assert!(message.contains("test limit"), "{message}");
    }

    #[test]
    fn application_resource_must_match_manifest_identity() {
        let dir = cargo_test_tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("ebin")).unwrap();
        std::fs::write(
            dir.path().join("ebin/probe.app"),
            b"{application, probe, [{vsn, \"2.0.0\"}]}.",
        )
        .unwrap();
        let application = ApplicationSection {
            name: "probe".to_string(),
            version: "1.0.0".to_string(),
            path: dir.path().to_path_buf(),
        };
        let error = validate_application_resource(
            &application,
            ManifestRuntimeProfile::Elixir,
            dir.path(),
            &std::collections::BTreeSet::from(["probe"]),
        )
        .unwrap_err();
        assert!(error.to_string().contains("does not match .app version"));
    }

    #[test]
    fn otp_profile_rejects_an_elixir_application_dependency() {
        let dir = cargo_test_tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("ebin")).unwrap();
        std::fs::write(
            dir.path().join("ebin/probe.app"),
            b"{application, probe, [{vsn, \"1.0.0\"}, {applications, [kernel, stdlib, elixir]}]}.",
        )
        .unwrap();
        let application = ApplicationSection {
            name: "probe".to_string(),
            version: "1.0.0".to_string(),
            path: dir.path().to_path_buf(),
        };
        let error = validate_application_resource(
            &application,
            ManifestRuntimeProfile::Otp,
            dir.path(),
            &std::collections::BTreeSet::from(["probe"]),
        )
        .unwrap_err();
        assert!(error.to_string().contains("use profile = \"elixir\""));
    }

    #[test]
    fn minimal_profile_requires_declared_application_dependencies() {
        let dir = cargo_test_tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("ebin")).unwrap();
        std::fs::write(
            dir.path().join("ebin/probe.app"),
            b"{application, probe, [{vsn, \"1.0.0\"}, {applications, [missing_app]}]}.",
        )
        .unwrap();
        let application = ApplicationSection {
            name: "probe".to_string(),
            version: "1.0.0".to_string(),
            path: dir.path().to_path_buf(),
        };
        let error = validate_application_resource(
            &application,
            ManifestRuntimeProfile::Minimal,
            dir.path(),
            &std::collections::BTreeSet::from(["probe"]),
        )
        .unwrap_err();
        assert!(error.to_string().contains("missing_app"));
        assert!(error.to_string().contains("only declared [[applications]]"));
    }

    #[test]
    fn generated_main_compiles_as_a_token_stream() {
        // A cheap guard that the emitted source is at least syntactically valid
        // Rust -- catches a stray brace / quote in the generator before the
        // (unsandboxable) real cargo build would.
        let m = BuildManifest::parse(SAMPLE).unwrap();
        let main = generate_main_rs(
            &m,
            "x86_64-unknown-linux-gnu",
            "aa",
            "bb",
            &MaterializedRuntimeArchives::default(),
            &[],
            Some("cc33"),
        );
        assert!(main.contains("application_bundle_sha256: Some(\"cc33\".to_string())"));
        syn::parse_file(&main).expect("generated main.rs must be valid Rust");
        let toml = generate_cargo_toml(
            &m,
            Path::new("/workspace"),
            Path::new("/workspace/build/dreamvm"),
        );
        toml::from_str::<toml::Value>(&toml).expect("generated Cargo.toml must be valid TOML");
    }

    #[test]
    fn publishes_the_built_binary_to_the_requested_path() {
        let dir = cargo_test_tempdir().expect("tempdir");
        let built = dir.path().join("target/release/dreamvm");
        std::fs::create_dir_all(built.parent().unwrap()).expect("target dir");
        std::fs::write(&built, b"assembled-dreamvm").expect("built binary");
        let output = dir.path().join("dist/bin/dreamvm");

        publish_artifact(&built, &output).expect("publish artifact");

        assert_eq!(
            std::fs::read(output).expect("published binary"),
            b"assembled-dreamvm"
        );
    }

    /// The generated crate must resolve its CLI dependency from a clean Cargo
    /// project before an assembled binary can be built.
    #[test]
    fn the_generated_crate_resolves_with_cargo() {
        let dir = cargo_test_tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("src")).expect("mkdir");
        materialize_runtime_source(dir.path()).expect("extract runtime source bundle");

        // A manifest with NO native crates: the CLI dep alone is what broke.
        let manifest = BuildManifest::parse("[runtime]\nprofile = \"minimal\"\n").unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            generate_cargo_toml(&manifest, dir.path(), dir.path()),
        )
        .expect("write toml");
        std::fs::write(
            dir.path().join("src/main.rs"),
            generate_main_rs(
                &manifest,
                "x86_64-unknown-linux-gnu",
                "",
                "",
                &MaterializedRuntimeArchives::default(),
                &[],
                None,
            ),
        )
        .expect("write main");

        let out = std::process::Command::new("cargo")
            .arg("generate-lockfile")
            .current_dir(dir.path())
            .output()
            .expect("spawn cargo");

        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "the generated crate must resolve; `cargo generate-lockfile` failed:\n{stderr}"
        );
        assert!(
            dir.path().join("Cargo.lock").is_file(),
            "a lockfile must be produced"
        );
    }
}
