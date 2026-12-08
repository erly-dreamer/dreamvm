//! Create small native or mixed-language DREAM projects.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{ArgGroup, Args};

use crate::{EXIT_SUCCESS, EXIT_USAGE};

/// Arguments for `dreamvm new`.
#[derive(Debug, Args)]
#[command(
    group(ArgGroup::new("language").required(true).args(["native", "erlang", "elixir", "gleam"])),
    after_long_help = r#"Choose the code that owns the application:
  --native  Rust only, using DREAM's native process runtime
  --erlang  A rebar3 application and a typed Rust service
  --elixir  A Mix application and a typed Rust service
  --gleam   A Gleam application and a typed Rust service

The starters include unified `dreamvm.toml` configuration and pre-configured
Cargo SDK patches so `cargo check` and `cargo test` work out of the box, and
the `build` command produces one self-contained executable."#
)]
pub(crate) struct NewArgs {
    /// Create a Rust project using DREAM's native process runtime.
    #[arg(long)]
    native: bool,

    /// Create a rebar3 project with a typed Rust service.
    #[arg(long)]
    erlang: bool,

    /// Create a Mix project with a typed Rust service.
    #[arg(long)]
    elixir: bool,

    /// Create a Gleam project with a typed Rust service.
    #[arg(long)]
    gleam: bool,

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
        native,
        erlang,
        elixir,
        gleam: _,
        path,
        name,
    } = args;
    let template = if native {
        Template::Native
    } else if erlang {
        Template::Erlang
    } else if elixir {
        Template::Elixir
    } else {
        Template::Gleam
    };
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

    match create_project(&path, &name, template) {
        Ok(()) => {
            println!(
                "Created {} DREAM project `{name}` at {}",
                template.label(),
                path.display()
            );
            println!();
            println!("Next:");
            println!("  cd {}", path.display());
            match template {
                Template::Native => println!("  dreamvm test"),
                Template::Erlang | Template::Elixir | Template::Gleam => {
                    println!("  dreamvm test");
                    println!("  dreamvm dev");
                    println!("  dreamvm build");
                    println!("  ./build/{} run", name.replace('-', "_"));
                }
            }
            ExitCode::from(EXIT_SUCCESS)
        }
        Err(error) => {
            eprintln!("dreamvm new: {error}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Clone, Copy)]
enum Template {
    Native,
    Erlang,
    Elixir,
    Gleam,
}

impl Template {
    fn label(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Erlang => "Erlang",
            Self::Elixir => "Elixir",
            Self::Gleam => "Gleam",
        }
    }
}

fn create_project(path: &Path, name: &str, template: Template) -> Result<(), String> {
    if matches!(template, Template::Erlang) {
        validate_erlang_application_name(name)?;
    }
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    // `create_dir` fails when anything, even an empty directory, is already there, so the
    // directory the rollback below removes is always one this call created.
    std::fs::create_dir(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            format!("destination already exists: {}", path.display())
        } else {
            format!("cannot create {}: {error}", path.display())
        }
    })?;

    let result = match template {
        Template::Native => create_native_project(path, name),
        Template::Erlang => create_erlang_project(path, name),
        Template::Elixir => create_elixir_project(path, name),
        Template::Gleam => create_gleam_project(path, name),
    };

    result.map_err(|error| roll_back_destination(path, error))
}

/// Remove the half-written project at `path` and return `error`; when the removal fails too,
/// say so, because the leftover directory makes a retry report "destination already exists".
fn roll_back_destination(path: &Path, error: String) -> String {
    match std::fs::remove_dir_all(path) {
        Ok(()) => error,
        Err(cleanup) => format!(
            "{error}; the partly written project could not be removed ({cleanup}), \
             so delete {} before trying again",
            path.display()
        ),
    }
}

fn create_native_project(path: &Path, name: &str) -> Result<(), String> {
    (|| {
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

        write(path.join("dreamvm.toml"), &native_dream_toml(name))?;
        write(path.join("Cargo.toml"), &cargo_toml(name))?;
        write(path.join("src/lib.rs"), LIB_RS)?;
        write(path.join("tests/calculator.rs"), &test_rs(name))?;
        write(path.join("README.md"), &readme(name))?;
        write(
            path.join(".gitignore"),
            "/target/\n/build/\n/.dreamvm/\n/dreamvm.local.toml\n",
        )?;
        Ok(())
    })()
}

fn prepare_mixed_rust_sdk(path: &Path) -> Result<(), String> {
    if !crate::build_cmd::has_embedded_source() {
        return Ok(());
    }
    crate::build_cmd::materialize_runtime_source(path)
        .map_err(|error| format!("cannot prepare the DREAM SDK: {error}"))?;
    // `native_cargo` declares a standalone `[workspace]`, so the crate is its own workspace root
    // and Cargo is not needed to find it.
    let service = path.join("native/service");
    crate::init_cmd::ensure_cargo_sdk_patch_config(
        &service,
        &service,
        &crate::init_cmd::bundled_source_root(2),
        &path.join(".dreamvm/source/dreamvm/Cargo.lock"),
        // The template depends on `dreamvm` alone.
        &crate::init_cmd::SDK_CRATES[..1],
    )
}

fn create_erlang_project(path: &Path, name: &str) -> Result<(), String> {
    let app = name.replace('-', "_");
    create_dirs(path, &["src", "native/service/src", "test"])?;
    write(
        path.join("dreamvm.toml"),
        &mixed_dream_toml(&app, "otp", "rebar3", &app),
    )?;
    write(
        path.join("rebar.config"),
        "{erl_opts, [debug_info, warnings_as_errors]}.\n{deps, []}.\n",
    )?;
    write(path.join("rebar.lock"), "[].\n")?;
    write(path.join(format!("src/{app}.app.src")), &erlang_app(&app))?;
    write(path.join(format!("src/{app}.erl")), &erlang_module(&app))?;
    write(
        path.join(format!("test/{app}_tests.erl")),
        &erlang_test(&app),
    )?;
    write(path.join("native/service/Cargo.toml"), &native_cargo(name))?;
    write(path.join("native/service/src/lib.rs"), MIXED_NATIVE_RS)?;
    prepare_mixed_rust_sdk(path)?;
    write(path.join("README.md"), &mixed_readme(name, "Erlang"))?;
    write(
        path.join(".gitignore"),
        "/_build/\n/build/\n/.dreamvm/\n/dreamvm.local.toml\n/native/service/target/\n",
    )
}

fn create_elixir_project(path: &Path, name: &str) -> Result<(), String> {
    let app = name.replace('-', "_");
    let module = elixir_module_name(name);
    create_dirs(path, &["lib", "native/service/src", "test"])?;
    write(
        path.join("dreamvm.toml"),
        &mixed_dream_toml(&app, "elixir", "mix", &format!("Elixir.{module}")),
    )?;
    write(path.join("mix.exs"), &mix_exs(&app, &module))?;
    write(path.join(format!("lib/{app}.ex")), &elixir_app(&module))?;
    write(path.join("native/service/Cargo.toml"), &native_cargo(name))?;
    write(path.join("native/service/src/lib.rs"), MIXED_NATIVE_RS)?;
    prepare_mixed_rust_sdk(path)?;
    write(path.join("test/test_helper.exs"), "ExUnit.start()\n")?;
    write(
        path.join(format!("test/{app}_test.exs")),
        &elixir_test(&module),
    )?;
    write(path.join("README.md"), &mixed_readme(name, "Elixir"))?;
    write(
        path.join(".formatter.exs"),
        "[inputs: [\"{mix,.formatter}.exs\", \"{config,lib,test}/**/*.{ex,exs}\"]]\n",
    )?;
    write(
        path.join(".gitignore"),
        "/_build/\n/deps/\n/build/\n/.dreamvm/\n/dreamvm.local.toml\n/native/service/target/\n",
    )
}

fn create_gleam_project(path: &Path, name: &str) -> Result<(), String> {
    let app = name.replace('-', "_");
    create_dirs(path, &["src", "native/service/src", "test"])?;
    write(
        path.join("dreamvm.toml"),
        &mixed_dream_toml(&app, "otp", "gleam", &app),
    )?;
    write(path.join("gleam.toml"), &gleam_toml(&app))?;
    write(path.join("manifest.toml"), GLEAM_MANIFEST)?;
    write(path.join(format!("src/{app}.gleam")), &gleam_module())?;
    write(path.join(format!("test/{app}_test.gleam")), GLEAM_TEST)?;
    write(path.join("native/service/Cargo.toml"), &native_cargo(name))?;
    write(path.join("native/service/src/lib.rs"), MIXED_NATIVE_RS)?;
    prepare_mixed_rust_sdk(path)?;
    write(path.join("README.md"), &mixed_readme(name, "Gleam"))?;
    write(
        path.join(".gitignore"),
        "/build/\n/.dreamvm/\n/dreamvm.local.toml\n/native/service/target/\n",
    )
}

fn create_dirs(path: &Path, directories: &[&str]) -> Result<(), String> {
    for directory in directories {
        std::fs::create_dir_all(path.join(directory))
            .map_err(|error| format!("cannot create {directory}: {error}"))?;
    }
    Ok(())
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

/// The Erlang starter writes the application and module name as an unquoted
/// atom, so a reserved word would not scan as an atom.
fn validate_erlang_application_name(name: &str) -> Result<(), String> {
    let app = name.replace('-', "_");
    if ERLANG_RESERVED_WORDS.contains(&app.as_str()) {
        return Err(format!(
            "invalid package name {name:?}; `{app}` is an Erlang reserved word and cannot name an Erlang module or application"
        ));
    }
    Ok(())
}

fn cargo_toml(name: &str) -> String {
    let version = env!("CARGO_PKG_VERSION");
    format!(
        "[workspace]\n\
         exclude = [\".dreamvm/source/dreamvm\"]\n\
         \n\
         [package]\n\
         name = \"{name}\"\n\
         version = \"0.1.0\"\n\
         edition = \"2024\"\n\
         rust-version = \"1.100\"\n\
         publish = false\n\
         \n\
         [dependencies]\n\
         dreamvm = {{ version = \"={version}\", path = \".dreamvm/source/dreamvm/crates/dreamvm\", default-features = false, features = [\"actors\"] }}\n\
         \n\
         [dev-dependencies]\n\
         dreamvm-test = {{ version = \"={version}\", path = \".dreamvm/source/dreamvm/crates/dreamvm-test\" }}\n"
    )
}

fn test_rs(package_name: &str) -> String {
    let crate_name = package_name.replace('-', "_");
    format!(
        "use {crate_name}::{{Calculator, CalculatorCall, CalculatorReply}};\n\
         use dreamvm::prelude::*;\n\
         use dreamvm_test::LiveVm;\n\
         \n\
         #[test]\n\
         fn calculator_serves_a_typed_request() -> Result<(), Box<dyn std::error::Error>> {{\n\
             let vm = LiveVm::new();\n\
             let calculator = vm.node().spawn_service_blocking(\n\
                 ServiceSpec::typed(|| Calculator),\n\
             )?;\n\
         \n\
             let reply = calculator.call_blocking(\n\
                 CalculatorCall::Add(20, 22),\n\
                 std::time::Duration::from_secs(2),\n\
             )?;\n\
             assert_eq!(reply, CalculatorReply::Sum(42));\n\
         \n\
             let reply = calculator.call_blocking(\n\
                 CalculatorCall::Add(i64::MAX, 1),\n\
                 std::time::Duration::from_secs(2),\n\
             )?;\n\
             assert_eq!(reply, CalculatorReply::Overflow);\n\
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
         dreamvm test\n\
         ```\n\
         \n\
         `cargo test` runs the same test directly.\n\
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

use dreamvm::prelude::*;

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
    /// The sum does not fit in an `i64`.
    Overflow,
}

/// A stateless typed service.
pub struct Calculator;

impl TypedGenServer for Calculator {
    type Calls = CalculatorCall;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<CalculatorCall> for Calculator {
    fn handle_call(
        &mut self,
        request: CalculatorCall,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<CalculatorReply, Self> {
        let CalculatorCall::Add(left, right) = request;
        TypedCallReply::Reply(
            left.checked_add(right)
                .map_or(CalculatorReply::Overflow, CalculatorReply::Sum),
        )
    }
}
"#;

fn native_dream_toml(name: &str) -> String {
    format!(
        "# dreamvm.toml - Unified project, build, and VM configuration.\n\
         # Inspect resolved settings anytime: `dreamvm config effective`\n\
         \n\
         [project]\n\
         name = \"{name}\"\n\
         runtime = \"none\"\n\
         \n\
         [rust]\n\
         manifest = \"Cargo.toml\"\n\
         \n\
         [logging]\n\
         level = \"info\"\n\
         format = \"text\"\n"
    )
}

fn mixed_dream_toml(app: &str, runtime: &str, producer: &str, module: &str) -> String {
    // The build tools boot DREAM before the project has an .app file.
    // The packaged executable starts by calling the entry function.
    format!(
        "# dreamvm.toml - Unified project, build, and VM configuration.\n\
         # Inspect resolved settings anytime: `dreamvm config effective`\n\
         \n\
         [project]\n\
         name = \"{app}\"\n\
         runtime = \"{runtime}\"\n\
         entry = \"{module}:run/0\"\n\
         beam = {{ kind = \"{producer}\" }}\n\
         \n\
         [rust]\n\
         manifest = \"native/service/Cargo.toml\"\n\
         \n\
         [build]\n\
         codegen = \"jit\"\n\
         snapshot = true\n\
         shake = \"none\"\n\
         allocator = \"jemalloc\"\n\
         \n\
         [logging]\n\
         level = \"info\"\n\
         format = \"text\"\n\
         \n\
         [observability]\n\
         crashdump = {{ enabled = true, format = \"both\" }}\n"
    )
}

fn native_cargo(name: &str) -> String {
    let version = env!("CARGO_PKG_VERSION");
    format!(
        "[workspace]\n\
         \n\
         [package]\n\
         name = \"{name}-native\"\n\
         version = \"0.1.0\"\n\
         edition = \"2024\"\n\
         rust-version = \"1.100\"\n\
         publish = false\n\
         \n\
         # `native/service/.cargo/config.toml` patches crates.io against the\n\
         # bundled `.dreamvm/source` SDK so `rust-analyzer`, `cargo check`,\n\
         # `cargo clippy`, and `cargo test` work directly in this directory.\n\
         [dependencies]\n\
         dreamvm = \"={version}\"\n"
    )
}

fn erlang_app(app: &str) -> String {
    format!(
        "{{application, {app},\n\
         \x20[{{description, \"A DREAM Erlang and Rust application\"}},\n\
         \x20 {{vsn, \"0.1.0\"}},\n\
         \x20 {{applications, [kernel, stdlib]}},\n\
         \x20 {{modules, [{app}]}}]}}.\n"
    )
}

fn erlang_module(app: &str) -> String {
    format!(
        "-module({app}).\n\
         -export([run/0]).\n\
         \n\
         -spec run() -> {{count, integer()}} | overflow.\n\
         run() ->\n\
         \x20   {{ok, Counter}} = dreamvm_native:spawn_link(dreamvm_counter, [], counter),\n\
         \x20   gen_server:call(Counter, {{increment, 42}}).\n"
    )
}

fn erlang_test(app: &str) -> String {
    format!(
        "-module({app}_tests).\n\
         -include_lib(\"eunit/include/eunit.hrl\").\n\
         \n\
         rust_add_test() ->\n\
         \x20   ?assertEqual(42, dreamvm_math:add(20, 22)).\n"
    )
}

fn elixir_module_name(name: &str) -> String {
    name.split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

fn mix_exs(app: &str, module: &str) -> String {
    format!(
        "defmodule {module}.MixProject do\n\
         \x20 use Mix.Project\n\
         \n\
         \x20 def project do\n\
         \x20   [app: :{app}, version: \"0.1.0\", elixir: \"~> 1.19\", deps: []]\n\
         \x20 end\n\
         \n\
         \x20 def application do\n\
         \x20   [extra_applications: [:logger]]\n\
         \x20 end\n\
         end\n"
    )
}

fn elixir_app(module: &str) -> String {
    format!(
        "defmodule {module} do\n\
         \x20 @moduledoc \"Calls a typed Rust service through the ordinary GenServer API.\"\n\
         \n\
         \x20 def run do\n\
         \x20   {{:ok, counter}} = DreamVM.Native.spawn_link(:dreamvm_counter, [], :counter)\n\
         \x20   GenServer.call(counter, {{:increment, 42}})\n\
         \x20 end\n\
         end\n"
    )
}

fn elixir_test(module: &str) -> String {
    format!(
        "defmodule {module}Test do\n\
         \x20 use ExUnit.Case\n\
         \n\
         \x20 test \"Rust adds two integers\" do\n\
         \x20   assert :dreamvm_math.add(20, 22) == 42\n\
         \x20 end\n\
         end\n"
    )
}

fn gleam_toml(app: &str) -> String {
    format!(
        "name = \"{app}\"\nversion = \"0.1.0\"\ntarget = \"erlang\"\n\n\
         [dev-dependencies]\ngleeunit = \">= 1.11.0 and < 2.0.0\"\n"
    )
}

const GLEAM_MANIFEST: &str = r#"# This file is managed by Gleam.
packages = [
  { name = "gleam_stdlib", version = "1.2.0", build_tools = ["gleam"], requirements = [], otp_app = "gleam_stdlib", source = "hex", outer_checksum = "93D27B978967D61211E06BB1F1062BCF36B6E546F67A575EFA928605F467AF65" },
  { name = "gleeunit", version = "1.11.0", build_tools = ["gleam"], requirements = ["gleam_stdlib"], otp_app = "gleeunit", source = "hex", outer_checksum = "EC31ABA74256AEA531EDF8169931D775BBB384FED0A8A1BDC4DD9354E3E21826" },
]

[requirements]
gleeunit = { version = ">= 1.11.0 and < 2.0.0" }
"#;

const GLEAM_TEST: &str = r#"import gleeunit

@external(erlang, "dreamvm_math", "add")
fn add(a: Int, b: Int) -> Int

pub fn main() -> Nil {
  gleeunit.main()
}

pub fn rust_add_test() {
  assert add(20, 22) == 42
}
"#;

fn gleam_module() -> String {
    r#"pub type CounterCall {
  Increment(Int)
}

pub type CounterReply {
  Count(Int)
  Overflow
}

type NativeModule {
  DreamvmCounter
}

type ServerName {
  Counter
}

type Pid
type SpawnError

@external(erlang, "dreamvm_native", "spawn_link")
fn spawn_link(
  module: NativeModule,
  arguments: List(Nil),
  name: ServerName,
) -> Result(Pid, SpawnError)

@external(erlang, "gen_server", "call")
fn call(server: Pid, request: CounterCall) -> CounterReply

pub fn run() -> CounterReply {
  let assert Ok(counter) = spawn_link(DreamvmCounter, [], Counter)
  call(counter, Increment(42))
}
"#
    .to_owned()
}

fn mixed_readme(name: &str, language: &str) -> String {
    let app = name.replace('-', "_");
    format!(
        "# {name}\n\
         \n\
         This project keeps {language} application code and a typed Rust service in\n\
         one source tree. `dreamvm build` compiles both and writes one executable;\n\
         the deployed program does not need loose BEAM files or a language runtime.\n\
         \n\
         ## Test, develop, and build\n\
         \n\
         ```console\n\
         dreamvm test\n\
         dreamvm dev\n\
         dreamvm build\n\
         ./build/{app} run\n\
         ```\n\
         \n\
         `dreamvm.toml` configures the runtime, BEAM producer, Cargo manifest, and VM\n\
         settings. The code under `native/service` is linked into the executable and\n\
         registered as `dreamvm_counter`; the {language} module calls it through the\n\
         ordinary `gen_server` protocol. The test suite also calls the typed Rust\n\
         function `dreamvm_math:add/2`.\n\
         \n\
         ## Working in `native/service`\n\
         \n\
         `native/service/.cargo/config.toml` points Cargo at the bundled\n\
         `.dreamvm/source` SDK, so `rust-analyzer`, `cargo check`, `cargo clippy`,\n\
         and `cargo test` work directly inside `native/service` before running\n\
         `dreamvm build`.\n"
    )
}

const MIXED_NATIVE_RS: &str = include_str!("../templates/mixed-native.rs.in");

const RUST_KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "gen", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut",
    "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "try",
    "type", "union", "unsafe", "use", "where", "while", "yield",
];

/// Reserved tokens of `erl_scan` (OTP `lib/stdlib/src/erl_scan.erl`).
const ERLANG_RESERVED_WORDS: &[&str] = &[
    "after", "and", "andalso", "band", "begin", "bnot", "bor", "bsl", "bsr", "bxor", "case",
    "catch", "cond", "div", "else", "end", "fun", "if", "let", "maybe", "not", "of", "or",
    "orelse", "receive", "rem", "try", "when", "xor",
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
        assert!(manifest.contains("features = [\"actors\"]"));
        assert!(manifest.contains(".dreamvm/source/dreamvm/crates/dreamvm"));
        assert!(manifest.contains(".dreamvm/source/dreamvm/crates/dreamvm-test"));
        assert!(!manifest.contains(env!("CARGO_MANIFEST_DIR")));
    }

    #[test]
    fn an_existing_destination_is_never_acquired_or_removed() {
        let root = tempfile::tempdir().expect("tempdir");
        let dest = root.path().join("occupied");
        std::fs::create_dir(&dest).unwrap();
        std::fs::write(dest.join("keep.txt"), "mine").unwrap();
        let error = create_project(&dest, "occupied", Template::Gleam)
            .expect_err("an occupied destination is refused");
        assert!(error.contains("destination already exists"), "{error}");
        assert_eq!(
            std::fs::read_to_string(dest.join("keep.txt")).unwrap(),
            "mine"
        );

        // An empty directory is occupied too: the starter owns only what it creates.
        let empty = root.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        let error = create_project(&empty, "empty", Template::Gleam)
            .expect_err("an empty directory is refused");
        assert!(error.contains("destination already exists"), "{error}");
        assert!(empty.is_dir());
    }

    #[test]
    fn a_failed_rollback_is_reported_with_the_generation_error() {
        let root = tempfile::tempdir().expect("tempdir");
        // `remove_dir_all` cannot remove a regular file, whoever runs the test.
        let stuck = root.path().join("stuck");
        std::fs::write(&stuck, "not a directory").unwrap();
        let message = roll_back_destination(&stuck, "cannot write README.md".to_owned());
        assert!(message.starts_with("cannot write README.md; "), "{message}");
        assert!(message.contains("could not be removed"), "{message}");
        let cause = std::fs::remove_dir_all(&stuck).unwrap_err().to_string();
        assert!(message.contains(&cause), "{message} lacks {cause}");
        assert!(message.contains(&stuck.display().to_string()), "{message}");

        let removable = root.path().join("removable");
        std::fs::create_dir(&removable).unwrap();
        assert_eq!(roll_back_destination(&removable, "boom".to_owned()), "boom");
        assert!(!removable.exists());
    }

    #[test]
    fn starter_services_answer_overflow_instead_of_wrapping_or_panicking() {
        assert!(LIB_RS.contains("checked_add"));
        assert!(LIB_RS.contains("CalculatorReply::Overflow"));
        assert!(test_rs("probe").contains("CalculatorCall::Add(i64::MAX, 1)"));
        assert!(MIXED_NATIVE_RS.contains("checked_add"));
        assert!(MIXED_NATIVE_RS.contains("CounterReply::Overflow"));
        assert!(!MIXED_NATIVE_RS.contains("self.0 += by"));
        assert!(gleam_module().contains("Overflow"));
        assert!(erlang_module("probe").contains("| overflow"));
    }

    #[test]
    fn erlang_starter_rejects_reserved_word_names_before_creating_anything() {
        let root = tempfile::tempdir().expect("tempdir");
        for name in ["if", "end", "maybe", "or"] {
            let dest = root.path().join(name);
            let error = create_project(&dest, name, Template::Erlang)
                .expect_err("reserved word must be rejected");
            assert!(error.contains("Erlang reserved word"), "{error}");
            assert!(!dest.exists(), "{name} left a directory behind");
        }
        assert!(validate_erlang_application_name("risk-engine").is_ok());
        assert!(validate_erlang_application_name("ends").is_ok());
    }
}
