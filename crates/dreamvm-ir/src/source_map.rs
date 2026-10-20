//! Per-instruction source-location resolution and breakpoint line tables.

// ---------------------------------------------------------------------------
// LineMap -- per-instruction source-location resolution
// ---------------------------------------------------------------------------

/// A resolved `{file, line}` source location for a lowered instruction.
///
/// The interpreter populates a stack frame's `Location` slot from this at
/// exception-raise time, producing the `{M, F, A, [{file, File}, {line, Line}]}`
/// stacktrace shape OTP emits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedLocation {
    /// Source file name (e.g. `"lists.erl"`). Carried as the literal string
    /// the `.beam`'s `Line` chunk resolved against the `CInf` `source` key /
    /// the chunk's own file table. The interpreter renders this as a charlist
    /// in the stacktrace term, matching OTP's `{file, "mod.erl"}` (the file
    /// term OTP stores in the line table's fname literals).
    pub file: String,
    /// 1-based source line number.
    pub line: u32,
}

/// Sparse source-location index: maps a lowered instruction offset to the
/// `{file, line}` in effect at that offset.
///
/// BEAM emits a `line` opcode *before* the instructions it covers; that
/// location stays in effect until the next `line` opcode. We record one
/// entry per `line` instruction (its lowered IP plus the resolved location),
/// sorted ascending by IP. [`Self::location_at_ip`] binary-searches for the
/// largest entry whose IP is `<= ip`; that is the active location for any
/// instruction between two `line` markers.
///
/// File names are interned into the map's private `files` table so frames
/// sharing a module's source path do not each heap-allocate a copy; entries
/// reference a file by index.
///
/// Empty when the module was compiled without a `Line` chunk (e.g. `+slim`),
/// or hand-synthesised in a test. The interpreter then falls back to the
/// DREAM-internal `[{ip, N}]` diagnostic (uncaught path) or `[]` (caught path
/// matching OTP's no-line-info shape).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LineMap {
    /// Interned file names; entries index into this vector.
    pub(crate) files: Vec<String>,
    /// `(instruction_offset, file_index, line)` triples, sorted ascending by
    /// the first element. One per `line` instruction with a resolved location.
    pub(crate) entries: Vec<(usize, u32, u32)>,
}

impl LineMap {
    /// Returns `true` when no line information was recorded (module compiled
    /// without a `Line` chunk, or hand-synthesised).
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Push one resolved location for the `line` instruction at `ip`.
    ///
    /// Callers must push in ascending `ip` order (the lowering pass walks
    /// instructions in code order, which guarantees this). The file name is
    /// interned: a repeat of the same path reuses the existing index.
    pub fn push(&mut self, ip: usize, file: &str, line: u32) {
        let file_idx = match self.files.iter().position(|f| f == file) {
            Some(i) => i as u32,
            None => {
                self.files.push(file.to_string());
                (self.files.len() - 1) as u32
            }
        };
        self.entries.push((ip, file_idx, line));
    }

    /// Resolve the `{file, line}` in effect at instruction offset `ip`.
    ///
    /// Returns the location of the most-recent `line` marker at or before
    /// `ip`. `None` when no `line` marker precedes `ip` (or the map is empty),
    /// in which case the caller falls back to the no-location behaviour.
    pub fn location_at_ip(&self, ip: usize) -> Option<ResolvedLocation> {
        self.location_at_ip_bounded(ip, 0)
    }

    /// Resolve the `{file, line}` in effect at instruction offset `ip`, provided
    /// that the location marker is at or after `min_ip`.
    ///
    /// Returns `None` when no `line` marker precedes `ip` (or the map is empty),
    /// or if the matched marker offset is strictly less than `min_ip` (meaning
    /// it belongs to a preceding function in the module).
    pub fn location_at_ip_bounded(&self, ip: usize, min_ip: usize) -> Option<ResolvedLocation> {
        let (file, line) = self.location_at_ip_borrowed_bounded(ip, min_ip)?;
        Some(ResolvedLocation {
            file: file.to_owned(),
            line,
        })
    }

    /// Borrow the source file and line active at an instruction offset.
    ///
    /// This uses the same preceding-marker rule as [`Self::location_at_ip`]
    /// without allocating. The borrow remains tied to this immutable map.
    pub fn location_at_ip_borrowed(&self, ip: usize) -> Option<(&str, u32)> {
        self.location_at_ip_borrowed_bounded(ip, 0)
    }

    /// Borrow the source file and line active at an instruction offset, provided
    /// that the location marker is at or after `min_ip`.
    pub fn location_at_ip_borrowed_bounded(&self, ip: usize, min_ip: usize) -> Option<(&str, u32)> {
        // partition_point gives the count of entries with offset <= ip; the
        // last such entry is the active location. (entries is sorted by ip.)
        let idx = self.entries.partition_point(|&(off, _, _)| off <= ip);
        if idx == 0 {
            return None;
        }
        let (off, file_idx, line) = self.entries[idx - 1];
        if off < min_ip {
            return None;
        }
        Some((&self.files[file_idx as usize], line))
    }

    /// Whether any recorded location names source line `line`.
    ///
    /// This is the membership test OTP's line debugger makes before deciding
    /// between its two "cannot set a breakpoint here" verdicts: a line the
    /// module's location table never names is `{badkey, Line}`, while a line it
    /// names but that carries no breakpoint site is `{unsupported, Line}`
    /// (`erl_debugger.c::erl_debugger_breakpoint_3`, whose `found_at_least_once`
    /// flag is set by `erts_find_next_code_for_line` walking exactly this
    /// table).
    pub fn contains_line(&self, line: u32) -> bool {
        self.entries.iter().any(|&(_, _, l)| l == line)
    }
}

use crate::ModuleTermIndex;

/// Per-module line-breakpoint sites: the source lines at which
/// `erl_debugger:breakpoint/3` can install a line breakpoint.
///
/// A module compiled with `erlc +beam_debug_info` carries a `debug_line Kind
/// Location Index Live` marker at every point the line debugger may stop at.
/// Only the `line` kind is a breakpoint site; the `entry` kind marks a function
/// head and OTP deletes it at load (`erts/emulator/beam/emu/ops.tab`:
/// `debug_line a==am_entry u u u => _`), which is why setting a breakpoint on a
/// function-head line answers `{unsupported, Line}`. `cover:compile_beam/1`'s
/// `executable_line` markers are coverage points, not breakpoint sites: they
/// contribute a location-table entry but never appear here.
///
/// Empty for a module compiled without `+beam_debug_info`, for a
/// hand-synthesised module, and for cover-instrumented code.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BreakpointLineTable {
    /// `(index into [`DreamModule::functions`], source line)` in code order.
    ///
    /// A line may repeat: OTP keeps one instrumentation point per `debug_line`
    /// marker and several markers can name the same line (its
    /// `build_breakpoints_info_for_fun` folds them into one map key).
    pub(crate) entries: Vec<(u32, u32)>,
    /// Module debug info term index (for `code:get_debug_info/1`), if present.
    pub(crate) debug_info: Option<ModuleTermIndex>,
}

impl BreakpointLineTable {
    /// Whether the module carries no breakpoint sites at all.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Return the module-level cooked debug-info literal index, if present.
    pub fn debug_info(&self) -> Option<ModuleTermIndex> {
        self.debug_info
    }

    /// Set the module-level cooked debug-info literal index.
    pub fn set_debug_info(&mut self, debug_info: Option<ModuleTermIndex>) {
        self.debug_info = debug_info;
    }

    /// Record a breakpoint site on source `line` inside function `function`.
    ///
    /// `function` indexes [`crate::DreamModule::functions`]. Callers push in code
    /// order.
    pub fn push(&mut self, function: u32, line: u32) {
        self.entries.push((function, line));
    }

    /// Every `(function index, line)` pair, in code order.
    pub fn entries(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.entries.iter().copied()
    }

    /// Whether source `line` is a breakpoint site anywhere in the module.
    pub fn contains_line(&self, line: u32) -> bool {
        self.entries.iter().any(|&(_, l)| l == line)
    }

    /// Breakpoint-site lines inside the function at `function`, in code order.
    ///
    /// Lines may repeat; callers that build OTP's `#{Line => boolean()}` map
    /// collapse them.
    pub fn lines_for_function(&self, function: u32) -> impl Iterator<Item = u32> + '_ {
        self.entries
            .iter()
            .filter(move |&&(f, _)| f == function)
            .map(|&(_, l)| l)
    }
}

// ---------------------------------------------------------------------------
// ModuleCoverageTable -- native code coverage instrumentation table
// ---------------------------------------------------------------------------

/// One instrumented executable line slot in a module.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct CoverageLineSlot {
    /// 0-based index of the function containing this line marker.
    pub function: u32,
    /// 1-based source line number (0 is invalid/sentinel line).
    pub line: u32,
    /// Cover ID assigned by compiler (`cover_id_line`).
    pub cover_id: u32,
}

/// Coverage side table recording line instrumentation points for a module.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ModuleCoverageTable {
    /// Whether the module was compiled with executable line markers (`BEAMFILE_EXECUTABLE_LINE`).
    pub has_executable_lines: bool,
    /// Whether the module forces line counters (`BEAMFILE_FORCE_LINE_COUNTERS`).
    pub force_line_counters: bool,
    /// Ordered list of distinct line coverage slots.
    pub slots: Vec<CoverageLineSlot>,
    /// Mapping from lowered instruction IP to slot index: `(instruction_ip, slot_idx)`.
    /// Kept strictly sorted ascending by instruction IP.
    pub executable_line_ips: Vec<(u32, u32)>,
}

impl ModuleCoverageTable {
    /// Binary search the slot index corresponding to an instruction IP.
    #[inline]
    #[must_use]
    pub fn slot_for_ip(&self, ip: usize) -> Option<usize> {
        let ip_u32 = u32::try_from(ip).ok()?;
        self.executable_line_ips
            .binary_search_by_key(&ip_u32, |&(i, _)| i)
            .ok()
            .map(|idx| self.executable_line_ips[idx].1 as usize)
    }
}
