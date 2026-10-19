//! `gen-loader-oracle` subcommand: regenerate the loader's stable
//! `beam_disasm:file/1` projection from the pinned OTP.
//!
//! This oracle deliberately stops at the `dreamvm-loader` assembly boundary.
//! The lower-level `erly-beam-disasm` oracle compares every instruction and
//! operand; repeating that adapter here would make the two tests fail for the
//! same reason. Instead, this projection covers what
//! `dreamvm_loader::ModuleRepr` assembles from the format and disassembly
//! crates: module identity, ordered exports in OTP's canonical MFA order, the
//! ordered function table (including entry labels and body sizes), the import
//! and local tables, module attributes, compile info, and the literal table.
//!
//! Terms -- attributes, compile info, literals -- are compared through a
//! canonical rendering emitted identically by `beam_lib`'s side here and by
//! `ModuleRepr`'s side in the test. It spells integers in hex and floats as
//! IEEE-754 bits so neither side has to agree about decimal formatting, and it
//! never uses Erlang's printable-list heuristic, so `"abc"` and `[97,98,99]`
//! render the same on both sides because they are the same term.

use std::path::Path;

use super::{mise_available, mise_in_workspace, verify_resolved_otp_version, workspace_root};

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
    Fixture {
        name: "arith",
        purpose: "Arithmetic guard BIFs and integer literals",
    },
    Fixture {
        name: "compare",
        purpose: "Term comparison across every type ordering",
    },
    Fixture {
        name: "guards",
        purpose: "Guard sequences and type tests",
    },
    Fixture {
        name: "native_records",
        purpose: "OTP 29 native records: local functions, a literal table, and a Recs chunk",
    },
    Fixture {
        name: "on_load_ok",
        purpose: "A compiler-emitted -on_load entry",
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
    imports: Vec<Import>,
    locals: Vec<Local>,
    attributes: String,
    compile_info: String,
    literals: Vec<String>,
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

struct Import {
    module: String,
    name: String,
    arity: u32,
}

struct Local {
    name: String,
    arity: u32,
    label: u32,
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
    let root = workspace_root()?;
    if !mise_available(&root) {
        return Err(
            "mise not found on PATH; install it and run `mise install` to activate pinned OTP"
                .to_string(),
        );
    }

    let otp_version = verify_resolved_otp_version(&root)?;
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
        projections.push((fixture, project_fixture(&root, &path)?));
    }

    Ok((render_oracle(&otp_version, &projections), otp_version))
}

fn project_fixture(workspace_root: &Path, path: &Path) -> Result<Projection, String> {
    let path = path
        .to_str()
        .ok_or_else(|| format!("fixture path is not UTF-8: {}", path.display()))?;
    let path = erlang_string(path);
    let eval = format!(
        r#"J = fun(Xs) -> lists:flatten(lists:join(",", Xs)) end,
Hex = fun(Bin) -> lists:flatten([io_lib:format("~2.16.0b", [X]) || <<X>> <= Bin]) end,
Canon = fun C(A) when is_atom(A) -> "a(" ++ atom_to_list(A) ++ ")";
            C(I) when is_integer(I), I < 0 -> "i(-" ++ integer_to_list(-I, 16) ++ ")";
            C(I) when is_integer(I) -> "i(" ++ integer_to_list(I, 16) ++ ")";
            C(F) when is_float(F) ->
              <<Bits:64>> = <<F/float>>,
              "f(" ++ integer_to_list(Bits, 16) ++ ")";
            C(T) when is_tuple(T) ->
              "t(" ++ J([C(E) || E <- tuple_to_list(T)]) ++ ")";
            C(M) when is_map(M) ->
              "m(" ++ J(lists:sort([C(K) ++ "=>" ++ C(V) || K := V <- M])) ++ ")";
            C(B) when is_binary(B) -> "b(" ++ Hex(B) ++ ")";
            C(B) when is_bitstring(B) ->
              N = bit_size(B),
              Pad = (8 - N rem 8) rem 8,
              "s(" ++ Hex(<<B/bitstring, 0:Pad>>) ++ "," ++ integer_to_list(N) ++ ")";
            C(L) when is_list(L) ->
              W = fun W2([H | T], Acc) -> W2(T, [C(H) | Acc]);
                      W2([], Acc) -> "l(" ++ J(lists:reverse(Acc)) ++ ")";
                      W2(Tail, Acc) -> "l(" ++ J(lists:reverse(Acc)) ++ "|" ++ C(Tail) ++ ")"
                  end,
              W(L, [])
        end,
case beam_disasm:file({path}) of
  {{beam_file, Module, Exports, Attributes, CompileInfo, Functions}} ->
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
      Functions),
    io:format("attributes\t~s~n", [Canon(Attributes)]),
    io:format("compile_info\t~s~n", [Canon(CompileInfo)])
end,
{{ok, {{_, Chunks}}}} =
  beam_lib:chunks({path}, [indexed_imports, labeled_locals, literals],
                  [allow_missing_chunks]),
lists:foreach(
  fun({{_, missing_chunk}}) ->
        ok;
     ({{indexed_imports, Imports}}) ->
        %% `beam_lib` sorts every symbol table it extracts, so only the
        %% indexed projection still carries ImpT order.
        lists:foreach(
          fun({{_Index, M, F, A}}) ->
            io:format("import\t~s\t~s\t~B~n", [atom_to_list(M), atom_to_list(F), A])
          end,
          lists:sort(Imports));
     ({{labeled_locals, Locals}}) ->
        lists:foreach(
          fun({{F, A, Label}}) ->
            io:format("local\t~s\t~B\t~B~n", [atom_to_list(F), A, Label])
          end,
          lists:sort(Locals));
     ({{literals, Literals}}) ->
        lists:foreach(
          fun({{Index, Term}}) ->
            io:format("literal\t~B\t~s~n", [Index, Canon(Term)])
          end,
          lists:sort(Literals))
  end,
  Chunks),
halt()."#
    );

    let output = mise_in_workspace(workspace_root)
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
    let mut imports = Vec::new();
    let mut locals = Vec::new();
    let mut attributes = None;
    let mut compile_info = None;
    let mut literals = Vec::new();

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
            ["import", module_name, name, arity] => imports.push(Import {
                module: (*module_name).to_string(),
                name: (*name).to_string(),
                arity: parse_number(path, line_number, "import arity", arity)?,
            }),
            ["local", name, arity, label] => locals.push(Local {
                name: (*name).to_string(),
                arity: parse_number(path, line_number, "local arity", arity)?,
                label: parse_number(path, line_number, "local entry label", label)?,
            }),
            ["attributes", term] if attributes.is_none() => {
                attributes = Some((*term).to_string());
            }
            ["compile_info", term] if compile_info.is_none() => {
                compile_info = Some((*term).to_string());
            }
            ["literal", index, term] => {
                let index: usize = parse_number(path, line_number, "literal index", index)?;
                if index != literals.len() {
                    return Err(format!(
                        "literal table for {path} is not densely indexed: expected {} but found \
                         {index}",
                        literals.len()
                    ));
                }
                literals.push((*term).to_string());
            }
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
    let missing = |what: &str| format!("beam_disasm projection for {path} had no {what}");
    Ok(Projection {
        module,
        exports,
        functions,
        imports,
        locals,
        attributes: attributes.ok_or_else(|| missing("attributes"))?,
        compile_info: compile_info.ok_or_else(|| missing("compile info"))?,
        literals,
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
    out.push_str(
        "source = \"OTP beam_disasm:file/1 and beam_lib:chunks/3 over committed BEAM \
         fixtures\"\n",
    );

    for (fixture, projection) in projections {
        out.push_str(&format!("\n# {}.\n", fixture.purpose));
        out.push_str("[[fixtures]]\n");
        out.push_str(&format!("fixture = {}\n", toml_string(fixture.name)));
        out.push_str(&format!("module = {}\n", toml_string(&projection.module)));
        out.push_str(&format!(
            "attributes = {}\n",
            toml_string(&projection.attributes)
        ));
        out.push_str(&format!(
            "compile_info = {}\n",
            toml_string(&projection.compile_info)
        ));
        out.push_str("literals = [\n");
        for literal in &projection.literals {
            out.push_str(&format!("  {},\n", toml_string(literal)));
        }
        out.push_str("]\n");

        for import in &projection.imports {
            out.push_str("\n[[fixtures.imports]]\n");
            out.push_str(&format!("module = {}\n", toml_string(&import.module)));
            out.push_str(&format!("name = {}\n", toml_string(&import.name)));
            out.push_str(&format!("arity = {}\n", import.arity));
        }

        for local in &projection.locals {
            out.push_str("\n[[fixtures.locals]]\n");
            out.push_str(&format!("name = {}\n", toml_string(&local.name)));
            out.push_str(&format!("arity = {}\n", local.arity));
            out.push_str(&format!("entry = {}\n", local.label));
        }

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
