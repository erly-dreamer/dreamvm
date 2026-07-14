//! Create a small Rust project using DREAM's native process runtime.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Args;

use crate::{EXIT_SUCCESS, EXIT_USAGE};

/// Arguments for `dreamvm new`.
#[derive(Debug, Args)]
#[command(
    after_long_help = r#"The native starter uses DREAM's Rust process model without the BEAM bytecode
engine. It includes a typed request protocol and a test that boots a live VM
through dreamvm-test."#
)]
pub(crate) struct NewArgs {
    /// Create a Rust project using DREAM's native process runtime.
    #[arg(long, required = true)]
    native: bool,

    /// Directory to create. Its final component is used as the package name.
    #[arg(value_name = "PATH")]
    path: PathBuf,

    /// Cargo package name. Defaults to the final component of PATH.
    #[arg(long, value_name = "NAME", value_parser = parse_package_name)]
    name: Option<String>,
}

/// Create the requested starter project.
pub(crate) fn run(args: NewArgs) -> ExitCode {
    let NewArgs {
        native: _,
        path,
        name,
    } = args;
    let name = match name.or_else(|| path.file_name()?.to_str().map(str::to_owned)) {
        Some(name) => match parse_package_name(&name) {
            Ok(name) => name,
            Err(error) => {
                eprintln!("dreamvm new: {error}");
                return ExitCode::from(EXIT_USAGE);
            }
        },
        None => {
            eprintln!(
                "dreamvm new: cannot derive a package name from {}; pass --name NAME",
                path.display()
            );
            return ExitCode::from(EXIT_USAGE);
        }
    };

    match create_native_project(&path, &name) {
        Ok(()) => {
            println!(
                "Created native DREAM project `{name}` at {}",
                path.display()
            );
            println!();
            println!("Next:");
            println!("  cd {}", path.display());
            println!("  cargo test");
            ExitCode::from(EXIT_SUCCESS)
        }
        Err(error) => {
            eprintln!("dreamvm new: {error}");
            ExitCode::FAILURE
        }
    }
}

fn create_native_project(path: &Path, name: &str) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => {
            return Err(format!("destination already exists: {}", path.display()));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "cannot inspect destination {}: {error}",
                path.display()
            ));
        }
    }

    std::fs::create_dir_all(path)
        .map_err(|error| format!("cannot create {}: {error}", path.display()))?;

    let result = (|| {
        std::fs::create_dir_all(path.join("src"))
            .map_err(|error| format!("cannot create src directory: {error}"))?;
        std::fs::create_dir_all(path.join("tests"))
            .map_err(|error| format!("cannot create tests directory: {error}"))?;
        crate::build_cmd::materialize_runtime_source(path)
            .map_err(|error| format!("cannot prepare the DREAM SDK: {error}"))?;
        std::fs::copy(
            path.join(".dreamvm/source/dreamvm/Cargo.lock"),
            path.join("Cargo.lock"),
        )
        .map_err(|error| format!("cannot seed the project lockfile: {error}"))?;

        write(path.join("Cargo.toml"), &cargo_toml(name))?;
        write(path.join("src/lib.rs"), LIB_RS)?;
        write(path.join("tests/calculator.rs"), &test_rs(name))?;
        write(path.join("README.md"), &readme(name))?;
        write(path.join(".gitignore"), "/target/\n")?;
        Ok(())
    })();

    if result.is_err() {
        let _ = std::fs::remove_dir_all(path);
    }
    result
}

fn write(path: PathBuf, contents: &str) -> Result<(), String> {
    std::fs::write(&path, contents)
        .map_err(|error| format!("cannot write {}: {error}", path.display()))
}

fn parse_package_name(value: &str) -> Result<String, String> {
    let bytes = value.as_bytes();
    let valid = bytes.first().is_some_and(u8::is_ascii_lowercase)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        });
    if !valid {
        return Err(format!(
            "invalid package name {value:?}; use lowercase letters, digits, hyphens, or underscores, starting with a letter"
        ));
    }

    let crate_name = value.replace('-', "_");
    if RUST_KEYWORDS.contains(&crate_name.as_str()) {
        return Err(format!(
            "invalid package name {value:?}; its Rust crate name is a reserved keyword"
        ));
    }
    Ok(value.to_owned())
}

fn cargo_toml(name: &str) -> String {
    let version = env!("CARGO_PKG_VERSION");
    format!(
        "[workspace]\n\
         exclude = [\".dreamvm/source/dreamvm\", \".dreamvm/source/erly\"]\n\
         \n\
         [package]\n\
         name = \"{name}\"\n\
         version = \"0.1.0\"\n\
         edition = \"2024\"\n\
         rust-version = \"1.85\"\n\
         publish = false\n\
         \n\
         [dependencies]\n\
         dreamvm-native = {{ version = \"={version}\", path = \".dreamvm/source/dreamvm/crates/dreamvm-native\", default-features = false, features = [\"native-processes\"] }}\n\
         \n\
         [dev-dependencies]\n\
         dreamvm-test = {{ version = \"={version}\", path = \".dreamvm/source/dreamvm/crates/dreamvm-test\" }}\n"
    )
}

fn test_rs(package_name: &str) -> String {
    let crate_name = package_name.replace('-', "_");
    format!(
        "use {crate_name}::{{Calculator, CalculatorCall, CalculatorReply}};\n\
         use dreamvm_native::prelude::*;\n\
         use dreamvm_test::LiveVm;\n\
         \n\
         #[test]\n\
         fn calculator_serves_a_typed_request() -> Result<(), Box<dyn std::error::Error>> {{\n\
             let vm = LiveVm::new();\n\
             let name = Atom::from_utf8(b\"calculator\").expect(\"calculator is a valid atom\");\n\
             let calculator = vm.node().spawn_typed_gen_server_blocking(name, Calculator)?;\n\
         \n\
             let reply = calculator.call_blocking(\n\
                 CalculatorCall::Add(20, 22),\n\
                 std::time::Duration::from_secs(2),\n\
             )?;\n\
             assert_eq!(reply, CalculatorReply::Sum(42));\n\
             Ok(())\n\
         }}\n"
    )
}

fn readme(name: &str) -> String {
    format!(
        "# {name}\n\
         \n\
         This project runs a typed Rust service on DREAM's native process runtime.\n\
         Its normal dependency graph does not include the BEAM bytecode engine.\n\
         \n\
         Run the generated test:\n\
         \n\
         ```console\n\
         cargo test\n\
         ```\n\
         \n\
         `src/lib.rs` defines the request protocol and service. The test boots a\n\
         live VM with `dreamvm-test`, starts the service, and makes a typed call.\n\
         \n\
         DREAM's crates are not published yet. `.dreamvm/source` contains the exact\n\
         SDK sources bundled with the `dreamvm` command that created this project.\n\
         Keep that directory with the project and treat it as generated code.\n"
    )
}

const LIB_RS: &str = r#"//! A typed service running on DREAM's native process runtime.

use dreamvm_native::prelude::*;

/// Requests accepted by [`Calculator`].
#[derive(Clone, Debug, Decode, Encode, Request)]
#[reply(CalculatorReply)]
pub enum CalculatorCall {
    /// Add two integers.
    Add(i64, i64),
}

/// Replies returned by [`Calculator`].
#[derive(Clone, Debug, Decode, Encode, PartialEq, Eq)]
pub enum CalculatorReply {
    /// The result of an addition.
    Sum(i64),
}

/// A stateless typed service.
pub struct Calculator;

impl TypedGenServer for Calculator {
    type Calls = CalculatorCall;
    type Cast = NoMessage;
    type Info = NoMessage;

    fn handle_foreign(&mut self, _term: TermRef<'_>) -> TypedAction {
        TypedAction::Continue
    }
}

impl HandleCall<CalculatorCall> for Calculator {
    fn handle_call(
        &mut self,
        request: CalculatorCall,
    ) -> TypedCallReply<CalculatorReply> {
        let CalculatorCall::Add(left, right) = request;
        TypedCallReply::Reply(CalculatorReply::Sum(left + right))
    }
}
"#;

const RUST_KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "gen", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut",
    "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "try",
    "type", "union", "unsafe", "use", "where", "while", "yield",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_names_are_safe_for_toml_and_rust_imports() {
        assert_eq!(parse_package_name("risk-engine").unwrap(), "risk-engine");
        assert!(parse_package_name("RiskEngine").is_err());
        assert!(parse_package_name("type").is_err());
        assert!(parse_package_name("9lives").is_err());
        assert!(parse_package_name("risk-engine-").is_err());
    }

    #[test]
    fn manifest_uses_only_project_local_dream_sources() {
        let manifest = cargo_toml("risk-engine");
        assert!(manifest.contains("features = [\"native-processes\"]"));
        assert!(manifest.contains(".dreamvm/source/dreamvm/crates/dreamvm-native"));
        assert!(manifest.contains(".dreamvm/source/dreamvm/crates/dreamvm-test"));
        assert!(!manifest.contains(env!("CARGO_MANIFEST_DIR")));
    }
}
