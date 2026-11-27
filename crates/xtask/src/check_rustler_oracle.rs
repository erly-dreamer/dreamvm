//! Stock-BEAM Rustler oracle: differential check of the Rustler NIF surface against OTP.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::bounded::run_command_bounded;
use crate::workspace_metadata;

const ORACLE_EXPR: &str = "Application.ensure_all_started(:ported_nif); corpus = PortedNif.verify!(); {bytes, referenced, copied} = PortedNif.subbinary_representation_probe(); thresholds = PortedNif.subbinary_threshold_probe(); lifecycle = PortedNif.load_nif_lifecycle_probe(); init_report = PortedNif.rustler_init_report_probe(); leaf = PortedNif.rustler_leaf_probe(); scheduler_thread = PortedNif.rustler_scheduler_thread_probe(); serde = PortedNif.rustler_serde_probe(); resource_generation = {PortedNif.rustler_resource_binary_probe(), PortedNif.rustler_resource_generation_probe()}; dirty_vm = PortedNif.rustler_dirty_vm_probe(); signal_order = PortedNif.rustler_signal_order_probe(); :ok = :logger.remove_handler(:default); rustler_logger = PortedNif.rustler_logger_dependency_probe(); IO.puts(\"PORTED_NIF=\" <> Base.encode64(:erlang.term_to_binary(corpus))); IO.puts(\"PORTED_NIF_SUBBINARY=#{bytes}/#{referenced}/#{copied}\"); IO.puts(\"PORTED_NIF_SUBBINARY_THRESHOLDS=\" <> Base.encode64(:erlang.term_to_binary(thresholds))); IO.puts(\"PORTED_NIF_LOAD_LIFECYCLE=\" <> Base.encode64(:erlang.term_to_binary(lifecycle))); IO.puts(\"PORTED_NIF_INIT=\" <> Base.encode64(:erlang.term_to_binary(init_report))); IO.puts(\"PORTED_NIF_LEAF=\" <> Base.encode64(:erlang.term_to_binary(leaf))); IO.puts(\"PORTED_NIF_SCHEDULER_THREAD=\" <> Base.encode64(:erlang.term_to_binary(scheduler_thread))); IO.puts(\"PORTED_NIF_SERDE=\" <> Base.encode64(:erlang.term_to_binary(serde))); IO.puts(\"PORTED_NIF_RESOURCE_GENERATION=\" <> Base.encode64(:erlang.term_to_binary(resource_generation))); IO.puts(\"PORTED_NIF_DIRTY_VM=\" <> Base.encode64(:erlang.term_to_binary(dirty_vm))); IO.puts(\"PORTED_NIF_SIGNAL_ORDER=\" <> Base.encode64(:erlang.term_to_binary(signal_order))); IO.puts(\"PORTED_NIF_RUSTLER_LOGGER=\" <> Base.encode64(:erlang.term_to_binary(rustler_logger)))";

const RESOURCE_LIFECYCLE_ORACLE_EXPR: &str = "Application.ensure_all_started(:ported_nif); destructor = PortedNif.rustler_resource_destructor_probe(); stateful = PortedNif.rustler_stateful_resource_probe(); gc = PortedNif.rustler_resource_gc_probe(); IO.puts(\"PORTED_NIF_RESOURCE_DESTRUCTOR=\" <> Base.encode64(:erlang.term_to_binary(destructor))); IO.puts(\"PORTED_NIF_STATEFUL_RESOURCE=\" <> Base.encode64(:erlang.term_to_binary(stateful))); IO.puts(\"PORTED_NIF_RESOURCE_GC=\" <> Base.encode64(:erlang.term_to_binary(gc)))";

#[derive(Debug, Default, PartialEq, Eq)]
struct RustlerOracleArgs {
    dream_executable: Option<PathBuf>,
    save_stock: Option<PathBuf>,
    reuse_stock: Option<PathBuf>,
}

fn parse_args(args: &[String]) -> Result<RustlerOracleArgs, String> {
    let usage = "usage: cargo xtask check-rustler-oracle [--dream-executable PATH] [--save-stock PATH | --reuse-stock PATH]";
    let mut parsed = RustlerOracleArgs::default();
    let mut index = 0;
    while index < args.len() {
        let Some(value) = args.get(index + 1) else {
            return Err(usage.to_owned());
        };
        match args[index].as_str() {
            "--dream-executable" if parsed.dream_executable.is_none() => {
                parsed.dream_executable = Some(PathBuf::from(value));
            }
            "--save-stock" if parsed.save_stock.is_none() => {
                parsed.save_stock = Some(PathBuf::from(value));
            }
            "--reuse-stock" if parsed.reuse_stock.is_none() => {
                parsed.reuse_stock = Some(PathBuf::from(value));
            }
            _ => return Err(usage.to_owned()),
        }
        index += 2;
    }
    if parsed.save_stock.is_some() && parsed.reuse_stock.is_some() {
        return Err(usage.to_owned());
    }
    if parsed.reuse_stock.is_some() && parsed.dream_executable.is_none() {
        return Err(usage.to_owned());
    }
    Ok(parsed)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StockOracleCapture {
    value_corpus: String,
    resource_lifecycle: String,
    custom_tracer: String,
}

impl StockOracleCapture {
    fn encode(&self) -> String {
        format!(
            "rustler-stock-oracle-v1\n{}\n{}{}\n{}{}\n{}",
            self.value_corpus.len(),
            self.value_corpus,
            self.resource_lifecycle.len(),
            self.resource_lifecycle,
            self.custom_tracer.len(),
            self.custom_tracer,
        )
    }

    fn decode(raw: &str) -> Result<Self, String> {
        fn take_field(input: &str) -> Result<(String, &str), String> {
            let (len_str, tail) = input
                .split_once('\n')
                .ok_or_else(|| "truncated stock Rustler oracle capture length".to_owned())?;
            let len: usize = len_str
                .parse()
                .map_err(|error| format!("invalid stock Rustler oracle length: {error}"))?;
            if tail.len() < len {
                return Err("truncated stock Rustler oracle capture payload".to_owned());
            }
            Ok((tail[..len].to_owned(), &tail[len..]))
        }

        let rest = raw
            .strip_prefix("rustler-stock-oracle-v1\n")
            .ok_or_else(|| "invalid stock Rustler oracle capture header".to_owned())?;
        let (value_corpus, rest) = take_field(rest)?;
        let (resource_lifecycle, rest) = take_field(rest)?;
        let (custom_tracer, rest) = take_field(rest)?;
        if !rest.is_empty() {
            return Err("unexpected trailing bytes in stock Rustler oracle capture".to_owned());
        }
        Ok(Self {
            value_corpus,
            resource_lifecycle,
            custom_tracer,
        })
    }
}

fn tracer_expression(fixture_directory: &Path) -> String {
    format!(
        "Application.ensure_all_started(:ported_nif); {{:ok, %{{module: module, config: config}} = handler}} = :logger.get_handler_config(:default); :ok = :logger.remove_handler(:default); :ok = :logger.add_handler(:default, module, Map.put(Map.drop(handler, [:id, :module]), :config, Map.put(config, :type, :standard_error))); {{:module, PortedNif.Native}} = :code.ensure_loaded(PortedNif.Native); true = :code.add_patha(String.to_charlist({:?})); IO.puts(\"PORTED_NIF_CUSTOM_TRACER=#{{:selected_custom_tracer.run()}}\")",
        fixture_directory.to_string_lossy(),
    )
}

pub(crate) fn cmd_check_rustler_oracle(args: &[String]) -> Result<(), String> {
    let parsed = parse_args(args)?;
    let dream_executable = parsed
        .dream_executable
        .map(|path| {
            std::fs::canonicalize(&path).map_err(|error| {
                format!(
                    "cannot resolve DREAM executable {}: {error}",
                    path.display()
                )
            })
        })
        .transpose()?;
    let metadata = workspace_metadata()?;
    let root = PathBuf::from(metadata.workspace_root.as_str());
    let fixture_directory = root.join("crates/dreamvm-test-support/fixtures");
    let tracer_expr = tracer_expression(&fixture_directory);

    let stock = if let Some(reuse_path) = &parsed.reuse_stock {
        let raw = std::fs::read_to_string(reuse_path).map_err(|error| {
            format!(
                "cannot read captured stock Rustler oracle {}: {error}",
                reuse_path.display()
            )
        })?;
        StockOracleCapture::decode(&raw)?
    } else {
        let capture = run_stock_oracle(&root, metadata.target_directory.as_str(), &tracer_expr)?;
        if let Some(save_path) = &parsed.save_stock {
            if let Some(parent) = save_path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent).map_err(|error| {
                    format!(
                        "cannot create stock Rustler oracle directory {}: {error}",
                        parent.display()
                    )
                })?;
            }
            std::fs::write(save_path, capture.encode()).map_err(|error| {
                format!(
                    "cannot write stock Rustler oracle {}: {error}",
                    save_path.display()
                )
            })?;
        }
        capture
    };

    if let Some(executable) = dream_executable {
        // Run from an isolated temporary directory with a cleared environment (retaining
        // only PATH, HOME pointing to the temp dir, and empty ERL_LIBS). This ensures
        // the assembled standalone executable does not rely on ambient workspace artifacts
        // or host environment variables. Note that reproducing failures with an inherited
        // host environment or in the workspace directory may pass while this isolated stage fails.
        let run_dir = tempfile::tempdir()
            .map_err(|error| format!("cannot create temporary run directory: {error}"))?;
        let path_env = std::env::var("PATH").unwrap_or_default();
        for (name, expression, expected) in [
            ("value corpus", ORACLE_EXPR, stock.value_corpus.as_bytes()),
            (
                "resource lifecycle",
                RESOURCE_LIFECYCLE_ORACLE_EXPR,
                stock.resource_lifecycle.as_bytes(),
            ),
            (
                "custom tracer",
                tracer_expr.as_str(),
                stock.custom_tracer.as_bytes(),
            ),
        ] {
            let mut command = Command::new(&executable);
            command
                .current_dir(run_dir.path())
                .env_clear()
                .env("PATH", &path_env)
                .env("HOME", run_dir.path())
                .env("ERL_LIBS", "")
                .args(["elixir", "-e", expression]);
            let actual = run_command_bounded(&mut command, std::time::Duration::from_secs(120))
                .map_err(|error| format!("DREAM Rustler {name}: {error}"))?;
            // The corpus panics inside NIFs on purpose. OTP contains each as `nif_panicked`
            // and writes a crash dump only when the VM itself dies.
            for dump in ["erl_crash.dump", "erl_crash.dump.cbor"] {
                if run_dir.path().join(dump).exists() {
                    return Err(format!(
                        "DREAM Rustler {name} wrote {dump} although the VM kept running:\nstderr:\n{}",
                        String::from_utf8_lossy(&actual.stderr)
                    ));
                }
            }
            if !actual.status.success() || actual.stdout != expected {
                return Err(format!(
                    "DREAM Rustler {name} differs from stock OTP (exit {}):\n(note: runs in an isolated tempdir with env_clear(), PATH, HOME=tempdir, and ERL_LIBS=\"\"; an inherited-env run may pass while this fails)\nexpected:\n{}\nstdout:\n{}\nstderr:\n{}",
                    actual.status.code().unwrap_or(-1),
                    String::from_utf8_lossy(expected),
                    String::from_utf8_lossy(&actual.stdout),
                    String::from_utf8_lossy(&actual.stderr),
                ));
            }
        }
        eprintln!("check-rustler-oracle: assembled DREAM agrees with stock BEAM");
    } else {
        eprintln!("check-rustler-oracle: stock BEAM oracle ok");
    }
    Ok(())
}

fn run_stock_oracle(
    root: &Path,
    target_directory: &str,
    tracer_expr: &str,
) -> Result<StockOracleCapture, String> {
    let oracle_dir = root.join("acceptance/rustler_oracle");

    let rustler_format = Command::new("cargo")
        .current_dir(&oracle_dir)
        .args([
            "fmt",
            "--manifest-path",
            "native/rustler/Cargo.toml",
            "--",
            "--check",
        ])
        .status()
        .map_err(|error| format!("failed to check Rustler oracle formatting: {error}"))?;
    if !rustler_format.success() {
        return Err("Rustler oracle formatting check failed".to_owned());
    }

    let elixir_format = Command::new("mise")
        .current_dir(&oracle_dir)
        .args(["exec", "--", "mix", "format", "--check-formatted"])
        .status()
        .map_err(|error| format!("failed to check Rustler oracle Elixir formatting: {error}"))?;
    if !elixir_format.success() {
        return Err("Rustler oracle Elixir formatting check failed".to_owned());
    }

    let rustler_target = PathBuf::from(target_directory).join("ported-nif-rustler");
    let rustler_build = Command::new("cargo")
        .current_dir(&oracle_dir)
        .args([
            "build",
            "--locked",
            "--manifest-path",
            "native/rustler/Cargo.toml",
            "--target-dir",
        ])
        .arg(&rustler_target)
        .status()
        .map_err(|error| format!("failed to build the Rustler oracle: {error}"))?;
    if !rustler_build.success() {
        return Err(format!(
            "Rustler oracle build failed (exit {})",
            rustler_build.code().unwrap_or(-1)
        ));
    }

    let mix_build = oracle_dir.join("_build");
    if mix_build.exists() {
        std::fs::remove_dir_all(&mix_build)
            .map_err(|error| format!("cannot clear the Rustler oracle Mix build: {error}"))?;
    }
    let mix_compile = Command::new("mise")
        .current_dir(&oracle_dir)
        .env("MIX_ENV", "dev")
        .args(["exec", "--", "mix", "compile"])
        .status()
        .map_err(|error| format!("failed to compile the Rustler oracle wrapper: {error}"))?;
    if !mix_compile.success() {
        return Err(format!(
            "Rustler oracle wrapper compilation failed (exit {})",
            mix_compile.code().unwrap_or(-1)
        ));
    }

    let oracle_library = rustler_target.join("debug").join(format!(
        "{}ported_nif_rustler{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ));
    let oracle_priv = mix_build.join("dev/lib/ported_nif/priv");
    std::fs::create_dir_all(&oracle_priv)
        .map_err(|error| format!("cannot create the Rustler oracle priv directory: {error}"))?;
    std::fs::copy(
        &oracle_library,
        oracle_priv.join(format!(
            "{}ported_nif{}",
            std::env::consts::DLL_PREFIX,
            std::env::consts::DLL_SUFFIX
        )),
    )
    .map_err(|error| {
        format!(
            "cannot install Rustler oracle library {}: {error}",
            oracle_library.display()
        )
    })?;

    // The probe traces delivery to `logger_proxy` itself. Remove only the
    // downstream console handler so its timestamped rendering cannot pollute
    // this exact stdout oracle.
    let oracle = Command::new("mise")
        .current_dir(&oracle_dir)
        .env("MIX_ENV", "dev")
        .args(["exec", "--", "mix", "run", "--no-start", "-e", ORACLE_EXPR])
        .output()
        .map_err(|error| format!("failed to run the Rustler oracle: {error}"))?;
    if !oracle.status.success() {
        return Err(format!(
            "Rustler oracle failed (exit {}):\nstdout:\n{}\nstderr:\n{}",
            oracle.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&oracle.stdout),
            String::from_utf8_lossy(&oracle.stderr)
        ));
    }
    let oracle_stdout = String::from_utf8(oracle.stdout)
        .map_err(|error| format!("Rustler oracle output was not UTF-8: {error}"))?;
    let mut oracle_lines = oracle_stdout.lines();
    let expected = oracle_lines.next().unwrap_or_default();
    let stock_subbinary = oracle_lines.next().unwrap_or_default();
    let stock_subbinary_thresholds = oracle_lines.next().unwrap_or_default();
    let stock_lifecycle = oracle_lines.next().unwrap_or_default();
    let stock_init = oracle_lines.next().unwrap_or_default();
    let stock_leaf = oracle_lines.next().unwrap_or_default();
    let stock_scheduler_thread = oracle_lines.next().unwrap_or_default();
    let stock_serde = oracle_lines.next().unwrap_or_default();
    let stock_resource_generation = oracle_lines.next().unwrap_or_default();
    let stock_dirty_vm = oracle_lines.next().unwrap_or_default();
    let stock_signal_order = oracle_lines.next().unwrap_or_default();
    let stock_rustler_logger = oracle_lines.next().unwrap_or_default();
    if !expected.starts_with("PORTED_NIF=")
        || stock_subbinary != "PORTED_NIF_SUBBINARY=128/1048576/128"
        || !stock_subbinary_thresholds.starts_with("PORTED_NIF_SUBBINARY_THRESHOLDS=")
        || !stock_lifecycle.starts_with("PORTED_NIF_LOAD_LIFECYCLE=")
        || !stock_init.starts_with("PORTED_NIF_INIT=")
        || !stock_leaf.starts_with("PORTED_NIF_LEAF=")
        || !stock_scheduler_thread.starts_with("PORTED_NIF_SCHEDULER_THREAD=")
        || !stock_serde.starts_with("PORTED_NIF_SERDE=")
        || !stock_resource_generation.starts_with("PORTED_NIF_RESOURCE_GENERATION=")
        || !stock_dirty_vm.starts_with("PORTED_NIF_DIRTY_VM=")
        || !stock_signal_order.starts_with("PORTED_NIF_SIGNAL_ORDER=")
        || !stock_rustler_logger.starts_with("PORTED_NIF_RUSTLER_LOGGER=")
        || oracle_lines.next().is_some()
    {
        return Err(format!(
            "unexpected Rustler oracle output: {oracle_stdout:?}"
        ));
    }

    // Keep scheduler-owned resource lifecycle proofs separate from the value
    // corpus: they are asynchronous output, not return-value codecs.
    // This second invocation reuses the already-built stock shared library.
    let resource_lifecycle_oracle = Command::new("mise")
        .current_dir(&oracle_dir)
        .env("MIX_ENV", "dev")
        .args([
            "exec",
            "--",
            "mix",
            "run",
            "--no-start",
            "-e",
            RESOURCE_LIFECYCLE_ORACLE_EXPR,
        ])
        .output()
        .map_err(|error| format!("failed to run the Rustler resource lifecycle oracle: {error}"))?;
    if !resource_lifecycle_oracle.status.success() {
        return Err(format!(
            "Rustler resource lifecycle oracle failed (exit {}):\nstdout:\n{}\nstderr:\n{}",
            resource_lifecycle_oracle.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&resource_lifecycle_oracle.stdout),
            String::from_utf8_lossy(&resource_lifecycle_oracle.stderr)
        ));
    }
    let stock_resource_lifecycle = String::from_utf8(resource_lifecycle_oracle.stdout)
        .map_err(|error| format!("Rustler resource lifecycle output was not UTF-8: {error}"))?;
    let mut stock_resource_lines = stock_resource_lifecycle.lines();
    let stock_resource_destructor = stock_resource_lines.next().unwrap_or_default();
    let stock_stateful_resource = stock_resource_lines.next().unwrap_or_default();
    let stock_resource_gc = stock_resource_lines.next().unwrap_or_default();
    if !stock_resource_destructor.starts_with("PORTED_NIF_RESOURCE_DESTRUCTOR=")
        || !stock_stateful_resource.starts_with("PORTED_NIF_STATEFUL_RESOURCE=")
        || !stock_resource_gc.starts_with("PORTED_NIF_RESOURCE_GC=")
        || stock_resource_lines.next().is_some()
    {
        return Err(format!(
            "unexpected Rustler resource lifecycle oracle output: {stock_resource_lifecycle:?}"
        ));
    }

    // Reuse the same stock library with the committed callback fixture. This
    // isolates callback delivery and association replacement from codec output.
    // OTP erl_bif_trace.c logs the deliberately rejected tracer replacement.
    // Keep diagnostics on stderr so stdout remains the exact result protocol.
    let tracer_oracle = Command::new("mise")
        .current_dir(&oracle_dir)
        .env("MIX_ENV", "dev")
        .args(["exec", "--", "mix", "run", "--no-start", "-e", tracer_expr])
        .output()
        .map_err(|error| format!("failed to run the Rustler custom tracer oracle: {error}"))?;
    if !tracer_oracle.stderr.is_empty() {
        eprint!("{}", String::from_utf8_lossy(&tracer_oracle.stderr));
    }
    if !tracer_oracle.status.success()
        || tracer_oracle.stdout != b"PORTED_NIF_CUSTOM_TRACER=custom_tracer_ok\n"
    {
        return Err(format!(
            "Rustler custom tracer oracle failed (exit {}):\nstdout:\n{}\nstderr:\n{}",
            tracer_oracle.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&tracer_oracle.stdout),
            String::from_utf8_lossy(&tracer_oracle.stderr),
        ));
    }
    let custom_tracer = String::from_utf8(tracer_oracle.stdout)
        .map_err(|error| format!("Rustler custom tracer output was not UTF-8: {error}"))?;

    Ok(StockOracleCapture {
        value_corpus: oracle_stdout,
        resource_lifecycle: stock_resource_lifecycle,
        custom_tracer,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_oracle_capture_round_trips_exact_multiline_outputs() {
        let capture = StockOracleCapture {
            value_corpus: "PORTED_NIF=abc\nPORTED_NIF_SUBBINARY=128/1048576/128\n".to_owned(),
            resource_lifecycle: "PORTED_NIF_RESOURCE_DESTRUCTOR=1\n".to_owned(),
            custom_tracer: "PORTED_NIF_CUSTOM_TRACER=custom_tracer_ok\n".to_owned(),
        };
        let encoded = capture.encode();
        assert_eq!(StockOracleCapture::decode(&encoded).unwrap(), capture);
    }

    #[test]
    fn rustler_oracle_args_validate_save_and_reuse_combinations() {
        assert_eq!(parse_args(&[]).unwrap(), RustlerOracleArgs::default());
        assert_eq!(
            parse_args(&["--save-stock".into(), "stock.txt".into()]).unwrap(),
            RustlerOracleArgs {
                dream_executable: None,
                save_stock: Some(PathBuf::from("stock.txt")),
                reuse_stock: None,
            }
        );
        assert_eq!(
            parse_args(&[
                "--dream-executable".into(),
                "dreamvm".into(),
                "--reuse-stock".into(),
                "stock.txt".into(),
            ])
            .unwrap(),
            RustlerOracleArgs {
                dream_executable: Some(PathBuf::from("dreamvm")),
                save_stock: None,
                reuse_stock: Some(PathBuf::from("stock.txt")),
            }
        );
        assert!(parse_args(&["--reuse-stock".into(), "stock.txt".into()]).is_err());
        assert!(
            parse_args(&[
                "--save-stock".into(),
                "a".into(),
                "--reuse-stock".into(),
                "b".into(),
            ])
            .is_err()
        );
    }
}
