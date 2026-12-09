use crate::workspace::workspace_root;
use std::collections::BTreeSet;
use std::ffi::OsStr;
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
    ("github:nextest-rs/nextest", &["cargo-nextest"]),
];

const HEX_LOCK_ROOTS: &[&str] = &[
    "crates/dreamvm-cli/tests/fixtures",
    "acceptance",
    "examples",
];

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct HexPackage {
    repository: String,
    name: String,
    version: String,
}

type ToolPin = (&'static str, String, &'static [&'static str]);

pub(crate) fn prepare_release_dependencies() -> Result<(), String> {
    let root = workspace_root()?;
    let elixir_root = command_stdout(&root, "mise", &["where", "elixir"])
        .map(PathBuf::from)
        .map_err(|error| {
            format!(
                "mise cannot locate the pinned Elixir installation before preflight setup: \
                 {error}; run `mise install`"
            )
        })?;
    let hex_home = hex_home()?;

    if !release_dependencies_need_seed(&root, &elixir_root, &hex_home)? {
        return Ok(());
    }

    eprintln!("preflight: preparing pinned Hex, rebar3, and locked fixture packages ...");
    let script = root.join("scripts/seed-hex-fixtures.sh");
    let status = Command::new("mise")
        .args(["exec", "--", "bash"])
        .arg(&script)
        .current_dir(&root)
        .status()
        .map_err(|error| {
            format!(
                "could not run preflight dependency setup at {}: {error}",
                script.display()
            )
        })?;
    if !status.success() {
        return Err(format!(
            "preflight dependency setup at {} failed with exit {}; check the network connection \
             and re-run `just preflight`",
            script.display(),
            status.code().unwrap_or(-1)
        ));
    }
    eprintln!("preflight: fixture dependencies ready");
    Ok(())
}

fn release_dependencies_need_seed(
    root: &Path,
    elixir_root: &Path,
    hex_home: &Path,
) -> Result<bool, String> {
    Ok(find_pinned_rebar3(elixir_root).is_err()
        || find_pinned_hex(elixir_root).is_err()
        || !has_hex_registry_cache(hex_home)
        || !missing_hex_packages(root, hex_home)?.is_empty())
}

pub(crate) fn check_release_prerequisites() -> Result<(), String> {
    let root = workspace_root()?;
    let mut errors = Vec::new();

    check_environment(&mut errors);
    check_locale(&root, &mut errors);
    check_command(
        &root,
        "cargo",
        &["nextest", "--version"],
        "the mise-pinned cargo-nextest is required; run `mise install`",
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
    check_pinned_hex(&root, &mut errors);
    check_hex_registry_cache(&root, &mut errors);
    check_hex_fixture_cache(&root, &mut errors);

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
            "preflight prerequisites: pinned Erlang, Elixir, Gleam, Hex, rebar3, the Hex registry cache, lock-pinned Hex packages, cargo-nextest, and PTY support are available"
        );
        #[cfg(not(unix))]
        eprintln!(
            "preflight prerequisites: pinned Erlang, Elixir, Gleam, Hex, rebar3, the Hex registry cache, lock-pinned Hex packages, and cargo-nextest are available"
        );
        Ok(())
    } else {
        Err(format!(
            "release prerequisites are not satisfied:\n- {}\n\
             Install missing pinned tools with `mise install`; other checks name their \
             setup command. Preflight does not skip release-required coverage.",
            errors.join("\n- ")
        ))
    }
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

/// `locale(1)` exits 0 even when glibc silently falls back to the POSIX/C
/// codeset because the named locale (e.g. `LANG=en_US.UTF-8`) was never
/// generated with `locale-gen`/`localedef`. That fallback is invisible to
/// DREAM but not to the Elixir oracle, which emits a native-name-encoding
/// warning on stderr that DREAM's own output lacks, breaking stderr-diff
/// differential tests confusingly. Check the resolved codeset directly
/// instead of trusting that LANG names a UTF-8 locale.
fn check_locale(root: &Path, errors: &mut Vec<String>) {
    match locale_charmap(root) {
        Ok(charmap) => {
            if let Err(error) = verify_utf8_charmap(&charmap) {
                errors.push(error);
            }
        }
        Err(error) => errors.push(error),
    }
}

fn locale_charmap(root: &Path) -> Result<String, String> {
    let output = Command::new("locale")
        .arg("charmap")
        .current_dir(root)
        .output()
        .map_err(|error| {
            format!(
                "could not run `locale charmap` to verify the effective locale is UTF-8: {error}"
            )
        })?;
    let stdout = String::from_utf8(output.stdout)
        .map_err(|error| format!("`locale charmap` returned non-UTF-8 output: {error}"))?;
    Ok(stdout.trim().to_owned())
}

fn verify_utf8_charmap(charmap: &str) -> Result<(), String> {
    if charmap.eq_ignore_ascii_case("UTF-8") {
        return Ok(());
    }
    let named = |var: &str| std::env::var(var).unwrap_or_else(|_| "(unset)".to_owned());
    Err(format!(
        "the effective locale is not a real, generated UTF-8 locale: `locale charmap` reports \
         `{charmap}` (LANG={}, LC_ALL={}, LC_CTYPE={}); glibc has silently fallen back to a \
         non-UTF-8 codeset (commonly ANSI_X3.4-1968, i.e. latin1/ASCII) because the named \
         locale was never generated. This makes stderr-diff differentials against the Elixir \
         oracle fail confusingly, since Elixir emits a native-name-encoding warning DREAM does \
         not. Run under an installed UTF-8 locale, e.g. `LANG=C.UTF-8`, or generate the named \
         locale first (`locale-gen` / `localedef`), then re-run.",
        named("LANG"),
        named("LC_ALL"),
        named("LC_CTYPE"),
    ))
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
    if let Err(error) = pinned_rebar3(root) {
        errors.push(error);
    }
}

pub(crate) fn pinned_rebar3(root: &Path) -> Result<PathBuf, String> {
    let elixir_root = command_stdout(root, "mise", &["where", "elixir"])
        .map(PathBuf::from)
        .map_err(|error| format!("mise cannot locate the pinned Elixir rebar3 escript: {error}"))?;
    find_pinned_rebar3(&elixir_root)
}

fn check_pinned_hex(root: &Path, errors: &mut Vec<String>) {
    let elixir_root = match command_stdout(root, "mise", &["where", "elixir"]) {
        Ok(path) => PathBuf::from(path),
        Err(error) => {
            errors.push(format!(
                "mise cannot locate the pinned Elixir Hex archive: {error}"
            ));
            return;
        }
    };
    if let Err(error) = find_pinned_hex(&elixir_root) {
        errors.push(error);
    }
}

fn find_pinned_hex(elixir_root: &Path) -> Result<PathBuf, String> {
    let archive_dir = elixir_root.join(".mix/archives");
    let entries = fs::read_dir(&archive_dir).map_err(|error| {
        format!(
            "pinned Elixir installation has no Mix archive directory at {}: {error}; run `mise exec -- bash scripts/seed-hex-fixtures.sh` while online",
            archive_dir.display()
        )
    })?;
    let mut candidates = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "could not inspect pinned Elixir Mix archives in {}: {error}",
                archive_dir.display()
            )
        })?;
        let name = entry.file_name();
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir())
            && name.to_string_lossy().starts_with("hex-")
            && path.join(&name).join("ebin/Elixir.Hex.beam").is_file()
        {
            candidates.push(path);
        }
    }
    candidates.sort();
    if candidates.is_empty() {
        return Err(format!(
            "pinned Elixir installation has no Hex archive at {}; run `mise exec -- bash scripts/seed-hex-fixtures.sh` while online",
            archive_dir.display()
        ));
    }
    Ok(candidates.pop().expect("a candidate was checked above"))
}

fn check_hex_fixture_cache(root: &Path, errors: &mut Vec<String>) {
    let hex_home = match hex_home() {
        Ok(hex_home) => hex_home,
        Err(error) => {
            errors.push(error);
            return;
        }
    };
    let missing = match missing_hex_packages(root, &hex_home) {
        Ok(missing) => missing,
        Err(error) => {
            errors.push(error);
            return;
        }
    };
    if !missing.is_empty() {
        let packages = missing
            .iter()
            .map(|package| format!("{} {}", package.name, package.version))
            .collect::<Vec<_>>()
            .join(", ");
        errors.push(format!(
            "the local Hex cache at {} is missing packages required by committed fixture locks: {packages}; run `mise exec -- bash scripts/seed-hex-fixtures.sh` from the workspace root while online",
            hex_home.display()
        ));
    }
}

fn check_hex_registry_cache(root: &Path, errors: &mut Vec<String>) {
    let hex_home = match hex_home() {
        Ok(hex_home) => hex_home,
        Err(error) => {
            errors.push(error);
            return;
        }
    };
    if !has_hex_registry_cache(&hex_home) {
        errors.push(format!(
            "the local Hex registry cache is unavailable in {} (expected a non-empty cache.bin or cache.ets); run `mise exec -- bash scripts/seed-hex-fixtures.sh` from the workspace root while online",
            hex_home.display()
        ));
        return;
    }

    let locks = match discover_fixture_locks(root) {
        Ok(locks) => locks,
        Err(error) => {
            errors.push(error);
            return;
        }
    };
    for lock in locks {
        if lock.with_file_name("mix.exs").is_file()
            && let Err(error) = resolve_offline_hex_fixture(root, &hex_home, &lock)
        {
            errors.push(format!(
                "the active Mix and Hex could not resolve {} offline using {}: {error}; run `mise exec -- bash scripts/seed-hex-fixtures.sh` from the workspace root while online",
                lock.strip_prefix(root).unwrap_or(&lock).display(),
                hex_home.display()
            ));
        }
    }
}

fn resolve_offline_hex_fixture(root: &Path, hex_home: &Path, lock: &Path) -> Result<(), String> {
    let probe = tempfile::tempdir().map_err(|error| error.to_string())?;
    let probe_hex = probe.path().join("hex");
    let copy = |source: &Path, destination: &Path| {
        fs::copy(source, destination)
            .map_err(|error| format!("could not copy {}: {error}", source.display()))
    };

    // Hex can migrate or remove a registry file as it opens it. Use a copy
    // so the prerequisite check leaves the source cache and fixture alone.
    fs::create_dir(&probe_hex).map_err(|error| error.to_string())?;
    for name in HEX_REGISTRY_CACHE_FILES
        .iter()
        .copied()
        .chain(["hex.config"])
    {
        let source = hex_home.join(name);
        if source.is_file() {
            copy(&source, &probe_hex.join(name))?;
        }
    }
    copy(
        &lock.with_file_name("mix.exs"),
        &probe.path().join("mix.exs"),
    )?;
    copy(lock, &probe.path().join("mix.lock"))?;
    for package in read_hex_lock(lock)? {
        let destination = hex_package_path(&probe_hex, &package);
        fs::create_dir_all(probe_hex.join("packages").join(&package.repository))
            .map_err(|error| error.to_string())?;
        copy(&hex_package_path(hex_home, &package), &destination)?;
    }

    // mise selects the pinned tools at the workspace root. Only Mix runs in
    // the private fixture directory, which needs no cross-process lock.
    let output = Command::new("mise")
        .args([
            "exec",
            "--",
            "bash",
            "-c",
            r#"cd "$1" && exec mix deps.get --only prod --check-locked"#,
            "bash",
        ])
        .arg(probe.path())
        .current_dir(root)
        .env("HEX_HOME", &probe_hex)
        .env("HEX_OFFLINE", "true")
        .env("MIX_ENV", "prod")
        .env("MIX_OS_CONCURRENCY_LOCK", "0")
        .env("MIX_EXS", "mix.exs")
        .env("MIX_DEPS_PATH", probe.path().join("deps"))
        .env("MIX_BUILD_PATH", probe.path().join("_build"))
        .output()
        .map_err(|error| format!("could not run Mix: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        let mut error = format!("mix deps.get failed ({})", output.status);
        if !detail.is_empty() {
            error.push_str(": ");
            error.push_str(detail);
        }
        Err(error)
    }
}

fn missing_hex_packages(root: &Path, hex_home: &Path) -> Result<Vec<HexPackage>, String> {
    Ok(required_hex_packages(root)?
        .into_iter()
        .filter(|package| !hex_package_path(hex_home, package).is_file())
        .collect())
}

fn hex_home() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("HEX_HOME") {
        return Ok(PathBuf::from(path));
    }
    std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".hex"))
        .ok_or_else(|| {
            "cannot locate the Hex cache because HOME and HEX_HOME are not set".to_owned()
        })
}

/// Hex 2.7 uses `cache.bin` and can migrate the older `cache.ets` format.
const HEX_REGISTRY_CACHE_FILES: &[&str] = &["cache.bin", "cache.ets"];

fn has_hex_registry_cache(hex_home: &Path) -> bool {
    HEX_REGISTRY_CACHE_FILES.iter().any(|name| {
        fs::metadata(hex_home.join(name))
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0)
    })
}

fn discover_fixture_locks(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut locks = Vec::new();
    for rel_root in HEX_LOCK_ROOTS {
        let lock_root = root.join(rel_root);
        if lock_root.is_dir() {
            collect_mix_locks(&lock_root, &mut locks)?;
        }
    }
    locks.sort();
    locks.dedup();
    Ok(locks)
}

fn required_hex_packages(root: &Path) -> Result<BTreeSet<HexPackage>, String> {
    let mut packages = BTreeSet::new();
    for lock in discover_fixture_locks(root)? {
        packages.extend(read_hex_lock(&lock)?);
    }
    Ok(packages)
}

fn read_hex_lock(lock: &Path) -> Result<BTreeSet<HexPackage>, String> {
    let contents = fs::read_to_string(lock)
        .map_err(|error| format!("could not read {}: {error}", lock.display()))?;
    let mut packages = BTreeSet::new();
    for (line_index, line) in contents.lines().enumerate() {
        let package = parse_hex_package(line).map_err(|error| {
            format!(
                "could not read Hex package entry in {}:{}: {error}",
                lock.display(),
                line_index + 1
            )
        })?;
        if let Some(package) = package {
            packages.insert(package);
        }
    }
    Ok(packages)
}

fn collect_mix_locks(directory: &Path, locks: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(directory).map_err(|error| {
        format!(
            "could not inspect Mix fixtures at {}: {error}",
            directory.display()
        )
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "could not inspect Mix fixtures at {}: {error}",
                directory.display()
            )
        })?;
        let file_type = entry
            .file_type()
            .map_err(|error| format!("could not inspect {}: {error}", entry.path().display()))?;
        if file_type.is_dir() {
            let name = entry.file_name();
            if !matches!(name.to_str(), Some("deps" | "_build" | "build" | "target")) {
                collect_mix_locks(&entry.path(), locks)?;
            }
        } else if file_type.is_file() && entry.file_name() == OsStr::new("mix.lock") {
            locks.push(entry.path());
        }
    }
    Ok(())
}

fn parse_hex_package(line: &str) -> Result<Option<HexPackage>, String> {
    let Some(marker) = line.find("{:hex,") else {
        return Ok(None);
    };
    let mut rest = line[marker + "{:hex,".len()..].trim_start();
    let (name, remaining) = parse_atom(rest)?;
    rest = remaining
        .trim_start()
        .strip_prefix(',')
        .ok_or_else(|| "expected a comma after the package name".to_owned())?
        .trim_start();
    let (version, _) = parse_quoted(rest)?;

    let quoted = quoted_strings(line)?;
    if quoted.len() < 3 {
        return Err("expected repository and checksum fields".to_owned());
    }
    let repository = quoted[quoted.len() - 2].clone();
    Ok(Some(HexPackage {
        repository,
        name,
        version,
    }))
}

fn parse_atom(input: &str) -> Result<(String, &str), String> {
    let rest = input
        .strip_prefix(':')
        .ok_or_else(|| "expected a package atom after {:hex,".to_owned())?;
    if rest.starts_with('"') {
        return parse_quoted(rest);
    }
    let end = rest
        .find(',')
        .ok_or_else(|| "expected a comma after the package atom".to_owned())?;
    let atom = rest[..end].trim();
    if atom.is_empty()
        || !atom
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'@')
    {
        return Err(format!("unsupported package atom `{atom}`"));
    }
    Ok((atom.to_owned(), &rest[end..]))
}

fn parse_quoted(input: &str) -> Result<(String, &str), String> {
    let bytes = input.as_bytes();
    if bytes.first() != Some(&b'"') {
        return Err("expected a quoted string".to_owned());
    }
    let mut value = String::new();
    let mut escaped = false;
    for (index, character) in input.char_indices().skip(1) {
        if escaped {
            value.push(character);
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else if character == '"' {
            return Ok((value, &input[index + character.len_utf8()..]));
        } else {
            value.push(character);
        }
    }
    Err("unterminated quoted string".to_owned())
}

fn quoted_strings(input: &str) -> Result<Vec<String>, String> {
    let mut strings = Vec::new();
    let mut rest = input;
    while let Some(start) = rest.find('"') {
        let (value, remaining) = parse_quoted(&rest[start..])?;
        strings.push(value);
        rest = remaining;
    }
    Ok(strings)
}

fn hex_package_path(hex_home: &Path, package: &HexPackage) -> PathBuf {
    hex_home
        .join("packages")
        .join(&package.repository)
        .join(format!("{}-{}.tar", package.name, package.version))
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
    use super::{
        HexPackage, find_pinned_hex, find_pinned_rebar3, hex_package_path, missing_hex_packages,
        parse_hex_package, read_required_pins, release_dependencies_need_seed,
        required_hex_packages, verify_utf8_charmap,
    };
    use std::fs;

    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_real_utf8_charmap_passes() {
        assert!(verify_utf8_charmap("UTF-8").is_ok());
        // `locale charmap` is not guaranteed to normalize case; accept it either way.
        assert!(verify_utf8_charmap("utf-8").is_ok());
    }

    #[test]
    fn an_ungenerated_locale_fallback_fails_with_an_actionable_message() {
        let error = verify_utf8_charmap("ANSI_X3.4-1968").unwrap_err();
        assert!(error.contains("ANSI_X3.4-1968"), "{error}");
        assert!(
            error.contains("not a real, generated UTF-8 locale"),
            "{error}"
        );
        assert!(error.contains("LANG=C.UTF-8"), "{error}");
        assert!(error.contains("locale-gen"), "{error}");
    }

    #[test]
    fn all_release_language_pins_are_required() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("mise.toml");
        fs::write(
            &path,
            "[tools]\nerlang = \"29.0.5\"\nelixir = \"1.20.2-otp-29\"\n",
        )
        .unwrap();

        let error = read_required_pins(&path).unwrap_err();
        assert!(error.contains("must pin `gleam`"), "{error}");
    }

    #[test]
    fn the_release_nextest_pin_is_required() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("mise.toml");
        fs::write(
            &path,
            "[tools]\nerlang = \"29.0.5\"\nelixir = \"1.20.2-otp-29\"\ngleam = \"1.16.0\"\n",
        )
        .unwrap();

        let error = read_required_pins(&path).unwrap_err();
        assert!(
            error.contains("must pin `github:nextest-rs/nextest`"),
            "{error}"
        );
    }

    fn hex_package(name: &str, version: &str) -> HexPackage {
        HexPackage {
            repository: "hexpm".to_owned(),
            name: name.to_owned(),
            version: version.to_owned(),
        }
    }

    #[test]
    fn mix_lock_hex_entries_supply_cache_coordinates() {
        let line = r#"  "web-client": {:hex, :"web-client", "2.3.4", "outer", [:mix], [{:dep, "~> 1.0", [repo: "hexpm"]}], "private", "checksum"},"#;
        let package = parse_hex_package(line).unwrap().unwrap();

        assert_eq!(
            package,
            HexPackage {
                repository: "private".to_owned(),
                name: "web-client".to_owned(),
                version: "2.3.4".to_owned(),
            }
        );
    }

    #[test]
    fn malformed_hex_lock_entries_are_errors() {
        let error = parse_hex_package(r#""telemetry": {:hex, telemetry, "1.4.1"}"#).unwrap_err();
        assert!(error.contains("package atom"), "{error}");
    }

    #[test]
    fn fixture_lock_discovery_is_recursive_and_ignores_build_outputs() {
        let root = tempfile::tempdir().unwrap();
        let fixtures = root.path().join("crates/dreamvm-cli/tests/fixtures");
        fs::create_dir_all(fixtures.join("app/nested")).unwrap();
        fs::create_dir_all(fixtures.join("app/deps/not_a_fixture")).unwrap();
        fs::write(
            fixtures.join("app/mix.lock"),
            "%{\n  \"telemetry\": {:hex, :telemetry, \"1.4.1\", \"outer\", [:rebar3], [], \"hexpm\", \"checksum\"},\n}\n",
        )
        .unwrap();
        fs::write(fixtures.join("app/nested/mix.lock"), "%{}\n").unwrap();
        fs::write(
            fixtures.join("app/deps/not_a_fixture/mix.lock"),
            "%{\n  \"wrong\": {:hex, :wrong, \"9.9.9\", \"outer\", [], [], \"hexpm\", \"checksum\"},\n}\n",
        )
        .unwrap();
        for pruned in ["build", "target", "_build"] {
            let dir = fixtures.join("app").join(pruned).join("ejected");
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("mix.lock"),
                "%{\n  \"ignored\": {:hex, :ignored, \"9.9.9\", \"outer\", [], [], \"hexpm\", \"checksum\"},\n}\n",
            )
            .unwrap();
        }

        let packages = required_hex_packages(root.path()).unwrap();
        assert_eq!(packages, [hex_package("telemetry", "1.4.1")].into());

        let acceptance = root.path().join("acceptance/phoenix_app");
        fs::create_dir_all(&acceptance).unwrap();
        fs::write(
            acceptance.join("mix.lock"),
            "%{\n  \"phoenix_live_view\": {:hex, :phoenix_live_view, \"1.1.30\", \"outer\", [], [], \"hexpm\", \"checksum\"},\n}\n",
        )
        .unwrap();
        let packages = required_hex_packages(root.path()).unwrap();
        assert_eq!(
            packages,
            [
                hex_package("phoenix_live_view", "1.1.30"),
                hex_package("telemetry", "1.4.1"),
            ]
            .into()
        );
    }

    #[test]
    fn every_missing_lock_pinned_package_is_reported_together() {
        let root = tempfile::tempdir().unwrap();
        let fixtures = root
            .path()
            .join("crates/dreamvm-cli/tests/fixtures/example");
        fs::create_dir_all(&fixtures).unwrap();
        fs::write(
            fixtures.join("mix.lock"),
            "%{\n  \"plug\": {:hex, :plug, \"1.20.3\", \"outer\", [], [], \"hexpm\", \"checksum\"},\n  \"telemetry\": {:hex, :telemetry, \"1.4.1\", \"outer\", [], [], \"hexpm\", \"checksum\"},\n}\n",
        )
        .unwrap();
        let hex_home = root.path().join("hex");
        let cached = hex_package("plug", "1.20.3");
        let cached_path = hex_package_path(&hex_home, &cached);
        fs::create_dir_all(cached_path.parent().unwrap()).unwrap();
        fs::write(cached_path, []).unwrap();

        assert_eq!(
            missing_hex_packages(root.path(), &hex_home).unwrap(),
            vec![hex_package("telemetry", "1.4.1")]
        );
    }

    #[test]
    fn pinned_elixir_must_contain_a_hex_archive() {
        let directory = tempfile::tempdir().unwrap();
        let archives = directory.path().join(".mix/archives");
        fs::create_dir_all(archives.join("hex-2.5.1/hex-2.5.1/ebin")).unwrap();
        fs::write(
            archives.join("hex-2.5.1/hex-2.5.1/ebin/Elixir.Hex.beam"),
            [],
        )
        .unwrap();
        assert_eq!(
            find_pinned_hex(directory.path()).unwrap(),
            archives.join("hex-2.5.1")
        );

        fs::create_dir_all(archives.join("hex-older/hex-older/ebin")).unwrap();
        fs::write(
            archives.join("hex-older/hex-older/ebin/Elixir.Hex.beam"),
            [],
        )
        .unwrap();
        assert_eq!(
            find_pinned_hex(directory.path()).unwrap(),
            archives.join("hex-older")
        );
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

    #[cfg(unix)]
    #[test]
    fn preflight_dependency_setup_is_needed_until_every_cache_is_ready() {
        let root = tempfile::tempdir().unwrap();
        let elixir_root = root.path().join("elixir");
        let hex_home = root.path().join("hex");
        let fixtures = root
            .path()
            .join("crates/dreamvm-cli/tests/fixtures/example");
        fs::create_dir_all(&fixtures).unwrap();
        fs::write(
            fixtures.join("mix.lock"),
            "%{\n  \"telemetry\": {:hex, :telemetry, \"1.4.1\", \"outer\", [], [], \"hexpm\", \"checksum\"},\n}\n",
        )
        .unwrap();

        assert!(release_dependencies_need_seed(root.path(), &elixir_root, &hex_home).unwrap());

        install_rebar3(&elixir_root, "1-20-otp-29");
        let hex_archive = elixir_root.join(".mix/archives/hex-2.5.1/hex-2.5.1/ebin");
        fs::create_dir_all(&hex_archive).unwrap();
        fs::write(hex_archive.join("Elixir.Hex.beam"), []).unwrap();
        assert!(release_dependencies_need_seed(root.path(), &elixir_root, &hex_home).unwrap());

        let package = hex_package("telemetry", "1.4.1");
        let package_path = hex_package_path(&hex_home, &package);
        fs::create_dir_all(package_path.parent().unwrap()).unwrap();
        fs::write(package_path, []).unwrap();
        assert!(release_dependencies_need_seed(root.path(), &elixir_root, &hex_home).unwrap());

        fs::write(hex_home.join("cache.bin"), []).unwrap();
        assert!(release_dependencies_need_seed(root.path(), &elixir_root, &hex_home).unwrap());

        fs::write(hex_home.join("cache.bin"), b"registry").unwrap();
        assert!(!release_dependencies_need_seed(root.path(), &elixir_root, &hex_home).unwrap());

        fs::remove_file(hex_home.join("cache.bin")).unwrap();
        assert!(release_dependencies_need_seed(root.path(), &elixir_root, &hex_home).unwrap());

        fs::write(hex_home.join("cache.ets"), b"registry").unwrap();
        assert!(!release_dependencies_need_seed(root.path(), &elixir_root, &hex_home).unwrap());
    }
}
