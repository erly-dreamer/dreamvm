//! Companion `.beam` stubs for Rust `#[bif]` modules, and the immutable
//! directory each prepared set of crates and stubs is published in.
//!
//! The stubs describe what the compiled crates register, so a function behind
//! a disabled Cargo feature or `cfg` gets no export and one a macro generates
//! does.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use dreamvm_build::companion_stubs::{
    CompanionExportSpec, CompanionModuleInput, synthesize_companion_beam,
};
use dreamvm_core_bif::registry::CoreBifRegistry;
use dreamvm_host_runtime::dev_reload::{AbiStamp, DevCrateReloadReport, DiscoveredLeafCrate};
use sha2::{Digest as _, Sha256};

use crate::mix_graph::{MixGraph, canonical, declared_modules};

/// The functions one compiled crate registers.
#[derive(Debug, Clone)]
pub(crate) struct LeafExports {
    package: String,
    /// The crate's canonical `Cargo.toml`. Two crates may share a package name.
    manifest: PathBuf,
    exports: Vec<LeafExport>,
}

#[derive(Debug, Clone)]
struct LeafExport {
    module: String,
    function: String,
    arity: u8,
    /// A public `#[bif]`. Rustler functions and private ones belong to an
    /// Elixir or Erlang module that loads them.
    public: bool,
}

impl LeafExports {
    /// Read from `report`, while its crate is still the one loaded.
    pub(crate) fn from_report(leaf: &DiscoveredLeafCrate, report: &DevCrateReloadReport) -> Self {
        let mut public: BTreeMap<&str, Vec<(&'static str, u8)>> = BTreeMap::new();
        let mut exports = Vec::new();
        for (module, function, arity) in &report.updated_bifs {
            // LiveView routes: `DreamVM.LiveView.Adapter` calls them.
            if module == "dreamvm_liveview" {
                continue;
            }
            let Ok(arity) = u8::try_from(*arity) else {
                continue;
            };
            let listed = public.entry(module).or_insert_with(|| {
                CoreBifRegistry::public_exports_for_module_checked(module, true)
            });
            exports.push(LeafExport {
                module: module.clone(),
                function: function.clone(),
                arity,
                public: listed.contains(&(function.as_str(), arity)),
            });
        }
        Self {
            package: leaf.package_name.clone(),
            manifest: canonical(&leaf.manifest_path),
            exports,
        }
    }
}

#[cfg(test)]
impl LeafExports {
    /// The crate `package` with one public function in `module`.
    pub(crate) fn for_test(package: &str, module: &str) -> Self {
        Self {
            package: package.to_owned(),
            manifest: Path::new("/app/native").join(package).join("Cargo.toml"),
            exports: vec![LeafExport {
                module: module.to_owned(),
                function: "call".to_owned(),
                arity: 0,
                public: true,
            }],
        }
    }
}

/// Refuse two crates that register functions in one BEAM module, whether or
/// not the module gets a stub.
///
/// # Errors
///
/// Returns a message naming both crates and the module.
pub(crate) fn check_owners(leaves: &[LeafExports]) -> Result<(), String> {
    let mut owners: BTreeMap<&str, &LeafExports> = BTreeMap::new();
    for leaf in leaves {
        for export in &leaf.exports {
            let owner = owners.entry(&export.module).or_insert(leaf);
            if owner.manifest != leaf.manifest {
                return Err(format!(
                    "Rust crates `{}` and `{}` both define the BEAM module `{}` ({} and {}); give \
                     each crate its own module name in `#[bif(module = \"...\")]` or `bif_module!`",
                    owner.package,
                    leaf.package,
                    export.module,
                    owner.manifest.display(),
                    leaf.manifest.display()
                ));
            }
        }
    }
    Ok(())
}

/// The stubs `selection` (`[rust] companion_modules`) asks for: every public
/// `#[bif]` module when absent, otherwise exactly the listed ones.
///
/// # Errors
///
/// Returns a message when two crates define one module, or no crate defines a
/// listed one.
pub(crate) fn companion_modules(
    selection: Option<&[String]>,
    leaves: &[LeafExports],
) -> Result<Vec<CompanionModuleInput>, String> {
    check_owners(leaves)?;
    let mut modules: BTreeMap<&str, (&str, Vec<CompanionExportSpec>)> = BTreeMap::new();
    for leaf in leaves {
        for export in &leaf.exports {
            let wanted = match selection {
                None => export.public,
                Some(list) => list.contains(&export.module),
            };
            if !wanted {
                continue;
            }
            let (_, exports) = modules
                .entry(&export.module)
                .or_insert_with(|| (&leaf.package, Vec::new()));
            exports.push(CompanionExportSpec {
                name: export.function.clone(),
                arity: export.arity,
                drmt_spec: None,
            });
        }
    }
    for module in selection.into_iter().flatten() {
        if !module.is_empty() && !modules.contains_key(module.as_str()) {
            let crates: Vec<String> = leaves
                .iter()
                .map(|leaf| format!("`{}`", leaf.package))
                .collect();
            return Err(format!(
                "[rust] companion_modules lists `{module}`, but the compiled crates ({}) register \
                 no function in it; check the module name, and any Cargo feature or `cfg` around \
                 the `#[bif]`, or remove the entry",
                crates.join(", ")
            ));
        }
    }
    Ok(modules
        .into_iter()
        .map(|(module, (package, mut exports))| {
            exports.sort_by(|a, b| (&a.name, a.arity).cmp(&(&b.name, b.arity)));
            CompanionModuleInput {
                module: module.to_owned(),
                exports,
                spec_verified: false,
                rust_crate: Some(package.to_owned()),
            }
        })
        .collect())
}

/// Both ways out of a module that Rust and the project define.
const SHARED_MODULE_HELP: &str = "\
help: give the Rust functions a module of their own, for example \
`#[bif(module = \"my_app_native\")]`
help: to combine them, so that each Rust function replaces the one with the same \
name and arity, set `companion_modules = []` under [rust] in dreamvm.toml";

fn owner(companion: &CompanionModuleInput) -> String {
    match &companion.rust_crate {
        Some(package) => format!("Rust crate `{package}`"),
        None => "[rust] companion_modules".to_owned(),
    }
}

/// Refuse a stub that would hide a real module: one compiled into `ebins`, or
/// one that belongs to Erlang/OTP, Elixir, or DREAM.
///
/// # Errors
///
/// Returns a message naming the Rust crate and the module's `.beam`.
pub(crate) fn check_collisions(
    modules: &[CompanionModuleInput],
    ebins: &[PathBuf],
) -> Result<(), String> {
    if modules.is_empty() {
        return Ok(());
    }
    let runtime = runtime_beams();
    for companion in modules {
        let module = &companion.module;
        let owner = owner(companion);
        let file = format!("{module}.beam");
        if let Some(beam) = ebins
            .iter()
            .map(|dir| dir.join(&file))
            .find(|p| p.is_file())
        {
            return Err(format!(
                "{owner} defines the BEAM module `{module}`, and so does {}\n\
                 {SHARED_MODULE_HELP}\n\
                 help: if you already removed that module, delete the leftover .beam file",
                beam.display()
            ));
        }
        let builtin = runtime
            .iter()
            .find(|beam| beam.rsplit('/').next() == Some(file.as_str()))
            .map(String::as_str)
            .or_else(|| {
                (!CoreBifRegistry::public_exports_for_module(module).is_empty())
                    .then_some("a module built into DREAM")
            });
        if let Some(builtin) = builtin {
            return Err(format!(
                "{owner} defines the BEAM module `{module}`, which already exists in the runtime \
                 ({builtin})\n\
                 help: give the Rust functions a module of their own, for example \
                 `#[bif(module = \"my_app_native\")]`"
            ));
        }
    }
    Ok(())
}

/// Refuse a stub for a module that the source files of `graph` declare. A
/// clean project has no `.beam` for [`check_collisions`] to find yet.
///
/// # Errors
///
/// Returns a message naming the Rust crate and the source file, or why Elixir
/// could not read a file that may declare one of `modules`.
pub(crate) fn check_source_collisions(
    modules: &[CompanionModuleInput],
    graph: &MixGraph,
) -> Result<(), String> {
    if modules.is_empty() {
        return Ok(());
    }
    let refuse = |companion: &CompanionModuleInput, source: &Path| {
        Err(format!(
            "{} defines the BEAM module `{}`, and so does {}\n{SHARED_MODULE_HELP}",
            owner(companion),
            companion.module,
            source.display()
        ))
    };
    // The compiler requires an Erlang, yecc, or leex file to be named after
    // its module.
    for file in source_files(&graph.erlang_sources, &["erl", "xrl", "yrl"]) {
        let stem = file.file_stem().and_then(|stem| stem.to_str());
        if let Some(companion) = modules.iter().find(|m| Some(m.module.as_str()) == stem) {
            return refuse(companion, &file);
        }
    }
    // Only Elixir's parser can tell a declaration from an example in a
    // documentation string, so it reads the few files that might hold one. A
    // declaration may span lines, but its file always spells the last name.
    let last_names: Vec<&str> = modules
        .iter()
        .filter_map(|companion| companion.module.rsplit('.').next())
        .collect();
    let candidates: Vec<PathBuf> = source_files(&graph.elixir_sources, &["ex"])
        .into_iter()
        .filter(|file| {
            let source = std::fs::read(file).unwrap_or_default();
            let source = String::from_utf8_lossy(&source);
            (source.contains("defmodule") || source.contains("defprotocol"))
                && last_names.iter().any(|name| source.contains(name))
        })
        .collect();
    if candidates.is_empty() {
        return Ok(());
    }
    let files: Vec<&Path> = candidates.iter().map(PathBuf::as_path).collect();
    let declared = declared_modules(&graph.project, &files)
        .map_err(|error| error.in_project(&graph.project))?;
    for (file, module) in declared {
        if let Some(companion) = modules.iter().find(|m| m.module == module) {
            return refuse(companion, &file);
        }
    }
    Ok(())
}

/// Every file under `roots` with one of `extensions`, visiting a directory
/// that links lead back to only once.
fn source_files(roots: &[PathBuf], extensions: &[&str]) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    let mut files = Vec::new();
    let mut pending = roots.to_vec();
    while let Some(path) = pending.pop() {
        if path.is_dir() {
            if seen.insert(canonical(&path)) {
                let entries = std::fs::read_dir(&path).into_iter().flatten().flatten();
                pending.extend(entries.map(|entry| entry.path()));
            }
        } else if path
            .extension()
            .is_some_and(|extension| extensions.iter().any(|wanted| extension == *wanted))
        {
            files.push(path);
        }
    }
    files.sort();
    files
}

/// The `.beam` entries of the OTP and Elixir archives in this executable.
fn runtime_beams() -> Vec<String> {
    [
        dreamvm_runner::embedded_otp_zip(),
        dreamvm_runner::embedded_elixir_zip(),
    ]
    .into_iter()
    .flatten()
    .filter_map(|bytes| zip::ZipArchive::new(std::io::Cursor::new(bytes)).ok())
    .flat_map(|archive| {
        archive
            .file_names()
            .filter(|name| name.ends_with(".beam"))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    })
    .collect()
}

/// Drop the stubs of a project that no longer has any.
///
/// # Errors
///
/// Returns a message when they cannot be removed.
pub(crate) fn clear(project_dir: &Path) -> Result<(), String> {
    let companions = project_dir.join(".dreamvm/companions");
    if companions.is_dir() {
        let _lock = lock_companions(&companions)?;
        point_ebin_at(&companions, None)?;
    }
    Ok(())
}

/// A file in each generation. Whoever uses the generation holds a shared lock
/// on it, and only an exclusive lock allows its removal.
const IN_USE: &str = ".in-use";

/// Keep `generation` from being removed until the result is dropped. A
/// filesystem without locks gives none, and nothing is removed there.
fn hold(generation: &Path) -> std::io::Result<File> {
    let file = File::open(generation.join(IN_USE))?;
    match file.lock_shared() {
        Err(error) if error.kind() != std::io::ErrorKind::Unsupported => Err(error),
        _ => Ok(file),
    }
}

/// [`hold`] the generation that `cdylib` was published in, if it was.
pub(crate) fn hold_library(cdylib: &Path) -> Option<File> {
    hold(cdylib.parent()?.parent()?).ok()
}

/// Generations kept besides the one just published.
const KEPT_GENERATIONS: usize = 3;

/// A generation this recent may belong to a program that is still starting.
const GENERATION_GRACE: Duration = Duration::from_secs(60 * 60);

/// A set of crates and stubs being assembled under
/// `<project>/.dreamvm/companions`. Dropping it unpublished removes it.
pub(crate) struct StagedGeneration {
    companions: PathBuf,
    staging: tempfile::TempDir,
    in_use: File,
    digest: Sha256,
    has_beams: bool,
    cdylibs: Vec<std::ffi::OsString>,
}

/// A published, never modified `.dreamvm/companions/gen-<digest>` directory.
#[derive(Debug)]
pub(crate) struct Generation {
    /// The directory of `.beam` files, when the generation has any.
    pub ebin: Option<PathBuf>,
    /// The crate libraries, in the order they were added.
    pub cdylibs: Vec<PathBuf>,
    /// Keeps the directory from being removed.
    pub in_use: File,
}

impl StagedGeneration {
    /// # Errors
    ///
    /// Returns a message when the companion directory cannot be written.
    pub(crate) fn new(project_dir: &Path) -> Result<Self, String> {
        let dot_dream = project_dir.join(".dreamvm");
        let companions = dot_dream.join("companions");
        let failed = |error: std::io::Error| {
            format!(
                "cannot write the generated companion directory {}: {error}",
                companions.display()
            )
        };
        std::fs::create_dir_all(&companions).map_err(failed)?;
        let ignore = dot_dream.join(".gitignore");
        if !ignore.exists() {
            std::fs::write(&ignore, "*\n").map_err(failed)?;
        }
        let staging = tempfile::Builder::new()
            .prefix(&format!(".staging-{}-", std::process::id()))
            .tempdir_in(&companions)
            .map_err(failed)?;
        let in_use = File::create(staging.path().join(IN_USE))
            .and_then(|_| hold(staging.path()))
            .map_err(failed)?;
        let mut digest = Sha256::new();
        digest.update(AbiStamp::HOST.to_bytes());
        Ok(Self {
            companions,
            staging,
            in_use,
            digest,
            has_beams: false,
            cdylibs: Vec::new(),
        })
    }

    /// Add a crate library, returning its staged path. Cargo replaces the
    /// original on the next build; the staged file keeps these bytes.
    ///
    /// # Errors
    ///
    /// Returns a message when the library cannot be read or stored.
    pub(crate) fn add_cdylib(&mut self, cdylib: &Path) -> Result<PathBuf, String> {
        let failed = |error: std::io::Error| format!("cannot stage {}: {error}", cdylib.display());
        let name = cdylib
            .file_name()
            .ok_or_else(|| format!("{} is not a library file", cdylib.display()))?;
        let native = self.staging.path().join("native");
        std::fs::create_dir_all(&native).map_err(failed)?;
        let staged = native.join(name);
        if std::fs::hard_link(cdylib, &staged).is_err() {
            // Another filesystem.
            std::fs::copy(cdylib, &staged).map_err(failed)?;
            let modified = std::fs::metadata(cdylib)
                .and_then(|meta| meta.modified())
                .map_err(failed)?;
            File::options()
                .write(true)
                .open(&staged)
                .and_then(|file| file.set_modified(modified))
                .map_err(failed)?;
        }
        let stamp = FileStamp::of(&staged).map_err(failed)?;
        self.hash(name.as_encoded_bytes());
        self.hash(&stamp.len.to_le_bytes());
        self.hash(&stamp.modified_nanos.to_le_bytes());
        self.cdylibs.push(name.to_owned());
        Ok(staged)
    }

    /// Add one `.beam` file.
    ///
    /// # Errors
    ///
    /// Returns a message when it cannot be written.
    pub(crate) fn add_beam(&mut self, module: &str, bytes: &[u8]) -> Result<(), String> {
        if module.contains(['/', '\\', '\0']) {
            return Err(format!(
                "companion module `{module}` cannot be a file name; rename it"
            ));
        }
        let ebin = self.staging.path().join("ebin");
        let path = ebin.join(format!("{module}.beam"));
        std::fs::create_dir_all(&ebin).map_err(|error| {
            format!(
                "cannot create companion directory {}: {error}",
                ebin.display()
            )
        })?;
        if path.is_file() {
            if std::fs::read(&path).is_ok_and(|existing| existing == bytes) {
                return Ok(());
            }
            return Err(format!("conflicting companion modules named {module:?}"));
        }
        std::fs::write(&path, bytes).map_err(|error| {
            format!("cannot write companion module {}: {error}", path.display())
        })?;
        self.hash(module.as_bytes());
        self.hash(bytes);
        self.has_beams = true;
        Ok(())
    }

    pub(crate) fn add_fixtures(
        &mut self,
        fixtures: &crate::beam_fixtures::BeamFixtures,
    ) -> Result<(), String> {
        for (name, bytes) in fixtures {
            self.add_beam(name.strip_suffix(".beam").unwrap_or(name), bytes)?;
        }
        Ok(())
    }

    /// Synthesize, validate, and add the stub of each module.
    ///
    /// # Errors
    ///
    /// Returns a message when a stub is invalid or cannot be written.
    pub(crate) fn add_stubs(&mut self, modules: &[CompanionModuleInput]) -> Result<(), String> {
        for module in modules {
            let bytes = synthesize_companion_beam(module).map_err(|error| {
                format!("cannot write companion module `{}`: {error}", module.module)
            })?;
            self.add_beam(&module.module, &bytes)?;
        }
        Ok(())
    }

    fn hash(&mut self, bytes: &[u8]) {
        self.digest.update((bytes.len() as u64).to_le_bytes());
        self.digest.update(bytes);
    }

    /// Publish the set under its digest, or reuse the identical one already
    /// there, and point `.dreamvm/companions/ebin` at its stubs.
    ///
    /// # Errors
    ///
    /// Returns a message when the directory cannot be put in place.
    pub(crate) fn publish(self) -> Result<Generation, String> {
        let digest = self.digest.finalize();
        let name: String = digest[..8]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let _lock = lock_companions(&self.companions)?;
        let staged = self.staging.path();
        // Windows does not rename a directory with an open file. Nothing is
        // removed while this process has the lock above.
        drop(self.in_use);
        // A published directory may be in use, so it is never replaced. One
        // that lost files to something else keeps its name, and this set takes
        // the next.
        let mut copy = 0;
        let (name, dir) = loop {
            let name = match copy {
                0 => format!("gen-{name}"),
                _ => format!("gen-{name}-{copy}"),
            };
            let dir = self.companions.join(&name);
            match std::fs::rename(staged, &dir) {
                Ok(()) => break (name, dir),
                Err(_) if same_files(staged, &dir) => {
                    // Keep the set in use among the newest.
                    if let Ok(handle) = File::open(&dir) {
                        let _ = handle.set_modified(SystemTime::now());
                    }
                    break (name, dir);
                }
                Err(_) if dir.is_dir() => copy += 1,
                Err(error) => {
                    return Err(format!(
                        "cannot publish the generated companion directory {}: {error}",
                        dir.display()
                    ));
                }
            }
        };
        let in_use =
            hold(&dir).map_err(|error| format!("cannot lock {}: {error}", dir.display()))?;
        let ebin = self.has_beams.then(|| dir.join("ebin"));
        point_ebin_at(&self.companions, ebin.as_ref().map(|_| name.as_str()))?;
        remove_old_generations(&self.companions, &name);
        Ok(Generation {
            ebin,
            cdylibs: self
                .cdylibs
                .iter()
                .map(|file| dir.join("native").join(file))
                .collect(),
            in_use,
        })
    }
}

/// Wait until no other `dreamvm` is publishing or removing generations in
/// `companions`.
fn lock_companions(companions: &Path) -> Result<File, String> {
    lock_file(&companions.join(".lock"))
}

/// Hold the lock file `path` until the result is dropped. A filesystem without
/// locks gives none.
///
/// # Errors
///
/// Returns a message when the file cannot be opened or locked.
pub(crate) fn lock_file(path: &Path) -> Result<File, String> {
    File::create(path)
        .and_then(|file| match file.lock() {
            Err(error) if error.kind() != std::io::ErrorKind::Unsupported => Err(error),
            _ => Ok(file),
        })
        .map_err(|error| format!("cannot lock {}: {error}", path.display()))
}

/// Whether `published` holds exactly the files of `staged`: the same beams, and
/// libraries of the same size and build time.
fn same_files(staged: &Path, published: &Path) -> bool {
    let names = |dir: &Path| -> BTreeSet<std::ffi::OsString> {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name())
            .collect()
    };
    published.join(IN_USE).is_file()
        && ["ebin", "native"].iter().all(|part| {
            let (staged, published) = (staged.join(part), published.join(part));
            let files = names(&staged);
            files == names(&published)
                && files.iter().all(|file| {
                    let (a, b) = (staged.join(file), published.join(file));
                    if *part == "native" {
                        matches!((FileStamp::of(&a), FileStamp::of(&b)), (Ok(a), Ok(b)) if a == b)
                    } else {
                        matches!((std::fs::read(a), std::fs::read(b)), (Ok(a), Ok(b)) if a == b)
                    }
                })
        })
}

/// Atomically point `<companions>/ebin` at the stubs of `generation`, or
/// remove it when there are none.
fn point_ebin_at(companions: &Path, generation: Option<&str>) -> Result<(), String> {
    let ebin = companions.join("ebin");
    let failed = |error: std::io::Error| {
        format!(
            "cannot replace the generated companion directory {}: {error}",
            ebin.display()
        )
    };
    match std::fs::symlink_metadata(&ebin) {
        // A plain directory from an earlier `dreamvm`.
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(&ebin).map_err(failed)?,
        Ok(meta) if !meta.is_symlink() => {
            return Err(failed(std::io::Error::other("a file is in the way")));
        }
        _ => {}
    }
    let Some(generation) = generation else {
        return match std::fs::remove_file(&ebin) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(failed(error)),
            _ => Ok(()),
        };
    };
    let target = Path::new(generation).join("ebin");
    #[cfg(unix)]
    {
        let next = companions.join(format!(".ebin-{}", std::process::id()));
        let _ = std::fs::remove_file(&next);
        std::os::unix::fs::symlink(target, &next)
            .and_then(|()| std::fs::rename(&next, &ebin))
            .map_err(failed)
    }
    #[cfg(not(unix))]
    {
        let source = companions.join(target);
        std::fs::create_dir_all(&ebin)
            .and_then(|()| {
                for entry in std::fs::read_dir(&source)? {
                    let entry = entry?;
                    std::fs::copy(entry.path(), ebin.join(entry.file_name()))?;
                }
                Ok(())
            })
            .map_err(failed)
    }
}

/// Remove generations past the newest few, and staging directories an
/// interrupted run left behind. Both wait out [`GENERATION_GRACE`], and stay
/// for as long as a process holds them.
fn remove_old_generations(companions: &Path, current: &str) {
    let expired = |modified: SystemTime| modified.elapsed().is_ok_and(|age| age > GENERATION_GRACE);
    let mut generations = Vec::new();
    for entry in std::fs::read_dir(companions)
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|name| *name != current) else {
            continue;
        };
        let Ok(modified) = entry.metadata().and_then(|meta| meta.modified()) else {
            continue;
        };
        if name.starts_with("gen-") {
            generations.push((modified, entry.path()));
        } else if name.starts_with(".staging-") && expired(modified) {
            let path = entry.path();
            if let Ok(_unused) = lock_unused(&path) {
                let _ = std::fs::remove_dir_all(path);
            }
        }
    }
    generations.sort_by_key(|found| std::cmp::Reverse(found.0));
    for (modified, path) in generations.into_iter().skip(KEPT_GENERATIONS) {
        if !expired(modified) {
            continue;
        }
        let Ok(_unused) = lock_unused(&path) else {
            continue;
        };
        // Renamed first, so an interrupted removal leaves no partial set
        // under a published name.
        let removed = path.with_file_name(format!(
            ".staging-{}-removed-{}",
            std::process::id(),
            path.file_name().unwrap_or_default().to_string_lossy()
        ));
        if std::fs::rename(&path, &removed).is_ok() {
            let _ = std::fs::remove_dir_all(removed);
        }
    }
}

/// Lock the directory `generation` for removal. Fails while a process
/// [holds](hold) it, or when that cannot be known. One without the file was
/// never published, or is already partly removed, and nobody can hold it.
fn lock_unused(generation: &Path) -> std::io::Result<Option<File>> {
    let file = match File::options().write(true).open(generation.join(IN_USE)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        opened => opened?,
    };
    file.try_lock()?;
    // On Windows an open file, this one or a holder's, itself prevents the
    // rename.
    Ok((!cfg!(windows)).then_some(file))
}

/// A file's size and modification time, which change whenever it is rebuilt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct FileStamp {
    pub len: u64,
    pub modified_nanos: u64,
}

impl FileStamp {
    pub(crate) fn of(path: &Path) -> std::io::Result<Self> {
        let meta = std::fs::metadata(path)?;
        let since_epoch = meta
            .modified()?
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        Ok(Self {
            len: meta.len(),
            modified_nanos: u64::try_from(since_epoch.as_nanos()).unwrap_or(u64::MAX),
        })
    }
}

/// The files of one published set, as they were when it was prepared.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct GenerationManifest {
    /// In load order.
    cdylibs: Vec<(PathBuf, FileStamp)>,
    ebin: Option<PathBuf>,
    beams: Vec<(PathBuf, FileStamp)>,
}

impl GenerationManifest {
    /// # Errors
    ///
    /// Returns a message when a file cannot be read.
    pub(crate) fn read(cdylibs: &[PathBuf], ebin: Option<&Path>) -> Result<Self, String> {
        let stamped = |paths: &[PathBuf]| {
            paths
                .iter()
                .map(|path| match FileStamp::of(path) {
                    Ok(stamp) => Ok((path.clone(), stamp)),
                    Err(error) => Err(format!("cannot read {}: {error}", path.display())),
                })
                .collect::<Result<Vec<_>, String>>()
        };
        let mut beams = Vec::new();
        if let Some(ebin) = ebin {
            let entries = std::fs::read_dir(ebin)
                .map_err(|error| format!("cannot read {}: {error}", ebin.display()))?;
            beams.extend(entries.flatten().map(|entry| entry.path()));
            beams.sort();
        }
        Ok(Self {
            cdylibs: stamped(cdylibs)?,
            ebin: ebin.map(Path::to_path_buf),
            beams: stamped(&beams)?,
        })
    }

    /// Whether the files on disk are still these.
    pub(crate) fn intact(&self) -> bool {
        Self::read(&self.cdylibs(), self.ebin()).is_ok_and(|now| now == *self)
    }

    /// [`hold`] the generation the files were published in.
    pub(crate) fn hold(&self) -> Option<File> {
        match (self.ebin(), self.cdylibs.first()) {
            (Some(ebin), _) => hold(ebin.parent()?).ok(),
            (None, Some((cdylib, _))) => hold_library(cdylib),
            (None, None) => None,
        }
    }

    pub(crate) fn cdylibs(&self) -> Vec<PathBuf> {
        self.cdylibs.iter().map(|(path, _)| path.clone()).collect()
    }

    pub(crate) fn ebin(&self) -> Option<&Path> {
        self.ebin.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(package: &str, exports: &[(&str, &str, u8, bool)]) -> LeafExports {
        LeafExports {
            package: package.to_owned(),
            manifest: Path::new("/app/native").join(package).join("Cargo.toml"),
            exports: exports
                .iter()
                .map(|&(module, function, arity, public)| LeafExport {
                    module: module.to_owned(),
                    function: function.to_owned(),
                    arity,
                    public,
                })
                .collect(),
        }
    }

    fn names(modules: &[CompanionModuleInput]) -> Vec<&str> {
        modules.iter().map(|m| m.module.as_str()).collect()
    }

    #[test]
    fn an_absent_list_selects_public_modules_and_a_list_selects_its_own() {
        let leaves = [
            leaf("prices", &[("prices", "total", 2, true)]),
            leaf("codec", &[("Elixir.Codec", "encode", 1, false)]),
        ];
        let auto = companion_modules(None, &leaves).unwrap();
        assert_eq!(names(&auto), ["prices"]);
        assert_eq!(auto[0].rust_crate.as_deref(), Some("prices"));

        let listed = companion_modules(Some(&["Elixir.Codec".to_owned()]), &leaves).unwrap();
        assert_eq!(names(&listed), ["Elixir.Codec"]);
        assert!(companion_modules(Some(&[]), &leaves).unwrap().is_empty());

        let error = companion_modules(Some(&["price".to_owned()]), &leaves).unwrap_err();
        assert!(
            error.contains("lists `price`") && error.contains("`prices`"),
            "{error}"
        );
    }

    #[test]
    fn two_crates_cannot_define_one_module() {
        let leaves = [
            leaf("prices", &[("native", "total", 2, true)]),
            leaf("taxes", &[("native", "rate", 0, true)]),
        ];
        let error = companion_modules(None, &leaves).unwrap_err();
        assert!(
            error.contains("`prices` and `taxes` both define the BEAM module `native`"),
            "{error}"
        );

        // Nor when no stub, or another one, is asked for, or when the two
        // packages have the same name.
        let mut twins = [
            leaf("prices", &[("native", "total", 2, true)]),
            leaf("prices", &[("native", "rate", 0, false)]),
        ];
        companion_modules(None, &twins).unwrap();
        twins[1].manifest = PathBuf::from("/elsewhere/prices/Cargo.toml");
        for selection in [None, Some(Vec::new()), Some(vec!["other".to_owned()])] {
            let error = companion_modules(selection.as_deref(), &twins).unwrap_err();
            assert!(
                error.contains("both define the BEAM module `native`")
                    && error.contains("/app/native/prices/Cargo.toml")
                    && error.contains("/elsewhere/prices/Cargo.toml"),
                "{error}"
            );
        }
    }

    #[test]
    fn a_stub_never_hides_a_compiled_or_runtime_module() {
        let tmp = tempfile::tempdir().unwrap();
        let ebins = [tmp.path().to_path_buf()];
        let stub = |module| {
            companion_modules(None, &[leaf("prices", &[(module, "total", 2, true)])]).unwrap()
        };
        check_collisions(&stub("prices"), &ebins).unwrap();
        let beam = tmp.path().join("prices.beam");
        std::fs::write(&beam, "").unwrap();
        let error = check_collisions(&stub("prices"), &ebins).unwrap_err();
        assert!(
            error.contains("Rust crate `prices`") && error.contains(beam.to_str().unwrap()),
            "{error}"
        );
        for module in ["erlang", "lists"] {
            let error = check_collisions(&stub(module), &[]).unwrap_err();
            assert!(error.contains("already exists in the runtime"), "{error}");
        }
    }

    #[test]
    fn concurrent_publishers_share_one_generation_and_replace_none() {
        let tmp = tempfile::tempdir().unwrap();
        let library = tmp.path().join("libleaf.so");
        std::fs::write(&library, "library").unwrap();
        let publish = || {
            let mut staged = StagedGeneration::new(tmp.path()).unwrap();
            staged.add_cdylib(&library).unwrap();
            staged.add_beam("prices", b"v1").unwrap();
            staged.publish().unwrap()
        };
        let start = std::sync::Barrier::new(8);
        let published: Vec<GenerationManifest> = std::thread::scope(|scope| {
            let publishers: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        let set = publish();
                        GenerationManifest::read(&set.cdylibs, set.ebin.as_deref()).unwrap()
                    })
                })
                .collect();
            publishers.into_iter().map(|p| p.join().unwrap()).collect()
        });
        assert!(published.iter().all(GenerationManifest::intact));
        let ebins: BTreeSet<_> = published
            .iter()
            .filter_map(GenerationManifest::ebin)
            .collect();
        assert_eq!(ebins.len(), 1, "{ebins:?}");
        let ebin = published[0].ebin().unwrap();
        let leftovers = std::fs::read_dir(tmp.path().join(".dreamvm/companions"))
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(".staging-"))
            .count();
        assert_eq!(leftovers, 0);

        // A damaged directory is neither reused nor removed.
        std::fs::write(ebin.join("prices.beam"), "xx").unwrap();
        let next = publish().ebin.unwrap();
        assert_ne!(next, ebin);
        assert_eq!(std::fs::read(ebin.join("prices.beam")).unwrap(), b"xx");
        assert_eq!(publish().ebin.unwrap(), next);
    }

    #[test]
    fn generations_are_immutable_reused_and_eventually_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let companions = tmp.path().join(".dreamvm/companions");
        let library = tmp.path().join("libleaf.so");
        std::fs::write(&library, "one").unwrap();
        let publish = |beam: &[u8]| {
            let mut staged = StagedGeneration::new(tmp.path()).unwrap();
            staged.add_cdylib(&library).unwrap();
            staged.add_beam("prices", beam).unwrap();
            staged.publish().unwrap()
        };
        let first = publish(b"v1");
        let again = publish(b"v1");
        assert_eq!(first.cdylibs, again.cdylibs);

        // Cargo replaces its output file on a rebuild.
        std::fs::remove_file(&library).unwrap();
        std::fs::write(&library, "two!").unwrap();
        let second = publish(b"v2");
        assert_ne!(first.ebin, second.ebin);
        assert_eq!(std::fs::read(&first.cdylibs[0]).unwrap(), b"one");
        let first_ebin = first.ebin.unwrap();
        assert_eq!(
            std::fs::read(first_ebin.join("prices.beam")).unwrap(),
            b"v1"
        );
        let current = companions.join("ebin/prices.beam");
        assert_eq!(std::fs::read(current).unwrap(), b"v2");

        // Old generations go once they are stale, past the newest few, and
        // nobody uses them.
        drop((first.in_use, again.in_use, second.in_use));
        for dir in [
            first_ebin.parent().unwrap(),
            second.ebin.as_ref().unwrap().parent().unwrap(),
        ] {
            let old = SystemTime::now() - 2 * GENERATION_GRACE;
            File::open(dir).unwrap().set_modified(old).unwrap();
        }
        for version in 3..=5u8 {
            publish(&[version]);
        }
        assert!(first_ebin.exists() || second.ebin.as_ref().unwrap().exists());
        publish(&[6]);
        assert!(!first_ebin.exists() && !second.ebin.unwrap().exists());

        clear(tmp.path()).unwrap();
        assert!(!companions.join("ebin").exists());
    }

    #[test]
    fn a_generation_in_use_is_never_removed() {
        let tmp = tempfile::tempdir().unwrap();
        let companions = tmp.path().join(".dreamvm/companions");
        let age = |dir: &Path| {
            let old = SystemTime::now() - 100 * GENERATION_GRACE;
            File::open(dir).unwrap().set_modified(old).unwrap();
        };
        let publish = |version: u8| {
            let mut staged = StagedGeneration::new(tmp.path()).unwrap();
            staged.add_beam("prices", &[version]).unwrap();
            let generation = staged.publish().unwrap();
            let dir = generation.ebin.as_ref().unwrap().parent().unwrap();
            age(dir);
            (dir.to_path_buf(), generation.in_use)
        };
        // The publisher's lock, and that of a Mix which inherited the receipt.
        let (published, publisher) = publish(1);
        let (inherited, other) = publish(2);
        let files = GenerationManifest::read(&[], Some(&inherited.join("ebin"))).unwrap();
        let nested = files.hold().expect("a published generation");
        drop(other);
        // A build that takes longer than the grace period.
        let staged = StagedGeneration::new(tmp.path()).unwrap();
        age(staged.staging.path());

        for version in 3..20 {
            publish(version);
        }
        assert!(published.join("ebin/prices.beam").is_file());
        assert!(files.intact());
        assert!(staged.staging.path().is_dir());
        let kept = std::fs::read_dir(&companions)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("gen-"))
            .count();
        assert!(kept <= KEPT_GENERATIONS + 3, "{kept} generations kept");

        drop((publisher, nested));
        for version in 20..25 {
            publish(version);
        }
        assert!(!published.exists() && !inherited.exists());
    }
}
