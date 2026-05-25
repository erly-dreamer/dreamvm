//! Input-agnostic coverage report model and the two input adapters.
//!
//! [`CoverageReport`] is the single seam between inputs and renderers:
//! renderers never see [`rizer_cover::CoverData`] or
//! [`rizer_cover_types::CoverageSnapshot`] directly.

use std::collections::{BTreeMap, HashMap};
use std::str::FromStr;

use rizer_cover::CoverData;
use rizer_cover_types::{BranchLabel, CoverageSnapshot};
use rizer_symbols::Atom;

// ---------------------------------------------------------------------------
// Model types
// ---------------------------------------------------------------------------

/// Input-agnostic coverage report: a set of files, each with line,
/// function, and (where available) branch coverage.
///
/// The three optional metadata fields (`mode`, `path_used`, `at`) are
/// populated only by the snapshot adapters ([`CoverageReport::from_snapshot`]
/// and [`CoverageReport::from_snapshot_with_paths`]). The `.coverdata` path
/// adapter ([`CoverageReport::from_cover_data`]) leaves them `None`.
#[derive(Debug, Clone)]
pub struct CoverageReport {
    /// One entry per instrumented source file (or module, for snapshots
    /// without supplied paths). Order mirrors the adapter's iteration order.
    pub files: Vec<FileCoverage>,
    /// Coverage granularity in effect when the snapshot was taken.
    /// `None` when the report was built from a `.coverdata` file.
    pub mode: Option<rizer_cover_types::CoverageMode>,
    /// Instrumentation path used for this session.
    /// `None` when the report was built from a `.coverdata` file.
    pub path_used: Option<rizer_cover_types::CoverPath>,
    /// Wall-clock instant when the snapshot was assembled on the Rust side.
    /// `None` when the report was built from a `.coverdata` file.
    pub at: Option<std::time::Instant>,
}

/// Coverage data for one source file (or module name used as the file name).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileCoverage {
    /// Source path from `CoverData`'s `FileDecl`, or the module name with an
    /// `.erl` suffix synthesised from OTP's `<module>.erl` convention when no
    /// `FileDecl` was present for the module, or the module name for snapshots
    /// where no path map was supplied. Used as the lcov `SF:` /
    /// Cobertura `filename` / Coveralls `name`.
    pub name: String,
    /// The module this coverage belongs to.
    pub module: Atom,
    /// Per-line execution counts, ascending by line, one entry per
    /// instrumented line. A line absent from this list is "not instrumented"
    /// (Coveralls `null`), distinct from count 0 ("not hit").
    pub lines: Vec<LineCount>,
    /// Per-function counts (lcov `FN`/`FNDA`). Empty when the input carries
    /// no function-level data.
    pub functions: Vec<FunctionCount>,
    /// Branch coverage (lcov `BRDA`, Cobertura branch-rate). Empty unless the
    /// input is a branch-mode `CoverageSnapshot`.
    pub branches: Vec<BranchCount>,
}

/// An execution count for one instrumented source line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineCount {
    /// 1-based source line number.
    pub line: u32,
    /// Number of times this line was executed.
    pub count: u64,
}

/// An execution count for one function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionCount {
    /// Function name atom.
    pub name: Atom,
    /// Function arity.
    pub arity: u32,
    /// Start line (lowest instrumented line for this function; 0 when
    /// line data is absent from a function-mode snapshot).
    pub line: u32,
    /// Total execution count (sum of all bump counts / clause counts for
    /// this function).
    pub count: u64,
}

/// lcov-shaped branch identity: a `(block, branch)` pair per source line.
///
/// The `block` discriminator is derived from the branch node's `node_line`
/// (the source line of the `case`/`if`/`receive`/`try` keyword), using a
/// per-(module, node_line) running sequence so that two branch nodes sharing
/// a line get distinct block numbers. The `branch` index is the arm's
/// zero-based `BranchLabel::Clause::index` within its node. This mapping is
/// documented here because `BranchLabel` carries no lcov-level identity;
/// the lcov grammar only requires that (line, block, branch) triples be
/// unique per file and stable across renders of the same input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchCount {
    /// Source line of the branch expression.
    pub line: u32,
    /// Per-(module, node_line) sequence number distinguishing multiple branch
    /// nodes on the same source line.
    pub block: u32,
    /// Zero-based arm index within the branch node.
    pub branch: u32,
    /// Total number of arms in this branch node, from
    /// `BranchLabel::Clause::total`. Renderers should prefer this over
    /// counting arms at render time; zero means the field was not populated
    /// (not a realistic value from OTP instrumentation).
    pub total: u32,
    /// What kind of branch node this arm belongs to (e.g. `case`, `if`).
    pub branch_kind: rizer_cover_types::BranchKind,
    /// Whether this arm was synthesised by the compiler (e.g. an implicit
    /// else-arm in Elixir `if`/`cond`).
    pub generated: bool,
    /// Number of times this arm was taken (0 = not taken).
    pub taken: u64,
}

// ---------------------------------------------------------------------------
// Adapters
// ---------------------------------------------------------------------------

impl CoverageReport {
    /// Build a report from an on-disk `.coverdata` file.
    ///
    /// Source paths come from `FileDecl`; line counts are the summed bumps
    /// per line; functions are the distinct `(function, arity)` pairs with
    /// their summed counts and lowest bump line. No branch data
    /// (`.coverdata` carries none).
    pub fn from_cover_data(data: &CoverData) -> Self {
        // Collect (module, source_path) pairs in file order. The same module
        // may appear in multiple FileDecl entries; last path wins (matching
        // how cover_server handles re-exports, and keeping the model simple).
        let mut module_paths: BTreeMap<String, String> = BTreeMap::new();
        for (module, path) in data.modules() {
            module_paths.insert(module.as_str().to_string(), path.to_string());
        }

        // Accumulate line counts and function stats per module.
        // Use BTreeMap<module -> ...> so the output order is deterministic.
        let mut module_lines: BTreeMap<String, BTreeMap<u32, u64>> = BTreeMap::new();
        // (module, function_name, arity) -> (min_line, total_count)
        // Suppressed: the nested generic is load-bearing and not extractable without
        // losing cohesion; a named alias would buy nothing here.
        #[allow(clippy::type_complexity)]
        let mut module_fns: BTreeMap<String, BTreeMap<(String, u32), (u32, u64)>> = BTreeMap::new();

        for bump in data.bumps() {
            let mod_key = bump.module.as_str().to_string();
            // Lines: sum counts across clauses for the same line.
            module_lines
                .entry(mod_key.clone())
                .or_default()
                .entry(bump.line)
                .and_modify(|c| *c = c.saturating_add(bump.count))
                .or_insert(bump.count);
            // Functions: track (min_line, sum_count) per (fn, arity).
            let fn_entry = module_fns
                .entry(mod_key)
                .or_default()
                .entry((bump.function.as_str().to_string(), bump.arity))
                .or_insert((bump.line, 0));
            fn_entry.0 = fn_entry.0.min(bump.line);
            fn_entry.1 = fn_entry.1.saturating_add(bump.count);
        }

        // Build the union of all module keys: FileDecl entries plus any modules
        // that have bumps but no matching FileDecl. The latter get a synthesised
        // path of `<module_name>.erl` per OTP convention (documented on
        // `FileCoverage::name`). Use a BTreeMap so output order is deterministic.
        let mut all_modules: BTreeMap<String, String> = module_paths.clone();
        for mod_name in module_lines.keys().chain(module_fns.keys()) {
            all_modules
                .entry(mod_name.clone())
                .or_insert_with(|| format!("{mod_name}.erl"));
        }

        // Build FileCoverage in alphabetical module order.
        let mut files = Vec::new();
        for (mod_name, source_path) in &all_modules {
            let module = Atom::from_str(mod_name).unwrap_or_else(|_| {
                // from_str rejects only strings that exceed OTP atom limits;
                // a module name that round-tripped through CoverData is valid.
                panic!("CoverData module atom is not a valid Atom: {mod_name:?}")
            });

            let lines: Vec<LineCount> = {
                let mut v: Vec<LineCount> = module_lines
                    .get(mod_name)
                    .map(|m| {
                        m.iter()
                            .map(|(&line, &count)| LineCount { line, count })
                            .collect()
                    })
                    .unwrap_or_default();
                // BTreeMap iteration is already ascending by key; preserve it.
                v.sort_by_key(|lc| lc.line);
                v
            };

            let functions: Vec<FunctionCount> = {
                let mut v: Vec<FunctionCount> = module_fns
                    .get(mod_name)
                    .map(|m| {
                        m.iter()
                            .map(|((fn_name, arity), &(line, count))| FunctionCount {
                                name: Atom::from_str(fn_name).unwrap_or_else(|_| {
                                    panic!("CoverData function atom is not valid: {fn_name:?}")
                                }),
                                arity: *arity,
                                line,
                                count,
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                // Sort by (name, arity) for deterministic output.
                v.sort_by(|a, b| {
                    a.name
                        .as_str()
                        .cmp(b.name.as_str())
                        .then(a.arity.cmp(&b.arity))
                });
                v
            };

            files.push(FileCoverage {
                name: source_path.clone(),
                module,
                lines,
                functions,
                branches: Vec::new(),
            });
        }

        CoverageReport {
            files,
            mode: None,
            path_used: None,
            at: None,
        }
    }

    /// Build a report from a live snapshot. File `name` is the module name
    /// (the snapshot carries no source path).
    ///
    /// See [`Self::from_snapshot_with_paths`] for a version that maps module
    /// atoms to real source paths.
    pub fn from_snapshot(snap: &CoverageSnapshot) -> Self {
        from_snapshot_impl(snap, None)
    }

    /// Build a report from a live snapshot with a caller-supplied
    /// module -> source-path map (e.g. resolved from `rizer-project` or
    /// each module's `CInf`).
    ///
    /// Modules not present in `paths` fall back to the module name.
    pub fn from_snapshot_with_paths(
        snap: &CoverageSnapshot,
        paths: &BTreeMap<Atom, String>,
    ) -> Self {
        from_snapshot_impl(snap, Some(paths))
    }
}

// ---------------------------------------------------------------------------
// Snapshot adapter implementation
// ---------------------------------------------------------------------------

fn from_snapshot_impl(
    snap: &CoverageSnapshot,
    paths: Option<&BTreeMap<Atom, String>>,
) -> CoverageReport {
    let mode = Some(snap.mode);
    let path_used = Some(snap.path_used);
    let at = Some(snap.at);

    let mut files: Vec<FileCoverage> = Vec::with_capacity(snap.modules.len());

    for mod_cov in &snap.modules {
        // Precedence:
        //   1. caller-supplied `paths` map (from_snapshot_with_paths) -- wins
        //      because the caller has the most context (e.g. a build system
        //      that knows the resolved source path);
        //   2. `mod_cov.file` populated by the producer (e.g. a future
        //      cover-live session that resolved the path via `code:which/1`
        //      or `cover:is_compiled/1`);
        //   3. fall back to the module atom string -- `from_cover_data`'s
        //      orphan-bump path synthesises `<module>.erl` in the same way.
        let name = match paths.and_then(|p| p.get(&mod_cov.module)) {
            Some(p) => p.clone(),
            None => mod_cov
                .file
                .clone()
                .unwrap_or_else(|| mod_cov.module.as_str().to_string()),
        };

        // Accumulate line counts across all functions in this module.
        // BTreeMap ensures ascending-line ordering without a sort pass.
        let mut line_map: BTreeMap<u32, u64> = BTreeMap::new();

        // Function stats: (fn_name, arity) -> (min_line, total_count).
        let mut fn_map: BTreeMap<(String, u32), (u32, u64)> = BTreeMap::new();

        for fn_cov in &mod_cov.functions {
            // --- line coverage ---
            for lc in &fn_cov.line_coverage {
                // Counts-vs-hits mapping per scope doc:
                //   call_count present -> use that count
                //   absent -> hit=true -> 1, hit=false -> 0
                let count: u64 = lc.call_count.unwrap_or(if lc.hit { 1 } else { 0 });
                line_map
                    .entry(lc.line)
                    .and_modify(|c| *c = c.saturating_add(count))
                    .or_insert(count);
            }

            // --- function coverage ---
            // Use the lowest line in line_coverage, or 0 when absent.
            let fn_line: u32 = fn_cov
                .line_coverage
                .iter()
                .map(|lc| lc.line)
                .min()
                .unwrap_or(0);

            // Clause-level hit/count -> function total.
            // In function mode, clauses carry the only count information.
            let fn_count: u64 = fn_cov
                .clauses
                .iter()
                .map(|c| c.call_count.unwrap_or(if c.hit { 1 } else { 0 }))
                .fold(0u64, |acc, c| acc.saturating_add(c));

            let fn_entry = fn_map
                .entry((fn_cov.function.as_str().to_string(), fn_cov.arity))
                .or_insert((fn_line, 0));
            // Take the lower start line if we somehow see the same fn twice.
            if fn_line != 0 {
                fn_entry.0 = if fn_entry.0 == 0 {
                    fn_line
                } else {
                    fn_entry.0.min(fn_line)
                };
            }
            fn_entry.1 = fn_entry.1.saturating_add(fn_count);
        }

        // --- branch coverage ---
        // Assign a block number per (node_line): branch arms within one node
        // arrive in ascending arm-index order, so an index that resets to 0
        // while a previous arm existed at a higher index signals a new branch
        // node sharing the same source line -- bump the block. `branch` is the
        // arm's `BranchLabel::Clause::index`. (Best available without a node
        // id in BranchLabel; documented on `BranchCount`.)
        let mut branch_vec: Vec<BranchCount> = Vec::new();
        let mut block_counter: HashMap<u32, (u32, u32)> = HashMap::new(); // node_line -> (current_block, last_index)
        for fn_cov in &mod_cov.functions {
            for bc in &fn_cov.branch_coverage {
                let node_line = bc.node_line;
                let (branch_index, total) = match bc.label {
                    BranchLabel::Clause { index, total } => (index, total),
                };

                let entry = block_counter.entry(node_line).or_insert((0, u32::MAX));
                // If the current arm index is 0 and there was a previous arm,
                // a new branch node has started on this line.
                if branch_index == 0 && entry.1 != u32::MAX {
                    entry.0 += 1;
                }
                let block = entry.0;
                entry.1 = branch_index;

                let taken: u64 = bc.call_count.unwrap_or(if bc.hit { 1 } else { 0 });
                branch_vec.push(BranchCount {
                    line: node_line,
                    block,
                    branch: branch_index,
                    total,
                    branch_kind: bc.branch_kind,
                    generated: bc.generated,
                    taken,
                });
            }
        }

        let lines: Vec<LineCount> = line_map
            .iter()
            .map(|(&line, &count)| LineCount { line, count })
            .collect();

        let functions: Vec<FunctionCount> = {
            let mut v: Vec<FunctionCount> = fn_map
                .iter()
                .map(|((fn_name, arity), &(line, count))| FunctionCount {
                    name: Atom::from_str(fn_name).unwrap_or_else(|_| {
                        panic!("snapshot function atom is not valid: {fn_name:?}")
                    }),
                    arity: *arity,
                    line,
                    count,
                })
                .collect();
            v.sort_by(|a, b| {
                a.name
                    .as_str()
                    .cmp(b.name.as_str())
                    .then(a.arity.cmp(&b.arity))
            });
            v
        };

        files.push(FileCoverage {
            name,
            module: mod_cov.module.clone(),
            lines,
            functions,
            branches: branch_vec,
        });
    }

    CoverageReport {
        files,
        mode,
        path_used,
        at,
    }
}
