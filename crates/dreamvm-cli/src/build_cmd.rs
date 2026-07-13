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

use crate::{EXIT_SUCCESS, EXIT_USAGE};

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
}

/// One production Mix project.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MixProjectSection {
    /// Project directory containing `mix.exs`, relative to the build manifest.
    /// Defaults to the manifest directory.
    #[serde(default = "default_mix_project")]
    pub project: PathBuf,
    /// Mix executable to invoke. A relative path containing a separator is
    /// resolved from the build manifest; a bare name is resolved through PATH.
    /// Defaults to `mix`.
    #[serde(default = "default_mix_tool")]
    pub tool: PathBuf,
}

fn default_mix_project() -> PathBuf {
    PathBuf::from(".")
}

fn default_mix_tool() -> PathBuf {
    PathBuf::from("mix")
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
        match (&self.version, &self.git, &self.path, &self.rev) {
            (Some(v), _, _, _) => format!("{{ version = {} }}", toml_string(v)),
            (None, Some(git), _, Some(rev)) => {
                format!(
                    "{{ git = {}, rev = {} }}",
                    toml_string(git),
                    toml_string(rev)
                )
            }
            (None, Some(git), _, None) => format!("{{ git = {} }}", toml_string(git)),
            (None, None, Some(path), _) => {
                let path = if path.is_absolute() {
                    path.clone()
                } else {
                    manifest_dir.join(path)
                };
                let path = relative_path(generated_dir, &path).unwrap_or(path);
                format!("{{ path = {} }}", toml_string(&path.display().to_string()))
            }
            (None, None, None, _) => String::new(),
        }
    }

    fn rust_name(&self) -> String {
        self.name.replace('-', "_")
    }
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
        let value: toml::Value = toml::from_str(text)?;
        let table = value.as_table().expect("a TOML document is a table");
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
                    if producer.project.as_os_str().is_empty() {
                        return Err(BuildError::BadProducer(
                            "Mix project must not be empty".to_string(),
                        ));
                    }
                    if producer.tool.as_os_str().is_empty() {
                        return Err(BuildError::BadProducer(
                            "Mix tool must not be empty; name the pinned/local Mix executable"
                                .to_string(),
                        ));
                    }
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
        }
        Ok(manifest)
    }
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
    format!(
        "dreamvm-cli = {{ version = \"={}\", path = \".dreamvm/source/dreamvm/crates/dreamvm-cli\", default-features = false, features = [\"unsafe-arena\", \"unsafe-jit\", \"alloc-jemalloc\"{runtime_features}] }}\n",
        cli_version(),
    )
}

fn native_facade_patch() -> String {
    format!(
        "dreamvm-native = {{ version = \"={}\", path = \".dreamvm/source/dreamvm/crates/dreamvm-native\" }}\n",
        cli_version()
    )
}

static EMBEDDED_SOURCE_ZIP: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/embedded_source.zip"));

fn materialize_runtime_source(crate_dir: &Path) -> Result<(), String> {
    materialize_runtime_source_from(crate_dir, EMBEDDED_SOURCE_ZIP)
}

fn materialize_runtime_source_from(crate_dir: &Path, archive_bytes: &[u8]) -> Result<(), String> {
    if archive_bytes.is_empty() {
        return Err(
            "this dreamvm executable was built without the `embedded-source` feature; install a distribution build that includes assembly sources"
                .to_string(),
        );
    }

    let source_dir = crate_dir.join(".dreamvm/source");
    let archive_hash = sha256_hex(archive_bytes);
    let hash_marker = source_dir.join(".bundle-sha256");
    if std::fs::read_to_string(&hash_marker).is_ok_and(|existing| existing.trim() == archive_hash) {
        return Ok(());
    }
    if source_dir.exists() {
        std::fs::remove_dir_all(&source_dir).map_err(|error| {
            format!(
                "cannot replace bundled source directory {}: {error}",
                source_dir.display()
            )
        })?;
    }
    std::fs::create_dir_all(&source_dir).map_err(|error| {
        format!(
            "cannot create bundled source directory {}: {error}",
            source_dir.display()
        )
    })?;

    let cursor = std::io::Cursor::new(archive_bytes);
    let mut archive = zip::ZipArchive::new(cursor)
        .map_err(|error| format!("invalid embedded source archive: {error}"))?;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| format!("cannot read embedded source entry {index}: {error}"))?;
        let relative = entry
            .enclosed_name()
            .ok_or_else(|| format!("unsafe path in embedded source archive: {}", entry.name()))?;
        let output = source_dir.join(relative);
        if entry.is_dir() {
            std::fs::create_dir_all(&output)
                .map_err(|error| format!("cannot create {}: {error}", output.display()))?;
            continue;
        }
        if let Some(parent) = output.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
        let mut file = std::fs::File::create(&output)
            .map_err(|error| format!("cannot create {}: {error}", output.display()))?;
        std::io::copy(&mut entry, &mut file)
            .map_err(|error| format!("cannot extract {}: {error}", output.display()))?;
    }
    std::fs::write(&hash_marker, format!("{archive_hash}\n"))
        .map_err(|error| format!("cannot write {}: {error}", hash_marker.display()))?;
    Ok(())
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
    let facade_patch = native_facade_patch();
    format!(
        "# GENERATED by `dreamvm build` -- do not edit.\n\
         # Regenerate from dream.build.toml. See docs/rust-interop/07-assembly.md.\n\
         [workspace]\n\
         exclude = [\".dreamvm/source/dreamvm\", \".dreamvm/source/erly\"]\n\
         \n\
         [package]\n\
         name = \"dreamvm-assembled\"\n\
         version = \"0.0.0\"\n\
         edition = \"2024\"\n\
         publish = false\n\
         \n\
         [[bin]]\n\
         name = \"dreamvm\"\n\
         path = \"src/main.rs\"\n\
         \n\
         [dependencies]\n\
         {deps}\n\
         # Until DREAM's crates are published, external native crates resolve\n\
         # the public facade from the same compilation bundle as the CLI.\n\
         [patch.crates-io]\n\
         {facade_patch}\n\
         # The native panic contract rides unwinding (05-lifecycle.md); pinned\n\
         # explicitly so a workspace-inherited `panic = \"abort\"` cannot apply.\n\
         [profile.release]\n\
         panic = \"unwind\"\n"
    )
}

/// Generate `src/main.rs` for the thin bin crate: the `use <crate> as _;` link
/// lines, the `register_build_info` stamp, and the delegation to
/// `dreamvm_cli::run()`.
///
/// `manifest_sha256` / `lockfile_sha256` are computed by the orchestrator after
/// the lockfile is resolved and threaded in here so the running binary reports
/// its own provenance.
pub fn generate_main_rs(
    manifest: &BuildManifest,
    manifest_sha256: &str,
    lockfile_sha256: &str,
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
            "        dreamvm_cli::NativeCrate {{ name: {:?}.to_string(), source: {:?}.to_string() }},\n",
            entry.name,
            entry.source_label()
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
        "{applications};\n    let bundle = dreamvm_cli::compiled_runtime_bundle(\n        dreamvm_cli::RuntimeProfile::{profile},\n        applications,\n    ).expect(\"generated runtime profile must match compiled archives\");\n    dreamvm_cli::run_with_bundle(bundle)"
    );
    let application_bundle_sha256 = match application_bundle_sha256 {
        Some(digest) => format!("Some({digest:?}.to_string())"),
        None => "None".to_string(),
    };
    let mut application_build_info = String::new();
    for application in application_provenance {
        application_build_info.push_str(&format!(
            "            dreamvm_cli::ApplicationBuildInfo {{ name: {:?}.to_string(), version: {:?}.to_string(), sha256: {:?}.to_string() }},\n",
            application.name, application.version, application.sha256
        ));
    }

    format!(
        "//! GENERATED by `dreamvm build` -- do not edit.\n\
         //! Regenerate from dream.build.toml. See docs/rust-interop/07-assembly.md.\n\
         \n\
         {uses}\n\
         fn main() -> std::process::ExitCode {{\n\
         \x20   dreamvm_cli::register_build_info(dreamvm_cli::BuildInfo {{\n\
         \x20       runtime_profile: {runtime_profile:?}.to_string(),\n\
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

// ---------------------------------------------------------------------------
// The subcommand (orchestration -- IO + cargo shell-out)
// ---------------------------------------------------------------------------

/// `dreamvm build` arguments.
#[derive(Debug, clap::Args)]
pub struct BuildArgs {
    /// The build manifest. Default: `dream.build.toml` in the current
    /// directory.
    #[arg(
        long = "manifest",
        value_name = "FILE",
        default_value = "dream.build.toml"
    )]
    manifest: PathBuf,
    /// Leave the generated bin crate on disk at DIR instead of a temp dir (the
    /// `--eject` escape hatch: a hand-maintained bin crate is ejected output,
    /// not a second mechanism).
    #[arg(long = "eject", value_name = "DIR")]
    eject: Option<PathBuf>,
    /// Copy the assembled release binary to FILE. By default it is written as
    /// `dreamvm` beside the build manifest.
    #[arg(long = "output", value_name = "FILE")]
    output: Option<PathBuf>,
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

    match generate_and_build(
        &manifest,
        &manifest_bytes,
        args.eject.as_deref(),
        &args.manifest,
        args.output.as_deref(),
    ) {
        Ok(()) => ExitCode::from(EXIT_SUCCESS),
        Err(code) => ExitCode::from(code),
    }
}

/// Emit the crate, resolve the lockfile, re-emit `main.rs` with the hashes, run
/// the release build, and commit the lockfile beside the manifest.
///
/// The cargo shell-outs are the non-thin-generator's only privilege: it never
/// links cargo, it drives it. Returns the exit code to surface on failure.
fn generate_and_build(
    manifest: &BuildManifest,
    manifest_bytes: &[u8],
    eject: Option<&Path>,
    manifest_path: &Path,
    output: Option<&Path>,
) -> Result<(), u8> {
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
    let mut effective_manifest = manifest.clone();
    let produced = run_application_producers(manifest, &manifest_dir).map_err(|error| {
        eprintln!("dreamvm build: {error}");
        EXIT_BUILD_FAILED
    })?;
    effective_manifest
        .applications
        .extend(produced.applications.iter().cloned());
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

    let crate_dir = match resolve_crate_dir(eject) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("dreamvm build: {e}");
            return Err(EXIT_BUILD_FAILED);
        }
    };
    let src_dir = crate_dir.path().join("src");
    if let Err(e) = std::fs::create_dir_all(&src_dir) {
        eprintln!("dreamvm build: cannot create {}: {e}", src_dir.display());
        return Err(EXIT_BUILD_FAILED);
    }
    if let Err(error) = materialize_runtime_source(crate_dir.path()) {
        eprintln!("dreamvm build: cannot prepare distributable runtime sources: {error}");
        return Err(EXIT_BUILD_FAILED);
    }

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
    let cargo_toml = generate_cargo_toml(&effective_manifest, &manifest_dir, &generated_dir);
    write_file(&crate_dir.path().join("Cargo.toml"), cargo_toml.as_bytes())?;

    // Phase 1: a placeholder main so `cargo generate-lockfile` can resolve.
    let manifest_sha = sha256_hex(manifest_bytes);
    let placeholder = generate_main_rs(
        &effective_manifest,
        &manifest_sha,
        "pending",
        &application_bundle.applications,
        application_bundle.bundle_sha256.as_deref(),
    );
    write_file(&src_dir.join("main.rs"), placeholder.as_bytes())?;

    let committed_lock = manifest_path.with_file_name("dream.build.lock");
    let bundled_lock = crate_dir.path().join(".dreamvm/source/dreamvm/Cargo.lock");
    if let Ok(seed_lock) = std::fs::read(&committed_lock).or_else(|_| std::fs::read(&bundled_lock))
    {
        write_file(&crate_dir.path().join("Cargo.lock"), &seed_lock)?;
    }
    // `cargo fetch` resolves and writes the lock while preserving compatible
    // versions from the seed. `cargo generate-lockfile` would discard the seed
    // and silently upgrade the distribution's pinned dependency graph.
    run_cargo(crate_dir.path(), &["fetch"])?;

    // Commit the resolved lockfile beside the manifest and hash it.
    let lockfile_src = crate_dir.path().join("Cargo.lock");
    let lockfile_bytes = match std::fs::read(&lockfile_src) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("dreamvm build: cargo produced no Cargo.lock: {e}");
            return Err(EXIT_BUILD_FAILED);
        }
    };
    write_file(&committed_lock, &lockfile_bytes)?;
    let lockfile_sha = sha256_hex(&lockfile_bytes);

    // Phase 2: re-emit main.rs with both hashes now known, then build.
    let stamped = generate_main_rs(
        &effective_manifest,
        &manifest_sha,
        &lockfile_sha,
        &application_bundle.applications,
        application_bundle.bundle_sha256.as_deref(),
    );
    write_file(&src_dir.join("main.rs"), stamped.as_bytes())?;

    // Pin the generated crate's target directory so a caller-level
    // CARGO_TARGET_DIR cannot move the artifact away from the path below.
    run_cargo(
        crate_dir.path(),
        &["build", "--release", "--target-dir", "target"],
    )?;

    let built_binary = crate_dir.path().join("target/release/dreamvm");
    let output = output
        .map(Path::to_path_buf)
        .unwrap_or_else(|| manifest_output_path(manifest_path));
    publish_artifact(&built_binary, &output)?;

    // Tier-A lint warn hook (E6, docs/rust-interop/13-lints.md): scan each
    // named native crate's source for the footgun catalog. Warn-only and
    // best-effort -- a metadata/scan failure never fails a build that compiled.
    let native_srcs = locate_native_sources(crate_dir.path(), &effective_manifest);
    crate::lint_cmd::build_warn_scan(&native_srcs);

    eprintln!(
        "dreamvm build: ok -- {} native crate(s), binary written to {}, lockfile committed to {}",
        manifest.native.crates.len(),
        output.display(),
        committed_lock.display()
    );
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProducerCommand {
    program: PathBuf,
    args: Vec<std::ffi::OsString>,
    current_dir: PathBuf,
    env: std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
    env_remove: Vec<std::ffi::OsString>,
}

struct ProducedApplicationGraph {
    applications: Vec<ApplicationSection>,
    _normalized_roots: Option<tempfile::TempDir>,
}

impl ProducerCommand {
    fn mix(program: PathBuf, project: &Path, args: &[&str]) -> Self {
        Self {
            program,
            args: args.iter().map(std::ffi::OsString::from).collect(),
            current_dir: project.to_path_buf(),
            env: [(
                std::ffi::OsString::from("MIX_ENV"),
                std::ffi::OsString::from("prod"),
            )]
            .into_iter()
            .collect(),
            env_remove: vec![std::ffi::OsString::from("MIX_BUILD_PATH")],
        }
    }

    fn label(&self) -> String {
        let args = self
            .args
            .iter()
            .map(|arg| arg.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");
        format!("{} {args}", self.program.display())
    }
}

fn run_application_producers(
    manifest: &BuildManifest,
    manifest_dir: &Path,
) -> Result<ProducedApplicationGraph, BuildError> {
    let normalized_roots = (!manifest.beam_projects.is_empty())
        .then(tempfile::tempdir)
        .transpose()
        .map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot create temporary normalized application roots: {error}"
            ))
        })?;
    let mut applications = Vec::new();
    for (index, producer) in manifest.beam_projects.iter().enumerate() {
        match producer {
            BeamProjectSection::Mix(producer) => {
                let staging = normalized_roots
                    .as_ref()
                    .expect("non-empty producer list has staging")
                    .path()
                    .join(index.to_string());
                applications.extend(run_mix_producer(producer, manifest_dir, &staging)?);
            }
        }
    }
    Ok(ProducedApplicationGraph {
        applications,
        _normalized_roots: normalized_roots,
    })
}

fn run_mix_producer(
    producer: &MixProjectSection,
    manifest_dir: &Path,
    normalized_root: &Path,
) -> Result<Vec<ApplicationSection>, BuildError> {
    let project = resolve_manifest_path(manifest_dir, &producer.project);
    let project = std::fs::canonicalize(&project).map_err(|error| {
        BuildError::BadProducer(format!(
            "cannot resolve Mix project {}: {error}",
            project.display()
        ))
    })?;
    if !project.join("mix.exs").is_file() {
        return Err(BuildError::BadProducer(format!(
            "Mix project {} has no mix.exs",
            project.display()
        )));
    }
    let tool = resolve_mix_tool(manifest_dir, &producer.tool);
    let lock_path = project.join("mix.lock");
    let lock_before = read_optional_file(&lock_path).map_err(|error| {
        BuildError::BadProducer(format!("cannot read {}: {error}", lock_path.display()))
    })?;
    let has_dependencies = mix_project_has_dependencies(&tool, &project)?;
    if lock_before.is_some() {
        validate_git_lock_state(&project, &lock_path)?;
    } else if has_dependencies {
        return Err(BuildError::BadProducer(format!(
            "Mix project {} declares dependencies but has no {}; run the pinned Mix dependency resolution deliberately, review the result, and commit mix.lock",
            project.display(),
            lock_path.display()
        )));
    }

    if has_dependencies {
        let deps = ProducerCommand::mix(tool.clone(), &project, &["deps.get", "--check-locked"]);
        let deps_result = run_producer_command(&deps);
        ensure_lock_unchanged(&lock_path, lock_before.as_deref())?;
        deps_result?;
    }

    let compile = ProducerCommand::mix(tool, &project, &["compile"]);
    let compile_result = run_producer_command(&compile);
    ensure_lock_unchanged(&lock_path, lock_before.as_deref())?;
    compile_result?;

    discover_mix_applications(&project, normalized_root)
}

fn resolve_manifest_path(manifest_dir: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        manifest_dir.join(path)
    }
}

fn resolve_mix_tool(manifest_dir: &Path, tool: &Path) -> PathBuf {
    if tool.is_absolute() || tool.components().count() == 1 {
        tool.to_path_buf()
    } else {
        manifest_dir.join(tool)
    }
}

fn read_optional_file(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn ensure_lock_unchanged(path: &Path, before: Option<&[u8]>) -> Result<(), BuildError> {
    let after = read_optional_file(path).map_err(|error| {
        BuildError::BadProducer(format!("cannot re-read {}: {error}", path.display()))
    })?;
    if after.as_deref() != before {
        return Err(BuildError::BadProducer(format!(
            "Mix changed {}; restore and commit the lock, then rebuild",
            path.display()
        )));
    }
    Ok(())
}

fn validate_git_lock_state(project: &Path, lock_path: &Path) -> Result<(), BuildError> {
    let root = std::process::Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(project)
        .output();
    let Ok(root) = root else {
        return Ok(());
    };
    if !root.status.success() {
        return Ok(());
    }
    let root = PathBuf::from(String::from_utf8_lossy(&root.stdout).trim());
    let relative = lock_path.strip_prefix(&root).map_err(|_| {
        BuildError::BadProducer(format!(
            "{} is outside the Mix project's Git worktree",
            lock_path.display()
        ))
    })?;
    let tracked = std::process::Command::new("git")
        .args(["ls-files", "--error-unmatch", "--"])
        .arg(relative)
        .current_dir(&root)
        .output()
        .map_err(|error| BuildError::BadProducer(format!("cannot inspect mix.lock: {error}")))?;
    if !tracked.status.success() {
        return Err(BuildError::BadProducer(format!(
            "{} is not committed; dependency-bearing Mix projects must commit their lock",
            lock_path.display()
        )));
    }
    for cached in [false, true] {
        let mut command = std::process::Command::new("git");
        command.arg("diff");
        if cached {
            command.arg("--cached");
        }
        let status = command
            .args(["--quiet", "--"])
            .arg(relative)
            .current_dir(&root)
            .status()
            .map_err(|error| {
                BuildError::BadProducer(format!("cannot inspect mix.lock: {error}"))
            })?;
        if !status.success() {
            return Err(BuildError::BadProducer(format!(
                "{} has uncommitted changes; commit or restore it before assembly",
                lock_path.display()
            )));
        }
    }
    Ok(())
}

fn run_producer_command(command: &ProducerCommand) -> Result<(), BuildError> {
    let output = execute_producer_command(command)?;
    if output.status.success() {
        std::io::Write::write_all(&mut std::io::stdout(), &output.stdout).ok();
        std::io::Write::write_all(&mut std::io::stderr(), &output.stderr).ok();
        return Ok(());
    }
    Err(producer_command_failure(command, &output))
}

fn execute_producer_command(command: &ProducerCommand) -> Result<std::process::Output, BuildError> {
    let mut child = std::process::Command::new(&command.program);
    child
        .args(&command.args)
        .current_dir(&command.current_dir)
        .envs(&command.env);
    for name in &command.env_remove {
        child.env_remove(name);
    }
    child.output().map_err(|error| {
        let hint = if error.kind() == std::io::ErrorKind::NotFound {
            "; install the pinned Elixir/Mix toolchain or set `tool` to its executable"
        } else {
            ""
        };
        BuildError::BadProducer(format!(
            "cannot run `{}` in {}: {error}{hint}",
            command.label(),
            command.current_dir.display()
        ))
    })
}

fn producer_command_failure(
    command: &ProducerCommand,
    output: &std::process::Output,
) -> BuildError {
    BuildError::BadProducer(format!(
        "`{}` failed with {}\nstdout:\n{}\nstderr:\n{}",
        command.label(),
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ))
}

fn mix_project_has_dependencies(tool: &Path, project: &Path) -> Result<bool, BuildError> {
    let command = ProducerCommand::mix(tool.to_path_buf(), project, &["deps", "--all"]);
    let output = execute_producer_command(&command)?;
    let has_dependencies = mix_deps_output_has_entries(&output.stdout);
    if has_dependencies {
        return Ok(true);
    }
    if !output.status.success() {
        return Err(producer_command_failure(&command, &output));
    }
    Ok(false)
}

fn mix_deps_output_has_entries(stdout: &[u8]) -> bool {
    String::from_utf8_lossy(stdout)
        .lines()
        .any(|line| line.trim_start().starts_with("* "))
}

fn discover_mix_applications(
    project: &Path,
    normalized_root: &Path,
) -> Result<Vec<ApplicationSection>, BuildError> {
    let lib = project.join("_build/prod/lib");
    let entries = std::fs::read_dir(&lib).map_err(|error| {
        BuildError::BadProducer(format!(
            "Mix produced no application graph at {}: {error}",
            lib.display()
        ))
    })?;
    let mut roots = entries.collect::<Result<Vec<_>, _>>().map_err(|error| {
        BuildError::BadProducer(format!("cannot inspect {}: {error}", lib.display()))
    })?;
    roots.sort_by_key(std::fs::DirEntry::file_name);
    let mut applications = Vec::with_capacity(roots.len());
    for entry in roots {
        if !entry
            .file_type()
            .map_err(|error| {
                BuildError::BadProducer(format!(
                    "cannot inspect {}: {error}",
                    entry.path().display()
                ))
            })?
            .is_dir()
        {
            return Err(BuildError::BadProducer(format!(
                "unexpected non-directory in Mix application graph: {}",
                entry.path().display()
            )));
        }
        applications.push(discover_mix_application(&entry.path(), normalized_root)?);
    }
    if applications.is_empty() {
        return Err(BuildError::BadProducer(format!(
            "Mix application graph {} is empty",
            lib.display()
        )));
    }
    Ok(applications)
}

fn discover_mix_application(
    root: &Path,
    normalized_root: &Path,
) -> Result<ApplicationSection, BuildError> {
    validate_mix_application_layout(root)?;
    let ebin = root.join("ebin");
    if !ebin.is_dir() {
        return Err(BuildError::BadProducer(format!(
            "Mix application {} has no ebin directory",
            root.display()
        )));
    }
    let mut app_resources = std::fs::read_dir(&ebin)
        .map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", ebin.display()))
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", ebin.display()))
        })?;
    app_resources.retain(|entry| {
        entry
            .path()
            .extension()
            .is_some_and(|extension| extension == "app")
    });
    app_resources.sort_by_key(std::fs::DirEntry::file_name);
    if app_resources.len() != 1 {
        return Err(BuildError::BadProducer(format!(
            "Mix application {} must contain exactly one ebin/*.app resource; found {}",
            root.display(),
            app_resources.len()
        )));
    }
    let resource_path = app_resources[0].path();
    let bytes = read_bounded_file(
        &resource_path,
        dreamvm_code_server::MAX_APP_RESOURCE_BYTES as u64,
        ".app resource limit",
    )
    .map_err(|error| {
        BuildError::BadProducer(format!("cannot read {}: {error}", resource_path.display()))
    })?;
    let resource = erly_app_resource::from_source_bytes(&bytes).map_err(|error| {
        BuildError::BadProducer(format!("{}: {error}", resource_path.display()))
    })?;
    let version = match resource.vsn {
        Some(erly_app_resource::Vsn::Literal(version)) => version,
        _ => {
            return Err(BuildError::BadProducer(format!(
                "{} must contain a literal version",
                resource_path.display()
            )));
        }
    };
    let name = resource.name.as_str().to_string();
    if root.file_name().and_then(|value| value.to_str()) != Some(name.as_str()) {
        return Err(BuildError::BadProducer(format!(
            "Mix output directory {} does not match .app identity {name:?}",
            root.display()
        )));
    }
    let has_beam = std::fs::read_dir(&ebin)
        .map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", ebin.display()))
        })?
        .filter_map(Result::ok)
        .any(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "beam")
        });
    if !has_beam {
        return Err(BuildError::BadProducer(format!(
            "Mix application {name:?} has no compiled ebin/*.beam output"
        )));
    }
    let normalized = normalized_root.join(&name);
    normalize_mix_application(root, &normalized)?;
    Ok(ApplicationSection {
        name,
        version,
        path: normalized,
    })
}

fn validate_mix_application_layout(root: &Path) -> Result<(), BuildError> {
    let entries = std::fs::read_dir(root).map_err(|error| {
        BuildError::BadProducer(format!("cannot inspect {}: {error}", root.display()))
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", root.display()))
        })?;
        let name = entry.file_name();
        if name != "ebin"
            && name != "priv"
            && name != "consolidated"
            && name != ".mix"
            && name != "src"
            && name != "include"
            && name != "mix.rebar.config"
        {
            return Err(BuildError::BadProducer(format!(
                "Mix application {} contains unsupported output {}; only complete ebin/ and priv/ trees can be bundled",
                root.display(),
                entry.path().display()
            )));
        }
    }
    reject_unsupported_native_assets(root, &root.join("ebin"))?;
    let consolidated = root.join("consolidated");
    if consolidated.exists() {
        reject_unsupported_native_assets(root, &consolidated)?;
    }
    let priv_dir = root.join("priv");
    if priv_dir.exists() {
        let canonical_priv = std::fs::canonicalize(&priv_dir).map_err(|error| {
            BuildError::BadProducer(format!("cannot resolve {}: {error}", priv_dir.display()))
        })?;
        reject_unsupported_native_assets(&canonical_priv, &canonical_priv)?;
    }
    Ok(())
}

fn normalize_mix_application(root: &Path, normalized: &Path) -> Result<(), BuildError> {
    let ebin = normalized.join("ebin");
    std::fs::create_dir_all(&ebin).map_err(|error| {
        BuildError::BadProducer(format!("cannot create {}: {error}", ebin.display()))
    })?;
    copy_mix_tree(&root.join("ebin"), &ebin)?;
    let consolidated = root.join("consolidated");
    if consolidated.is_dir() {
        copy_mix_consolidated(&consolidated, &ebin)?;
    }
    let priv_dir = root.join("priv");
    if priv_dir.exists() {
        let canonical_priv = std::fs::canonicalize(&priv_dir).map_err(|error| {
            BuildError::BadProducer(format!("cannot resolve {}: {error}", priv_dir.display()))
        })?;
        copy_mix_tree(&canonical_priv, &normalized.join("priv"))?;
    }
    Ok(())
}

fn copy_mix_consolidated(source: &Path, ebin: &Path) -> Result<(), BuildError> {
    let mut entries = std::fs::read_dir(source)
        .map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", source.display()))
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", source.display()))
        })?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let file_type = entry.file_type().map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot inspect {}: {error}",
                entry.path().display()
            ))
        })?;
        if !file_type.is_file()
            || entry.path().extension().and_then(|value| value.to_str()) != Some("beam")
        {
            return Err(BuildError::BadProducer(format!(
                "Mix consolidated output must contain only .beam files: {}",
                entry.path().display()
            )));
        }
        let destination = ebin.join(entry.file_name());
        if destination.exists() {
            return Err(BuildError::BadProducer(format!(
                "Mix application output would create duplicate normalized path {}",
                destination.display()
            )));
        }
        std::fs::copy(entry.path(), &destination).map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot normalize consolidated module {} to {}: {error}",
                entry.path().display(),
                destination.display()
            ))
        })?;
    }
    Ok(())
}

fn copy_mix_tree(source: &Path, destination: &Path) -> Result<(), BuildError> {
    std::fs::create_dir_all(destination).map_err(|error| {
        BuildError::BadProducer(format!("cannot create {}: {error}", destination.display()))
    })?;
    let mut entries = std::fs::read_dir(source)
        .map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", source.display()))
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", source.display()))
        })?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let file_type = entry.file_type().map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot inspect {}: {error}",
                entry.path().display()
            ))
        })?;
        if file_type.is_symlink() {
            return Err(BuildError::BadProducer(format!(
                "Mix application contains an internal symbolic link, which cannot be normalized safely: {}",
                entry.path().display()
            )));
        }
        let target = destination.join(entry.file_name());
        if file_type.is_dir() {
            copy_mix_tree(&entry.path(), &target)?;
            continue;
        }
        if !file_type.is_file() {
            return Err(BuildError::BadProducer(format!(
                "Mix application contains an unsupported filesystem entry: {}",
                entry.path().display()
            )));
        }
        if target.exists() {
            return Err(BuildError::BadProducer(format!(
                "Mix application output would create duplicate normalized path {}",
                target.display()
            )));
        }
        std::fs::copy(entry.path(), &target).map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot normalize {} to {}: {error}",
                entry.path().display(),
                target.display()
            ))
        })?;
    }
    Ok(())
}

fn reject_unsupported_native_assets(root: &Path, directory: &Path) -> Result<(), BuildError> {
    if !directory.exists() {
        return Ok(());
    }
    for entry in std::fs::read_dir(directory).map_err(|error| {
        BuildError::BadProducer(format!("cannot inspect {}: {error}", directory.display()))
    })? {
        let entry = entry.map_err(|error| {
            BuildError::BadProducer(format!("cannot inspect {}: {error}", directory.display()))
        })?;
        let file_type = entry.file_type().map_err(|error| {
            BuildError::BadProducer(format!(
                "cannot inspect {}: {error}",
                entry.path().display()
            ))
        })?;
        if file_type.is_symlink() {
            return Err(BuildError::BadProducer(format!(
                "Mix application contains a symbolic link, which is not a normalized bundle input: {}",
                entry.path().display()
            )));
        }
        if file_type.is_dir() {
            reject_unsupported_native_assets(root, &entry.path())?;
            continue;
        }
        if !file_type.is_file() {
            return Err(BuildError::BadProducer(format!(
                "Mix application contains an unsupported filesystem entry: {}",
                entry.path().display()
            )));
        }
        let extension = entry
            .path()
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let native_extension = matches!(
            extension.as_str(),
            "so" | "dylib" | "dll" | "exe" | "a" | "o"
        );
        #[cfg(unix)]
        let executable = {
            use std::os::unix::fs::PermissionsExt;
            entry
                .metadata()
                .map_err(|error| {
                    BuildError::BadProducer(format!(
                        "cannot inspect {}: {error}",
                        entry.path().display()
                    ))
                })?
                .permissions()
                .mode()
                & 0o111
                != 0
        };
        #[cfg(not(unix))]
        let executable = false;
        let relative = entry
            .path()
            .strip_prefix(root)
            .unwrap_or(&entry.path())
            .to_path_buf();
        if native_extension || (executable && relative.starts_with("priv")) {
            return Err(BuildError::BadProducer(format!(
                "Mix application contains unsupported native asset or executable port {}",
                entry.path().display()
            )));
        }
    }
    Ok(())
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
    if manifest.applications.is_empty() {
        return Ok(MaterializedApplicationBundle::default());
    }
    let destination_dir = crate_dir.join(".dreamvm/applications");
    std::fs::create_dir_all(&destination_dir).map_err(|error| {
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
        let bytes = pack_application(application, &canonical_root).map_err(|error| {
            BuildError::BadApplication(format!("cannot pack {}: {error}", canonical_root.display()))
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
        std::fs::write(&destination, bytes).map_err(|error| {
            BuildError::BadApplication(format!("cannot write {}: {error}", destination.display()))
        })?;
        applications.push(dreamvm_resources::ApplicationBuildInfo {
            name: application.name.clone(),
            version: application.version.clone(),
            sha256: digest,
        });
    }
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

fn pack_application(application: &ApplicationSection, root: &Path) -> std::io::Result<Vec<u8>> {
    let mut files = std::collections::BTreeMap::<String, Vec<u8>>::new();
    let mut total_bytes = 0_u64;
    collect_application_tree(root, &root.join("ebin"), &mut files, &mut total_bytes)?;
    let priv_dir = root.join("priv");
    if priv_dir.is_dir() {
        collect_application_tree(root, &priv_dir, &mut files, &mut total_bytes)?;
    }

    let mut index = format!(
        "{}\nname={}\nversion={}\n",
        dreamvm_code_server::APPLICATION_INDEX_HEADER,
        application.name,
        application.version
    );
    for (path, bytes) in &files {
        index.push_str(&format!(
            "file={}\t{}\t{:o}\t{}\n",
            path,
            bytes.len(),
            dreamvm_code_server::APPLICATION_FILE_MODE,
            sha256_hex(bytes)
        ));
    }
    let index = index.into_bytes();
    enforce_application_file_size(".dreamvm/index", index.len() as u64)?;
    total_bytes = total_bytes.checked_add(index.len() as u64).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "application payload aggregate size overflow",
        )
    })?;
    if total_bytes > dreamvm_code_server::MAX_APPLICATION_TOTAL_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "application payload is {total_bytes} uncompressed bytes; limit is {} bytes",
                dreamvm_code_server::MAX_APPLICATION_TOTAL_BYTES
            ),
        ));
    }
    files.insert(".dreamvm/index".to_string(), index);

    let mut output = Vec::new();
    {
        let mut archive = zip::ZipWriter::new(std::io::Cursor::new(&mut output));
        let options = zip::write::FileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .last_modified_time(zip::DateTime::default())
            .unix_permissions(dreamvm_code_server::APPLICATION_FILE_MODE);
        for (path, bytes) in files {
            archive.start_file(path, options)?;
            std::io::Write::write_all(&mut archive, &bytes)?;
        }
        archive.finish()?;
    }
    Ok(output)
}

fn collect_application_tree(
    root: &Path,
    directory: &Path,
    files: &mut std::collections::BTreeMap<String, Vec<u8>>,
    total_bytes: &mut u64,
) -> std::io::Result<()> {
    if !directory.is_dir() {
        return Ok(());
    }
    let mut entries: Vec<_> = std::fs::read_dir(directory)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let file_type = entry.file_type()?;
        let path = entry.path();
        if file_type.is_symlink() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "symbolic link is not a normalized bundle input: {}",
                    path.display()
                ),
            ));
        }
        if file_type.is_dir() {
            collect_application_tree(root, &path, files, total_bytes)?;
        } else if file_type.is_file() {
            let relative = path
                .strip_prefix(root)
                .expect("collected application file is below its root")
                .to_string_lossy()
                .replace('\\', "/");
            if files.len() + 1 >= dreamvm_code_server::MAX_APPLICATION_FILES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "application payload has too many files; limit is {} including .dreamvm/index",
                        dreamvm_code_server::MAX_APPLICATION_FILES
                    ),
                ));
            }
            let (limit, limit_name) = if relative.ends_with(".app") {
                (
                    dreamvm_code_server::MAX_APP_RESOURCE_BYTES as u64,
                    ".app resource limit",
                )
            } else {
                (
                    dreamvm_code_server::MAX_APPLICATION_FILE_BYTES,
                    "per-file limit",
                )
            };
            let bytes = read_bounded_file(&path, limit, limit_name)?;
            let actual_size = bytes.len() as u64;
            *total_bytes = total_bytes.checked_add(actual_size).ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "application payload aggregate size overflow",
                )
            })?;
            if *total_bytes > dreamvm_code_server::MAX_APPLICATION_TOTAL_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "application payload exceeds the {} byte uncompressed limit at {relative:?}",
                        dreamvm_code_server::MAX_APPLICATION_TOTAL_BYTES
                    ),
                ));
            }
            if files.insert(relative.clone(), bytes).is_some() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("duplicate application path: {relative}"),
                ));
            }
        }
    }
    Ok(())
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

fn enforce_application_file_size(path: &str, size: u64) -> std::io::Result<()> {
    if size > dreamvm_code_server::MAX_APPLICATION_FILE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "application file {path:?} is {size} bytes; per-file limit is {} bytes",
                dreamvm_code_server::MAX_APPLICATION_FILE_BYTES
            ),
        ));
    }
    Ok(())
}

fn manifest_output_path(manifest_path: &Path) -> PathBuf {
    manifest_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join("dreamvm")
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

/// A generated-crate directory: either a caller-owned `--eject` path or a
/// self-cleaning temp dir.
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

fn resolve_crate_dir(eject: Option<&Path>) -> std::io::Result<CrateDir> {
    match eject {
        Some(dir) => {
            std::fs::create_dir_all(dir)?;
            Ok(CrateDir::Ejected(dir.to_path_buf()))
        }
        None => Ok(CrateDir::Temp(tempfile::tempdir()?)),
    }
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), u8> {
    std::fs::write(path, bytes).map_err(|e| {
        eprintln!("dreamvm build: cannot write {}: {e}", path.display());
        EXIT_BUILD_FAILED
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
        [runtime]
        profile = "elixir"

        [native]
        crates = [
          { name = "ex_tokenize_native", version = "1.3.0" },
          { name = "acme_hsm", git = "https://example.com/acme_hsm.git", rev = "abc123" },
        ]
    "#;

    #[test]
    fn manifest_parses_both_source_shapes() {
        let m = BuildManifest::parse(SAMPLE).expect("parses");
        assert_eq!(m.runtime.profile, ManifestRuntimeProfile::Elixir);
        assert_eq!(m.native.crates.len(), 2);
        assert_eq!(m.native.crates[0].name, "ex_tokenize_native");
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
    fn manifest_parses_an_explicit_mix_producer() {
        let common = BuildManifest::parse(
            "[runtime]\nprofile = \"elixir\"\n[[beam_projects]]\nkind = \"mix\"\n",
        )
        .unwrap();
        assert_eq!(
            common.beam_projects,
            vec![BeamProjectSection::Mix(MixProjectSection {
                project: PathBuf::from("."),
                tool: PathBuf::from("mix"),
            })]
        );

        let manifest = BuildManifest::parse(
            "[runtime]\nprofile = \"elixir\"\n[[beam_projects]]\nkind = \"mix\"\nproject = \".\"\ntool = \".mise/shims/mix\"\n",
        )
        .unwrap();
        assert_eq!(
            manifest.beam_projects,
            vec![BeamProjectSection::Mix(MixProjectSection {
                project: PathBuf::from("."),
                tool: PathBuf::from(".mise/shims/mix"),
            })]
        );

        let error = BuildManifest::parse(
            "[runtime]\nprofile = \"elixir\"\n[[beam_projects]]\nkind = \"mix\"\nproject = \".\"\ntool = \"\"\n",
        )
        .unwrap_err();
        assert!(error.to_string().contains("Mix tool must not be empty"));
    }

    #[test]
    fn mix_command_plan_is_structured_and_forces_production() {
        let command = ProducerCommand::mix(
            PathBuf::from("/opt/pinned/bin/mix"),
            Path::new("/srv/ledger"),
            &["deps.get", "--check-locked"],
        );
        assert_eq!(command.program, Path::new("/opt/pinned/bin/mix"));
        assert_eq!(
            command.args,
            ["deps.get", "--check-locked"].map(std::ffi::OsString::from)
        );
        assert_eq!(command.current_dir, Path::new("/srv/ledger"));
        assert_eq!(
            command.env.get(std::ffi::OsStr::new("MIX_ENV")),
            Some(&std::ffi::OsString::from("prod"))
        );
        assert_eq!(
            command.env_remove,
            vec![std::ffi::OsString::from("MIX_BUILD_PATH")]
        );

        let compile =
            ProducerCommand::mix(PathBuf::from("mix"), Path::new("/srv/ledger"), &["compile"]);
        assert_eq!(compile.args, ["compile"].map(std::ffi::OsString::from));
        assert!(mix_deps_output_has_entries(
            b"* telemetry 1.4.1 (Hex package)\n"
        ));
        assert!(!mix_deps_output_has_entries(b""));
    }

    #[test]
    fn mix_discovery_is_deterministic_and_uses_app_identity() {
        let project = tempfile::tempdir().unwrap();
        let normalized = tempfile::tempdir().unwrap();
        for (name, version) in [("zebra", "2.0.0"), ("ant", "1.0.0")] {
            let ebin = project
                .path()
                .join("_build/prod/lib")
                .join(name)
                .join("ebin");
            std::fs::create_dir_all(&ebin).unwrap();
            std::fs::write(
                ebin.join(format!("{name}.app")),
                format!(
                    "{{application, {name}, [{{vsn, \"{version}\"}}, {{modules, [{name}]}}]}}."
                ),
            )
            .unwrap();
            std::fs::write(ebin.join(format!("{name}.beam")), b"FOR1fixture").unwrap();
        }
        let consolidated = project.path().join("_build/prod/lib/ant/consolidated");
        std::fs::create_dir_all(&consolidated).unwrap();
        std::fs::write(consolidated.join("Elixir.Protocol.beam"), b"FOR1protocol").unwrap();
        let applications = discover_mix_applications(project.path(), normalized.path()).unwrap();
        assert_eq!(
            applications
                .iter()
                .map(|application| (application.name.as_str(), application.version.as_str()))
                .collect::<Vec<_>>(),
            vec![("ant", "1.0.0"), ("zebra", "2.0.0")]
        );
        assert!(
            normalized
                .path()
                .join("ant/ebin/Elixir.Protocol.beam")
                .is_file()
        );
    }

    #[test]
    fn mix_discovery_rejects_incomplete_and_native_outputs() {
        let project = tempfile::tempdir().unwrap();
        let normalized = tempfile::tempdir().unwrap();
        let root = project.path().join("_build/prod/lib/probe");
        std::fs::create_dir_all(root.join("ebin")).unwrap();
        std::fs::write(
            root.join("ebin/probe.app"),
            b"{application, probe, [{vsn, \"1\"}, {modules, [probe]}]}.",
        )
        .unwrap();
        let incomplete = discover_mix_applications(project.path(), normalized.path()).unwrap_err();
        assert!(incomplete.to_string().contains("no compiled ebin/*.beam"));

        std::fs::write(root.join("ebin/probe.beam"), b"FOR1fixture").unwrap();
        std::fs::create_dir_all(root.join("priv")).unwrap();
        std::fs::write(root.join("priv/probe.so"), b"native").unwrap();
        let native = discover_mix_applications(project.path(), normalized.path()).unwrap_err();
        assert!(native.to_string().contains("unsupported native asset"));
    }

    #[test]
    fn mix_lock_snapshot_detects_mutation() {
        let project = tempfile::tempdir().unwrap();
        let lock = project.path().join("mix.lock");
        std::fs::write(&lock, b"%{}\n").unwrap();
        let before = std::fs::read(&lock).unwrap();
        ensure_lock_unchanged(&lock, Some(&before)).unwrap();
        std::fs::write(&lock, b"%{changed: true}\n").unwrap();
        let error = ensure_lock_unchanged(&lock, Some(&before)).unwrap_err();
        assert!(error.to_string().contains("restore and commit the lock"));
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

        let main = generate_main_rs(&manifest, "aa", "bb", &[], None);
        assert!(main.contains("use local_worker as _;"));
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
        assert!(toml.contains("ex_tokenize_native = { version = \"1.3.0\" }"));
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
        let temp = tempfile::tempdir().expect("tempdir");
        let error = materialize_runtime_source_from(temp.path(), &[]).unwrap_err();
        assert!(error.contains("without the `embedded-source` feature"));
        assert!(error.contains("install a distribution build"));
    }

    /// Exercise the ejected project as an external Cargo consumer. The source
    /// directory that generated it is removed before Cargo runs, so every path
    /// needed by `cargo check` must travel inside the copied project.
    #[test]
    fn copied_away_generated_project_checks_with_bundled_sources() {
        let temp = tempfile::tempdir().expect("tempdir");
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
        let bundled_dream = generated.join(".dreamvm/source/dreamvm");
        assert!(bundled_dream.join("LICENSE").is_file());
        assert!(bundled_dream.join("NOTICE").is_file());
        assert!(bundled_dream.join("rust-toolchain.toml").is_file());
        assert!(bundled_dream.join("crates/dreamvm-cli/build.rs").is_file());
        assert!(
            !bundled_dream.join("crates/dreamvm-cli/tests").exists(),
            "developer-only test trees must not inflate the compilation bundle"
        );

        let manifest = BuildManifest::parse(
            "[runtime]\nprofile = \"minimal\"\n[native]\ncrates = [{ name = \"local-native\", path = \"native/local-native\" }]\n",
        )
        .expect("local native manifest");
        std::fs::write(
            generated.join("Cargo.toml"),
            generate_cargo_toml(&manifest, &original_app, &generated),
        )
        .expect("generated Cargo.toml");
        std::fs::write(
            generated.join("src/main.rs"),
            generate_main_rs(&manifest, "", "", &[], None),
        )
        .expect("generated main.rs");

        copy_dir(&original_app, &copied_app);
        std::fs::remove_dir_all(&original_app).expect("remove generator-side application");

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
        let main = generate_main_rs(&m, "aa11", "bb22", &[], None);
        // One link line per native crate, purely for its inventory registration.
        assert!(main.contains("use ex_tokenize_native as _;"));
        assert!(main.contains("use acme_hsm as _;"));
        // The provenance stamp carries the hashes and the source labels.
        assert!(main.contains("manifest_sha256: \"aa11\".to_string()"));
        assert!(main.contains("lockfile_sha256: \"bb22\".to_string()"));
        assert!(main.contains("applications: vec!["));
        assert!(main.contains("application_bundle_sha256: None"));
        assert!(main.contains(
            "dreamvm_cli::NativeCrate { name: \"ex_tokenize_native\".to_string(), source: \"1.3.0\".to_string() }"
        ));
        // Delegation to the shared entry point closes the generated main.
        assert!(main.contains("RuntimeProfile::Elixir"));
        assert!(main.contains("dreamvm_cli::run_with_bundle(bundle)"));
        assert!(main.contains("runtime_profile: \"elixir\".to_string()"));
    }

    #[test]
    fn application_archive_is_deterministic_and_runtime_validated() {
        let dir = tempfile::tempdir().unwrap();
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

        let first = pack_application(&application, &root).unwrap();
        let second = pack_application(&application, &root).unwrap();
        assert_eq!(first, second, "host timestamps must not affect the archive");
        let first_sha = sha256_hex(&first);
        let payload =
            dreamvm_code_server::EmbeddedApplication::from_zip_bytes("probe", "1.0.0", first)
                .unwrap();
        assert_eq!(payload.name(), "probe");
        assert_eq!(payload.version(), "1.0.0");

        std::fs::write(root.join("priv/nested/message.txt"), b"changed").unwrap();
        let changed_sha = sha256_hex(&pack_application(&application, &root).unwrap());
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
            "manifest",
            "lock",
            &provenance,
            Some("bundle-sha"),
        );
        assert!(main.contains(&format!("sha256: {changed_sha:?}.to_string()")));
        assert!(main.contains("application_bundle_sha256: Some(\"bundle-sha\".to_string())"));
    }

    #[test]
    fn application_bundle_rejects_overlapping_archive_roots() {
        let dir = tempfile::tempdir().unwrap();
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

    #[test]
    fn application_packer_rejects_an_oversized_file_before_reading_it() {
        let dir = tempfile::tempdir().unwrap();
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

        let error = pack_application(&application, dir.path()).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("huge.beam"));
        assert!(message.contains("per-file limit"));
    }

    #[test]
    fn application_resource_rejects_an_oversized_file_before_reading_it() {
        let dir = tempfile::tempdir().unwrap();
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
        let dir = tempfile::tempdir().unwrap();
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
        let dir = tempfile::tempdir().unwrap();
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
        let dir = tempfile::tempdir().unwrap();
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
        let main = generate_main_rs(&m, "aa", "bb", &[], Some("cc33"));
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
        let dir = tempfile::tempdir().expect("tempdir");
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

    #[test]
    fn default_output_lives_beside_the_manifest() {
        assert_eq!(
            manifest_output_path(Path::new("project/dream.build.toml")),
            Path::new("project/dreamvm")
        );
        assert_eq!(
            manifest_output_path(Path::new("dream.build.toml")),
            Path::new("./dreamvm")
        );
    }

    /// The generated crate must resolve its CLI dependency from a clean Cargo
    /// project before an assembled binary can be built.
    #[test]
    fn the_generated_crate_resolves_with_cargo() {
        let dir = std::env::temp_dir().join(format!(
            "dreamvm-build-resolve-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("src")).expect("mkdir");
        materialize_runtime_source(&dir).expect("extract runtime source bundle");

        // A manifest with NO native crates: the CLI dep alone is what broke.
        let manifest = BuildManifest::parse("[runtime]\nprofile = \"minimal\"\n").unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            generate_cargo_toml(&manifest, &dir, &dir),
        )
        .expect("write toml");
        std::fs::write(
            dir.join("src/main.rs"),
            generate_main_rs(&manifest, "", "", &[], None),
        )
        .expect("write main");

        let out = std::process::Command::new("cargo")
            .arg("generate-lockfile")
            .current_dir(&dir)
            .output()
            .expect("spawn cargo");

        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "the generated crate must resolve; `cargo generate-lockfile` failed:\n{stderr}"
        );
        assert!(
            dir.join("Cargo.lock").is_file(),
            "a lockfile must be produced"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
