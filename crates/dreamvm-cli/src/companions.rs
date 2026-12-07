//! Companion `.beam` stubs for Rust `#[bif]` modules, and the immutable
//! directory each prepared set of crates and stubs is published in.
//!
//! The stubs describe what the compiled crates register, so a function behind
//! a disabled Cargo feature or `cfg` gets no export and one a macro generates
//! does.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use dreamvm_build::companion_stubs::{
    CompanionExportSpec, CompanionModuleInput, synthesize_companion_beam,
};
use dreamvm_core_bif::registry::CoreBifRegistry;
use dreamvm_host_runtime::dev_reload::{AbiStamp, DevCrateReloadReport};
use sha2::{Digest as _, Sha256};

/// The functions one compiled crate registers.
#[derive(Debug, Clone, Default)]
pub(crate) struct LeafExports {
    pub package: String,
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
    pub(crate) fn from_report(package: &str, report: &DevCrateReloadReport) -> Self {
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
            package: package.to_owned(),
            exports,
        }
    }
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
            let (owner, exports) = modules
                .entry(&export.module)
                .or_insert_with(|| (&leaf.package, Vec::new()));
            if *owner != leaf.package {
                return Err(format!(
                    "Rust crates `{owner}` and `{}` both define the BEAM module `{}`; give each \
                     crate its own module name in `#[bif(module = \"...\")]` or `bif_module!`",
                    leaf.package, export.module
                ));
            }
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
        let owner = match &companion.rust_crate {
            Some(package) => format!("Rust crate `{package}`"),
            None => "[rust] companion_modules".to_owned(),
        };
        let file = format!("{module}.beam");
        if let Some(beam) = ebins
            .iter()
            .map(|dir| dir.join(&file))
            .find(|p| p.is_file())
        {
            return Err(format!(
                "{owner} defines the BEAM module `{module}`, and so does {}\n\
                 help: give the Rust functions a module of their own, for example \
                 `#[bif(module = \"my_app_native\")]`\n\
                 help: to combine them, so that each Rust function replaces the one with the same \
                 name and arity, set `companion_modules = []` under [rust] in dreamvm.toml\n\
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
        point_ebin_at(&companions, None)?;
    }
    Ok(())
}

/// Generations kept besides the one in use.
const KEPT_GENERATIONS: usize = 3;

/// A generation this recent may belong to a program that is still starting.
const GENERATION_GRACE: Duration = Duration::from_secs(60 * 60);

/// A set of crates and stubs being assembled under
/// `<project>/.dreamvm/companions`. Dropping it unpublished removes it.
pub(crate) struct StagedGeneration {
    companions: PathBuf,
    staging: tempfile::TempDir,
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
        let mut digest = Sha256::new();
        digest.update(AbiStamp::HOST.to_bytes());
        Ok(Self {
            companions,
            staging,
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
            std::fs::File::options()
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
        std::fs::create_dir_all(&ebin)
            .and_then(|()| std::fs::write(&path, bytes))
            .map_err(|error| {
                format!("cannot write companion module {}: {error}", path.display())
            })?;
        self.hash(module.as_bytes());
        self.hash(bytes);
        self.has_beams = true;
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
        let name = format!("gen-{name}");
        let dir = self.companions.join(&name);
        let failed = |error: std::io::Error| {
            format!(
                "cannot publish the generated companion directory {}: {error}",
                dir.display()
            )
        };
        if same_files(self.staging.path(), &dir) {
            // Keep the set in use among the newest.
            if let Ok(handle) = std::fs::File::open(&dir) {
                let _ = handle.set_modified(SystemTime::now());
            }
        } else {
            // An incomplete directory of this name is a damaged leftover.
            match std::fs::remove_dir_all(&dir) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(failed(error));
                }
                _ => {}
            }
            let staged = self.staging.keep();
            if let Err(error) = std::fs::rename(&staged, &dir) {
                let _ = std::fs::remove_dir_all(&staged);
                // Another process may have published the same set first.
                if !dir.is_dir() {
                    return Err(failed(error));
                }
            }
        }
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
        })
    }
}

/// Whether `published` holds every file of `staged`, at the same size.
fn same_files(staged: &Path, published: &Path) -> bool {
    ["ebin", "native"].iter().all(|part| {
        let Ok(entries) = std::fs::read_dir(staged.join(part)) else {
            return true;
        };
        entries.flatten().all(|entry| {
            let copy = published.join(part).join(entry.file_name());
            match (entry.metadata(), std::fs::metadata(copy)) {
                (Ok(a), Ok(b)) => b.is_file() && a.len() == b.len(),
                _ => false,
            }
        })
    }) && published.is_dir()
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
/// interrupted run left behind. Both wait out [`GENERATION_GRACE`].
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
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
    generations.sort_by_key(|found| std::cmp::Reverse(found.0));
    for (modified, path) in generations.into_iter().skip(KEPT_GENERATIONS) {
        if expired(modified) {
            let _ = std::fs::remove_dir_all(path);
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(package: &str, exports: &[(&str, &str, u8, bool)]) -> LeafExports {
        LeafExports {
            package: package.to_owned(),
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

        // Old generations go once they are both stale and past the newest few.
        for dir in [
            first_ebin.parent().unwrap(),
            second.ebin.as_ref().unwrap().parent().unwrap(),
        ] {
            let old = SystemTime::now() - 2 * GENERATION_GRACE;
            std::fs::File::open(dir).unwrap().set_modified(old).unwrap();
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
}
