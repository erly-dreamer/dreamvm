//! Core `analyze()` implementation.
//!
//! Modules-mode cross-reference analysis over a set of parsed BEAM files.
//! Mirrors OTP xref's `do_modules_analysis/1` path: operates on ExpT, ImpT,
//! and Attr chunks only; no AST walking.
//!
//! Algorithm:
//!   1. Decode exports and imports for each analysed module.
//!   2. Build an export index: (module, function, arity) -> defined.
//!   3. Build a deprecated index from each module's Attr chunk.
//!   4. Per module, collect all imports and classify:
//!      - undefined: not in export index, not in library, not a BIF
//!      - deprecated: import target is in the defining module's deprecated set
//!      - module_call_graph: (analysed_mod, imported_mod) edges
//!   5. Compute unused_exports: exports not imported by any analysed module.
//!   6. Sort and dedup all output vecs.

use std::collections::{HashMap, HashSet};

use rizer_symbols::Atom;

use crate::bif::is_bif;
use crate::deprecated::deprecated_from_attr;
use crate::error::XrefError;
use crate::types::{FunctionId, LibraryModule, ModuleEdge, XrefReport};
use rizer_beam_format::ParsedBeam;

/// Returns true for functions that OTP xref suppresses from `exports_not_used`.
///
/// Matches the set in `xref_utils.erl::predefined_functions` (lines 334-335):
/// `module_info/0`, `module_info/1`, `behaviour_info/1`. These are emitted
/// by the compiler for every module and would otherwise produce false-positive
/// unused-export reports.
fn is_predefined_function(func: &str, arity: u32) -> bool {
    (func == "module_info" && (arity == 0 || arity == 1))
        || (func == "behaviour_info" && arity == 1)
}

pub fn analyze<'a>(
    modules: &'a [&'a ParsedBeam<'a>],
    library_exports: &'a [LibraryModule],
) -> Result<XrefReport, XrefError> {
    // -- Step 1: decode per-module data -------------------------------------

    struct ModuleData {
        name: Atom,
        exports: Vec<(Atom, u32)>, // (function, arity) -- without module field yet
        imports: Vec<(Atom, Atom, u32)>, // (module, function, arity)
        deprecated: HashSet<(Atom, u32)>, // (function, arity) pairs declared deprecated
    }

    let mut all_modules: Vec<ModuleData> = Vec::with_capacity(modules.len());

    for parsed in modules {
        // beam-format's parse gate guarantees a non-empty atom table; an
        // empty one would be a framework-invariant violation, which per
        // AGENTS.md is a panic, not a typed error to the consumer.
        let name = parsed
            .atoms()
            .first()
            .cloned()
            .expect("ParsedBeam invariant: atom table is non-empty");

        // Decode exports.
        let raw_exports = parsed.exports().map_err(|_| XrefError::MissingChunk {
            module: name.clone(),
            chunk: *b"ExpT",
        })?;

        // Check for duplicate exports.
        let mut seen_exports: HashSet<(Atom, u32)> = HashSet::new();
        for exp in &raw_exports {
            let key = (exp.name.clone(), exp.arity);
            if !seen_exports.insert(key.clone()) {
                return Err(XrefError::DuplicateExport {
                    module: name.clone(),
                    function: key.0,
                    arity: key.1 as i32,
                });
            }
        }

        let exports: Vec<(Atom, u32)> =
            raw_exports.into_iter().map(|e| (e.name, e.arity)).collect();

        // Decode imports.
        let raw_imports = parsed.imports().map_err(|_| XrefError::MissingChunk {
            module: name.clone(),
            chunk: *b"ImpT",
        })?;
        let imports: Vec<(Atom, Atom, u32)> = raw_imports
            .into_iter()
            .map(|i| (i.module, i.name, i.arity))
            .collect();

        // Decode deprecated attribute.
        let deprecated_pairs = if let Some(attr_result) = parsed.attributes() {
            match attr_result {
                Ok(attr_term) => deprecated_from_attr(&name, &attr_term, &exports)?,
                Err(e) => {
                    return Err(XrefError::MalformedAttrChunk {
                        module: name.clone(),
                        detail: e.to_string(),
                    });
                }
            }
        } else {
            Vec::new() // no Attr chunk: no deprecations
        };
        let deprecated: HashSet<(Atom, u32)> = deprecated_pairs.into_iter().collect();

        all_modules.push(ModuleData {
            name,
            exports,
            imports,
            deprecated,
        });
    }

    // -- Step 2: build the combined export index ----------------------------

    // Key: (module, function, arity) -> () for analysed modules.
    let mut analysed_export_set: HashSet<(Atom, Atom, u32)> = HashSet::new();

    for md in &all_modules {
        for (func, arity) in &md.exports {
            analysed_export_set.insert((md.name.clone(), func.clone(), *arity));
        }
    }

    // Library exports.
    let mut library_export_set: HashSet<(Atom, Atom, u32)> = HashSet::new();
    for lib in library_exports {
        for fid in &lib.exports {
            library_export_set.insert((fid.module.clone(), fid.function.clone(), fid.arity as u32));
        }
    }

    // -- Step 3: build deprecated index per module --------------------------
    // Key: module name -> set of (function, arity) that the module declared deprecated.
    let mut deprecated_index: HashMap<Atom, &HashSet<(Atom, u32)>> = HashMap::new();
    for md in &all_modules {
        deprecated_index.insert(md.name.clone(), &md.deprecated);
    }

    // -- Step 4: classify imports -------------------------------------------

    let mut undefined_set: HashSet<(Atom, Atom, u32)> = HashSet::new();
    let mut deprecated_set: HashSet<(Atom, Atom, u32)> = HashSet::new();
    let mut module_edges: HashSet<(Atom, Atom)> = HashSet::new();

    // Set of (module, function, arity) triples that are imported by any
    // analysed module (used for unused_exports computation).
    let mut imported_by_analysed: HashSet<(Atom, Atom, u32)> = HashSet::new();

    for md in &all_modules {
        for (imp_mod, imp_func, imp_arity) in &md.imports {
            let bif = is_bif(imp_mod.as_str(), imp_func.as_str(), *imp_arity);

            // Record the module edge only for non-BIF calls, matching OTP xref's ME
            // relation which is built from E (the known/non-BIF call edges).
            if !bif {
                module_edges.insert((md.name.clone(), imp_mod.clone()));
            }

            // Record the import triple for unused-export computation.
            imported_by_analysed.insert((imp_mod.clone(), imp_func.clone(), *imp_arity));

            // Classify the import.
            let in_analysed =
                analysed_export_set.contains(&(imp_mod.clone(), imp_func.clone(), *imp_arity));
            let in_library =
                library_export_set.contains(&(imp_mod.clone(), imp_func.clone(), *imp_arity));

            if !in_analysed && !in_library && !bif {
                undefined_set.insert((imp_mod.clone(), imp_func.clone(), *imp_arity));
            }

            // Check if the import target is marked deprecated by the target module.
            if let Some(dep_set) = deprecated_index.get(imp_mod)
                && dep_set.contains(&(imp_func.clone(), *imp_arity))
            {
                deprecated_set.insert((imp_mod.clone(), imp_func.clone(), *imp_arity));
            }
        }
    }

    // -- Step 5: compute unused_exports -------------------------------------

    // Exports of analysed modules not present in imported_by_analysed.
    // Predefined functions are suppressed to match OTP xref_utils.erl::predefined_functions
    // (lines 334-335): module_info/0, module_info/1, behaviour_info/1.
    let mut unused_exports: Vec<FunctionId> = Vec::new();
    for md in &all_modules {
        for (func, arity) in &md.exports {
            if is_predefined_function(func.as_str(), *arity) {
                continue;
            }
            let key = (md.name.clone(), func.clone(), *arity);
            if !imported_by_analysed.contains(&key) {
                unused_exports.push(FunctionId {
                    module: md.name.clone(),
                    function: func.clone(),
                    arity: *arity as i32,
                });
            }
        }
    }

    // -- Step 6: assemble and sort output -----------------------------------

    let mut undefined_functions: Vec<FunctionId> = undefined_set
        .into_iter()
        .map(|(m, f, a)| FunctionId {
            module: m,
            function: f,
            arity: a as i32,
        })
        .collect();
    undefined_functions.sort();
    undefined_functions.dedup();

    unused_exports.sort();
    unused_exports.dedup();

    let mut deprecated_functions: Vec<FunctionId> = deprecated_set
        .into_iter()
        .map(|(m, f, a)| FunctionId {
            module: m,
            function: f,
            arity: a as i32,
        })
        .collect();
    deprecated_functions.sort();
    deprecated_functions.dedup();

    let mut module_call_graph: Vec<ModuleEdge> = module_edges
        .into_iter()
        .map(|(from, to)| ModuleEdge { from, to })
        .collect();
    module_call_graph.sort();
    module_call_graph.dedup();

    Ok(XrefReport {
        undefined_functions,
        unused_exports,
        deprecated_functions,
        module_call_graph,
    })
}

#[cfg(test)]
mod tests {
    use super::is_predefined_function;

    #[test]
    fn predefined_module_info_0() {
        assert!(is_predefined_function("module_info", 0));
    }

    #[test]
    fn predefined_module_info_1() {
        assert!(is_predefined_function("module_info", 1));
    }

    #[test]
    fn predefined_module_info_2_not_predefined() {
        assert!(!is_predefined_function("module_info", 2));
    }

    #[test]
    fn predefined_behaviour_info_1() {
        // OTP xref_utils.erl::predefined_functions includes behaviour_info/1.
        assert!(is_predefined_function("behaviour_info", 1));
    }

    #[test]
    fn predefined_behaviour_info_0_not_predefined() {
        assert!(!is_predefined_function("behaviour_info", 0));
    }

    #[test]
    fn predefined_user_func_not_predefined() {
        assert!(!is_predefined_function("start", 0));
    }
}
