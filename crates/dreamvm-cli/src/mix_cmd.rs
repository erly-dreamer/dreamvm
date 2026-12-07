//! `dreamvm mix` and the linked `mix` command: prepare the project's Rust
//! crates, then run Mix with them loaded.
//!
//! Preparation happens once per project and environment. The result reaches
//! Mix, and every `mix` it starts, as a [`MixPrepReceipt`] in
//! `DREAMVM_MIX_PREP_RECEIPT`. A nested `mix` reuses it only for the same
//! project, environment, and target, so a test that runs `mix` in another
//! project prepares that project's own crates.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use dreamvm_host_runtime::config::unified::SubcommandKind;
use dreamvm_host_runtime::dev_reload::{AbiStamp, DevReloadRegistry};
use dreamvm_runner::{RunnerCommand, RuntimeBundleProvider};
use serde::{Deserialize, Serialize};

use crate::companions::FileStamp;
use crate::mix_graph::{GRAPH_PROBE_ENV, MixGraph, canonical};
use crate::project::{NativeInputs, NativePrep, PRELOAD_CDYLIBS_ENV, Project};

/// Carries a [`MixPrepReceipt`] to Mix and the programs it starts.
pub(crate) const RECEIPT_ENV: &str = "DREAMVM_MIX_PREP_RECEIPT";

/// The project a Mix invocation works on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct MixPrepKey {
    /// Canonical directory of the project.
    project_root: String,
    /// Canonical `mix.exs`, or the file `MIX_EXS` names.
    mix_exs: String,
    /// Canonical `MIX_DEPS_PATH`, or `<project>/deps`.
    deps_path: String,
}

/// What the caller asked of Mix, before `mix.exs` has a say.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct MixRequest {
    mix_env: Option<String>,
    mix_target: Option<String>,
    task: Option<String>,
}

/// A prepared set of Rust crates and the Mix invocations it is good for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MixPrepReceipt {
    key: MixPrepKey,
    mix_env: String,
    mix_target: String,
    /// The request Mix resolved to `mix_env` and `mix_target`. `None` when
    /// `dreamvm` itself chose the environment, whatever the task.
    request: Option<MixRequest>,
    /// [`AbiStamp::HOST`] of the `dreamvm` that prepared the crates.
    abi: Vec<u8>,
    /// Every prepared library and companion module.
    artifacts: Vec<(PathBuf, FileStamp)>,
    /// What preparation put in front of the user's `ERL_AFLAGS`.
    aflags: String,
}

/// Whether a receipt covers an invocation.
#[derive(Debug, PartialEq, Eq)]
enum Coverage {
    Yes,
    No,
    /// Only `mix.exs` can tell which environment the task selects.
    AskMix,
}

/// One Mix invocation.
struct Invocation {
    key: MixPrepKey,
    request: MixRequest,
}

impl Invocation {
    /// Mix in `mix_dir` with the environment `lookup` reads, or `None` when
    /// there is no project there. Like Mix, this does not look in parent
    /// directories.
    fn new(
        mix_dir: &Path,
        task: Option<String>,
        lookup: impl Fn(&str) -> Option<OsString>,
    ) -> Option<Self> {
        let mix_exs = mix_dir.join(lookup("MIX_EXS").unwrap_or_else(|| "mix.exs".into()));
        if !mix_exs.is_file() {
            return None;
        }
        let deps_path = match lookup("MIX_DEPS_PATH") {
            Some(path) => mix_dir.join(path),
            None => mix_dir.join("deps"),
        };
        let text = |path: &Path| canonical(path).to_string_lossy().into_owned();
        let value = |name| lookup(name).map(|value| value.to_string_lossy().into_owned());
        Some(Self {
            key: MixPrepKey {
                project_root: text(mix_dir),
                mix_exs: text(&mix_exs),
                deps_path: text(&deps_path),
            },
            request: MixRequest {
                mix_env: value("MIX_ENV"),
                mix_target: value("MIX_TARGET"),
                task,
            },
        })
    }
}

impl MixPrepReceipt {
    fn new(
        key: MixPrepKey,
        (mix_env, mix_target): (&str, &str),
        request: Option<MixRequest>,
        native: &NativePrep,
    ) -> Result<Self, String> {
        let mut artifacts = native.cdylibs.clone();
        if let Some(ebin) = &native.companion_ebin {
            let beams = std::fs::read_dir(ebin)
                .map_err(|error| format!("cannot read {}: {error}", ebin.display()))?;
            artifacts.extend(beams.flatten().map(|entry| entry.path()));
        }
        artifacts.sort();
        let artifacts = artifacts
            .into_iter()
            .map(|path| match FileStamp::of(&path) {
                Ok(stamp) => Ok((path, stamp)),
                Err(error) => Err(format!("cannot read {}: {error}", path.display())),
            })
            .collect::<Result<_, String>>()?;
        Ok(Self {
            key,
            mix_env: mix_env.to_owned(),
            mix_target: mix_target.to_owned(),
            request,
            abi: AbiStamp::HOST.to_bytes().to_vec(),
            artifacts,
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

    fn covers(&self, key: &MixPrepKey, request: &MixRequest) -> Coverage {
        let intact = self.abi == AbiStamp::HOST.to_bytes()
            && self
                .artifacts
                .iter()
                .all(|(path, stamp)| FileStamp::of(path).is_ok_and(|now| now == *stamp));
        if self.key != *key || !intact {
            return Coverage::No;
        }
        // An unset variable leaves the choice to `mix.exs`, which answers the
        // same for the same task.
        let check = |asked: &Option<String>, resolved: &str, then: Option<&Option<String>>| match (
            asked, then,
        ) {
            (Some(asked), _) if asked == resolved => Coverage::Yes,
            (Some(_), _) => Coverage::No,
            (None, Some(None)) => Coverage::Yes,
            (None, _) => Coverage::AskMix,
        };
        let same_task = self
            .request
            .as_ref()
            .filter(|then| then.task == request.task);
        let env = check(
            &request.mix_env,
            &self.mix_env,
            same_task.map(|then| &then.mix_env),
        );
        let target = match &self.request {
            None => check(&request.mix_target, &self.mix_target, Some(&None)),
            Some(_) => check(
                &request.mix_target,
                &self.mix_target,
                same_task.map(|then| &then.mix_target),
            ),
        };
        match (env, target) {
            (Coverage::No, _) | (_, Coverage::No) => Coverage::No,
            (Coverage::Yes, Coverage::Yes) => Coverage::Yes,
            _ => Coverage::AskMix,
        }
    }
}

/// The encoded receipt for a Mix child that `dreamvm` starts in `mix_dir` with
/// `MIX_ENV` set to `mix_env`, so the child runs with `native` as it is
/// instead of preparing the project again. `None` when `mix_dir` has no
/// project.
///
/// # Errors
///
/// Returns a message when a prepared file has disappeared.
pub(crate) fn child_receipt(
    mix_dir: &Path,
    mix_env: &str,
    deps_path: Option<&Path>,
    native: &NativePrep,
) -> Result<Option<OsString>, String> {
    let invocation = Invocation::new(mix_dir, None, |name| match (name, deps_path) {
        ("MIX_DEPS_PATH", Some(path)) => Some(path.into()),
        _ => std::env::var_os(name),
    });
    let Some(invocation) = invocation else {
        return Ok(None);
    };
    let target = invocation.request.mix_target.as_deref().unwrap_or("host");
    MixPrepReceipt::new(invocation.key, (mix_env, target), None, native)?
        .encode()
        .map(Some)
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

/// Whether this process was started as `mix`, or as `dreamvm mix`.
pub(crate) struct MixCommandLine {
    /// Started through a program name of `mix`.
    pub linked: bool,
    /// Either spelling.
    pub is_mix: bool,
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
        let linked = name == Some(OsStr::new("mix"));
        Self {
            linked,
            is_mix: linked || args.next().as_deref() == Some(OsStr::new("mix")),
        }
    }
}

/// Run Mix with `args`, preparing the project's Rust crates first when a
/// parent has not.
pub(crate) fn run(args: Vec<String>, provider: &mut RuntimeBundleProvider) -> ExitCode {
    match plan(&args) {
        Ok(Launch::Here) => {}
        Ok(Launch::HereWithCrates) => {
            if let Err(message) = crate::project::preload_cdylibs_from_env() {
                eprintln!("dreamvm: {message}");
                return ExitCode::from(crate::EXIT_INTERNAL);
            }
        }
        Ok(Launch::Child(child)) => return launch(child),
        Err(message) => {
            eprintln!("dreamvm mix: {message}");
            return ExitCode::FAILURE;
        }
    }
    // Answers for a program name of `mix`.
    if let Some(exit) = dreamvm_runner::dispatch_cli(provider) {
        return exit;
    }
    dreamvm_runner::dispatch_runner_command(RunnerCommand::Mix { args }, provider)
}

enum Launch {
    /// In this process, with no Rust crates.
    Here,
    /// In this process, with the crates `DREAMVM_PRELOAD_CDYLIBS` names.
    HereWithCrates,
    /// In a fresh process whose environment carries the prepared crates.
    Child(ChildEnv),
}

/// Values for a child's environment; `None` removes the variable.
type ChildEnv = [(&'static str, Option<OsString>); 3];

fn plan(args: &[String]) -> Result<Launch, String> {
    let is_set = |name| std::env::var_os(name).is_some_and(|value| value == "1");
    let shortcut =
        matches!(args, [only] if matches!(only.as_str(), "-h" | "--help" | "-v" | "--version"));
    if shortcut
        || is_set(GRAPH_PROBE_ENV)
        || is_set(dreamvm_host_runtime::toolchain_discovery::OTP_DISCOVERY_SENTINEL_ENV)
    {
        return Ok(Launch::Here);
    }
    let mix_dir = std::env::current_dir()
        .map_err(|error| format!("cannot read the current directory: {error}"))?;
    let invocation = Invocation::new(&mix_dir, args.first().cloned(), |name| {
        std::env::var_os(name)
    });
    let Some(invocation) = invocation.filter(|_| DevReloadRegistry::is_dlopen_available()) else {
        return Ok(Launch::HereWithCrates);
    };

    let receipt = MixPrepReceipt::inherited();
    let coverage = receipt.as_ref().map_or(Coverage::No, |receipt| {
        receipt.covers(&invocation.key, &invocation.request)
    });
    if coverage == Coverage::Yes {
        return Ok(Launch::HereWithCrates);
    }
    let another_projects_crates =
        receipt.is_some() || std::env::var_os(PRELOAD_CDYLIBS_ENV).is_some();

    let (native, resolved) = match MixGraph::probe(&mix_dir, args, &[]) {
        Ok(graph) => {
            if coverage == Coverage::AskMix
                && receipt.is_some_and(|receipt| {
                    receipt.mix_env == graph.mix_env && receipt.mix_target == graph.mix_target
                })
            {
                return Ok(Launch::HereWithCrates);
            }
            let native = mix_native_inputs(&mix_dir, &graph)?.prepare()?;
            (native, (graph.mix_env, graph.mix_target))
        }
        Err(reason) => {
            // Mix reports a broken project better than this command could.
            eprintln!(
                "dreamvm: Rust crates are not loaded; Mix cannot read this project: {reason}"
            );
            let or = |value: &Option<String>, default: &str| {
                value.clone().unwrap_or_else(|| default.to_owned())
            };
            let request = &invocation.request;
            let resolved = (or(&request.mix_env, "dev"), or(&request.mix_target, "host"));
            (NativePrep::default(), resolved)
        }
    };
    if native.is_empty() && !another_projects_crates {
        return Ok(Launch::Here);
    }
    let preload = native.preload_list()?;
    let aflags = match native.companion_aflags() {
        Some(generated) => Some(crate::project::join_aflags(&generated, user_aflags())),
        None => user_aflags(),
    };
    let receipt = MixPrepReceipt::new(
        invocation.key,
        (&resolved.0, &resolved.1),
        Some(invocation.request),
        &native,
    )?;
    Ok(Launch::Child([
        (PRELOAD_CDYLIBS_ENV, preload),
        ("ERL_AFLAGS", aflags),
        (RECEIPT_ENV, Some(receipt.encode()?)),
    ]))
}

/// The crates and settings `dreamvm mix` prepares in `mix_dir`: those of the
/// `dreamvm.toml` project it belongs to, or just the Mix graph's.
fn mix_native_inputs(mix_dir: &Path, graph: &MixGraph) -> Result<NativeInputs, String> {
    let subcommand = if graph.mix_env == "test" {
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
    let selected = std::env::var_os("DREAMVM_MANIFEST")
        .and_then(|_| Project::discover_in(mix_dir, None, None, None, false, subcommand).ok()?)
        .filter(owns);
    let project = match selected {
        Some(project) => Some(project),
        None => Project::discover_from_files(mix_dir, subcommand)?,
    };
    match project {
        Some(project) if owns(&project) => {
            project.native_inputs_with(&graph.mix_env, std::slice::from_ref(graph))
        }
        enclosing => {
            let mut inputs = NativeInputs::for_mix(mix_dir, graph)?;
            // An enclosing project's crates are not this one's, but its choice
            // to have no companion modules also holds for its umbrella apps.
            inputs.companion_modules = enclosing
                .and_then(|project| project.config().rust_companion_modules.clone())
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

    fn request(mix_env: Option<&str>, task: &str) -> MixRequest {
        MixRequest {
            mix_env: mix_env.map(str::to_owned),
            mix_target: None,
            task: Some(task.to_owned()),
        }
    }

    fn invocation(dir: &Path, env: &'static [(&'static str, &'static str)]) -> Invocation {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("mix.exs"), "").unwrap();
        Invocation::new(dir, Some("test".to_owned()), |name| {
            env.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.into())
        })
        .expect("a Mix project")
    }

    #[test]
    fn a_receipt_covers_the_same_project_environment_and_target_only() {
        let tmp = tempfile::tempdir().unwrap();
        let here = invocation(&tmp.path().join("a"), &[]);
        let library = tmp.path().join("liba.so");
        std::fs::write(&library, "generation one").unwrap();
        let native = NativePrep {
            cdylibs: vec![library.clone()],
            ..NativePrep::default()
        };
        let receipt = MixPrepReceipt::new(
            here.key.clone(),
            ("test", "host"),
            Some(request(None, "test")),
            &native,
        )
        .unwrap();
        let receipt: MixPrepReceipt =
            serde_json::from_str(receipt.encode().unwrap().to_str().unwrap()).unwrap();

        // The process `dreamvm mix test` becomes, and `mix test` inside it.
        assert_eq!(receipt.covers(&here.key, &here.request), Coverage::Yes);
        let covers = |request| receipt.covers(&here.key, &request);
        assert_eq!(covers(request(Some("test"), "test")), Coverage::Yes);
        assert_eq!(covers(request(Some("dev"), "test")), Coverage::No);
        // `mix.exs` may prefer any environment or target for another task.
        assert_eq!(covers(request(None, "compile")), Coverage::AskMix);
        assert_eq!(covers(request(Some("test"), "compile")), Coverage::AskMix);
        let firmware = MixRequest {
            mix_target: Some("rpi4".to_owned()),
            ..request(None, "test")
        };
        assert_eq!(covers(firmware), Coverage::No);

        let elsewhere = invocation(&tmp.path().join("b"), &[]);
        assert_eq!(
            receipt.covers(&elsewhere.key, &elsewhere.request),
            Coverage::No
        );
        let other_deps = invocation(&tmp.path().join("a"), &[("MIX_DEPS_PATH", "vendor")]);
        assert_eq!(
            receipt.covers(&other_deps.key, &other_deps.request),
            Coverage::No
        );

        std::fs::write(&library, "generation two, rebuilt").unwrap();
        assert_eq!(receipt.covers(&here.key, &here.request), Coverage::No);
        std::fs::remove_file(&library).unwrap();
        assert_eq!(receipt.covers(&here.key, &here.request), Coverage::No);
    }

    #[test]
    fn a_receipt_from_dreamvm_itself_covers_every_task_in_its_environment() {
        let tmp = tempfile::tempdir().unwrap();
        let here = invocation(tmp.path(), &[]);
        let receipt = MixPrepReceipt::new(
            here.key.clone(),
            ("prod", "host"),
            None,
            &NativePrep::default(),
        )
        .unwrap();
        for task in ["deps.get", "compile"] {
            assert_eq!(
                receipt.covers(&here.key, &request(Some("prod"), task)),
                Coverage::Yes
            );
        }
        assert_eq!(
            receipt.covers(&here.key, &request(None, "compile")),
            Coverage::AskMix
        );
    }

    #[test]
    fn a_directory_without_mix_exs_is_not_an_invocation() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("mix.exs"), "").unwrap();
        let nested = tmp.path().join("lib");
        std::fs::create_dir(&nested).unwrap();
        assert!(Invocation::new(&nested, None, |_| None).is_none());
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
