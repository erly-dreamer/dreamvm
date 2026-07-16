//! `gen-loader-oracle` subcommand: regenerate the loader's stable
//! `beam_disasm:file/1` projection from the pinned OTP.
//!
//! This oracle deliberately stops at the `dreamvm-loader` assembly boundary.
//! The lower-level `erly-beam-disasm` oracle compares every instruction and
//! operand; repeating that adapter here would make the two tests fail for the
//! same reason. Instead, this projection covers the module identity, ordered
//! exports in OTP's canonical MFA order, and ordered function table (including
//! entry labels and body sizes) that `dreamvm_loader::ModuleRepr` assembles
//! from the format and disassembly crates.

use std::path::Path;
use std::process::Command;

use super::{mise_available, read_pinned_otp_version, workspace_root};

const LOADER_ORACLE_REL: &str = "crates/dreamvm-loader/tests/oracles/loader_oracle.toml";
const FIXTURES_REL: &str = "crates/dreamvm-test-fixtures/fixtures";
const FIXTURES: &[Fixture] = &[
    Fixture {
        name: "factorial",
        purpose: "Ordinary calls, branches, and compiler-generated module_info functions",
    },
    Fixture {
        name: "bin_match",
        purpose: "A larger function table with binary-matching instruction bodies",
    },
    Fixture {
        name: "exceptions",
        purpose: "Exception paths and imported error BIF calls",
    },
];

struct Fixture {
    name: &'static str,
    purpose: &'static str,
}

struct Projection {
    module: String,
    exports: Vec<Export>,
    functions: Vec<Function>,
}

struct Export {
    name: String,
    arity: u32,
    entry: u32,
}

struct Function {
    name: String,
    arity: u32,
    entry: u32,
    instruction_count: usize,
}

/// Regenerate the entire committed loader oracle from pinned OTP output.
pub fn gen_loader_oracle() -> Result<(), String> {
    let (toml, otp_version) = build_loader_oracle_toml()?;
    let oracle_path = workspace_root()?.join(LOADER_ORACLE_REL);
    std::fs::write(&oracle_path, toml)
        .map_err(|error| format!("writing {}: {error}", oracle_path.display()))?;
    eprintln!(
        "gen-loader-oracle: regenerated {} from OTP {otp_version} ({} fixtures)",
        oracle_path.display(),
        FIXTURES.len()
    );
    Ok(())
}

/// Regenerate in memory and byte-compare without changing the worktree.
pub(crate) fn verify_loader_oracle() -> Result<(), String> {
    let (regenerated, otp_version) = build_loader_oracle_toml()?;
    let oracle_path = workspace_root()?.join(LOADER_ORACLE_REL);
    let committed = std::fs::read_to_string(&oracle_path)
        .map_err(|error| format!("reading {}: {error}", oracle_path.display()))?;

    if committed == regenerated {
        eprintln!(
            "gen-loader-oracle (verify): {} matches OTP {otp_version} -- ok",
            oracle_path.display()
        );
        Ok(())
    } else {
        Err(format!(
            "loader oracle drift: pinned OTP {otp_version} produces a projection that differs \
             from {}. Run `cargo xtask gen-loader-oracle`, then review the diff (ADR 0008).",
            oracle_path.display()
        ))
    }
}

fn build_loader_oracle_toml() -> Result<(String, String), String> {
    if !mise_available() {
        return Err(
            "mise not found on PATH; install it and run `mise install` to activate pinned OTP"
                .to_string(),
        );
    }

    let root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&root)?;
    let fixtures_dir = root.join(FIXTURES_REL);
    let mut projections = Vec::with_capacity(FIXTURES.len());

    for fixture in FIXTURES {
        let path = fixtures_dir.join(format!("{}.beam", fixture.name));
        if !path.is_file() {
            return Err(format!(
                "loader oracle fixture is missing at {}; run `cargo xtask gen-fixtures`",
                path.display()
            ));
        }
        projections.push((fixture, project_fixture(&path)?));
    }

    Ok((render_oracle(&otp_version, &projections), otp_version))
}

fn project_fixture(path: &Path) -> Result<Projection, String> {
    let path = path
        .to_str()
        .ok_or_else(|| format!("fixture path is not UTF-8: {}", path.display()))?;
    let path = erlang_string(path);
    let eval = format!(
        r#"case beam_disasm:file({path}) of
  {{beam_file, Module, Exports, _Attributes, _CompileInfo, Functions}} ->
    io:format("module\t~s~n", [atom_to_list(Module)]),
    lists:foreach(
      fun({{Name, Arity, Entry}}) ->
        io:format("export\t~s\t~B\t~B~n", [atom_to_list(Name), Arity, Entry])
      end,
      Exports),
    lists:foreach(
      fun({{function, Name, Arity, Entry, Code}}) ->
        io:format("function\t~s\t~B\t~B\t~B~n",
                  [atom_to_list(Name), Arity, Entry, length(Code)])
      end,
      Functions)
end,
halt()."#
    );

    let output = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", &eval])
        .output()
        .map_err(|error| format!("running beam_disasm:file/1 for {path}: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "beam_disasm:file/1 failed for {path} (exit {}):\nstdout:\n{}\nstderr:\n{}",
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let stdout = String::from_utf8(output.stdout)
        .map_err(|error| format!("beam_disasm output for {path} was not UTF-8: {error}"))?;
    parse_projection(path.as_str(), &stdout)
}

fn parse_projection(path: &str, output: &str) -> Result<Projection, String> {
    let mut module = None;
    let mut exports = Vec::new();
    let mut functions = Vec::new();

    for (line_number, line) in output.lines().enumerate() {
        let fields: Vec<&str> = line.split('\t').collect();
        match fields.as_slice() {
            ["module", name] if module.is_none() => module = Some((*name).to_string()),
            ["export", name, arity, entry] => exports.push(Export {
                name: (*name).to_string(),
                arity: parse_number(path, line_number, "export arity", arity)?,
                entry: parse_number(path, line_number, "export entry label", entry)?,
            }),
            ["function", name, arity, entry, instruction_count] => functions.push(Function {
                name: (*name).to_string(),
                arity: parse_number(path, line_number, "function arity", arity)?,
                entry: parse_number(path, line_number, "function entry label", entry)?,
                instruction_count: parse_number(
                    path,
                    line_number,
                    "function instruction count",
                    instruction_count,
                )?,
            }),
            _ => {
                return Err(format!(
                    "unexpected beam_disasm projection line {} for {path}: {line:?}",
                    line_number + 1
                ));
            }
        }
    }

    let module =
        module.ok_or_else(|| format!("beam_disasm projection for {path} had no module"))?;
    if functions.is_empty() {
        return Err(format!(
            "beam_disasm projection for {path} had no functions"
        ));
    }
    Ok(Projection {
        module,
        exports,
        functions,
    })
}

fn parse_number<T>(path: &str, line: usize, field: &str, value: &str) -> Result<T, String>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    value.parse().map_err(|error| {
        format!(
            "invalid {field} on beam_disasm projection line {} for {path}: {value:?}: {error}",
            line + 1
        )
    })
}

fn render_oracle(otp_version: &str, projections: &[(&Fixture, Projection)]) -> String {
    let mut out = String::new();
    out.push_str("# Generated by `cargo xtask gen-loader-oracle`; do not edit by hand.\n\n");
    out.push_str("[provenance]\n");
    out.push_str(&format!("otp_version = {}\n", toml_string(otp_version)));
    out.push_str("generator = \"cargo xtask gen-loader-oracle\"\n");
    out.push_str("source = \"OTP beam_disasm:file/1 over committed BEAM fixtures\"\n");

    for (fixture, projection) in projections {
        out.push_str(&format!("\n# {}.\n", fixture.purpose));
        out.push_str("[[fixtures]]\n");
        out.push_str(&format!("fixture = {}\n", toml_string(fixture.name)));
        out.push_str(&format!("module = {}\n", toml_string(&projection.module)));

        for export in &projection.exports {
            out.push_str("\n[[fixtures.exports]]\n");
            out.push_str(&format!("name = {}\n", toml_string(&export.name)));
            out.push_str(&format!("arity = {}\n", export.arity));
            out.push_str(&format!("entry = {}\n", export.entry));
        }

        for function in &projection.functions {
            out.push_str("\n[[fixtures.functions]]\n");
            out.push_str(&format!("name = {}\n", toml_string(&function.name)));
            out.push_str(&format!("arity = {}\n", function.arity));
            out.push_str(&format!("entry = {}\n", function.entry));
            out.push_str(&format!(
                "instruction_count = {}\n",
                function.instruction_count
            ));
        }
    }
    out
}

fn erlang_string(value: &str) -> String {
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn toml_string(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t");
    format!("\"{escaped}\"")
}
