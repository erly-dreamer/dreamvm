//! `dreamvm mix` and the linked `mix` command: prepare the project's Rust
//! crates, then run Mix with them loaded.
//!
//! The prepared crates reach Mix, and every `mix` it starts, as a
//! [`MixPrepReceipt`] in `DREAMVM_MIX_PREP_RECEIPT`. A nested `mix` asks Mix
//! what its own task resolves to and reuses the crates only when that, the
//! DREAM configuration, and the prepared files are all unchanged. Otherwise it
//! prepares again, so a test that runs `mix` in another project gets that
//! project's crates.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use dreamvm_host_runtime::config::unified::SubcommandKind;
use dreamvm_host_runtime::dev_reload::{AbiStamp, DevReloadRegistry};
use dreamvm_runner::{RunnerCommand, RuntimeBundleProvider};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::companions::GenerationManifest;
use crate::mix_graph::{GRAPH_PROBE_ENV, MixGraph, MixGraphId, canonical, task_digest};
use crate::project::{
    NativeInputs, NativePrep, PRELOAD_CDYLIBS_ENV, Project, companion_erl_aflags, join_aflags,
};

/// Carries a [`MixPrepReceipt`] to Mix and the programs it starts.
pub(crate) const RECEIPT_ENV: &str = "DREAMVM_MIX_PREP_RECEIPT";

/// What a set of Rust crates was prepared for, apart from what Mix resolves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct MixPrepKey {
    /// Canonical directory of the project.
    project_root: PathBuf,
    /// Canonical `mix.exs`, or the file `MIX_EXS` names.
    mix_exs: PathBuf,
    mix_env: String,
}

/// Who may use a receipt without asking Mix what the task resolves to, when the
/// task is the one the crates were prepared for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Issued {
    /// The process that prepared the crates and then became Mix.
    ToProcess(u32),
    /// The Mix a `dreamvm` command started itself.
    ToChildrenOf(u32),
    /// Every Mix in the project and environment: the enclosing `dreamvm`
    /// wants no crates loaded there, so there is nothing to go stale.
    WithoutCrates,
}

/// A prepared set of Rust crates and what it was prepared from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MixPrepReceipt {
    key: MixPrepKey,
    issued: Issued,
    /// [`config_digest`] of the project.
    config: String,
    /// What Mix resolved, when it was asked.
    graph: Option<MixGraphId>,
    /// [`AbiStamp::HOST`] of the `dreamvm` that prepared the crates, which
    /// includes its build profile.
    abi: Vec<u8>,
    files: GenerationManifest,
    /// What preparation put in front of the user's `ERL_AFLAGS`.
    aflags: String,
}

/// Whether a receipt covers a Mix invocation.
#[derive(Debug, PartialEq, Eq)]
enum Coverage {
    Yes,
    No,
    /// Only if Mix still resolves the same graph.
    SameGraph,
}

impl MixPrepKey {
    /// The project Mix loads in `mix_dir`, or `None` when there is none. Like
    /// Mix, this does not look in parent directories.
    fn new(
        mix_dir: &Path,
        mix_env: &str,
        lookup: impl Fn(&str) -> Option<OsString>,
    ) -> Option<Self> {
        let mix_exs = mix_dir.join(lookup("MIX_EXS").unwrap_or_else(|| "mix.exs".into()));
        mix_exs.is_file().then(|| Self {
            project_root: canonical(mix_dir),
            mix_exs: canonical(&mix_exs),
            mix_env: mix_env.to_owned(),
        })
    }
}

impl MixPrepReceipt {
    fn new(
        key: MixPrepKey,
        issued: Issued,
        config: String,
        native: &NativePrep,
    ) -> Result<Self, String> {
        let graph = native
            .graphs
            .iter()
            .find(|graph| graph.project == key.project_root)
            .cloned();
        Ok(Self {
            key,
            issued,
            config,
            graph,
            abi: AbiStamp::HOST.to_bytes().to_vec(),
            files: GenerationManifest::read(&native.cdylibs, native.companion_ebin.as_deref())?,
            aflags: native.companion_aflags().unwrap_or_default(),
        })
    }

    /// The receipt this process inherited, if it can be read.
    fn inherited() -> Option<Self> {
        serde_json::from_str(std::env::var(RECEIPT_ENV).ok()?.as_str()).ok()
    }

    fn encode(&self) -> Result<OsString, String> {
        serde_json::to_string(self)
            .map(OsString::from)
            .map_err(|error| format!("cannot describe the prepared Rust crates: {error}"))
    }

    /// Whether the receipt covers Mix in `mix_dir` with `args`, for the process
    /// `pid` started by `parent`, with the environment `lookup` reads.
    fn covers(
        &self,
        mix_dir: &Path,
        args: &[String],
        (pid, parent): (u32, u32),
        lookup: impl Fn(&str) -> Option<OsString> + Copy,
    ) -> Coverage {
        if MixPrepKey::new(mix_dir, &self.key.mix_env, lookup).as_ref() != Some(&self.key) {
            return Coverage::No;
        }
        let asked = lookup("MIX_ENV");
        let same_env = asked.as_deref() == Some(OsStr::new(&self.key.mix_env));
        if self.issued == Issued::WithoutCrates {
            return if same_env {
                Coverage::Yes
            } else {
                Coverage::No
            };
        }
        let current = (asked.is_none() || same_env)
            && self.abi == AbiStamp::HOST.to_bytes()
            && config_digest(mix_dir, &self.key.mix_env, lookup).as_ref() == Ok(&self.config)
            && self.files.intact();
        let same_task = self
            .graph
            .as_ref()
            .is_some_and(|graph| graph.task == task_digest(args));
        match self.issued {
            _ if !current => Coverage::No,
            _ if !same_task => Coverage::SameGraph,
            Issued::ToProcess(id) if id == pid => Coverage::Yes,
            Issued::ToChildrenOf(id) if id == parent => Coverage::Yes,
            _ => Coverage::SameGraph,
        }
    }

    /// What Mix's environment has to say for exactly the files of this
    /// receipt to be loaded.
    fn env(&self) -> Result<ChildEnv, String> {
        let cdylibs = self.files.cdylibs();
        let preload = (!cdylibs.is_empty())
            .then(|| std::env::join_paths(cdylibs))
            .transpose()
            .map_err(|error| format!("cannot list the Rust crates to load: {error}"))?;
        let aflags = match self.files.ebin() {
            Some(ebin) => Some(join_aflags(&companion_erl_aflags(ebin), user_aflags())),
            None => user_aflags(),
        };
        Ok([
            (PRELOAD_CDYLIBS_ENV, preload),
            ("ERL_AFLAGS", aflags),
            (RECEIPT_ENV, Some(self.encode()?)),
        ])
    }

    /// Run Mix with the files of this receipt. `DREAMVM_PRELOAD_CDYLIBS` and
    /// `ERL_AFLAGS` are separate variables that anything in between may have
    /// changed, and Mix passes them on, so a difference needs a new process.
    fn launch(mut self) -> Result<Launch, String> {
        let this = std::process::id();
        if self.issued == Issued::ToProcess(this) {
            return Ok(Launch::Here(self.files.cdylibs()));
        }
        let unchanged = self
            .env()?
            .iter()
            .filter(|(name, _)| *name != RECEIPT_ENV)
            .all(|(name, value)| std::env::var_os(name) == *value);
        if unchanged {
            return Ok(Launch::Here(self.files.cdylibs()));
        }
        if self.issued != Issued::WithoutCrates {
            self.issued = Issued::ToProcess(this);
        }
        self.env().map(|env| Launch::Child(env, None))
    }
}

/// The encoded receipt for a Mix that `dreamvm` starts in `mix_dir` with
/// `MIX_ENV` set to `mix_env` and `envs` added to its environment. The child
/// runs with `native` as it is instead of preparing the project again, or with
/// no crates when there is none. `None` when `mix_dir` has no project.
///
/// # Errors
///
/// Returns a message when the configuration or a prepared file cannot be read.
pub(crate) fn child_receipt(
    mix_dir: &Path,
    mix_env: &str,
    envs: &[(String, OsString)],
    native: Option<&NativePrep>,
) -> Result<Option<OsString>, String> {
    // As `apply_child_env` leaves it.
    let lookup = |name: &str| match envs.iter().rfind(|(key, _)| key == name) {
        Some((_, value)) => Some(value.clone()),
        None if name == "DREAMVM_CONFIG" => None,
        None => std::env::var_os(name),
    };
    let Some(key) = MixPrepKey::new(mix_dir, mix_env, lookup) else {
        return Ok(None);
    };
    let receipt = match native {
        Some(native) => {
            let issued = Issued::ToChildrenOf(std::process::id());
            let config = config_digest(mix_dir, mix_env, lookup)?;
            MixPrepReceipt::new(key, issued, config, native)
        }
        None => MixPrepReceipt::new(
            key,
            Issued::WithoutCrates,
            String::new(),
            &NativePrep::default(),
        ),
    };
    receipt?.encode().map(Some)
}

/// `ERL_AFLAGS` as the user set it, without the part an enclosing `dreamvm`
/// put in front for its own project.
pub(crate) fn user_aflags() -> Option<OsString> {
    let flags = std::env::var_os("ERL_AFLAGS")?;
    let generated = MixPrepReceipt::inherited().map_or_else(String::new, |r| r.aflags);
    let user = strip_generated_aflags(&flags, &generated);
    (!user.is_empty()).then_some(user)
}

fn strip_generated_aflags(flags: &OsStr, generated: &str) -> OsString {
    match flags.to_str().and_then(|text| text.strip_prefix(generated)) {
        Some(user) if !generated.is_empty() => OsString::from(user.trim_start()),
        _ => flags.to_owned(),
    }
}

/// How this process was started.
pub(crate) enum MixCommandLine {
    /// Through a program name of `mix`.
    Linked,
    /// As `dreamvm mix`.
    Subcommand,
    Other,
}

impl MixCommandLine {
    pub(crate) fn current() -> Self {
        let mut args = std::env::args_os();
        let program = args.next().unwrap_or_default();
        let program = Path::new(&program);
        let name = if cfg!(windows) {
            program.file_stem()
        } else {
            program.file_name()
        };
        if name == Some(OsStr::new("mix")) {
            Self::Linked
        } else if args.next().as_deref() == Some(OsStr::new("mix")) {
            Self::Subcommand
        } else {
            Self::Other
        }
    }
}

/// `dreamvm mix`: run Mix with `args` and the project's Rust crates.
pub(crate) fn run(args: Vec<String>, provider: &mut RuntimeBundleProvider) -> ExitCode {
    match load_crates(&args) {
        Ok(()) => dreamvm_runner::dispatch_runner_command(RunnerCommand::Mix { args }, provider),
        Err(exit) => exit,
    }
}

/// The linked `mix`: load the project's Rust crates for the runner, which
/// dispatches every linked tool by its program name and starts Mix.
///
/// # Errors
///
/// As [`load_crates`].
pub(crate) fn prepare_linked() -> Result<(), ExitCode> {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    load_crates(&args)
}

/// Load the Rust crates for Mix with `args` into this process, preparing them
/// first unless a parent has.
///
/// # Errors
///
/// Returns the exit status when Mix ran in another process, or when the crates
/// cannot be prepared or loaded.
fn load_crates(args: &[String]) -> Result<(), ExitCode> {
    let loaded = match plan(args) {
        Ok(Launch::Here(cdylibs)) => crate::project::preload_cdylibs(cdylibs.into_iter()),
        Ok(Launch::HereWithAmbientCrates) => crate::project::preload_cdylibs_from_env(),
        Ok(Launch::Child(env, _in_use)) => return Err(launch(env)),
        Err(message) => {
            eprintln!("dreamvm mix: {message}");
            return Err(ExitCode::FAILURE);
        }
    };
    loaded.map_err(|message| {
        eprintln!("dreamvm: {message}");
        ExitCode::from(crate::EXIT_INTERNAL)
    })
}

enum Launch {
    /// In this process, with these crate libraries.
    Here(Vec<PathBuf>),
    /// In this process, outside any project, with the crates
    /// `DREAMVM_PRELOAD_CDYLIBS` names.
    HereWithAmbientCrates,
    /// In a fresh process with this environment, holding the generation lock
    /// until the child exits.
    Child(ChildEnv, Option<std::fs::File>),
}

/// Values for a child's environment; `None` removes the variable.
type ChildEnv = [(&'static str, Option<OsString>); 3];

fn process_env(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

fn plan(args: &[String]) -> Result<Launch, String> {
    // Mix answers these without loading the project.
    let shortcut =
        matches!(args, [only] if matches!(only.as_str(), "-h" | "--help" | "-v" | "--version"));
    if shortcut || process_env(GRAPH_PROBE_ENV).is_some_and(|value| value == "1") {
        return Ok(Launch::Here(Vec::new()));
    }
    let mix_dir = std::env::current_dir()
        .map_err(|error| format!("cannot read the current directory: {error}"))?;
    if MixPrepKey::new(&mix_dir, "", process_env).is_none()
        || !DevReloadRegistry::is_dlopen_available()
    {
        return Ok(Launch::HereWithAmbientCrates);
    }

    let another_projects_crates =
        [RECEIPT_ENV, PRELOAD_CDYLIBS_ENV].map(process_env) != [None, None];
    let receipt = MixPrepReceipt::inherited().map(|receipt| {
        // Held first, so that files found intact stay that way.
        let in_use = receipt.files.hold();
        let processes = (std::process::id(), parent_id());
        let coverage = receipt.covers(&mix_dir, args, processes, process_env);
        (coverage, receipt, in_use)
    });
    // Mix uses the files until this process exits.
    let launch = |receipt: MixPrepReceipt, in_use: Option<std::fs::File>| {
        std::mem::forget(in_use);
        receipt.launch()
    };
    let reusable = match receipt {
        Some((Coverage::Yes, receipt, in_use)) => return launch(receipt, in_use),
        Some((Coverage::SameGraph, receipt, in_use)) => Some((receipt, in_use)),
        _ => None,
    };
    let graph = MixGraph::probe(&mix_dir, args, &[]).map_err(|error| error.in_project(&mix_dir))?;
    if let Some((receipt, in_use)) = reusable
        && let Some(prepared) = &receipt.graph
        && prepared.digest == graph.digest()
    {
        return launch(receipt, in_use);
    }

    let mix_env = graph.mix_env.clone();
    let mut native = mix_native_inputs(&mix_dir, graph)?.prepare()?;
    if native.is_empty() && !another_projects_crates {
        return Ok(Launch::Here(Vec::new()));
    }
    let key = MixPrepKey::new(&mix_dir, &mix_env, process_env)
        .ok_or_else(|| format!("{} no longer has a mix.exs", mix_dir.display()))?;
    let config = config_digest(&mix_dir, &mix_env, process_env)?;
    let issued = Issued::ToProcess(std::process::id());
    let env = MixPrepReceipt::new(key, issued, config, &native)?.env()?;
    Ok(Launch::Child(env, native.in_use.take()))
}

#[cfg(unix)]
fn parent_id() -> u32 {
    std::os::unix::process::parent_id()
}

#[cfg(not(unix))]
fn parent_id() -> u32 {
    0
}

/// The `dreamvm.toml` project around `mix_dir`, and whether `mix_dir` is the
/// project itself or one of its BEAM subprojects. Any other project merely
/// encloses it.
fn configured_project(
    mix_dir: &Path,
    mix_env: &str,
    lookup: impl Fn(&str) -> Option<OsString> + Copy,
) -> Result<Option<(Project, bool)>, String> {
    let subcommand = if mix_env == "test" {
        SubcommandKind::Test
    } else {
        SubcommandKind::Dev
    };
    let root = canonical(mix_dir);
    let owns = |project: &Project| {
        canonical(&project.dir) == root
            || project
                .beam_projects()
                .iter()
                .any(|beam| canonical(&beam.dir) == root)
    };
    // `DREAMVM_MANIFEST` may still name the project of an enclosing `dreamvm`.
    if lookup("DREAMVM_MANIFEST").is_some()
        && let Ok(Some(project)) = Project::discover_with(mix_dir, subcommand, true, lookup)
        && owns(&project)
    {
        return Ok(Some((project, true)));
    }
    let project = Project::discover_with(mix_dir, subcommand, false, lookup)?;
    Ok(project.map(|project| {
        let owned = owns(&project);
        (project, owned)
    }))
}

/// Identifies the DREAM configuration that applies in `mix_dir`: its files and
/// the settings they resolve to.
fn config_digest(
    mix_dir: &Path,
    mix_env: &str,
    lookup: impl Fn(&str) -> Option<OsString> + Copy,
) -> Result<String, String> {
    let mut digest = Sha256::new();
    if let Some((project, _)) = configured_project(mix_dir, mix_env, lookup)? {
        let local = project.dir.join("dreamvm.local.toml");
        let files = [
            Some(&project.manifest_path),
            (!project.locked).then_some(&local),
            project.runtime_config_path.as_ref(),
        ];
        for file in files.into_iter().flatten() {
            let text = std::fs::read(file).unwrap_or_default();
            digest.update(format!("{file:?} {}\n", text.len()));
            digest.update(text);
        }
        digest.update(format!("{} {:?}", project.profile(), project.config()));
    }
    Ok(format!("{:x}", digest.finalize()))
}

/// The crates and settings `dreamvm mix` prepares in `mix_dir`: those of the
/// `dreamvm.toml` project it belongs to, or just the Mix graph's.
fn mix_native_inputs(mix_dir: &Path, graph: MixGraph) -> Result<NativeInputs, String> {
    let mix_env = graph.mix_env.clone();
    match configured_project(mix_dir, &mix_env, process_env)? {
        Some((project, true)) => project.native_inputs_with(&mix_env, vec![graph]),
        enclosing => {
            let mut inputs = NativeInputs::for_mix(mix_dir, graph)?;
            // An enclosing project's crates are not this one's, but its choice
            // to have no companion modules also holds for its umbrella apps.
            inputs.companion_modules = enclosing
                .and_then(|(project, _)| project.config().rust_companion_modules.clone())
                .filter(Vec::is_empty);
            Ok(inputs)
        }
    }
}

/// Start this command line again with `env` applied.
fn launch(env: ChildEnv) -> ExitCode {
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(error) => {
            eprintln!("dreamvm mix: cannot locate this executable: {error}");
            return ExitCode::FAILURE;
        }
    };
    let mut args = std::env::args_os();
    let program = args.next().unwrap_or_else(|| exe.clone().into());
    let mut command = Command::new(exe);
    command.args(args);
    for (name, value) in env {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
    #[cfg(unix)]
    let error = {
        use std::os::unix::process::CommandExt as _;
        command.arg0(program).exec()
    };
    #[cfg(not(unix))]
    let error = {
        let _ = program;
        match command.status() {
            Ok(status) => {
                return ExitCode::from(u8::try_from(status.code().unwrap_or(1)).unwrap_or(1));
            }
            Err(error) => error,
        }
    };
    eprintln!("dreamvm mix: cannot start Mix: {error}");
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use super::*;

    const HERE: (u32, u32) = (200, 100);

    fn task(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    /// Coverage for the task [`prepared`] issues receipts for.
    fn covers(
        receipt: &MixPrepReceipt,
        dir: &Path,
        lookup: impl Fn(&str) -> Option<OsString> + Copy,
    ) -> Coverage {
        receipt.covers(dir, &task(&["test", "--trace"]), HERE, lookup)
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// A Mix project in `dir`, and a receipt issued for one prepared library.
    fn prepared(dir: &Path, issued: Issued) -> MixPrepReceipt {
        write(&dir.join("mix.exs"), "");
        write(&dir.join("liba.so"), "generation one");
        let native = NativePrep {
            cdylibs: vec![dir.join("liba.so")],
            graphs: vec![MixGraphId {
                project: canonical(dir),
                task: task_digest(&task(&["test", "--trace"])),
                digest: "resolved".to_owned(),
            }],
            ..NativePrep::default()
        };
        let key = MixPrepKey::new(dir, "test", |_| None).expect("a Mix project");
        let config = config_digest(dir, "test", |_| None).unwrap();
        let receipt = MixPrepReceipt::new(key, issued, config, &native).unwrap();
        serde_json::from_str(receipt.encode().unwrap().to_str().unwrap()).unwrap()
    }

    fn mix_env(value: &'static str) -> impl Fn(&str) -> Option<OsString> + Copy {
        move |name| (name == "MIX_ENV").then(|| value.into())
    }

    #[test]
    fn only_the_process_a_receipt_was_issued_to_need_not_ask_mix() {
        let tmp = tempfile::tempdir().unwrap();
        for (issued, expected) in [
            (Issued::ToProcess(HERE.0), Coverage::Yes),
            (Issued::ToProcess(HERE.1), Coverage::SameGraph),
            (Issued::ToChildrenOf(HERE.1), Coverage::Yes),
            (Issued::ToChildrenOf(7), Coverage::SameGraph),
        ] {
            let receipt = prepared(tmp.path(), issued);
            assert_eq!(covers(&receipt, tmp.path(), |_| None), expected);
            assert_eq!(covers(&receipt, tmp.path(), mix_env("test")), expected);
            assert_eq!(covers(&receipt, tmp.path(), mix_env("dev")), Coverage::No);
        }
    }

    #[test]
    fn another_task_must_ask_mix_even_in_the_process_a_receipt_was_issued_to() {
        let tmp = tempfile::tempdir().unwrap();
        for issued in [Issued::ToProcess(HERE.0), Issued::ToChildrenOf(HERE.1)] {
            let mut receipt = prepared(tmp.path(), issued);
            let covers = |receipt: &MixPrepReceipt, args: &[&str]| {
                receipt.covers(tmp.path(), &task(args), HERE, |_| None)
            };
            assert_eq!(covers(&receipt, &["test", "--trace"]), Coverage::Yes);
            for other in [&["compile"][..], &["test"], &["test --trace"], &[]] {
                assert_eq!(covers(&receipt, other), Coverage::SameGraph, "{other:?}");
            }
            receipt.graph = None;
            assert_eq!(covers(&receipt, &["test", "--trace"]), Coverage::SameGraph);
        }
    }

    #[test]
    fn another_project_configuration_or_library_invalidates_a_receipt() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        let manifest = a.join("dreamvm.toml");
        let config = |companions: &str| {
            let text =
                format!("[project]\nname = \"a\"\n[rust]\ncompanion_modules = {companions}\n");
            write(&manifest, &text);
        };
        config("[]");
        let receipt = prepared(&a, Issued::ToProcess(HERE.0));
        let covers = |dir: &Path| covers(&receipt, dir, |_| None);
        assert_eq!(covers(&a), Coverage::Yes);
        write(&b.join("mix.exs"), "");
        assert_eq!(covers(&b), Coverage::No);

        config("[\"a_native\"]");
        assert_eq!(covers(&a), Coverage::No);
        config("[]");
        assert_eq!(covers(&a), Coverage::Yes);
        write(
            &a.join("dreamvm.local.toml"),
            "[rust]\ncompanion_modules = [\"x\"]\n",
        );
        assert_eq!(covers(&a), Coverage::No);
        std::fs::remove_file(a.join("dreamvm.local.toml")).unwrap();

        write(&a.join("liba.so"), "generation two, rebuilt");
        assert_eq!(covers(&a), Coverage::No);
        std::fs::remove_file(a.join("liba.so")).unwrap();
        assert_eq!(covers(&a), Coverage::No);
    }

    #[test]
    fn a_receipt_without_crates_covers_its_environment_only() {
        let tmp = tempfile::tempdir().unwrap();
        write(&tmp.path().join("mix.exs"), "");
        let receipt = child_receipt(tmp.path(), "prod", &[], None)
            .unwrap()
            .unwrap();
        let receipt: MixPrepReceipt = serde_json::from_str(receipt.to_str().unwrap()).unwrap();
        assert_eq!(covers(&receipt, tmp.path(), |_| None), Coverage::No);
        let covers = |env| covers(&receipt, tmp.path(), mix_env(env));
        assert_eq!(covers("prod"), Coverage::Yes);
        assert_eq!(covers("dev"), Coverage::No);
    }

    #[test]
    fn a_directory_without_mix_exs_has_no_key() {
        let tmp = tempfile::tempdir().unwrap();
        write(&tmp.path().join("mix.exs"), "");
        let nested = tmp.path().join("lib");
        std::fs::create_dir(&nested).unwrap();
        assert!(MixPrepKey::new(&nested, "dev", |_| None).is_none());
    }

    #[test]
    fn only_generated_aflags_are_stripped() {
        let strip = |flags: &str, generated| strip_generated_aflags(OsStr::new(flags), generated);
        assert_eq!(
            strip("-pa /a/ebin -extra user", "-pa /a/ebin"),
            "-extra user"
        );
        assert_eq!(strip("-pa /a/ebin", "-pa /a/ebin"), "");
        assert_eq!(strip("-extra user", "-pa /a/ebin"), "-extra user");
        assert_eq!(strip("-extra user", ""), "-extra user");
    }
}
