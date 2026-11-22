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
//! aggregator that imports and calls all of them, runs `gleam build` (to
//! verify OTP compiles every module's `.abstr` and to obtain the `.cache`
//! artefacts) plus `gleam compile-package --target erlang --no-beam` (to
//! emit textual `.erl` source via `ErlangSourceBuilder`), and reads four
//! answers back out of what the compiler wrote:
//!
//! - `module_attr` -- the text inside `-module(...)` in the module's own
//!   generated `.erl` (`compiler-core/src/erlang.rs`, via
//!   `ast::Module::erlang_name`), with **no** atom escaping applied (see
//!   the caveat below).
//! - `artefact_stem` -- the file stem the compiler wrote the `.erl` under
//!   (`compiler-core/src/codegen.rs`, via `build::Module::erlang_name`).
//! - `call_form` -- how the aggregator's generated Erlang spells the
//!   module in a remote call. This one *does* go through Gleam's atom
//!   escaper (`atom_string` -> `escape_atom_string`), so it is the column
//!   that pins `ModuleRef::write_erlang_atom_form`.
//! - `cache_stem` -- the file stem of the module's `.cache`
//!   (`CacheFiles::new`, `compiler-core/src/build/package_loader.rs`).
//!
//! **Only the last of those is independently derived.** The first three
//! all funnel through one function -- `module_erlang_name`, whose whole
//! body is `gleam_name.replace("/", "@")` -- so they witness the rule once
//! each rather than three times over, and their pairwise agreement is true
//! by construction. What they do carry separately is the *use*: whether
//! the result was escaped, and whether it was written into an attribute, a
//! file name, or a call site. `cache_stem` is the one column whose value
//! comes from a second implementation of the mangling
//! (`module_name.replace("/", "@")` inline in `CacheFiles::new`), so it is
//! the only pair whose disagreement would be news.
//!
//! Linkage to an input avoids the rule under test: both the textual `.erl`
//! (`-export([f_<index>/0]).`) and the `.cache` (raw exported value name)
//! are located by the uniquely-named function that input's module exports,
//! not by looking up a mangled name.
//!
//! ## Corpus caveat
//!
//! A single-segment Gleam module named after an Erlang reserved word
//! (`div`, `after`, `receive`, ...) cannot be in the corpus: Gleam's
//! textual Erlang emitter writes `-module(div).` unescaped, which erlc
//! rejects. That is an upstream defect, recorded in
//! `docs/upstream-issues.md`; it is not a gap we chose. Reserved words as
//! a *segment* of a multi-segment name do build and are covered.
//!
//! Requires `gleam` on PATH at the version pinned in `mise.toml`, plus the
//! pinned OTP (`gleam build` compiles the emitted `.abstr` forms through
//! OTP). No network access: the generated project declares no dependencies.

use std::fs;
use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};

use super::shared::{load_inputs, render_body, run_command, write_oracle_file, xtask_dir};

const GLEAM_MODULE_INPUTS_REL: &str = "oracles/gleam-module/inputs.toml";
const GLEAM_MODULE_ORACLE_REL: &str = "../erly-symbols/tests/fixtures/gleam_module_oracle.toml";

/// The Gleam release the oracle is generated with. Keep in step with the
/// `gleam` entry in `mise.toml`; a bump means regenerating this fixture.
const GLEAM_VERSION: &str = "1.19.2";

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
    cache_stem: String,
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

    // Full build: compiles `.abstr` to `.beam` via OTP and writes `.cache`.
    run_command(
        Command::new("gleam").arg("build").current_dir(&project_dir),
        "gleam build (gleam-module oracle project)",
    )?;

    // Textual Erlang emission (`ErlangOutput::Textual`): writes `.erl`
    // files so `-module(...)` and remote-call escaping can be read back
    // directly from Gleam's source codegen.
    let textual_out = tmpdir.path().join("textual_out");
    let empty_lib = tmpdir.path().join("empty_lib");
    fs::create_dir_all(&textual_out)
        .map_err(|e| format!("creating {}: {e}", textual_out.display()))?;
    fs::create_dir_all(&empty_lib).map_err(|e| format!("creating {}: {e}", empty_lib.display()))?;
    run_command(
        Command::new("gleam")
            .args(["compile-package", "--target", "erlang", "--no-beam"])
            .arg("--package")
            .arg(&project_dir)
            .arg("--out")
            .arg(&textual_out)
            .arg("--lib")
            .arg(&empty_lib),
        "gleam compile-package --no-beam (gleam-module oracle project)",
    )?;

    let build_artefacts = project_dir
        .join("build/dev/erlang")
        .join(PROJECT)
        .join("_gleam_artefacts");
    let textual_artefacts = textual_out.join("_gleam_artefacts");

    let aggregator = fs::read_to_string(textual_artefacts.join(format!("{PROJECT}.erl")))
        .map_err(|e| format!("reading aggregator .erl: {e}"))?;
    let erls = read_curated_erls(&textual_artefacts)?;
    let caches = read_caches(&build_artefacts)?;

    let mut entries: Vec<GleamModuleEntry> = Vec::with_capacity(inputs.len());
    for (index, input) in inputs.iter().enumerate() {
        let (artefact_stem, module_attr) = erl_for(&erls, index, &input.gleam_module)?;
        let call_form = call_form_for(&aggregator, index).ok_or_else(|| {
            format!(
                "aggregator .erl contains no call to `f_{index}` for {:?}",
                input.gleam_module
            )
        })?;
        let cache_stem = cache_stem_for(&caches, index, &input.gleam_module)?;
        entries.push(GleamModuleEntry {
            description: input.description.clone(),
            gleam_module: input.gleam_module.clone(),
            module_attr,
            artefact_stem,
            call_form,
            cache_stem,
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
         # Each entry is read back out of what the Gleam compiler wrote for a\n\
         # throwaway project, not computed by us.\n\
         #\n\
         # Schema:\n\
         #   [[entry]]\n\
         #   description   -- human-readable label for the input case\n\
         #   gleam_module  -- Gleam module name (source path under src/, '/'-separated)\n\
         #   module_attr   -- text inside `-module(...)` in the module's generated .erl\n\
         #   artefact_stem -- file stem the compiler wrote the .erl under\n\
         #   call_form     -- how a remote call in another module spells this module\n\
         #                    (this column, unlike the other three, goes through\n\
         #                    Gleam's atom escaper)\n\
         #   cache_stem    -- file stem of the module's .cache\n\
         #\n\
         # The first three columns all route through one function,\n\
         # `module_erlang_name` (compiler-core/src/build.rs), so their\n\
         # agreement is true by construction; what they carry separately is\n\
         # whether the result was escaped and what it was written into.\n\
         # `cache_stem` comes from a second implementation of the same rule\n\
         # (`CacheFiles::new`, compiler-core/src/build/package_loader.rs),\n\
         # and is the only column whose disagreement would be news.\n",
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
        // compiler-core/src/build/package_loader.rs:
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

/// Every curated module's generated `.erl` in `artefacts`, as
/// `(file stem, source text)`.
///
/// The aggregator and any synthesised entrypoint (`gleam@@compile`,
/// `<pkg>@@main`) are skipped.
fn read_curated_erls(artefacts: &Path) -> Result<Vec<(String, String)>, String> {
    let mut erls: Vec<(String, String)> = Vec::new();
    let dir =
        fs::read_dir(artefacts).map_err(|e| format!("reading {}: {e}", artefacts.display()))?;
    for entry in dir {
        let path = entry
            .map_err(|e| format!("reading {}: {e}", artefacts.display()))?
            .path();
        if path.extension().and_then(|e| e.to_str()) != Some("erl") {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| format!("non-UTF-8 artefact name {}", path.display()))?
            .to_string();
        if stem == PROJECT || stem.contains("@@") {
            continue;
        }
        let text =
            fs::read_to_string(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
        erls.push((stem, text));
    }
    if erls.is_empty() {
        return Err(format!(
            "no curated .erl artefacts under {}; did `gleam compile-package --no-beam` \
             change where it writes them?",
            artefacts.display()
        ));
    }
    Ok(erls)
}

/// Locate the `.erl` stem and `-module(...)` attribute for the input at
/// `index` by matching its unique `-export([f_<index>/0]).` declaration,
/// without using the mangling rule.
fn erl_for(
    erls: &[(String, String)],
    index: usize,
    gleam_module: &str,
) -> Result<(String, String), String> {
    let export_line = format!("-export([f_{index}/0]).");
    let matches: Vec<(&str, &str)> = erls
        .iter()
        .filter(|(_, text)| text.lines().any(|line| line.trim() == export_line))
        .filter_map(|(stem, text)| Some((stem.as_str(), module_attr(text)?)))
        .collect();
    match matches.as_slice() {
        [(stem, attr)] => Ok(((*stem).to_string(), (*attr).to_string())),
        [] => Err(format!(
            "no generated .erl declares `{export_line}` for {gleam_module:?}; \
             did `gleam compile-package --no-beam` skip it?"
        )),
        many => Err(format!(
            "`{export_line}` for {gleam_module:?} matched {many:?}; the marker \
             is no longer unique"
        )),
    }
}

/// Every curated module's `.cache` in the artefact directory, as
/// (file stem, raw bytes).
///
/// The stem is what `CacheFiles::new` derived -- the one place Gleam
/// mangles a module name without going through `module_erlang_name`, and
/// therefore the only column of this oracle that is a second witness of
/// the rule rather than a second reading of the same one.
///
/// The aggregator's own cache is skipped: it records the modules it imports
/// and the functions it calls, so it names every `f_<index>` marker and
/// would make all of them ambiguous.
fn read_caches(artefacts: &Path) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut caches: Vec<(String, Vec<u8>)> = Vec::new();
    let dir =
        fs::read_dir(artefacts).map_err(|e| format!("reading {}: {e}", artefacts.display()))?;
    for entry in dir {
        let path = entry
            .map_err(|e| format!("reading {}: {e}", artefacts.display()))?
            .path();
        if path.extension().and_then(|e| e.to_str()) != Some("cache") {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| format!("non-UTF-8 cache name {}", path.display()))?
            .to_string();
        if stem == PROJECT {
            continue;
        }
        let bytes = fs::read(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
        caches.push((stem, bytes));
    }
    if caches.is_empty() {
        return Err(format!(
            "no .cache artefacts under {}; did `gleam build` change where it \
             writes them?",
            artefacts.display()
        ));
    }
    Ok(caches)
}

/// The `.cache` stem for the input at `index`, found without using the
/// mangling rule.
///
/// A `.cache` is bitcode, which stores string payloads as raw UTF-8 bytes,
/// and `write_project` gives every input's module a function whose name no
/// other module has. Searching for that name is the linkage; the stem is
/// then read off the file. Requiring exactly one match is what makes it a
/// linkage rather than a guess: `f_1` is a prefix of `f_10`, so the search
/// also refuses a match followed by a digit, and any remaining ambiguity
/// fails generation instead of picking one.
fn cache_stem_for(
    caches: &[(String, Vec<u8>)],
    index: usize,
    gleam_module: &str,
) -> Result<String, String> {
    let needle = format!("f_{index}").into_bytes();
    let matches: Vec<&str> = caches
        .iter()
        .filter(|(_, bytes)| contains_exported_name(bytes, &needle))
        .map(|(stem, _)| stem.as_str())
        .collect();
    match matches.as_slice() {
        [stem] => Ok((*stem).to_string()),
        [] => Err(format!(
            "no .cache artefact exports `f_{index}` for {gleam_module:?}; \
             did the cache encoding stop storing value names verbatim?"
        )),
        many => Err(format!(
            "`f_{index}` for {gleam_module:?} matched {many:?}; the marker is \
             no longer unique, so the .cache linkage cannot be trusted"
        )),
    }
}

/// True if `haystack` contains `needle` not immediately followed by an
/// ASCII digit.
fn contains_exported_name(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .enumerate()
        .any(|(at, window)| {
            window == needle
                && !haystack
                    .get(at + needle.len())
                    .is_some_and(u8::is_ascii_digit)
        })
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
    use super::{
        GleamModuleInput, cache_stem_for, call_form_for, contains_exported_name, erl_for,
        module_attr,
    };

    fn cache(stem: &str, marker: &str) -> (String, Vec<u8>) {
        // Shaped like the real thing: a length-prefixed name embedded in
        // opaque bytes, not a bare string.
        let mut bytes = vec![0x03, 0xff];
        bytes.extend_from_slice(marker.as_bytes());
        bytes.extend_from_slice(&[0x00, 0x7f]);
        (stem.to_string(), bytes)
    }

    #[test]
    fn cache_stem_is_found_by_its_modules_exported_name() {
        let caches = vec![cache("alpha", "f_0"), cache("alpha@beta", "f_1")];
        assert_eq!(
            cache_stem_for(&caches, 1, "alpha/beta").unwrap(),
            "alpha@beta"
        );
    }

    /// `f_1` is a prefix of `f_10`, so a naive substring search would match
    /// two caches and silently take the first.
    #[test]
    fn a_marker_that_prefixes_another_does_not_match_it() {
        let caches = vec![cache("ten", "f_10"), cache("one", "f_1")];
        assert_eq!(cache_stem_for(&caches, 1, "one").unwrap(), "one");
        assert_eq!(cache_stem_for(&caches, 10, "ten").unwrap(), "ten");
    }

    #[test]
    fn an_ambiguous_marker_fails_generation() {
        let caches = vec![cache("a", "f_0"), cache("b", "f_0")];
        assert!(cache_stem_for(&caches, 0, "a").is_err());
    }

    #[test]
    fn a_missing_marker_fails_generation() {
        let caches = vec![cache("a", "f_0")];
        assert!(cache_stem_for(&caches, 7, "g/h").is_err());
    }

    #[test]
    fn exported_name_search_rejects_a_digit_suffix() {
        assert!(contains_exported_name(b"xxf_1yy", b"f_1"));
        assert!(!contains_exported_name(b"xxf_10yy", b"f_1"));
    }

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
    fn extracts_module_attr_and_links_by_export() {
        let erls = vec![
            (
                "alpha".to_string(),
                "-module(alpha).\n-export([f_0/0]).\n".to_string(),
            ),
            (
                "alpha@beta".to_string(),
                "-module(alpha@beta).\n-export([f_1/0]).\n".to_string(),
            ),
        ];
        assert_eq!(module_attr(&erls[1].1), Some("alpha@beta"));
        assert_eq!(
            erl_for(&erls, 1, "alpha/beta").unwrap(),
            ("alpha@beta".to_string(), "alpha@beta".to_string())
        );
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
