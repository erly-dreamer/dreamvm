use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const REQUIRED_TOOLS: &[(&str, &[&str])] = &[
    (
        "erlang",
        &[
            "bin/erl",
            "bin/erlc",
            "bin/escript",
            "bin/epmd",
            "bin/ct_run",
            "bin/dialyzer",
            "bin/typer",
        ],
    ),
    (
        "elixir",
        &["bin/elixir", "bin/elixirc", "bin/iex", "bin/mix"],
    ),
    ("gleam", &["gleam"]),
];

type ToolPin = (&'static str, String, &'static [&'static str]);

pub(crate) fn check_release_prerequisites() -> Result<(), String> {
    let root = workspace_root();
    let mut errors = Vec::new();

    check_environment(&mut errors);
    check_command(
        &root,
        "cargo",
        &["nextest", "--version"],
        "cargo-nextest is required; install it with `cargo install cargo-nextest`",
        &mut errors,
    );

    let pins = match read_required_pins(&root.join("mise.toml")) {
        Ok(pins) => pins,
        Err(error) => {
            errors.push(error);
            Vec::new()
        }
    };

    check_command(
        &root,
        "mise",
        &["--version"],
        "mise is required to select the pinned Erlang, Elixir, and Gleam releases",
        &mut errors,
    );
    for (tool, version, executables) in pins {
        check_mise_tool(&root, tool, &version, executables, &mut errors);
    }
    check_pinned_rebar3(&root, &mut errors);

    #[cfg(unix)]
    check_pty(&root, &mut errors);

    #[cfg(not(unix))]
    eprintln!(
        "preflight prerequisites: PTY and launcher differentials are not applicable on {}; \
         their Unix-only coverage is excluded",
        std::env::consts::OS
    );

    if errors.is_empty() {
        #[cfg(unix)]
        eprintln!(
            "preflight prerequisites: pinned Erlang, Elixir, Gleam, rebar3, cargo-nextest, and PTY support are available"
        );
        #[cfg(not(unix))]
        eprintln!(
            "preflight prerequisites: pinned Erlang, Elixir, Gleam, rebar3, and cargo-nextest are available"
        );
        Ok(())
    } else {
        Err(format!(
            "release prerequisites are not satisfied:\n- {}\n\
             Run `mise install` from the workspace root after installing mise. \
             Preflight does not skip release-required coverage.",
            errors.join("\n- ")
        ))
    }
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn check_environment(errors: &mut Vec<String>) {
    match std::env::var_os("HOME") {
        Some(home) if Path::new(&home).is_dir() => {}
        Some(home) => errors.push(format!(
            "HOME does not name a directory: {}",
            Path::new(&home).display()
        )),
        None => errors.push("HOME is not set".to_owned()),
    }
    if std::env::var_os("PATH").is_none_or(|path| path.is_empty()) {
        errors.push("PATH is not set".to_owned());
    }
}

fn read_required_pins(path: &Path) -> Result<Vec<ToolPin>, String> {
    let contents = fs::read_to_string(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    let document = contents
        .parse::<toml::Value>()
        .map_err(|error| format!("could not parse {}: {error}", path.display()))?;
    let tools = document
        .get("tools")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| format!("{} has no [tools] table", path.display()))?;

    REQUIRED_TOOLS
        .iter()
        .map(|(tool, executables)| {
            let version = tools
                .get(*tool)
                .and_then(toml::Value::as_str)
                .ok_or_else(|| {
                    format!(
                        "{} must pin `{tool}` to a string version in [tools]",
                        path.display()
                    )
                })?;
            Ok((*tool, version.to_owned(), *executables))
        })
        .collect()
}

fn check_mise_tool(
    root: &Path,
    tool: &str,
    version: &str,
    executables: &[&str],
    errors: &mut Vec<String>,
) {
    let selected = command_stdout(root, "mise", &["where", tool]);
    let pinned_spec = format!("{tool}@{version}");
    let pinned = command_stdout(root, "mise", &["where", &pinned_spec]);

    let (selected, pinned) = match (selected, pinned) {
        (Ok(selected), Ok(pinned)) => (PathBuf::from(selected), PathBuf::from(pinned)),
        (selected, pinned) => {
            if let Err(error) = selected {
                errors.push(format!("mise cannot select {tool} {version}: {error}"));
            }
            if let Err(error) = pinned {
                errors.push(format!(
                    "mise does not have {pinned_spec} installed: {error}"
                ));
            }
            return;
        }
    };

    let selected_canonical = fs::canonicalize(&selected).unwrap_or(selected.clone());
    let pinned_canonical = fs::canonicalize(&pinned).unwrap_or(pinned.clone());
    if selected_canonical != pinned_canonical {
        errors.push(format!(
            "mise selects {tool} at {}, but mise.toml pins {version} at {}",
            selected.display(),
            pinned.display()
        ));
        return;
    }

    #[cfg(unix)]
    for relative in executables {
        let executable = selected.join(relative);
        match fs::metadata(&executable) {
            Ok(metadata) if metadata.is_file() && is_executable(&metadata) => {}
            Ok(_) => errors.push(format!(
                "pinned {tool} launcher is not an executable file: {}",
                executable.display()
            )),
            Err(error) => errors.push(format!(
                "pinned {tool} launcher is unavailable at {}: {error}",
                executable.display()
            )),
        }
    }

    #[cfg(not(unix))]
    let _ = executables;
}

fn check_pinned_rebar3(root: &Path, errors: &mut Vec<String>) {
    let elixir_root = match command_stdout(root, "mise", &["where", "elixir"]) {
        Ok(path) => PathBuf::from(path),
        Err(error) => {
            errors.push(format!(
                "mise cannot locate the pinned Elixir rebar3 escript: {error}"
            ));
            return;
        }
    };
    if let Err(error) = find_pinned_rebar3(&elixir_root) {
        errors.push(error);
    }
}

fn find_pinned_rebar3(elixir_root: &Path) -> Result<PathBuf, String> {
    let archive_dir = elixir_root.join(".mix/elixir");
    let entries = fs::read_dir(&archive_dir).map_err(|error| {
        format!(
            "pinned Elixir installation has no rebar3 archive directory at {}: {error}",
            archive_dir.display()
        )
    })?;
    let mut candidates = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "could not inspect pinned Elixir rebar3 archives in {}: {error}",
                archive_dir.display()
            )
        })?;
        let candidate = entry.path().join("rebar3");
        if candidate.is_file() {
            candidates.push(candidate);
        }
    }
    candidates.sort();
    if candidates.len() != 1 {
        return Err(format!(
            "expected exactly one rebar3 escript in the pinned Elixir installation at {}, found {candidates:?}",
            archive_dir.display()
        ));
    }
    let rebar3 = candidates.pop().expect("one candidate checked above");
    #[cfg(unix)]
    {
        let metadata = fs::metadata(&rebar3)
            .map_err(|error| format!("could not inspect {}: {error}", rebar3.display()))?;
        if !is_executable(&metadata) {
            return Err(format!(
                "pinned Elixir rebar3 is not executable: {}",
                rebar3.display()
            ));
        }
    }
    Ok(rebar3)
}

#[cfg(unix)]
fn is_executable(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;

    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(unix)]
fn check_pty(root: &Path, errors: &mut Vec<String>) {
    if !Path::new("/dev/ptmx").exists() {
        errors.push("/dev/ptmx is unavailable; Unix PTY differentials cannot run".to_owned());
    }
    check_command(
        root,
        "python3",
        &[
            "-c",
            "import os,pty; master,slave=pty.openpty(); os.close(master); os.close(slave)",
        ],
        "python3 with working PTY support is required by the interactive launcher differentials",
        errors,
    );
}

fn check_command(
    root: &Path,
    program: &str,
    args: &[&str],
    failure: &str,
    errors: &mut Vec<String>,
) {
    if let Err(error) = command_output(root, program, args) {
        errors.push(format!("{failure}: {error}"));
    }
}

fn command_stdout(root: &Path, program: &str, args: &[&str]) -> Result<String, String> {
    let output = command_output(root, program, args)?;
    let stdout = String::from_utf8(output.stdout)
        .map_err(|error| format!("{program} returned non-UTF-8 output: {error}"))?;
    let stdout = stdout.trim();
    if stdout.is_empty() {
        Err(format!(
            "`{program} {}` returned an empty path",
            args.join(" ")
        ))
    } else {
        Ok(stdout.to_owned())
    }
}

fn command_output(root: &Path, program: &str, args: &[&str]) -> Result<Output, String> {
    let output = Command::new(program)
        .args(args)
        .current_dir(root)
        .output()
        .map_err(|error| format!("could not run `{program} {}`: {error}", args.join(" ")))?;
    if output.status.success() {
        Ok(output)
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(format!(
            "`{program} {}` exited with {}{}",
            args.join(" "),
            output.status.code().unwrap_or(-1),
            if stderr.trim().is_empty() {
                String::new()
            } else {
                format!(": {}", stderr.trim())
            }
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::{find_pinned_rebar3, read_required_pins};
    use std::fs;

    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn all_release_language_pins_are_required() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("mise.toml");
        fs::write(
            &path,
            "[tools]\nerlang = \"29.0.1\"\nelixir = \"1.20.0-rc.6-otp-29\"\n",
        )
        .unwrap();

        let error = read_required_pins(&path).unwrap_err();
        assert!(error.contains("must pin `gleam`"), "{error}");
    }

    #[cfg(unix)]
    fn install_rebar3(root: &std::path::Path, version: &str) -> std::path::PathBuf {
        let path = root.join(".mix/elixir").join(version).join("rebar3");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "#!/bin/sh\n").unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&path, permissions).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn pinned_elixir_must_contain_exactly_one_executable_rebar3() {
        let directory = tempfile::tempdir().unwrap();
        let expected = install_rebar3(directory.path(), "1-20-otp-29");
        assert_eq!(find_pinned_rebar3(directory.path()).unwrap(), expected);

        install_rebar3(directory.path(), "another-layout");
        let error = find_pinned_rebar3(directory.path()).unwrap_err();
        assert!(error.contains("expected exactly one rebar3"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn pinned_rebar3_must_be_executable() {
        let directory = tempfile::tempdir().unwrap();
        let rebar3 = install_rebar3(directory.path(), "1-20-otp-29");
        let mut permissions = fs::metadata(&rebar3).unwrap().permissions();
        permissions.set_mode(0o644);
        fs::set_permissions(&rebar3, permissions).unwrap();

        let error = find_pinned_rebar3(directory.path()).unwrap_err();
        assert!(error.contains("rebar3 is not executable"), "{error}");
    }

    #[test]
    fn pinned_elixir_without_rebar3_fails_the_prerequisite() {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir_all(directory.path().join(".mix/elixir")).unwrap();
        let error = find_pinned_rebar3(directory.path()).unwrap_err();
        assert!(error.contains("expected exactly one rebar3"), "{error}");
    }
}
