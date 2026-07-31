//! Gleam-module oracle (erly-symbols Gleam module-name mangling vs the
//! Gleam compiler's own Erlang codegen)
//!
//! `erly-symbols` claims that a Gleam module `a/b/c` becomes the BEAM atom
//! `a@b@c`. Until this oracle landed that claim rested on reading the
//! compiler's source and on one committed real-BEAM fixture that happens
//! to contain no `@` atom at all, while the sibling Elixir rule has been
//! oracle-backed since v0.1. This closes the asymmetry.
//!
//! Rather than call into `gleam-core` and compare against the same
//! `replace('/', "@")` expression erly is being checked against, the
//! generator drives the **shipped compiler binary** end to end: it writes
//! a throwaway Gleam project with one module per curated input plus an
//! aggregator that imports and calls all of them, runs `gleam build`, and
//! reads three independently-produced answers back out of the generated
//! Erlang:
//!
//! - `module_attr` -- the text inside `-module(...)` in the module's own
//!   generated `.erl`. Gleam produces this from `Module::erlang_name`
//!   (`compiler-core/src/build.rs::module_erlang_name`), with **no** atom
//!   escaping applied (see the caveat below).
//! - `artefact_stem` -- the file stem of the generated `.erl` / `.cache`,
//!   which Gleam derives separately in
//!   `compiler-core/src/build/package_loader.rs::CacheFiles::new`.
//! - `call_form` -- how the aggregator's generated Erlang spells the
//!   module in a remote call. This one *does* go through Gleam's atom
//!   escaper (`compiler-core/src/erlang.rs::escape_atom_string`), so it is
//!   the column that pins `ModuleRef::write_erlang_atom_form`.
//!
//! Three sites, one rule: if they ever disagree, the regenerated fixture
//! shows it as a diff rather than as a silent agreement with whichever
//! site we happened to read.
//!
//! ## Corpus caveat
//!
//! A single-segment Gleam module named after an Erlang reserved word
//! (`div`, `after`, `receive`, ...) cannot be in the corpus: Gleam emits
//! `-module(div).` unescaped and erlc rejects the file, so the project
//! does not build. That is an upstream defect, recorded in
//! `docs/upstream-issues.md`; it is not a gap we chose. Reserved words as
//! a *segment* of a multi-segment name do build and are covered.
//!
//! Requires `gleam` on PATH at the version pinned in `mise.toml`, plus the
//! pinned OTP (Gleam shells out to `escript`/`erlc` during `gleam build`).
//! No network access: the generated project declares no dependencies.

use std::fs;
use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};

use super::shared::{load_inputs, render_body, run_command, write_oracle_file, xtask_dir};

const GLEAM_MODULE_INPUTS_REL: &str = "oracles/gleam-module/inputs.toml";
const GLEAM_MODULE_ORACLE_REL: &str = "../erly-symbols/tests/fixtures/gleam_module_oracle.toml";

/// The Gleam release the oracle is generated with. Keep in step with the
/// `gleam` entry in `mise.toml`; a bump means regenerating this fixture.
const GLEAM_VERSION: &str = "1.16.0";

/// Name of the throwaway project, and of its aggregator module. Chosen so
/// it cannot collide with a curated input.
const PROJECT: &str = "erly_module_oracle";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GleamModuleInput {
    description: String,
    /// Gleam module name: source path relative to `src/`, `/`-separated,
    /// no extension.
    gleam_module: String,
}

#[derive(Serialize)]
struct GleamModuleEntry {
    description: String,
    gleam_module: String,
    module_attr: String,
    artefact_stem: String,
    call_form: String,
}

/// Regenerate the erly-symbols Gleam-module oracle.
pub fn gen_gleam_module_oracle() -> Result<(), String> {
    let dir = xtask_dir();
    let output = dir.join(GLEAM_MODULE_ORACLE_REL);

    let inputs: Vec<GleamModuleInput> = load_inputs(&dir.join(GLEAM_MODULE_INPUTS_REL))?;
    check_inputs(&inputs)?;

    let version = run_command(Command::new("gleam").arg("--version"), "gleam --version")?;
    let version = version.trim().to_string();
    let expected = format!("gleam {GLEAM_VERSION}");
    if version != expected {
        return Err(format!(
            "expected '{expected}' but got '{version}'. \
             Run `mise install` to pin the version declared in mise.toml.",
        ));
    }
    eprintln!("gen-gleam-module-oracle: Gleam version: {version}");

    let tmpdir = tempfile::tempdir().map_err(|e| format!("creating temp dir: {e}"))?;
    let project_dir = tmpdir.path().join(PROJECT);
    write_project(&project_dir, &inputs)?;

    run_command(
        Command::new("gleam").arg("build").current_dir(&project_dir),
        "gleam build (gleam-module oracle project)",
    )?;

    let artefacts = project_dir
        .join("build/dev/erlang")
        .join(PROJECT)
        .join("_gleam_artefacts");

    let aggregator = fs::read_to_string(artefacts.join(format!("{PROJECT}.erl")))
        .map_err(|e| format!("reading aggregator .erl: {e}"))?;
    let by_source = index_artefacts_by_source(&artefacts)?;

    let mut entries: Vec<GleamModuleEntry> = Vec::with_capacity(inputs.len());
    for (index, input) in inputs.iter().enumerate() {
        let source = format!("src/{}.gleam", input.gleam_module);
        let (artefact_stem, module_attr) = by_source
            .iter()
            .find(|(_, (src, _))| *src == source)
            .map(|(stem, (_, attr))| (stem.clone(), attr.clone()))
            .ok_or_else(|| {
                format!(
                    "no generated .erl declares `-define(FILEPATH, \"{source}\")`; \
                     did `gleam build` skip {:?}?",
                    input.gleam_module
                )
            })?;
        let call_form = call_form_for(&aggregator, index).ok_or_else(|| {
            format!(
                "aggregator .erl contains no call to `f_{index}` for {:?}",
                input.gleam_module
            )
        })?;
        entries.push(GleamModuleEntry {
            description: input.description.clone(),
            gleam_module: input.gleam_module.clone(),
            module_attr,
            artefact_stem,
            call_form,
        });
    }
    entries.sort_by(|a, b| a.description.cmp(&b.description));

    let header = format!(
        "# gleam_module_oracle.toml -- committed differential oracle for\n\
         # erly_symbols Gleam-module conversions.\n\
         #\n\
         # DO NOT HAND-EDIT. Regenerate with:\n\
         #   mise exec -- cargo xtask gen-gleam-module-oracle\n\
         #\n\
         # {version}\n\
         # Inputs:  crates/xtask/oracles/gleam-module/inputs.toml\n\
         #\n\
         # Each entry is read back out of the Erlang the Gleam compiler\n\
         # generated for a throwaway project, not computed by us.\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description   -- human-readable label for the input case\n\
         #   gleam_module  -- Gleam module name (source path under src/, '/'-separated)\n\
         #   module_attr   -- text inside `-module(...)` in the module's generated .erl\n\
         #   artefact_stem -- file stem of the generated .erl / .cache artefacts\n\
         #   call_form     -- how a remote call in another module spells this module\n\
         #                    (this column, unlike the other two, goes through\n\
         #                    Gleam's atom escaper)\n",
    );
    let count = entries.len();
    let body = render_body(entries)?;
    write_oracle_file(&output, &header, &body)?;
    eprintln!(
        "wrote {count} gleam-module oracle entries to {} ({version})",
        output.display()
    );
    Ok(())
}

/// Reject inputs the generator cannot faithfully drive, with a message
/// that says which rule the input broke.
fn check_inputs(inputs: &[GleamModuleInput]) -> Result<(), String> {
    let mut seen: Vec<&str> = Vec::with_capacity(inputs.len());
    for input in inputs {
        if input.gleam_module == PROJECT {
            return Err(format!(
                "input {:?} collides with the aggregator module name",
                input.gleam_module
            ));
        }
        if seen.contains(&input.gleam_module.as_str()) {
            return Err(format!("duplicate input module {:?}", input.gleam_module));
        }
        seen.push(&input.gleam_module);

        // Mirrors `is_gleam_path` in
        // compiler-core/src/build/package_loader.rs (Gleam v1.16.0):
        // every segment matches `[a-z][_a-z0-9]*`. Checking here turns a
        // silently-skipped source file into a named error.
        for segment in input.gleam_module.split('/') {
            let mut chars = segment.chars();
            let ok = matches!(chars.next(), Some('a'..='z'))
                && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
            if !ok {
                return Err(format!(
                    "input {:?} has segment {segment:?} that Gleam would not load \
                     (segments must match [a-z][_a-z0-9]*)",
                    input.gleam_module
                ));
            }
        }
    }
    Ok(())
}

/// Write a dependency-free Gleam project: one module per input, each
/// exporting a uniquely-named nullary function, plus an aggregator that
/// imports every one of them and calls each function once.
fn write_project(project_dir: &Path, inputs: &[GleamModuleInput]) -> Result<(), String> {
    let src = project_dir.join("src");
    fs::create_dir_all(&src).map_err(|e| format!("creating {}: {e}", src.display()))?;
    fs::write(
        project_dir.join("gleam.toml"),
        format!("name = \"{PROJECT}\"\nversion = \"1.0.0\"\n\n[dependencies]\n"),
    )
    .map_err(|e| format!("writing gleam.toml: {e}"))?;

    for (index, input) in inputs.iter().enumerate() {
        let path = src.join(format!("{}.gleam", input.gleam_module));
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("creating {}: {e}", parent.display()))?;
        }
        fs::write(&path, format!("pub fn f_{index}() -> Int {{ {index} }}\n"))
            .map_err(|e| format!("writing {}: {e}", path.display()))?;
    }

    // Aliasing every import sidesteps collisions between inputs that share
    // a final segment, and between a final segment and a Gleam keyword.
    let mut aggregator = String::new();
    for (index, input) in inputs.iter().enumerate() {
        aggregator.push_str(&format!("import {} as m{index}\n", input.gleam_module));
    }
    aggregator.push_str("\npub fn main() -> Int {\n  ");
    for index in 0..inputs.len() {
        if index != 0 {
            aggregator.push_str(" + ");
        }
        aggregator.push_str(&format!("m{index}.f_{index}()"));
    }
    aggregator.push_str("\n}\n");
    let path = src.join(format!("{PROJECT}.gleam"));
    fs::write(&path, aggregator).map_err(|e| format!("writing {}: {e}", path.display()))?;
    Ok(())
}

/// Map each generated `.erl` file stem to its source path and `-module`
/// attribute text.
///
/// Modules Gleam synthesises for itself (`gleam@@compile`, `<pkg>@@main`)
/// carry no `FILEPATH` define and are skipped.
type ArtefactIndex = Vec<(String, (String, String))>;

fn index_artefacts_by_source(artefacts: &Path) -> Result<ArtefactIndex, String> {
    let mut index: ArtefactIndex = Vec::new();
    let dir =
        fs::read_dir(artefacts).map_err(|e| format!("reading {}: {e}", artefacts.display()))?;
    for entry in dir {
        let path = entry
            .map_err(|e| format!("reading {}: {e}", artefacts.display()))?
            .path();
        if path.extension().and_then(|e| e.to_str()) != Some("erl") {
            continue;
        }
        let text =
            fs::read_to_string(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
        let (Some(source), Some(module_attr)) = (filepath_define(&text), module_attr(&text)) else {
            continue;
        };
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| format!("non-UTF-8 artefact name {}", path.display()))?
            .to_string();
        index.push((stem, (source.to_string(), module_attr.to_string())));
    }
    Ok(index)
}

/// The source path out of `-define(FILEPATH, "src/a/b.gleam").`
fn filepath_define(erl: &str) -> Option<&str> {
    erl.lines()
        .find_map(|line| line.strip_prefix("-define(FILEPATH, \""))
        .and_then(|rest| rest.strip_suffix("\")."))
}

/// The module text out of `-module(a@b).` -- verbatim, so a quoted
/// `-module('a b').` is recorded with its quotes.
fn module_attr(erl: &str) -> Option<&str> {
    erl.lines()
        .find_map(|line| line.strip_prefix("-module("))
        .and_then(|rest| rest.strip_suffix(")."))
}

/// The module part of the aggregator's remote call to `f_<index>`.
///
/// Gleam's pretty-printer may wrap the argument list across lines, so the
/// scan anchors on `:f_<index>(` and walks backwards over the module
/// token -- a quoted atom back to its opening quote, otherwise the run of
/// characters legal in a bare atom.
fn call_form_for(erl: &str, index: usize) -> Option<String> {
    let needle = format!(":f_{index}(");
    let colon = erl.find(&needle)?;
    let before = &erl[..colon];
    if let Some(inside) = before.strip_suffix('\'') {
        let open = inside.rfind('\'')?;
        return Some(before[open..].to_string());
    }
    let start = before
        .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '@'))
        .map_or(0, |i| i + 1);
    let token = &before[start..];
    if token.is_empty() {
        return None;
    }
    Some(token.to_string())
}

#[cfg(test)]
mod tests {
    use super::{GleamModuleInput, call_form_for, filepath_define, module_attr};

    #[test]
    fn gleam_module_input_rejects_unknown_field() {
        let toml = "description = \"t\"\ngleam_module = \"a/b\"\ntypo = 1\n";
        let result: Result<GleamModuleInput, _> = toml::from_str(toml);
        assert!(
            result.is_err(),
            "GleamModuleInput must reject unknown field"
        );
    }

    #[test]
    fn extracts_module_attr_and_filepath() {
        let erl = "-module(alpha@beta).\n\
                   -compile([no_auto_import]).\n\
                   -define(FILEPATH, \"src/alpha/beta.gleam\").\n";
        assert_eq!(module_attr(erl), Some("alpha@beta"));
        assert_eq!(filepath_define(erl), Some("src/alpha/beta.gleam"));
    }

    #[test]
    fn call_form_survives_pretty_printer_wrapping() {
        let erl = "main() ->\n    (alpha:f_0() + w@x@y@z:f_1(\n        \n    )).\n";
        assert_eq!(call_form_for(erl, 0).as_deref(), Some("alpha"));
        assert_eq!(call_form_for(erl, 1).as_deref(), Some("w@x@y@z"));
    }

    #[test]
    fn call_form_keeps_quotes_on_a_quoted_module() {
        let erl = "main() ->\n    'odd module':f_0().\n";
        assert_eq!(call_form_for(erl, 0).as_deref(), Some("'odd module'"));
    }

    #[test]
    fn call_form_absent_is_none() {
        assert_eq!(call_form_for("main() -> alpha:f_0().\n", 3), None);
    }
}
