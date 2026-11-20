//! OTP 29 CPU-topology detection, external grammar validation (`cput_e2i`),
//! and canonical nested/internal term shaping (`cput_i2e`).

use std::cmp::Ordering;
use std::sync::OnceLock;

use dreamvm_core_heap::TurnRead;
use dreamvm_core_word::{ATOM_UNDEFINED, AtomTable, BrandWord, RawWord, TAG_CONS, TAG_TUPLE};

/// One logical CPU's coordinates (`erts_cpu_topology_t`). `-1` marks an undefined level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuCoord {
    pub node: i32,
    pub processor: i32,
    pub processor_node: i32,
    pub core: i32,
    pub thread: i32,
    pub logical: i32,
}

/// Validated CPU topology in OTP's canonical order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CpuTopology {
    coords: Vec<CpuCoord>,
}

/// Pure heap-independent representation of a formatted `cpu_topology` term.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CpuTermShape {
    Undefined,
    Logical(i32),
    Tagged(&'static str, Box<Self>),
    List(Vec<Self>),
}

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
        let k = recs.partition_point(|c| level_field(c, lvl) == v);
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

impl CpuTopology {
    pub fn from_raw(mut coords: Vec<CpuCoord>, no_nodes: usize) -> Self {
        adjust_processor_nodes(&mut coords, no_nodes);
        coords.sort_unstable_by(cpu_cmp);
        numerate_threads(&mut coords);
        Self { coords }
    }

    pub fn coords(&self) -> &[CpuCoord] {
        &self.coords
    }

    pub fn to_term_shape(&self) -> CpuTermShape {
        if self.coords.is_empty() {
            CpuTermShape::Undefined
        } else {
            i2e_shape(&self.coords, true, LVL_NODE)
        }
    }
}

/// Cached host CPU topology probed once from Linux sysfs.
pub fn detected_cpu_topology() -> Option<&'static CpuTopology> {
    static DETECTED: OnceLock<Option<CpuTopology>> = OnceLock::new();
    DETECTED.get_or_init(detect).as_ref()
}

pub fn detect() -> Option<CpuTopology> {
    #[cfg(target_os = "linux")]
    {
        detect_linux()
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

#[cfg(target_os = "linux")]
fn detect_linux() -> Option<CpuTopology> {
    let online = std::fs::read_to_string("/sys/devices/system/cpu/online").ok()?;
    let cpus = parse_cpu_list(&online);
    if cpus.is_empty() {
        return None;
    }
    let mut node_of = std::collections::HashMap::new();
    let mut no_nodes = 0usize;
    if let Ok(node_dir) = std::fs::read_dir("/sys/devices/system/node") {
        for entry in node_dir.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Some(id) = name
                .strip_prefix("node")
                .and_then(|n| n.parse::<i32>().ok())
            else {
                continue;
            };
            let list_path = format!("/sys/devices/system/node/node{id}/cpulist");
            let Ok(list) = std::fs::read_to_string(&list_path) else {
                continue;
            };
            no_nodes += 1;
            for cpu in parse_cpu_list(&list) {
                node_of.insert(cpu, id);
            }
        }
    }
    let mut coords = Vec::with_capacity(cpus.len());
    for cpu in cpus {
        let base = format!("/sys/devices/system/cpu/cpu{cpu}/topology");
        let processor = read_int(&format!("{base}/physical_package_id"))?;
        let core = read_int(&format!("{base}/core_id"))?;
        coords.push(CpuCoord {
            node: node_of.get(&cpu).copied().unwrap_or(-1),
            processor,
            processor_node: -1,
            core,
            thread: 0,
            logical: cpu as i32,
        });
    }
    Some(CpuTopology::from_raw(coords, no_nodes))
}

#[cfg(target_os = "linux")]
fn parse_cpu_list(s: &str) -> Vec<u32> {
    let mut out = Vec::new();
    for part in s.trim().split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        match part.split_once('-') {
            Some((lo, hi)) => {
                if let (Ok(lo), Ok(hi)) = (lo.parse::<u32>(), hi.parse::<u32>()) {
                    out.extend(lo..=hi);
                }
            }
            None => {
                if let Ok(id) = part.parse::<u32>() {
                    out.push(id);
                }
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

#[cfg(target_os = "linux")]
fn read_int(path: &str) -> Option<i32> {
    std::fs::read_to_string(path)
        .ok()?
        .trim()
        .parse::<i32>()
        .ok()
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

enum WalkStep<'a> {
    Visit(BrandWord<'a>),
    FinishContainer(usize),
}

impl CpuSyntaxWorkspace {
    fn from_turn_read<'turn>(
        read: &TurnRead<'_, 'turn>,
        root: BrandWord<'turn>,
        atoms: &AtomTable,
    ) -> Result<Self, InvalidCpuTopology> {
        let mut ws = Self::default();
        let mut stack = vec![WalkStep::Visit(root)];
        let mut steps = 0usize;
        while let Some(step) = stack.pop() {
            steps += 1;
            if steps > 262_144 {
                return Err(InvalidCpuTopology);
            }
            match step {
                WalkStep::FinishContainer(at) => {
                    let end = ws.syntax.len();
                    match &mut ws.syntax[at] {
                        CpuSyntax::Tuple { end: slot, .. } | CpuSyntax::Cons { end: slot } => {
                            *slot = end;
                        }
                        _ => return Err(InvalidCpuTopology),
                    }
                }
                WalkStep::Visit(bw) => {
                    let raw = bw.raw();
                    if let Some(n) = raw.as_small() {
                        ws.syntax.push(CpuSyntax::Small(n));
                    } else if raw.is_nil() {
                        ws.syntax.push(CpuSyntax::Nil);
                    } else if let Some(aid) = raw.as_atom() {
                        let s = atoms.resolve(aid).ok_or(InvalidCpuTopology)?;
                        let tag = match s.as_str() {
                            "node" => CpuTag::Node,
                            "processor" => CpuTag::Processor,
                            "core" => CpuTag::Core,
                            "thread" => CpuTag::Thread,
                            "logical" => CpuTag::Logical,
                            "undefined" => CpuTag::Undefined,
                            _ => return Err(InvalidCpuTopology),
                        };
                        ws.syntax.push(CpuSyntax::Tag(tag));
                    } else if raw.tag() == TAG_CONS {
                        let (h, t) = read.as_cons(bw).ok_or(InvalidCpuTopology)?;
                        let at = ws.syntax.len();
                        ws.syntax.push(CpuSyntax::Cons { end: 0 });
                        stack.push(WalkStep::FinishContainer(at));
                        stack.push(WalkStep::Visit(t));
                        stack.push(WalkStep::Visit(h));
                    } else if raw.tag() == TAG_TUPLE {
                        let arity = read.tuple_arity(bw).ok_or(InvalidCpuTopology)?;
                        if arity != 2 && arity != 3 {
                            return Err(InvalidCpuTopology);
                        }
                        let at = ws.syntax.len();
                        ws.syntax.push(CpuSyntax::Tuple { arity, end: 0 });
                        stack.push(WalkStep::FinishContainer(at));
                        for idx in (1..=arity).rev() {
                            let elem = read
                                .tuple_element_1based(bw, idx)
                                .ok_or(InvalidCpuTopology)?;
                            stack.push(WalkStep::Visit(elem));
                        }
                    } else {
                        return Err(InvalidCpuTopology);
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

/// An `erlang:system_flag(cpu_topology, Term)` value OTP rejects with `badarg`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidCpuTopology;

/// Validates an external `erlang:system_flag(cpu_topology, Term)` value against OTP 29's
/// `cput_e2i` grammar and `erts_set_cpu_topology` physical entity invariants.
///
/// Returns `Ok(None)` when `Term == undefined`, `Ok(Some(topo))` on a valid hierarchy,
/// and `Err(InvalidCpuTopology)` on `badarg`.
pub fn validate_cpu_topology_turn<'turn>(
    read: &TurnRead<'_, 'turn>,
    root: BrandWord<'turn>,
    atoms: &AtomTable,
) -> Result<Option<CpuTopology>, InvalidCpuTopology> {
    let workspace = CpuSyntaxWorkspace::from_turn_read(read, root, atoms)?;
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

/// OTP's `verify_topology`: unique logical ids and entities, and a consistent node
/// layout. Sorts `coords` in the order OTP stores a user-defined topology.
fn verified(mut coords: Vec<CpuCoord>) -> Result<CpuTopology, InvalidCpuTopology> {
    let mut logical: Vec<i32> = coords.iter().map(|c| c.logical).collect();
    logical.sort_unstable();
    if logical.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(InvalidCpuTopology);
    }
    coords.sort_unstable_by(|a, b| {
        a.processor
            .cmp(&b.processor)
            .then(a.node.cmp(&b.node))
            .then(a.processor_node.cmp(&b.processor_node))
            .then(a.core.cmp(&b.core))
            .then(a.thread.cmp(&b.thread))
    });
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

/// Validates an `erlang:system_flag(internal_cpu_topology, Term)` value as
/// `erts_set_cpu_topology` does: `undefined`, or a non-empty list of
/// `{cpu, Node, Processor, ProcessorNode, Core, Thread, Logical}` tuples whose ids are
/// integers from `-1` through `65535`, forming a topology `verify_topology` accepts.
///
/// Returns `Ok(None)` for `undefined`.
pub fn validate_internal_cpu_topology_turn<'turn>(
    read: &TurnRead<'_, 'turn>,
    root: BrandWord<'turn>,
    atoms: &AtomTable,
) -> Result<Option<CpuTopology>, InvalidCpuTopology> {
    if root.raw() == RawWord::atom(ATOM_UNDEFINED) {
        return Ok(None);
    }
    let cpu_atom = RawWord::atom(atoms.intern("cpu"));
    let mut coords = Vec::new();
    let mut list = root;
    while list.raw().tag() == TAG_CONS {
        let (head, tail) = read.as_cons(list).ok_or(InvalidCpuTopology)?;
        if head.raw().tag() != TAG_TUPLE || read.tuple_arity(head) != Some(7) {
            return Err(InvalidCpuTopology);
        }
        let field = |index: usize| {
            read.tuple_element_1based(head, index)
                .ok_or(InvalidCpuTopology)
        };
        if field(1)?.raw() != cpu_atom {
            return Err(InvalidCpuTopology);
        }
        let mut ids = [0_i32; 6];
        for (slot, index) in ids.iter_mut().zip(2..=7) {
            *slot = field(index)?
                .raw()
                .as_small()
                .and_then(|id| i32::try_from(id).ok())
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
        list = tail;
    }
    if coords.is_empty() || !list.raw().is_nil() {
        return Err(InvalidCpuTopology);
    }
    verified(coords).map(Some)
}

/// `erlang:system_flag(scheduler_bind_type, _)` orders by their `erl_cpu_topology.c`
/// names. Index `0` is `unbound`, the initial order.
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

/// The [`SCHEDULER_BIND_TYPES`] index a `scheduler_bind_type` request selects;
/// `default_bind` is `thread_no_node_processor_spread` (`ERTS_CPU_BIND_DEFAULT_BIND`).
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
