//! CPU-topology probe, spread ordering, and OTP term reshaping.
//!
//! This module is the shared, pure core behind two surfaces:
//!
//! - `erlang:system_info(cpu_topology)` (the reader, in
//!   `dispatch::runtime_system_info`) needs the detected hierarchy in OTP's
//!   nested term shape.
//! - the scheduler-affinity layer (`dreamvm-sched::affinity`) needs the
//!   per-bind-type *spread order* -- the sequence of logical CPUs OTP assigns
//!   to schedulers 1, 2, ... under `+sbt` / `+stbt`.
//!
//! It lives in `dreamvm-interp` (not `dreamvm-sched`) because `dreamvm-sched`
//! depends on `dreamvm-interp`, not the reverse: the reader in interp cannot
//! reach up into sched, so the shared probe sits at the lower tier and the
//! scheduler consumes it.
//!
//! # OTP model
//!
//! OTP detects the topology in `erl_misc_utils.c::read_topology` (Linux: reads
//! `/sys/devices/system/cpu/cpuN/topology/{physical_package_id,core_id}` and
//! the NUMA node dirs), producing an array of `erts_cpu_topology_t` records
//! `{node, processor, processor_node, core, thread, logical}` sorted into a
//! canonical order (`cpu_cmp`: node, processor, processor_node, core, thread,
//! logical) with `thread` numbered 0-based within each core.
//!
//! - The term (`erl_cpu_topology.c::get_cpu_topology_term`) builds a flat
//!   `[{cpu,Node,Proc,ProcNode,Core,Thread,Logical}]` list, then traps to
//!   `erlang:format_cpu_topology/1` (`erts/preloaded/src/erlang.erl`, the
//!   `cput_i2e` reshaper) which folds it into the nested
//!   `[{node,[{processor,[{core,[{thread,{logical,N}}]}]}]}]` form (levels with
//!   a single degenerate group are elided; the processor level is always kept).
//!   [`CpuTopology::prepare_term_plan`] reproduces `cput_i2e` directly.
//!
//! - The spread order (`erl_cpu_topology.c::write_schedulers_bind_change`)
//!   copies the detected records, calls `cpu_bind_order_sort(_, _, order, 1)`
//!   which first re-sequences ids (`make_cpudata_id_seq`, collapsing the node
//!   dimension for the `no_node` bind types) then `qsort`s by the bind type's
//!   comparator, and finally walks the sorted list assigning scheduler `s_ix`
//!   (1-based) the `s_ix`-th available `logical`. [`CpuTopology::spread_order`]
//!   reproduces `make_cpudata_id_seq` + the seven comparators verbatim.

use std::cmp::Ordering;

use dreamvm_term::{BuiltTerm, PreparedTermBuildPlan, RegionSetTermBuildRejection, TermBuilder};

/// One logical CPU's coordinates. Mirrors OTP's `erts_cpu_topology_t`
/// (`erts/include/internal/erl_misc_utils.h`). `-1` marks an undefined level
/// (no NUMA node / no processor sub-node), matching OTP's sentinel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuCoord {
    /// NUMA node id, or `-1` when the machine exposes no NUMA nodes.
    pub node: i32,
    /// Physical package id (`physical_package_id`).
    pub processor: i32,
    /// Sub-NUMA node within a package, or `-1`. Always `-1` from the Linux
    /// probe (fixed up by OTP's `adjust_processor_nodes` only when a single
    /// package spans several NUMA nodes).
    pub processor_node: i32,
    /// Core id within the package (`core_id`).
    pub core: i32,
    /// Hardware thread index within the core (0-based, numbered by the probe).
    pub thread: i32,
    /// OS logical CPU id (`cpuN`). The value schedulers pin to.
    pub logical: i32,
}

/// A detected CPU topology in OTP's canonical order (`cpu_cmp`), with `thread`
/// numbered 0-based within each core.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CpuTopology {
    coords: Vec<CpuCoord>,
}

/// `cpu_cmp` (`erl_misc_utils.c`): node, processor, processor_node, core,
/// thread, logical.
fn cpu_cmp(x: &CpuCoord, y: &CpuCoord) -> Ordering {
    x.node
        .cmp(&y.node)
        .then(x.processor.cmp(&y.processor))
        .then(x.processor_node.cmp(&y.processor_node))
        .then(x.core.cmp(&y.core))
        .then(x.thread.cmp(&y.thread))
        .then(x.logical.cmp(&y.logical))
}

/// `pn_cmp` (`erl_misc_utils.c`): processor, node, processor_node, core,
/// thread, logical -- the pre-sort `adjust_processor_nodes` uses.
fn pn_cmp(x: &CpuCoord, y: &CpuCoord) -> Ordering {
    x.processor
        .cmp(&y.processor)
        .then(x.node.cmp(&y.node))
        .then(x.processor_node.cmp(&y.processor_node))
        .then(x.core.cmp(&y.core))
        .then(x.thread.cmp(&y.thread))
        .then(x.logical.cmp(&y.logical))
}

/// Port of `erl_misc_utils.c::adjust_processor_nodes`. When more than one NUMA
/// node is present AND a single package spans several nodes, OTP demotes the
/// package's `node` into `processor_node` (a processor-local NUMA node) and
/// clears `node`. A no-op for the common single-node and node-per-package
/// layouts; ported to match OTP on exotic hardware.
fn adjust_processor_nodes(coords: &mut [CpuCoord], no_nodes: usize) {
    if no_nodes <= 1 || coords.is_empty() {
        return;
    }
    coords.sort_unstable_by(pn_cmp);

    let mut processor = -1;
    let mut node = -1;
    let mut processor_node = false;
    let mut prev: usize = 0;

    let mut i = 0;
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

/// The `make_processor_node:` label body from `adjust_processor_nodes`: walk
/// backwards over the run of records sharing `processor`, moving `node` into
/// `processor_node`.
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

/// Numerate `thread` 0-based within each (node, processor, processor_node,
/// core) run, after the canonical `cpu_cmp` sort. Mirrors the tail of
/// `read_topology`.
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

impl CpuTopology {
    /// Build from raw `(node, processor, core, logical)` coords (as read from
    /// sysfs, with `processor_node = -1`, `thread = 0`): apply
    /// `adjust_processor_nodes`, sort into `cpu_cmp` order, numerate threads.
    fn from_raw(mut coords: Vec<CpuCoord>, no_nodes: usize) -> Self {
        adjust_processor_nodes(&mut coords, no_nodes);
        coords.sort_unstable_by(cpu_cmp);
        numerate_threads(&mut coords);
        CpuTopology { coords }
    }

    /// Construct directly from canonical coords. For tests and callers that
    /// already hold a normalized topology; runs the same normalization as the
    /// probe so a synthetic input is treated identically.
    pub fn from_coords(coords: Vec<CpuCoord>, no_nodes: usize) -> Self {
        Self::from_raw(coords, no_nodes)
    }

    /// The canonical coords (`cpu_cmp` order).
    pub fn coords(&self) -> &[CpuCoord] {
        &self.coords
    }

    /// Number of logical CPUs in the topology.
    pub fn len(&self) -> usize {
        self.coords.len()
    }

    /// True when the topology carries no logical CPUs.
    pub fn is_empty(&self) -> bool {
        self.coords.is_empty()
    }

    /// The logical-CPU ids in the order OTP's `write_schedulers_bind_change`
    /// hands them to schedulers 1, 2, ... for `bind_type`. `bind_type` is the
    /// OTP atom name (e.g. `"spread"`, `"thread_no_node_processor_spread"`).
    /// `unbound` and unrecognised names fall back to the canonical
    /// (`cpu_cmp`) order.
    ///
    /// # Panics
    ///
    /// Panics if scratch or output storage for the CPU ordering cannot be
    /// reserved. Use [`Self::try_spread_order`] to handle that refusal.
    pub fn spread_order(&self, bind_type: &str) -> Vec<u32> {
        self.try_spread_order(bind_type)
            .expect("CPU spread ordering storage")
    }

    /// Apply the canonical bind comparator with checked scratch admission.
    ///
    /// # Errors
    ///
    /// Returns the reservation error if the ordering's scratch or output
    /// vectors cannot admit the topology's logical CPUs.
    pub fn try_spread_order(
        &self,
        bind_type: &str,
    ) -> Result<Vec<u32>, std::collections::TryReserveError> {
        let mut result = Vec::new();
        result.try_reserve_exact(self.coords.len())?;
        if let Some((cmp, no_node)) = bind_comparator(bind_type) {
            let mut data = Vec::new();
            data.try_reserve_exact(self.coords.len())?;
            data.extend_from_slice(&self.coords);
            make_cpudata_id_seq(&mut data, no_node);
            data.sort_unstable_by(cmp);
            result.extend(data.iter().map(|c| c.logical as u32));
        } else {
            result.extend(self.coords.iter().map(|c| c.logical as u32));
        }
        Ok(result)
    }

    /// The nested OTP term for `erlang:system_info(cpu_topology)`:
    /// `[{node,[{processor,[{core,[{thread,{logical,N}}]}]}]}]` with degenerate
    /// levels elided exactly as `erlang:format_cpu_topology/1` (`cput_i2e`)
    /// does. Returns the atom `undefined` for an empty topology (OTP's
    /// `cput_i2e(undefined)`).
    ///
    /// # Errors
    /// Returns a build capacity refusal before destination publication.
    pub fn prepare_term_plan(&self) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        PreparedTermBuildPlan::build(0, |builder, _roots| {
            let result = if self.coords.is_empty() {
                builder.atom(erly_symbols::Atom::known("undefined"))?
            } else {
                i2e(&self.coords, true, LVL_NODE, builder)?.into_value(builder)?
            };
            builder.select_result(result)
        })
    }

    /// The flat OTP term for `erlang:system_info({internal_cpu_topology, Which})`:
    /// `[{cpu, Node, Processor, ProcessorNode, Core, Thread, Logical}, ...]`.
    /// Returns the atom `undefined` for an empty topology.
    ///
    /// # Errors
    /// Returns a build capacity refusal before destination publication.
    pub fn prepare_internal_term_plan(
        &self,
    ) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        PreparedTermBuildPlan::build(0, |builder, _roots| {
            if self.coords.is_empty() {
                let atom = builder.atom(erly_symbols::Atom::known("undefined"))?;
                return builder.select_result(atom);
            }
            let mut list = builder.nil()?;
            let cpu_atom = builder.atom(erly_symbols::Atom::known("cpu"))?;
            for coord in self.coords.iter().rev() {
                let node = builder.signed_integer(i64::from(coord.node))?;
                let proc = builder.signed_integer(i64::from(coord.processor))?;
                let proc_node = builder.signed_integer(i64::from(coord.processor_node))?;
                let core = builder.signed_integer(i64::from(coord.core))?;
                let thread = builder.signed_integer(i64::from(coord.thread))?;
                let logical = builder.signed_integer(i64::from(coord.logical))?;
                let tuple =
                    builder.tuple(&[cpu_atom, node, proc, proc_node, core, thread, logical])?;
                list = builder.cons(tuple, list)?;
            }
            builder.select_result(list)
        })
    }
}

// ---------------------------------------------------------------------------
// Bind-type spread comparators (erl_cpu_topology.c). Each returns the OTP sort
// key priority; `no_node` selects the node-collapsing variant of
// `make_cpudata_id_seq`.
// ---------------------------------------------------------------------------

type CoordCmp = fn(&CpuCoord, &CpuCoord) -> Ordering;

fn bind_comparator(bind_type: &str) -> Option<(CoordCmp, bool)> {
    match bind_type {
        "spread" => Some((cmp_spread, false)),
        "processor_spread" => Some((cmp_processor_spread, false)),
        "thread_spread" => Some((cmp_thread_spread, false)),
        // `default_bind` is stored as its canonical name, but accept both.
        "thread_no_node_processor_spread" | "default_bind" => {
            Some((cmp_thread_no_node_processor_spread, true))
        }
        "no_node_processor_spread" => Some((cmp_no_node_processor_spread, true)),
        "no_node_thread_spread" => Some((cmp_no_node_thread_spread, true)),
        "no_spread" => Some((cmp_no_spread, false)),
        _ => None,
    }
}

/// `cpu_spread_order_cmp`: thread, core, processor_node, processor, node.
fn cmp_spread(x: &CpuCoord, y: &CpuCoord) -> Ordering {
    x.thread
        .cmp(&y.thread)
        .then(x.core.cmp(&y.core))
        .then(x.processor_node.cmp(&y.processor_node))
        .then(x.processor.cmp(&y.processor))
        .then(x.node.cmp(&y.node))
}

/// `cpu_processor_spread_order_cmp`: thread, processor_node, core, node, processor.
fn cmp_processor_spread(x: &CpuCoord, y: &CpuCoord) -> Ordering {
    x.thread
        .cmp(&y.thread)
        .then(x.processor_node.cmp(&y.processor_node))
        .then(x.core.cmp(&y.core))
        .then(x.node.cmp(&y.node))
        .then(x.processor.cmp(&y.processor))
}

/// `cpu_thread_spread_order_cmp`: thread, node, processor, processor_node, core.
fn cmp_thread_spread(x: &CpuCoord, y: &CpuCoord) -> Ordering {
    x.thread
        .cmp(&y.thread)
        .then(x.node.cmp(&y.node))
        .then(x.processor.cmp(&y.processor))
        .then(x.processor_node.cmp(&y.processor_node))
        .then(x.core.cmp(&y.core))
}

/// `cpu_thread_no_node_processor_spread_order_cmp`: thread, node, core, processor.
fn cmp_thread_no_node_processor_spread(x: &CpuCoord, y: &CpuCoord) -> Ordering {
    x.thread
        .cmp(&y.thread)
        .then(x.node.cmp(&y.node))
        .then(x.core.cmp(&y.core))
        .then(x.processor.cmp(&y.processor))
}

/// `cpu_no_node_processor_spread_order_cmp`: node, thread, core, processor.
fn cmp_no_node_processor_spread(x: &CpuCoord, y: &CpuCoord) -> Ordering {
    x.node
        .cmp(&y.node)
        .then(x.thread.cmp(&y.thread))
        .then(x.core.cmp(&y.core))
        .then(x.processor.cmp(&y.processor))
}

/// `cpu_no_node_thread_spread_order_cmp`: node, thread, processor, core.
fn cmp_no_node_thread_spread(x: &CpuCoord, y: &CpuCoord) -> Ordering {
    x.node
        .cmp(&y.node)
        .then(x.thread.cmp(&y.thread))
        .then(x.processor.cmp(&y.processor))
        .then(x.core.cmp(&y.core))
}

/// `cpu_no_spread_order_cmp`: node, processor, processor_node, core, thread.
fn cmp_no_spread(x: &CpuCoord, y: &CpuCoord) -> Ordering {
    x.node
        .cmp(&y.node)
        .then(x.processor.cmp(&y.processor))
        .then(x.processor_node.cmp(&y.processor_node))
        .then(x.core.cmp(&y.core))
        .then(x.thread.cmp(&y.thread))
}

/// Port of `erl_cpu_topology.c::make_cpudata_id_seq`. Re-sequences the level
/// ids to dense 0-based values in appearance order (the input must be in
/// canonical `cpu_cmp` order). `no_node` collapses the NUMA-node dimension for
/// the `*_no_node_*` / `no_node_*` bind types. Mutates in place, mirroring OTP.
fn make_cpudata_id_seq(cpudata: &mut [CpuCoord], no_node: bool) {
    let mut node = -1i32;
    let mut processor = -1i32;
    let mut processor_node = -1i32;
    let mut processor_node_node = -1i32;
    let mut core = -1i32;
    let mut thread = -1i32;
    let mut old_node = -1i32;
    let mut old_processor = -1i32;
    let mut old_processor_node = -1i32;
    let mut old_core = -1i32;
    let mut old_thread = -1i32;

    for c in cpudata.iter_mut() {
        if !no_node || c.node >= 0 {
            if old_node == c.node {
                c.node = node;
            } else {
                old_node = c.node;
                old_processor = -1;
                processor = -1;
                if !no_node {
                    old_processor_node = -1;
                    processor_node = -1;
                }
                old_core = -1;
                core = -1;
                old_thread = -1;
                thread = -1;
                if no_node || c.node >= 0 {
                    node += 1;
                    c.node = node;
                }
            }
        }
        if old_processor == c.processor {
            c.processor = processor;
        } else {
            old_processor = c.processor;
            if !no_node {
                processor_node_node = -1;
                old_processor_node = -1;
                processor_node = -1;
            }
            old_core = -1;
            core = -1;
            old_thread = -1;
            thread = -1;
            processor += 1;
            c.processor = processor;
        }
        if no_node && c.processor_node < 0 {
            old_processor_node = -1;
        } else if old_processor_node == c.processor_node {
            if no_node {
                c.node = node;
                c.processor_node = node;
            } else {
                if processor_node_node >= 0 {
                    c.node = processor_node_node;
                }
                c.processor_node = processor_node;
            }
        } else {
            old_processor_node = c.processor_node;
            old_core = -1;
            core = -1;
            old_thread = -1;
            thread = -1;
            if no_node {
                node += 1;
                c.node = node;
                c.processor_node = node;
            } else {
                node += 1;
                c.node = node;
                processor_node_node = node;
                processor_node += 1;
                c.processor_node = processor_node;
            }
        }
        if !no_node && c.processor_node < 0 {
            c.processor_node = 0;
        }
        if old_core == c.core {
            c.core = core;
        } else {
            old_core = c.core;
            old_thread = -1;
            thread = -1;
            core += 1;
            c.core = core;
        }
        if old_thread == c.thread {
            c.thread = thread;
        } else {
            // C: `old_thread = cpudata[ix].thread = ++thread;`
            thread += 1;
            c.thread = thread;
            old_thread = thread;
        }
    }
}

// ---------------------------------------------------------------------------
// cput_i2e: flat -> nested term reshaper (erlang.erl::format_cpu_topology/1).
// ---------------------------------------------------------------------------

// Level indices into the record, in OTP's `#cpu` field order.
const LVL_NODE: usize = 0;
const LVL_PROCESSOR: usize = 1;
const LVL_PROCESSOR_NODE: usize = 2;
const LVL_CORE: usize = 3;
const LVL_THREAD: usize = 4;
const LVL_LOGICAL: usize = 5;

/// A `cput_i2e` result is either the `{logical, LID}` leaf or a list of
/// `{tag, children}` tuples.
enum I2e<'build> {
    Leaf(BuiltTerm<'build>),
    List(Vec<BuiltTerm<'build>>),
}

impl<'build> I2e<'build> {
    fn into_value(
        self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        match self {
            Self::Leaf(value) => Ok(value),
            Self::List(values) => {
                let mut list = builder.nil()?;
                for value in values.into_iter().rev() {
                    list = builder.cons(value, list)?;
                }
                Ok(list)
            }
        }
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

/// The external tag for a level. `processor_node` reports as `node`
/// (`cput_i2e_tag`), everything else uses its own name.
fn level_tag(lvl: usize) -> &'static str {
    match lvl {
        LVL_NODE => "node",
        LVL_PROCESSOR => "processor",
        LVL_PROCESSOR_NODE => "node",
        LVL_CORE => "core",
        _ => "thread",
    }
}

/// Port of `cput_i2e/4` + `/6` (`erts/preloaded/src/erlang.erl`). `recs` is a
/// contiguous slice in canonical order; `frst` marks the first group at this
/// level within its parent.
fn i2e<'build>(
    mut recs: &[CpuCoord],
    mut frst: bool,
    lvl: usize,
    builder: &mut TermBuilder<'build>,
) -> Result<I2e<'build>, RegionSetTermBuildRejection> {
    if recs.is_empty() {
        return Ok(I2e::List(Vec::new()));
    }
    if lvl == LVL_LOGICAL {
        let tag = builder.atom(erly_symbols::Atom::known("logical"))?;
        let id = builder.small(recs[0].logical as i64)?;
        return Ok(I2e::Leaf(builder.tuple(&[tag, id])?));
    }
    let mut out = Vec::new();
    while !recs.is_empty() {
        let v = level_field(&recs[0], lvl);
        let k = recs.partition_point(|c| level_field(c, lvl) == v);
        let (same_v, rest) = recs.split_at(k);
        if (v == -1 && frst && rest.is_empty())
            || (frst && rest.is_empty() && lvl != LVL_PROCESSOR && lvl != LVL_PROCESSOR_NODE)
        {
            return i2e(same_v, true, lvl + 1, builder);
        }
        if v == -1 && lvl == LVL_NODE {
            match i2e(same_v, true, LVL_PROCESSOR, builder)? {
                I2e::List(mut values) => {
                    out.try_reserve(values.len())
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                    out.append(&mut values);
                }
                I2e::Leaf(value) => {
                    out.try_reserve(1)
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                    out.push(value);
                }
            }
        } else {
            let child = i2e(same_v, true, lvl + 1, builder)?.into_value(builder)?;
            let tag = builder.atom(erly_symbols::Atom::known(level_tag(lvl)))?;
            let head = builder.tuple(&[tag, child])?;
            out.try_reserve(1)
                .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
            out.push(head);
        }
        recs = rest;
        frst = false;
    }
    Ok(I2e::List(out))
}

// ---------------------------------------------------------------------------
// sysfs probe (Linux). Pure `std::fs`; no hwloc C dependency.
// ---------------------------------------------------------------------------

/// Detect the CPU topology from Linux sysfs. Returns `Some` with the detected
/// hierarchy when `/sys/devices/system/cpu` yields consistent
/// `physical_package_id` / `core_id` for every online CPU; `None` when sysfs is
/// unavailable or inconsistent (containers / non-Linux / a CPU-count mismatch),
/// exactly the cases where OTP reports `undefined` and the scheduler falls back
/// to a flat sequential binding.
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

/// The number of online logical CPUs (`/sys/devices/system/cpu/online`
/// cardinality), or `None` when unreadable. Backs
/// `system_info(logical_processors)`.
pub fn online_count() -> Option<usize> {
    #[cfg(target_os = "linux")]
    {
        let s = std::fs::read_to_string("/sys/devices/system/cpu/online").ok()?;
        let cpus = parse_cpu_list(&s);
        if cpus.is_empty() {
            None
        } else {
            Some(cpus.len())
        }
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

    // Map each logical CPU to its NUMA node from /sys/devices/system/node/nodeN
    // (absent on non-NUMA machines -> node stays -1 for all).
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

/// Parse a Linux CPU-list string like `"0-3,8,10-11"` into the sorted set of
/// ids it names.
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
                    for id in lo..=hi {
                        out.push(id);
                    }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The 2-node / 1-processor-per-node / 2-core / 2-thread synthetic topology
    /// used as a live-OTP differential oracle (see the module tests). Ground
    /// truth captured from `erl +sct ... +sbt ...` on OTP 29.0.5:
    ///
    /// ```text
    /// L0: node0 proc0 core0 thread0    L4: node1 proc1 core0 thread0
    /// L1: node0 proc0 core0 thread1    L5: node1 proc1 core0 thread1
    /// L2: node0 proc0 core1 thread0    L6: node1 proc1 core1 thread0
    /// L3: node0 proc0 core1 thread1    L7: node1 proc1 core1 thread1
    /// ```
    fn synthetic_two_node() -> CpuTopology {
        let raw = vec![
            CpuCoord {
                node: 0,
                processor: 0,
                processor_node: -1,
                core: 0,
                thread: 0,
                logical: 0,
            },
            CpuCoord {
                node: 0,
                processor: 0,
                processor_node: -1,
                core: 0,
                thread: 1,
                logical: 1,
            },
            CpuCoord {
                node: 0,
                processor: 0,
                processor_node: -1,
                core: 1,
                thread: 0,
                logical: 2,
            },
            CpuCoord {
                node: 0,
                processor: 0,
                processor_node: -1,
                core: 1,
                thread: 1,
                logical: 3,
            },
            CpuCoord {
                node: 1,
                processor: 1,
                processor_node: -1,
                core: 0,
                thread: 0,
                logical: 4,
            },
            CpuCoord {
                node: 1,
                processor: 1,
                processor_node: -1,
                core: 0,
                thread: 1,
                logical: 5,
            },
            CpuCoord {
                node: 1,
                processor: 1,
                processor_node: -1,
                core: 1,
                thread: 0,
                logical: 6,
            },
            CpuCoord {
                node: 1,
                processor: 1,
                processor_node: -1,
                core: 1,
                thread: 1,
                logical: 7,
            },
        ];
        CpuTopology::from_coords(raw, 2)
    }

    /// A single-node / single-processor / N-core / 2-thread box, mirroring this
    /// host's layout (core `c` owns logicals `c` and `c + ncores`). Matches
    /// OTP 29.0.5's detected topology on the CI host.
    fn synthetic_smt(ncores: i32) -> CpuTopology {
        let mut raw = Vec::new();
        for c in 0..ncores {
            raw.push(CpuCoord {
                node: 0,
                processor: 0,
                processor_node: -1,
                core: c,
                thread: 0,
                logical: c,
            });
            raw.push(CpuCoord {
                node: 0,
                processor: 0,
                processor_node: -1,
                core: c,
                thread: 1,
                logical: c + ncores,
            });
        }
        CpuTopology::from_coords(raw, 1)
    }

    // -- spread order: differential vs live OTP 29.0.5 --------------------

    #[test]
    fn spread_order_matches_otp_on_two_node_topology() {
        // Ground truth captured from `erl +S 8 +sct<synthetic> +sbt <T>` on
        // OTP 29.0.5 (system_info(scheduler_bindings), all 8 schedulers).
        let topo = synthetic_two_node();
        let cases: &[(&str, [u32; 8])] = &[
            ("spread", [0, 4, 2, 6, 1, 5, 3, 7]),
            ("processor_spread", [0, 4, 2, 6, 1, 5, 3, 7]),
            ("thread_spread", [0, 2, 4, 6, 1, 3, 5, 7]),
            ("thread_no_node_processor_spread", [0, 2, 4, 6, 1, 3, 5, 7]),
            ("no_node_processor_spread", [0, 2, 1, 3, 4, 6, 5, 7]),
            ("no_node_thread_spread", [0, 2, 1, 3, 4, 6, 5, 7]),
            ("no_spread", [0, 1, 2, 3, 4, 5, 6, 7]),
            // default_bind is stored as thread_no_node_processor_spread.
            ("default_bind", [0, 2, 4, 6, 1, 3, 5, 7]),
        ];
        for (bind, expected) in cases {
            assert_eq!(
                topo.spread_order(bind),
                expected.to_vec(),
                "spread_order({bind}) must match OTP's write_schedulers_bind_change walk"
            );
        }
    }

    #[test]
    fn spread_order_distinguishes_no_spread_on_smt_box() {
        // On a single-node SMT box every thread-first comparator collapses to
        // ascending, but no_spread packs sibling threads together (core-major).
        // Ground truth from `erl +S 8 +sbt <T>` on the OTP 29.0.5 CI host
        // (16 cores x 2 threads: {0..7} for the spreads, {0,16,1,17,...} for ns).
        let topo = synthetic_smt(16);
        for bind in [
            "spread",
            "processor_spread",
            "thread_spread",
            "thread_no_node_processor_spread",
            "no_node_processor_spread",
            "no_node_thread_spread",
            "default_bind",
        ] {
            assert_eq!(
                topo.spread_order(bind)[..8],
                [0, 1, 2, 3, 4, 5, 6, 7],
                "thread-first bind {bind} spreads across cores first"
            );
        }
        assert_eq!(
            topo.spread_order("no_spread")[..8],
            [0, 16, 1, 17, 2, 18, 3, 19],
            "no_spread fills sibling threads before moving to the next core"
        );
    }

    #[test]
    fn unbound_and_unknown_fall_back_to_canonical_order() {
        let topo = synthetic_smt(4);
        let canonical: Vec<u32> = topo.coords().iter().map(|c| c.logical as u32).collect();
        assert_eq!(topo.spread_order("unbound"), canonical);
        assert_eq!(topo.spread_order("not_a_bind_type"), canonical);
    }

    // -- sysfs probe on the live host (skips in a container) --------------

    #[test]
    fn detect_on_host_is_consistent_with_online_count() {
        let Some(topo) = detect() else {
            eprintln!("no sysfs topology on this platform; skipping");
            return;
        };
        assert!(!topo.is_empty(), "detected topology must be non-empty");
        if let Some(n) = online_count() {
            assert_eq!(topo.len(), n, "one coord per online logical CPU");
        }
        // Logical ids must be unique.
        let mut logicals: Vec<i32> = topo.coords().iter().map(|c| c.logical).collect();
        logicals.sort_unstable();
        let unique = {
            let mut l = logicals.clone();
            l.dedup();
            l.len()
        };
        assert_eq!(unique, logicals.len(), "logical ids must be unique");
    }
}

/// Why an authored CPU hierarchy cannot become a canonical VM override.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpuTopologyValidationFailure {
    /// The hierarchy violates OTP's external grammar or entity constraints.
    Badarg,
    /// Scalar parser workspace could not be reserved.
    Allocation,
    /// The retained source violates its sealed projection contract.
    Projection,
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

// Purpose-specific syntax coordinates, never retained terms or term owners.
// Containers use an exclusive end coordinate so list tails are walked without
// recursion. Only the finite OTP hierarchy levels recurse during validation.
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
    open: Vec<usize>,
}

impl dreamvm_term::OwnedTermVisitor for CpuSyntaxWorkspace {
    type Error = CpuTopologyValidationFailure;
    fn visit(&mut self, event: dreamvm_term::OwnedTermVisitEvent) -> Result<(), Self::Error> {
        use CpuTopologyValidationFailure as Failure;
        use dreamvm_term::OwnedTermVisitEvent as Event;
        let syntax = match event {
            Event::Small(value) => CpuSyntax::Small(value),
            Event::Atom(atom) => CpuSyntax::Tag(match atom.as_str() {
                "node" => CpuTag::Node,
                "processor" => CpuTag::Processor,
                "core" => CpuTag::Core,
                "thread" => CpuTag::Thread,
                "logical" => CpuTag::Logical,
                "undefined" => CpuTag::Undefined,
                _ => return Err(Failure::Badarg),
            }),
            Event::Nil => CpuSyntax::Nil,
            Event::BeginTuple { arity } if arity == 2 || arity == 3 => {
                self.open.try_reserve(1).map_err(|_| Failure::Allocation)?;
                self.open.push(self.syntax.len());
                CpuSyntax::Tuple { arity, end: 0 }
            }
            Event::BeginCons => {
                self.open.try_reserve(1).map_err(|_| Failure::Allocation)?;
                self.open.push(self.syntax.len());
                CpuSyntax::Cons { end: 0 }
            }
            Event::End => {
                let at = self.open.pop().ok_or(Failure::Projection)?;
                let end = self.syntax.len();
                match &mut self.syntax[at] {
                    CpuSyntax::Tuple { end: slot, .. } | CpuSyntax::Cons { end: slot } => {
                        *slot = end
                    }
                    _ => return Err(Failure::Projection),
                }
                return Ok(());
            }
            _ => return Err(Failure::Badarg),
        };
        self.syntax
            .try_reserve(1)
            .map_err(|_| Failure::Allocation)?;
        self.syntax.push(syntax);
        Ok(())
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

impl CpuSyntaxWorkspace {
    fn at(&self, at: usize) -> Result<CpuSyntax, CpuTopologyValidationFailure> {
        self.syntax
            .get(at)
            .copied()
            .ok_or(CpuTopologyValidationFailure::Badarg)
    }
    fn next(&self, at: usize) -> Result<usize, CpuTopologyValidationFailure> {
        Ok(match self.at(at)? {
            CpuSyntax::Tuple { end, .. } | CpuSyntax::Cons { end } => end,
            _ => at + 1,
        })
    }
    fn entry(&self, at: usize) -> Result<(CpuTag, usize), CpuTopologyValidationFailure> {
        use CpuTopologyValidationFailure::Badarg;
        let CpuSyntax::Tuple { arity, end } = self.at(at)? else {
            return Err(Badarg);
        };
        let CpuSyntax::Tag(tag) = self.at(at + 1)? else {
            return Err(Badarg);
        };
        let body = if arity == 3 {
            if !matches!(self.at(at + 2)?, CpuSyntax::Nil) {
                return Err(Badarg);
            }
            at + 3
        } else {
            at + 2
        };
        if self.next(body)? != end {
            return Err(Badarg);
        }
        Ok((tag, body))
    }
    fn child_level(&self, at: usize, parent: i32) -> Result<usize, CpuTopologyValidationFailure> {
        use CpuTopologyValidationFailure::Badarg;
        let first = match self.at(at)? {
            CpuSyntax::Tuple { arity: 2, .. } => {
                // cput_e2i_clvl accepts a bare tuple only for this exact leaf.
                return if matches!(self.entry(at)?.0, CpuTag::Logical) {
                    Ok(LVL_LOGICAL)
                } else {
                    Err(Badarg)
                };
            }
            CpuSyntax::Cons { .. } => at + 1,
            _ => return Err(Badarg),
        };
        Ok(match self.entry(first)?.0 {
            CpuTag::Node if parent == -1 => LVL_NODE,
            CpuTag::Node if parent == LVL_PROCESSOR as i32 => LVL_PROCESSOR_NODE,
            CpuTag::Processor if parent == -1 => LVL_NODE,
            CpuTag::Processor if parent == LVL_NODE as i32 => LVL_PROCESSOR,
            CpuTag::Core => LVL_CORE,
            CpuTag::Thread => LVL_THREAD,
            _ => return Err(Badarg),
        })
    }

    fn content(
        &self,
        mut at: usize,
        mut context: CpuGrammarContext,
        out: &mut Vec<CpuCoord>,
    ) -> Result<(), CpuTopologyValidationFailure> {
        use CpuTopologyValidationFailure::Badarg;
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
                        let last = *out.last().ok_or(Badarg)?;
                        context.node_id = last.node.max(last.processor_node);
                        context.processor_id = last.processor;
                        context.cpu = last;
                    }
                    let tail = self.next(at + 1)?;
                    if self.next(tail)? != end {
                        return Err(Badarg);
                    }
                    at = tail;
                }
                _ => return Err(Badarg),
            }
        }
    }
    fn parse_entry(
        &self,
        at: usize,
        mut context: CpuGrammarContext,
        out: &mut Vec<CpuCoord>,
    ) -> Result<(), CpuTopologyValidationFailure> {
        use CpuTopologyValidationFailure::{Allocation, Badarg};
        let (tag, body) = self.entry(at)?;
        let parent = context.parent;
        let level = context.level;
        match tag {
            CpuTag::Logical if parent < LVL_LOGICAL as i32 && level == LVL_LOGICAL => {
                let CpuSyntax::Small(id) = self.at(body)? else {
                    return Err(Badarg);
                };
                if !(0..65536).contains(&id) {
                    return Err(Badarg);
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
                out.try_reserve(1).map_err(|_| Allocation)?;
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
            _ => return Err(Badarg),
        }
        context.level = self.child_level(body, context.parent)?;
        // Every recursive descent increases the parent hierarchy level.
        self.content(body, context, out)
    }
}

fn empty_cpu() -> CpuCoord {
    CpuCoord {
        node: -1,
        processor: -1,
        processor_node: -1,
        core: -1,
        thread: -1,
        logical: -1,
    }
}

/// Validate an owned external hierarchy into OTP's scalar CPU records.
///
/// The source is consumed. The caller retains its canonical store owner and
/// invokes this operation on a snapshot or a prepublication validation clone.
/// `undefined` denotes resetting the override; empty external lists are invalid.
///
/// # Errors
/// Returns exact grammar/entity refusal, workspace refusal, or invalid storage.
pub fn validate_cpu_topology(
    source: dreamvm_term::OwnedTerm,
) -> Result<Option<CpuTopology>, CpuTopologyValidationFailure> {
    use CpuTopologyValidationFailure as Failure;
    let mut workspace = CpuSyntaxWorkspace::default();
    source
        .visit_consuming(&mut workspace)
        .map_err(|failure| match failure {
            dreamvm_term::OwnedTermVisitFailure::Visitor(error) => error,
            dreamvm_term::OwnedTermVisitFailure::Storage => Failure::Allocation,
            _ => Failure::Projection,
        })?;
    if !workspace.open.is_empty() {
        return Err(Failure::Projection);
    }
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
    // erl_cpu_topology.c::verify_topology sorts by processor order before
    // validating physical entities and NUMA mode. Preserve that render order.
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
            return Err(Failure::Badarg);
        }
    }
    let mut logical = Vec::new();
    logical
        .try_reserve_exact(coords.len())
        .map_err(|_| Failure::Allocation)?;
    logical.extend(coords.iter().map(|cpu| cpu.logical));
    logical.sort_unstable();
    if logical.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(Failure::Badarg);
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
        return Err(Failure::Badarg);
    }
    if let Some(first) = coords.first() {
        let no_nodes = first.node < 0 && first.processor_node < 0;
        let mut node = first.node;
        let mut processor = first.processor;
        for cpu in coords.iter().skip(1) {
            if no_nodes {
                if cpu.node >= 0 || cpu.processor_node >= 0 {
                    return Err(Failure::Badarg);
                }
            } else {
                if cpu.processor == processor && cpu.node != node {
                    return Err(Failure::Badarg);
                }
                node = cpu.node;
                processor = cpu.processor;
                if (node >= 0 && cpu.processor_node >= 0) || (node < 0 && cpu.processor_node < 0) {
                    return Err(Failure::Badarg);
                }
            }
        }
    }
    Ok(Some(CpuTopology { coords }))
}
