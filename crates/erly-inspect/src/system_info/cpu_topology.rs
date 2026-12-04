//! OTP 29 CPU-topology detection, external grammar validation (`cput_e2i`),
//! canonical nested/internal term shaping (`cput_i2e`), and scheduler-binding
//! order definitions.
//!
//! Pure sans-I/O data model over [`erly_etf::Term`] and [`erly_symbols::Atom`],
//! plus sysfs string/directory helpers for Linux host detection.
//!
//! Reference: `erts/emulator/beam/erl_cpu_topology.c` and
//! `erts/lib_src/common/erl_misc_utils.c` in OTP 29.

use std::cmp::Ordering;
use std::fmt;
use std::path::Path;
use std::sync::OnceLock;

use erly_etf::{BigInt, Sign, Term};
use erly_symbols::Atom;

/// One logical CPU's hierarchy coordinates (`erts_cpu_topology_t`).
/// `-1` marks an undefined level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CpuCoord {
    /// NUMA node id above processor level (`-1` when absent or sub-processor).
    pub node: i32,
    /// Physical package / socket id.
    pub processor: i32,
    /// Sub-processor NUMA node id (`-1` when absent or top-level).
    pub processor_node: i32,
    /// Physical core id within package.
    pub core: i32,
    /// Hardware thread / SMT index within core.
    pub thread: i32,
    /// OS logical CPU id (`0..=65535`).
    pub logical: i32,
}

/// One Linux sysfs logical CPU entry (`physical_package_id`, `core_id`, and
/// optional NUMA node id).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SysfsCpuEntry {
    /// Logical CPU id from the `cpuN` entry.
    pub logical: u32,
    /// `physical_package_id`.
    pub processor: i32,
    /// `core_id`.
    pub core: i32,
    /// NUMA node id from the containing `nodeN` directory, if any.
    pub node: Option<i32>,
}

/// CPU coordinates with projections for OTP's internal and external terms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CpuTopology {
    coords: Vec<CpuCoord>,
}

/// Representation-neutral nested `cpu_topology` shape produced by OTP's
/// `cput_i2e`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CpuTermShape {
    /// Atom `undefined` (empty topology).
    Undefined,
    /// `{logical, Id}`.
    Logical(i32),
    /// `{Tag, Child}` where `Tag` is `node`, `processor`, `core`, or `thread`.
    Tagged(&'static str, Box<Self>),
    /// Proper list of child entries.
    List(Vec<Self>),
}

impl CpuTermShape {
    /// Convert this nested topology shape into an [`erly_etf::Term`].
    #[must_use]
    pub fn to_term(&self) -> Term {
        match self {
            Self::Undefined => Term::Atom(Atom::from_static("undefined")),
            Self::Logical(id) => Term::Tuple(vec![
                Term::Atom(Atom::from_static("logical")),
                i32_to_term(*id),
            ]),
            Self::Tagged(tag, child) => {
                Term::Tuple(vec![Term::Atom(Atom::from_static(tag)), child.to_term()])
            }
            Self::List(items) => {
                if items.is_empty() {
                    Term::Nil
                } else {
                    Term::List {
                        elements: items.iter().map(Self::to_term).collect(),
                        tail: Box::new(Term::Nil),
                    }
                }
            }
        }
    }
}

/// Error returned when an `erlang:system_flag(cpu_topology | internal_cpu_topology, Term)`
/// input violates OTP's `cput_e2i` / `verify_topology` invariants (`badarg`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidCpuTopology;

impl fmt::Display for InvalidCpuTopology {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid OTP cpu_topology term")
    }
}

impl std::error::Error for InvalidCpuTopology {}

const LVL_NODE: usize = 0;
const LVL_PROCESSOR: usize = 1;
const LVL_PROCESSOR_NODE: usize = 2;
const LVL_CORE: usize = 3;
const LVL_THREAD: usize = 4;
const LVL_LOGICAL: usize = 5;

fn cpu_cmp(x: &CpuCoord, y: &CpuCoord) -> Ordering {
    x.node
        .cmp(&y.node)
        .then(x.processor.cmp(&y.processor))
        .then(x.processor_node.cmp(&y.processor_node))
        .then(x.core.cmp(&y.core))
        .then(x.thread.cmp(&y.thread))
        .then(x.logical.cmp(&y.logical))
}

fn pn_cmp(x: &CpuCoord, y: &CpuCoord) -> Ordering {
    x.processor
        .cmp(&y.processor)
        .then(x.node.cmp(&y.node))
        .then(x.processor_node.cmp(&y.processor_node))
        .then(x.core.cmp(&y.core))
        .then(x.thread.cmp(&y.thread))
        .then(x.logical.cmp(&y.logical))
}

fn make_processor_node(coords: &mut [CpuCoord], mut prev: usize, processor: i32) {
    loop {
        if coords[prev].processor != processor {
            break;
        }
        coords[prev].processor_node = coords[prev].node;
        coords[prev].node = -1;
        if prev == 0 {
            break;
        }
        prev -= 1;
    }
}

fn adjust_processor_nodes(coords: &mut [CpuCoord], no_nodes: usize) {
    if no_nodes <= 1 || coords.is_empty() {
        return;
    }
    coords.sort_unstable_by(pn_cmp);
    let mut processor = -1;
    let mut node = -1;
    let mut processor_node = false;
    let mut prev = 0usize;
    let mut i = 0usize;
    loop {
        let this = i;
        if processor == coords[this].processor {
            if node != coords[this].node {
                processor_node = true;
            }
        } else {
            if processor_node {
                make_processor_node(coords, prev, processor);
                processor_node = false;
            }
            processor = coords[this].processor;
            node = coords[this].node;
        }
        if this == coords.len() - 1 {
            if processor_node {
                make_processor_node(coords, this, processor);
            }
            break;
        }
        prev = this;
        i += 1;
    }
}

fn numerate_threads(coords: &mut [CpuCoord]) {
    if coords.is_empty() {
        return;
    }
    coords[0].thread = 0;
    for i in 1..coords.len() {
        let same = coords[i].node == coords[i - 1].node
            && coords[i].processor == coords[i - 1].processor
            && coords[i].processor_node == coords[i - 1].processor_node
            && coords[i].core == coords[i - 1].core;
        coords[i].thread = if same { coords[i - 1].thread + 1 } else { 0 };
    }
}

fn level_field(c: &CpuCoord, lvl: usize) -> i32 {
    match lvl {
        LVL_NODE => c.node,
        LVL_PROCESSOR => c.processor,
        LVL_PROCESSOR_NODE => c.processor_node,
        LVL_CORE => c.core,
        LVL_THREAD => c.thread,
        _ => c.logical,
    }
}

const fn level_tag(lvl: usize) -> &'static str {
    match lvl {
        LVL_NODE | LVL_PROCESSOR_NODE => "node",
        LVL_PROCESSOR => "processor",
        LVL_CORE => "core",
        _ => "thread",
    }
}

fn i2e_shape(mut recs: &[CpuCoord], mut frst: bool, lvl: usize) -> CpuTermShape {
    if recs.is_empty() {
        return CpuTermShape::List(Vec::new());
    }
    if lvl == LVL_LOGICAL {
        return CpuTermShape::Logical(recs[0].logical);
    }
    let mut out = Vec::new();
    while !recs.is_empty() {
        let v = level_field(&recs[0], lvl);
        let k = recs.iter().take_while(|c| level_field(c, lvl) == v).count();
        let (same_v, rest) = recs.split_at(k);
        if (v == -1 && frst && rest.is_empty())
            || (frst && rest.is_empty() && lvl != LVL_PROCESSOR && lvl != LVL_PROCESSOR_NODE)
        {
            return i2e_shape(same_v, true, lvl + 1);
        }
        if v == -1 && lvl == LVL_NODE {
            match i2e_shape(same_v, true, LVL_PROCESSOR) {
                CpuTermShape::List(mut values) => out.append(&mut values),
                other => out.push(other),
            }
        } else {
            let child = i2e_shape(same_v, true, lvl + 1);
            out.push(CpuTermShape::Tagged(level_tag(lvl), Box::new(child)));
        }
        recs = rest;
        frst = false;
    }
    CpuTermShape::List(out)
}

/// Maximum logical CPU identifier accepted from sysfs or external topology terms
/// (`0..=65535`, matching OTP's `u16` logical processor id domain).
pub const MAX_LOGICAL_CPU_ID: u32 = u16::MAX as u32;

impl CpuTopology {
    /// Normalize trusted raw coordinates by adjusting NUMA placement,
    /// sorting node-first, and numbering hardware threads within each core.
    #[must_use]
    pub fn from_raw(mut coords: Vec<CpuCoord>, no_nodes: usize) -> Self {
        adjust_processor_nodes(&mut coords, no_nodes);
        coords.sort_unstable_by(cpu_cmp);
        numerate_threads(&mut coords);
        Self { coords }
    }

    /// Construct a [`CpuTopology`] from pure parsed sysfs CPU entries and NUMA
    /// node count without performing filesystem I/O.
    ///
    /// Validates the normalized coordinates and retains them in OTP's
    /// processor-first order. Returns `None` for empty or inconsistent
    /// records, including logical IDs above [`MAX_LOGICAL_CPU_ID`] and
    /// node/processor/core coordinates outside the internal coordinate
    /// domain (`-1..=MAX_LOGICAL_CPU_ID`) the imported-term validator
    /// enforces, so the built topology's own projections stay valid.
    #[must_use]
    pub fn from_sysfs_entries(entries: &[SysfsCpuEntry], no_nodes: usize) -> Option<Self> {
        if entries.is_empty() {
            return None;
        }
        let in_coord_domain = |id: i32| (-1..=MAX_LOGICAL_CPU_ID as i32).contains(&id);
        let mut coords = Vec::with_capacity(entries.len());
        for e in entries {
            let logical = i32::from(u16::try_from(e.logical).ok()?);
            let node = e.node.unwrap_or(-1);
            if !in_coord_domain(node) || !in_coord_domain(e.processor) || !in_coord_domain(e.core) {
                return None;
            }
            coords.push(CpuCoord {
                node,
                processor: e.processor,
                processor_node: -1,
                core: e.core,
                thread: 0,
                logical,
            });
        }
        verified(Self::from_raw(coords, no_nodes).coords).ok()
    }

    /// Coordinates in stored order.
    #[must_use]
    pub fn coords(&self) -> &[CpuCoord] {
        &self.coords
    }

    /// Project into [`CpuTermShape`] (`cput_i2e`).
    #[must_use]
    pub fn to_term_shape(&self) -> CpuTermShape {
        if self.coords.is_empty() {
            CpuTermShape::Undefined
        } else {
            i2e_shape(&self.coords, true, LVL_NODE)
        }
    }

    /// Project into the external Erlang [`Term`] (`cput_i2e`).
    #[must_use]
    pub fn to_term(&self) -> Term {
        self.to_term_shape().to_term()
    }

    /// Project into OTP's `internal_cpu_topology` list of
    /// `{cpu, Node, Processor, ProcessorNode, Core, Thread, Logical}` tuples
    /// (or `undefined` when empty).
    #[must_use]
    pub fn to_internal_term(&self) -> Term {
        if self.coords.is_empty() {
            return Term::Atom(Atom::from_static("undefined"));
        }
        let elements = self
            .coords
            .iter()
            .map(|c| {
                Term::Tuple(vec![
                    Term::Atom(Atom::from_static("cpu")),
                    i32_to_term(c.node),
                    i32_to_term(c.processor),
                    i32_to_term(c.processor_node),
                    i32_to_term(c.core),
                    i32_to_term(c.thread),
                    i32_to_term(c.logical),
                ])
            })
            .collect();
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

/// Parse a Linux sysfs CPU range list (such as `"0-3,8,10-11"`) into sorted,
/// deduplicated logical CPU ids bounded to `0..=65535` ([`MAX_LOGICAL_CPU_ID`]).
///
/// Out-of-range tokens or inverted ranges (such as `"0-4294967295"` or `"8-3"`)
/// are ignored without allocating unbounded vectors.
#[must_use]
pub fn parse_cpu_list(s: &str) -> Vec<u32> {
    let mut out = Vec::new();
    for part in s.trim().split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        match part.split_once('-') {
            Some((lo, hi)) => {
                if let (Ok(lo), Ok(hi)) = (lo.parse::<u32>(), hi.parse::<u32>())
                    && lo <= hi
                    && hi <= MAX_LOGICAL_CPU_ID
                {
                    out.extend(lo..=hi);
                }
            }
            None => {
                if let Ok(id) = part.parse::<u32>()
                    && id <= MAX_LOGICAL_CPU_ID
                {
                    out.push(id);
                }
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Read a CPU topology tree from a sysfs-shaped directory root (e.g.
/// `/sys/devices/system`).
///
/// Scans `cpuN` entries under NUMA nodes or the CPU directory, including
/// offline CPUs that expose topology attributes. Unreadable CPU records
/// are skipped. The result must cover at least the online CPU count and
/// fit within the configured CPU count.
#[must_use]
pub fn detect_from_sysfs_root(system_dir: &Path) -> Option<CpuTopology> {
    let cpu_dir = system_dir.join("cpu");
    let online = std::fs::read_to_string(cpu_dir.join("online")).ok()?;
    let online = parse_cpu_list(&online).len();
    if online == 0 {
        return None;
    }
    let configured = if let Ok(present) = std::fs::read_to_string(cpu_dir.join("present")) {
        parse_cpu_list(&present).len()
    } else {
        std::fs::read_dir(&cpu_dir)
            .ok()?
            .flatten()
            .filter(|entry| sysfs_id(&entry.file_name(), "cpu").is_some())
            .count()
    };
    let mut entries = Vec::new();
    let mut no_nodes = 0usize;
    if let Ok(node_dir) = std::fs::read_dir(system_dir.join("node")) {
        for entry in node_dir.flatten() {
            let Some(id) =
                sysfs_id(&entry.file_name(), "node").and_then(|id| i32::try_from(id).ok())
            else {
                continue;
            };
            no_nodes += 1;
            collect_sysfs_entries(&entry.path(), Some(id), configured, &mut entries)?;
        }
    } else {
        collect_sysfs_entries(&cpu_dir, None, configured, &mut entries)?;
    }
    if entries.len() < online {
        return None;
    }
    CpuTopology::from_sysfs_entries(&entries, no_nodes)
}

fn sysfs_id(name: &std::ffi::OsStr, prefix: &str) -> Option<u32> {
    name.to_str()?.strip_prefix(prefix)?.parse().ok()
}

fn collect_sysfs_entries(
    dir: &Path,
    node: Option<i32>,
    configured: usize,
    entries: &mut Vec<SysfsCpuEntry>,
) -> Option<()> {
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let Some(logical) = sysfs_id(&entry.file_name(), "cpu") else {
            continue;
        };
        let base = entry.path().join("topology");
        let (Some(processor), Some(core)) = (
            read_sysfs_i32(&base.join("physical_package_id")),
            read_sysfs_i32(&base.join("core_id")),
        ) else {
            continue;
        };
        if entries.len() >= configured {
            return None;
        }
        entries.push(SysfsCpuEntry {
            logical,
            processor,
            core,
            node,
        });
    }
    Some(())
}

fn read_sysfs_i32(path: &Path) -> Option<i32> {
    std::fs::read_to_string(path)
        .ok()?
        .trim()
        .parse::<i32>()
        .ok()
}

/// Probe the current host's CPU topology on Linux (`/sys/devices/system`).
/// Returns `None` when a consistent Linux sysfs topology is unavailable.
#[must_use]
pub fn detect_cpu_topology() -> Option<CpuTopology> {
    #[cfg(target_os = "linux")]
    {
        detect_from_sysfs_root(Path::new("/sys/devices/system"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Host CPU topology captured on the first call.
///
/// Use [`detect_cpu_topology`] to read the current topology, including after
/// a CPU configuration change or a failed initial probe.
#[must_use]
pub fn detected_cpu_topology() -> Option<&'static CpuTopology> {
    static DETECTED: OnceLock<Option<CpuTopology>> = OnceLock::new();
    DETECTED.get_or_init(detect_cpu_topology).as_ref()
}

#[derive(Clone, Copy)]
enum CpuTag {
    Node,
    Processor,
    Core,
    Thread,
    Logical,
    Undefined,
}

#[derive(Clone, Copy)]
enum CpuSyntax {
    Tag(CpuTag),
    Small(i64),
    Nil,
    Tuple { arity: usize, end: usize },
    Cons { end: usize },
}

#[derive(Default)]
struct CpuSyntaxWorkspace {
    syntax: Vec<CpuSyntax>,
}

enum TermWalk<'a> {
    Visit(&'a Term),
    ConsSlice { rest: &'a [Term], tail: &'a Term },
    FinishContainer(usize),
}

fn term_as_i64(term: &Term) -> Option<i64> {
    match term {
        Term::SmallInteger(b) => Some(i64::from(*b)),
        Term::Integer(i) => Some(i64::from(*i)),
        Term::BigInt(BigInt { sign, digits }) => {
            let trimmed_len = digits.iter().rposition(|&d| d != 0).map_or(0, |i| i + 1);
            if trimmed_len > 8 {
                return None;
            }
            let mag = digits[..trimmed_len]
                .iter()
                .enumerate()
                .fold(0u64, |acc, (i, &b)| acc | (u64::from(b) << (i * 8)));
            match sign {
                Sign::Positive => i64::try_from(mag).ok(),
                Sign::Negative => {
                    if mag == 0 {
                        Some(0)
                    } else if mag <= i64::MIN.unsigned_abs() {
                        Some((mag as i64).wrapping_neg())
                    } else {
                        None
                    }
                }
            }
        }
        _ => None,
    }
}

fn i32_to_term(n: i32) -> Term {
    match u8::try_from(n) {
        Ok(b) => Term::SmallInteger(b),
        Err(_) => Term::Integer(n),
    }
}

impl CpuSyntaxWorkspace {
    fn from_term(root: &Term) -> Result<Self, InvalidCpuTopology> {
        // Charge each legal logical ID for up to six hierarchy levels.
        // A level can take nine steps: a singleton list (five) and a
        // three-element tuple with an empty options list (four, excluding
        // the child). Shared ancestors and wider lists cost less per leaf.
        const MAX_STEPS: usize = (1 + u16::MAX as usize) * (LVL_LOGICAL + 1) * 9;
        let mut ws = Self::default();
        let mut stack = vec![TermWalk::Visit(root)];
        let mut steps = 0usize;
        while let Some(step) = stack.pop() {
            steps += 1;
            if steps > MAX_STEPS {
                return Err(InvalidCpuTopology);
            }
            match step {
                TermWalk::FinishContainer(at) => {
                    let end = ws.syntax.len();
                    match &mut ws.syntax[at] {
                        CpuSyntax::Tuple { end: slot, .. } | CpuSyntax::Cons { end: slot } => {
                            *slot = end;
                        }
                        _ => return Err(InvalidCpuTopology),
                    }
                }
                TermWalk::ConsSlice { rest, tail } => match rest.split_first() {
                    Some((head, more)) => {
                        let at = ws.syntax.len();
                        ws.syntax.push(CpuSyntax::Cons { end: 0 });
                        stack.push(TermWalk::FinishContainer(at));
                        stack.push(TermWalk::ConsSlice { rest: more, tail });
                        stack.push(TermWalk::Visit(head));
                    }
                    None => stack.push(TermWalk::Visit(tail)),
                },
                TermWalk::Visit(term) => {
                    if let Some(n) = term_as_i64(term) {
                        ws.syntax.push(CpuSyntax::Small(n));
                    } else {
                        match term {
                            Term::Nil => ws.syntax.push(CpuSyntax::Nil),
                            Term::Atom(a) => {
                                let tag = match a.as_str() {
                                    "node" => CpuTag::Node,
                                    "processor" => CpuTag::Processor,
                                    "core" => CpuTag::Core,
                                    "thread" => CpuTag::Thread,
                                    "logical" => CpuTag::Logical,
                                    "undefined" => CpuTag::Undefined,
                                    _ => return Err(InvalidCpuTopology),
                                };
                                ws.syntax.push(CpuSyntax::Tag(tag));
                            }
                            Term::List { elements, tail } => {
                                stack.push(TermWalk::ConsSlice {
                                    rest: elements,
                                    tail,
                                });
                            }
                            Term::Tuple(elems) => {
                                let arity = elems.len();
                                if arity != 2 && arity != 3 {
                                    return Err(InvalidCpuTopology);
                                }
                                let at = ws.syntax.len();
                                ws.syntax.push(CpuSyntax::Tuple { arity, end: 0 });
                                stack.push(TermWalk::FinishContainer(at));
                                for elem in elems.iter().rev() {
                                    stack.push(TermWalk::Visit(elem));
                                }
                            }
                            _ => return Err(InvalidCpuTopology),
                        }
                    }
                }
            }
        }
        Ok(ws)
    }

    fn at(&self, at: usize) -> Result<CpuSyntax, InvalidCpuTopology> {
        self.syntax.get(at).copied().ok_or(InvalidCpuTopology)
    }

    fn next(&self, at: usize) -> Result<usize, InvalidCpuTopology> {
        Ok(match self.at(at)? {
            CpuSyntax::Tuple { end, .. } | CpuSyntax::Cons { end } => end,
            _ => at + 1,
        })
    }

    fn entry(&self, at: usize) -> Result<(CpuTag, usize), InvalidCpuTopology> {
        let CpuSyntax::Tuple { arity, end } = self.at(at)? else {
            return Err(InvalidCpuTopology);
        };
        let CpuSyntax::Tag(tag) = self.at(at + 1)? else {
            return Err(InvalidCpuTopology);
        };
        let body = if arity == 3 {
            if !matches!(self.at(at + 2)?, CpuSyntax::Nil) {
                return Err(InvalidCpuTopology);
            }
            at + 3
        } else {
            at + 2
        };
        if self.next(body)? != end {
            return Err(InvalidCpuTopology);
        }
        Ok((tag, body))
    }

    fn child_level(&self, at: usize, parent: i32) -> Result<usize, InvalidCpuTopology> {
        let first = match self.at(at)? {
            CpuSyntax::Tuple { arity: 2, .. } => {
                return if matches!(self.entry(at)?.0, CpuTag::Logical) {
                    Ok(LVL_LOGICAL)
                } else {
                    Err(InvalidCpuTopology)
                };
            }
            CpuSyntax::Cons { .. } => at + 1,
            _ => return Err(InvalidCpuTopology),
        };
        Ok(match self.entry(first)?.0 {
            CpuTag::Node if parent == -1 => LVL_NODE,
            CpuTag::Node if parent == LVL_PROCESSOR as i32 => LVL_PROCESSOR_NODE,
            CpuTag::Processor if parent == -1 => LVL_NODE,
            CpuTag::Processor if parent == LVL_NODE as i32 => LVL_PROCESSOR,
            CpuTag::Core => LVL_CORE,
            CpuTag::Thread => LVL_THREAD,
            _ => return Err(InvalidCpuTopology),
        })
    }

    fn content(
        &self,
        mut at: usize,
        mut context: CpuGrammarContext,
        out: &mut Vec<CpuCoord>,
    ) -> Result<(), InvalidCpuTopology> {
        if !matches!(self.at(at)?, CpuSyntax::Cons { .. } | CpuSyntax::Nil) {
            return self.parse_entry(at, context, out);
        }
        loop {
            match self.at(at)? {
                CpuSyntax::Nil => return Ok(()),
                CpuSyntax::Cons { end } => {
                    let before = out.len();
                    self.parse_entry(at + 1, context, out)?;
                    if out.len() != before {
                        let last = *out.last().ok_or(InvalidCpuTopology)?;
                        context.node_id = last.node.max(last.processor_node);
                        context.processor_id = last.processor;
                        context.cpu = last;
                    }
                    let tail = self.next(at + 1)?;
                    if self.next(tail)? != end {
                        return Err(InvalidCpuTopology);
                    }
                    at = tail;
                }
                _ => return Err(InvalidCpuTopology),
            }
        }
    }

    fn parse_entry(
        &self,
        at: usize,
        mut context: CpuGrammarContext,
        out: &mut Vec<CpuCoord>,
    ) -> Result<(), InvalidCpuTopology> {
        let (tag, body) = self.entry(at)?;
        let parent = context.parent;
        let level = context.level;
        match tag {
            CpuTag::Logical if parent < LVL_LOGICAL as i32 && level == LVL_LOGICAL => {
                let CpuSyntax::Small(id) = self.at(body)? else {
                    return Err(InvalidCpuTopology);
                };
                if !(0..65536).contains(&id) {
                    return Err(InvalidCpuTopology);
                }
                context.cpu.logical = id as i32;
                if context.cpu.processor == -1 {
                    context.cpu.processor = context.processor_id + 1;
                }
                if context.cpu.core == -1 {
                    context.cpu.core = 0;
                }
                if context.cpu.thread == -1 {
                    context.cpu.thread = 0;
                }
                out.push(context.cpu);
                return Ok(());
            }
            CpuTag::Node if parent == -1 && level == LVL_NODE => {
                context.node_id += 1;
                context.cpu = empty_cpu();
                context.cpu.node = context.node_id;
                context.parent = LVL_NODE as i32;
            }
            CpuTag::Processor if parent == -1 && level == LVL_NODE => {
                context.processor_id += 1;
                context.cpu = empty_cpu();
                context.cpu.processor = context.processor_id;
                context.parent = LVL_PROCESSOR as i32;
            }
            CpuTag::Processor if parent < LVL_PROCESSOR as i32 && level <= LVL_PROCESSOR => {
                context.processor_id += 1;
                context.cpu.processor = context.processor_id;
                context.cpu.processor_node = -1;
                context.cpu.core = -1;
                context.cpu.thread = -1;
                context.parent = LVL_PROCESSOR as i32;
            }
            CpuTag::Node if parent == LVL_PROCESSOR as i32 && level == LVL_PROCESSOR_NODE => {
                context.node_id += 1;
                context.cpu.processor_node = context.node_id;
                context.parent = LVL_PROCESSOR_NODE as i32;
            }
            CpuTag::Core if parent < LVL_CORE as i32 && level == LVL_CORE => {
                context.cpu.core += 1;
                context.cpu.thread = -1;
                context.parent = LVL_CORE as i32;
            }
            CpuTag::Thread if parent < LVL_THREAD as i32 && level == LVL_THREAD => {
                context.cpu.thread += 1;
                context.parent = LVL_THREAD as i32;
            }
            _ => return Err(InvalidCpuTopology),
        }
        context.level = self.child_level(body, context.parent)?;
        self.content(body, context, out)
    }
}

#[derive(Clone, Copy)]
struct CpuGrammarContext {
    node_id: i32,
    processor_id: i32,
    cpu: CpuCoord,
    parent: i32,
    level: usize,
}

const fn empty_cpu() -> CpuCoord {
    CpuCoord {
        node: -1,
        processor: -1,
        processor_node: -1,
        core: -1,
        thread: -1,
        logical: -1,
    }
}

/// Validate an external `erlang:system_flag(cpu_topology, Term)` value against
/// OTP 29's `cput_e2i` grammar and `erts_set_cpu_topology` physical entity
/// invariants.
///
/// Returns `Ok(None)` when `term` is the atom `undefined`, `Ok(Some(topology))`
/// on a valid hierarchy, and `Err(InvalidCpuTopology)` when OTP raises `badarg`.
pub fn validate_cpu_topology_term(term: &Term) -> Result<Option<CpuTopology>, InvalidCpuTopology> {
    let workspace = CpuSyntaxWorkspace::from_term(term)?;
    if matches!(workspace.at(0)?, CpuSyntax::Tag(CpuTag::Undefined)) {
        return Ok(None);
    }
    let level = workspace.child_level(0, -1)?;
    let mut coords = Vec::new();
    workspace.content(
        0,
        CpuGrammarContext {
            node_id: -1,
            processor_id: -1,
            cpu: empty_cpu(),
            parent: -1,
            level,
        },
        &mut coords,
    )?;
    for cpu in &coords {
        if [
            cpu.node,
            cpu.processor,
            cpu.processor_node,
            cpu.core,
            cpu.thread,
            cpu.logical,
        ]
        .iter()
        .any(|id| !(-1..=65535).contains(id))
        {
            return Err(InvalidCpuTopology);
        }
    }
    verified(coords).map(Some)
}

fn verified(mut coords: Vec<CpuCoord>) -> Result<CpuTopology, InvalidCpuTopology> {
    if coords.is_empty() {
        return Err(InvalidCpuTopology);
    }
    let mut logical: Vec<i32> = coords.iter().map(|c| c.logical).collect();
    logical.sort_unstable();
    if logical.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(InvalidCpuTopology);
    }
    coords.sort_unstable_by(pn_cmp);
    if coords.windows(2).any(|pair| {
        let (a, b) = (pair[0], pair[1]);
        (a.processor, a.node, a.processor_node, a.core, a.thread)
            == (b.processor, b.node, b.processor_node, b.core, b.thread)
    }) {
        return Err(InvalidCpuTopology);
    }
    if let Some(first) = coords.first() {
        let no_nodes = first.node < 0 && first.processor_node < 0;
        let mut node = first.node;
        let mut processor = first.processor;
        for cpu in coords.iter().skip(1) {
            if no_nodes {
                if cpu.node >= 0 || cpu.processor_node >= 0 {
                    return Err(InvalidCpuTopology);
                }
            } else {
                if cpu.processor == processor && cpu.node != node {
                    return Err(InvalidCpuTopology);
                }
                node = cpu.node;
                processor = cpu.processor;
                if (node >= 0 && cpu.processor_node >= 0) || (node < 0 && cpu.processor_node < 0) {
                    return Err(InvalidCpuTopology);
                }
            }
        }
    }
    Ok(CpuTopology { coords })
}

/// Validate an `erlang:system_flag(internal_cpu_topology, Term)` value against
/// `erts_set_cpu_topology`: `undefined`, or a non-empty proper list of
/// `{cpu, Node, Processor, ProcessorNode, Core, Thread, Logical}` tuples whose
/// ids lie in `-1..=65535` and pass `verify_topology`.
pub fn validate_internal_cpu_topology_term(
    term: &Term,
) -> Result<Option<CpuTopology>, InvalidCpuTopology> {
    if matches!(term, Term::Atom(a) if a.as_str() == "undefined") {
        return Ok(None);
    }
    let Term::List { elements, tail } = term else {
        return Err(InvalidCpuTopology);
    };
    if elements.is_empty() || !matches!(**tail, Term::Nil) {
        return Err(InvalidCpuTopology);
    }
    let mut coords = Vec::with_capacity(elements.len());
    for item in elements {
        let Term::Tuple(fields) = item else {
            return Err(InvalidCpuTopology);
        };
        if fields.len() != 7 || !matches!(&fields[0], Term::Atom(a) if a.as_str() == "cpu") {
            return Err(InvalidCpuTopology);
        }
        let mut ids = [0i32; 6];
        for (slot, field) in ids.iter_mut().zip(&fields[1..]) {
            *slot = term_as_i64(field)
                .and_then(|v| i32::try_from(v).ok())
                .filter(|id| (-1..=65535).contains(id))
                .ok_or(InvalidCpuTopology)?;
        }
        coords.push(CpuCoord {
            node: ids[0],
            processor: ids[1],
            processor_node: ids[2],
            core: ids[3],
            thread: ids[4],
            logical: ids[5],
        });
    }
    verified(coords).map(Some)
}

/// Canonical OTP `scheduler_bind_type` atom names indexed `0..8` per
/// `erl_cpu_topology.c` (`unbound` = `0`).
pub const SCHEDULER_BIND_TYPES: [&str; 8] = [
    "unbound",
    "no_spread",
    "thread_spread",
    "processor_spread",
    "spread",
    "no_node_thread_spread",
    "no_node_processor_spread",
    "thread_no_node_processor_spread",
];

/// Typed scheduler-binding strategy accepted and reported by
/// `erlang:system_flag(scheduler_bind_type, _)` and
/// `erlang:system_info(scheduler_bind_type)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum SchedulerBindType {
    /// `unbound` (`u`).
    #[default]
    Unbound = 0,
    /// `no_spread` (`ns`).
    NoSpread = 1,
    /// `thread_spread` (`ts`).
    ThreadSpread = 2,
    /// `processor_spread` (`ps`).
    ProcessorSpread = 3,
    /// `spread` (`s`).
    Spread = 4,
    /// `no_node_thread_spread` (`nnts`).
    NoNodeThreadSpread = 5,
    /// `no_node_processor_spread` (`nnps`).
    NoNodeProcessorSpread = 6,
    /// `thread_no_node_processor_spread` (`tnnps`, also selected by `default_bind` / `db`).
    ThreadNoNodeProcessorSpread = 7,
}

impl SchedulerBindType {
    /// Parse an OTP `scheduler_bind_type` atom name (resolving `default_bind`
    /// to [`Self::ThreadNoNodeProcessorSpread`]) or `+sbt` short flag.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "unbound" | "u" => Some(Self::Unbound),
            "no_spread" | "ns" => Some(Self::NoSpread),
            "thread_spread" | "ts" => Some(Self::ThreadSpread),
            "processor_spread" | "ps" => Some(Self::ProcessorSpread),
            "spread" | "s" => Some(Self::Spread),
            "no_node_thread_spread" | "nnts" => Some(Self::NoNodeThreadSpread),
            "no_node_processor_spread" | "nnps" => Some(Self::NoNodeProcessorSpread),
            "thread_no_node_processor_spread" | "tnnps" | "default_bind" | "db" => {
                Some(Self::ThreadNoNodeProcessorSpread)
            }
            _ => None,
        }
    }

    /// Look up by 0-based index into [`SCHEDULER_BIND_TYPES`].
    #[must_use]
    pub const fn from_index(index: u8) -> Option<Self> {
        match index {
            0 => Some(Self::Unbound),
            1 => Some(Self::NoSpread),
            2 => Some(Self::ThreadSpread),
            3 => Some(Self::ProcessorSpread),
            4 => Some(Self::Spread),
            5 => Some(Self::NoNodeThreadSpread),
            6 => Some(Self::NoNodeProcessorSpread),
            7 => Some(Self::ThreadNoNodeProcessorSpread),
            _ => None,
        }
    }

    /// Canonical OTP atom name for this bind strategy.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        SCHEDULER_BIND_TYPES[self as usize]
    }
}

/// Return the [`SCHEDULER_BIND_TYPES`] index selected by `name` (mapping
/// `default_bind` to `thread_no_node_processor_spread`, index `7`).
#[must_use]
pub fn scheduler_bind_type_index(name: &str) -> Option<u8> {
    let name = if name == "default_bind" {
        "thread_no_node_processor_spread"
    } else {
        name
    };
    SCHEDULER_BIND_TYPES
        .iter()
        .position(|&n| n == name)
        .map(|i| i as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detected_entries_publish_processors_in_order() {
        let entries = [
            SysfsCpuEntry {
                logical: 2,
                processor: 0,
                core: 0,
                node: Some(1),
            },
            SysfsCpuEntry {
                logical: 1,
                processor: 0,
                core: 0,
                node: Some(1),
            },
            SysfsCpuEntry {
                logical: 0,
                processor: 1,
                core: 0,
                node: Some(0),
            },
        ];
        let topology = CpuTopology::from_sysfs_entries(&entries, 2).unwrap();
        let coords: Vec<_> = topology
            .coords()
            .iter()
            .map(|c| (c.logical, c.thread))
            .collect();
        assert_eq!(coords, [(1, 0), (2, 1), (0, 0)]);
    }

    #[test]
    fn topology_projection_keeps_nonadjacent_node_runs_separate() {
        let entries: Vec<_> = [1, 0, 1, 1, 1]
            .into_iter()
            .enumerate()
            .map(|(id, node)| SysfsCpuEntry {
                logical: id as u32,
                processor: id as i32,
                core: 0,
                node: Some(node),
            })
            .collect();
        let topology = CpuTopology::from_sysfs_entries(&entries, 2).unwrap();
        let CpuTermShape::List(nodes) = topology.to_term_shape() else {
            panic!("expected a list of NUMA runs");
        };
        assert_eq!(nodes.len(), 3);
        assert!(
            nodes
                .iter()
                .all(|node| matches!(node, CpuTermShape::Tagged("node", _)))
        );
    }

    #[test]
    fn detected_entries_reject_inconsistent_coordinates() {
        let entry = SysfsCpuEntry {
            logical: 0,
            processor: 0,
            core: 0,
            node: None,
        };
        assert!(CpuTopology::from_sysfs_entries(&[entry, entry], 0).is_none());
        let other = SysfsCpuEntry {
            logical: 1,
            processor: 1,
            node: Some(0),
            ..entry
        };
        assert!(CpuTopology::from_sysfs_entries(&[entry, other], 1).is_none());
    }

    #[test]
    fn sysfs_scans_configured_cpus_and_checks_online_coverage() {
        let root = tempfile::tempdir().unwrap();
        let cpu = root.path().join("cpu");
        let first = cpu.join("cpu0/topology");
        let unavailable = cpu.join("cpu1/topology");
        let offline = cpu.join("cpu2/topology");
        for path in [&first, &unavailable, &offline] {
            std::fs::create_dir_all(path).unwrap();
            std::fs::write(path.join("physical_package_id"), "0").unwrap();
        }
        std::fs::write(cpu.join("online"), "0-1").unwrap();
        std::fs::write(cpu.join("present"), "0-2").unwrap();
        std::fs::write(first.join("core_id"), "0").unwrap();
        std::fs::write(offline.join("core_id"), "2").unwrap();
        let topology = detect_from_sysfs_root(root.path()).unwrap();
        let logical: Vec<_> = topology
            .coords()
            .iter()
            .map(|coord| coord.logical)
            .collect();
        assert_eq!(logical, [0, 2]);
        std::fs::write(cpu.join("online"), "0-2").unwrap();
        assert!(detect_from_sysfs_root(root.path()).is_none());
        std::fs::write(cpu.join("online"), "0").unwrap();
        std::fs::write(cpu.join("present"), "0").unwrap();
        assert!(detect_from_sysfs_root(root.path()).is_none());
    }

    #[test]
    fn external_topology_accepts_the_full_logical_id_domain() {
        let elements = (0..=u16::MAX)
            .map(|cpu| {
                Term::Tuple(vec![
                    Term::Atom(Atom::from_static("processor")),
                    Term::Tuple(vec![
                        Term::Atom(Atom::from_static("logical")),
                        i32_to_term(i32::from(cpu)),
                    ]),
                ])
            })
            .collect();
        let topology = validate_cpu_topology_term(&Term::List {
            elements,
            tail: Box::new(Term::Nil),
        })
        .unwrap()
        .unwrap();
        assert_eq!(topology.coords().len(), usize::from(u16::MAX) + 1);
        assert_eq!(
            topology.coords().last().unwrap().logical,
            i32::from(u16::MAX)
        );
    }

    #[test]
    fn cpu_list_parses_ranges_and_deduplicates() {
        assert_eq!(
            parse_cpu_list("0-3, 8, 2-4, 10-11\n"),
            vec![0, 1, 2, 3, 4, 8, 10, 11]
        );
        assert!(parse_cpu_list("   ").is_empty());
    }

    #[test]
    fn sysfs_smt_and_sub_numa_roundtrip_through_external_and_internal_terms() {
        // Two SMT sibling pairs on package 0 across two sub-processor NUMA nodes.
        let entries = [
            SysfsCpuEntry {
                logical: 0,
                processor: 0,
                core: 0,
                node: Some(0),
            },
            SysfsCpuEntry {
                logical: 4,
                processor: 0,
                core: 0,
                node: Some(0),
            },
            SysfsCpuEntry {
                logical: 2,
                processor: 0,
                core: 1,
                node: Some(1),
            },
            SysfsCpuEntry {
                logical: 6,
                processor: 0,
                core: 1,
                node: Some(1),
            },
        ];
        let topo = CpuTopology::from_sysfs_entries(&entries, 2).expect("non-empty");
        assert_eq!(topo.coords().len(), 4);
        // Sub-processor NUMA moves `node` into `processor_node` with `node == -1`.
        assert!(
            topo.coords()
                .iter()
                .all(|c| c.node == -1 && c.processor_node >= 0)
        );
        assert_eq!(topo.coords()[0].thread, 0);
        assert_eq!(topo.coords()[1].thread, 1);

        let ext_term = topo.to_term();
        let from_ext = validate_cpu_topology_term(&ext_term)
            .expect("valid external cpu_topology")
            .expect("non-undefined");
        assert_eq!(from_ext.to_term(), ext_term);

        let int_term = topo.to_internal_term();
        let from_int = validate_internal_cpu_topology_term(&int_term)
            .expect("valid internal_cpu_topology")
            .expect("non-undefined");
        assert_eq!(from_int.to_internal_term(), int_term);

        assert_eq!(
            validate_cpu_topology_term(&Term::Atom(Atom::from_static("undefined"))),
            Ok(None)
        );
        // Duplicate logical CPU ids must fail `verify_topology`.
        let dup = Term::List {
            elements: vec![
                Term::Tuple(vec![
                    Term::Atom(Atom::from_static("logical")),
                    Term::SmallInteger(0),
                ]),
                Term::Tuple(vec![
                    Term::Atom(Atom::from_static("logical")),
                    Term::SmallInteger(0),
                ]),
            ],
            tail: Box::new(Term::Nil),
        };
        assert_eq!(validate_cpu_topology_term(&dup), Err(InvalidCpuTopology));
    }

    #[test]
    fn scheduler_bind_types_resolve_canonical_names_and_default_bind() {
        assert_eq!(scheduler_bind_type_index("unbound"), Some(0));
        assert_eq!(scheduler_bind_type_index("default_bind"), Some(7));
        assert_eq!(
            scheduler_bind_type_index("thread_no_node_processor_spread"),
            Some(7)
        );
        assert_eq!(scheduler_bind_type_index("bogus"), None);
        assert_eq!(
            SchedulerBindType::from_name("db"),
            Some(SchedulerBindType::ThreadNoNodeProcessorSpread)
        );
        assert_eq!(
            SchedulerBindType::from_index(4),
            Some(SchedulerBindType::Spread)
        );
    }

    #[test]
    fn cpu_list_and_sysfs_entries_reject_logical_ids_past_u16_max() {
        assert_eq!(parse_cpu_list("0-4294967295"), Vec::<u32>::new());
        assert_eq!(
            parse_cpu_list("0-3,65535,65536,10-5"),
            vec![0, 1, 2, 3, 65535]
        );

        let ok_entry = [SysfsCpuEntry {
            logical: 65535,
            processor: 0,
            core: 0,
            node: None,
        }];
        assert!(CpuTopology::from_sysfs_entries(&ok_entry, 0).is_some());

        let overflow_entry = [SysfsCpuEntry {
            logical: u32::MAX,
            processor: 0,
            core: 0,
            node: None,
        }];
        assert!(CpuTopology::from_sysfs_entries(&overflow_entry, 0).is_none());

        // A physical coordinate outside the internal domain (`-1..=65535`)
        // must be rejected, not built into a topology whose own projections
        // fail validation.
        let wide_core = [SysfsCpuEntry {
            logical: 0,
            processor: 0,
            core: 65536,
            node: None,
        }];
        assert!(CpuTopology::from_sysfs_entries(&wide_core, 0).is_none());

        let negative_core = [SysfsCpuEntry {
            logical: 0,
            processor: 0,
            core: -2,
            node: None,
        }];
        assert!(CpuTopology::from_sysfs_entries(&negative_core, 0).is_none());
    }
}
