#[cfg(unix)]
mod unix {
    use std::path::Path;
    use std::process::ExitCode;
    use std::time::Duration;

    use dreamvm::embed::{
        ApplicationBundle, BeamEnvironment, ChildCommandPolicy, RuntimeBundle, ShutdownOutcome, Vm,
        VmConfig,
    };

    const PROBE: &str = r#"
-module(child_tool_probe).
-export([run/0]).

command(Name) ->
    Path = os:find_executable(binary_to_list(Name)),
    {Output, Status} = 'Elixir.System':cmd(
        Name,
        [<<"--version">>],
        [{stderr_to_stdout, true}]
    ),
    {list_to_binary(Path), Status, Output}.

run() ->
    {command(<<"mix">>), command(<<"rebar3">>)}.
"#;

    type CommandResult = (String, i64, String);

    // Each `run/0` eval re-enters this binary as the `mix` and `rebar3` child
    // commands, and each re-entry re-binds the embedded ERTS+Elixir runtime
    // (~49 MB of archives) before answering. A debug build under parallel load
    // spends most of that on the re-bind, so this is sized several times the
    // observed cost rather than near it: a hung child still trips it, but a busy
    // host does not.
    const CHILD_EVAL_DEADLINE: Duration = Duration::from_secs(30);

    fn basename() -> Option<String> {
        std::env::args_os()
            .next()
            .and_then(|path| Path::new(&path).file_name()?.to_str().map(str::to_owned))
    }

    fn start(
        bundle: RuntimeBundle,
        policy: ChildCommandPolicy,
    ) -> Result<Vm, Box<dyn std::error::Error>> {
        Ok(Vm::start_blocking(
            VmConfig::new()
                .runtime_bundle(bundle)
                .beam_environment(BeamEnvironment::empty())
                .child_command_policy(policy),
        )?)
    }

    fn run(bundle: RuntimeBundle) -> Result<(), Box<dyn std::error::Error>> {
        let policy = ChildCommandPolicy::current_executable().with_current_executable("rebar3")?;
        let first = start(bundle.clone(), policy.clone())?;
        let second = start(bundle, policy)?;

        let first_module = first
            .node()
            .compile_and_load_blocking(PROBE, Duration::from_secs(10))
            .map_err(|error| format!("first VM compile_and_load: {error}"))?;
        let second_module = second
            .node()
            .compile_and_load_blocking(PROBE, Duration::from_secs(10))
            .map_err(|error| format!("second VM compile_and_load: {error}"))?;
        assert_eq!(first_module.as_str(), "child_tool_probe");
        assert_eq!(second_module.as_str(), "child_tool_probe");

        let (first_mix, first_rebar): (CommandResult, CommandResult) = first
            .node()
            .eval_blocking("child_tool_probe", "run", &[] as &[u8], CHILD_EVAL_DEADLINE)
            .map_err(|error| format!("first VM child_tool_probe:run/0 eval: {error}"))?;
        let (second_mix, second_rebar): (CommandResult, CommandResult) = second
            .node()
            .eval_blocking("child_tool_probe", "run", &[] as &[u8], CHILD_EVAL_DEADLINE)
            .map_err(|error| format!("second VM child_tool_probe:run/0 eval: {error}"))?;

        for (mix, rebar) in [(&first_mix, &first_rebar), (&second_mix, &second_rebar)] {
            assert_eq!(mix.1, 0, "mix failed: {}", mix.2);
            assert!(mix.2.contains("Mix"), "unexpected mix output: {}", mix.2);
            assert_eq!(rebar.1, 0, "rebar3 failed: {}", rebar.2);
            assert_eq!(rebar.2.trim(), "embedded rebar3 entry point");
        }
        assert_ne!(first_mix.0, second_mix.0);
        assert_ne!(first_rebar.0, second_rebar.0);

        assert_eq!(first.stop_blocking(), ShutdownOutcome::Drained);
        assert_eq!(second.stop_blocking(), ShutdownOutcome::Drained);
        println!("nested child commands used two isolated VM paths");
        Ok(())
    }

    pub(crate) fn main() -> ExitCode {
        if let Some(exit) = dreamvm::toolchain::dispatch() {
            return exit;
        }
        if basename().as_deref() == Some("rebar3") {
            println!("embedded rebar3 entry point");
            return ExitCode::SUCCESS;
        }

        let bundle = match RuntimeBundle::embedded_elixir(ApplicationBundle::empty()) {
            Ok(bundle) => bundle,
            Err(error) => {
                eprintln!("could not bind the embedded runtime: {error}");
                return ExitCode::FAILURE;
            }
        };

        match run(bundle) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("embedded child-command test failed: {error}");
                ExitCode::FAILURE
            }
        }
    }
}

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    unix::main()
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::SUCCESS
}
