//! Seed-deterministic scheduling and resource live-count assertions.

use std::path::Path;
use std::sync::Arc;

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_code::CodeServer;
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_word::AtomTable;
use dreamvm_host_runtime::{
    CoreSimVm, DEFAULT_SLICE_REDUCTIONS, MultiNodeSimCluster, decode_from_detached_for_node,
    encode_to_detached_for_node,
};
use dreamvm_nif::{Decode, Encode, EncodeError, NifResource};
use dreamvm_resources::core_resource::load_count;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

use crate::{CallArgEncoder, CallArgs, TestVmError};

struct DetachedCallArgEncoder<'a> {
    atoms: &'a AtomTable,
    resources: &'a SharedColdResourceTable,
    code_server: &'a CodeServer,
}

impl CallArgEncoder for DetachedCallArgEncoder<'_> {
    type Item = DetachedTerm;

    #[inline]
    fn encode_arg<T: Encode>(&mut self, value: &T) -> Result<Self::Item, EncodeError> {
        encode_to_detached_for_node(value, self.atoms, Some(self.resources), self.code_server)
    }
}

/// Multi-node deterministic simulation cluster stepped on a single OS thread
/// with virtual time and programmable network partitions and link delays.
///
/// Supports `1..=16` simulated nodes; bare node names such as `"a"` normalize
/// to `"a@sim"`.
pub struct SimCluster {
    inner: MultiNodeSimCluster,
    resources: Arc<SharedColdResourceTable>,
}

impl SimCluster {
    /// Construct a multi-node simulation cluster with `schedulers_per_node`
    /// simulated schedulers on each node and a deterministic `seed`.
    ///
    /// # Panics
    ///
    /// Panics if `node_names` is empty, has more than 16 nodes, or contains
    /// duplicate normalized routing names.
    #[must_use]
    pub fn new(node_names: &[&str], schedulers_per_node: usize, seed: u64) -> Self {
        Self {
            inner: MultiNodeSimCluster::new(node_names, schedulers_per_node.max(1), seed),
            resources: Arc::new(SharedColdResourceTable::new()),
        }
    }

    fn resolve_node_idx_and_name(&self, node: &str) -> Result<(usize, String), TestVmError> {
        let normalized = if node.contains('@') {
            node.to_owned()
        } else {
            format!("{node}@sim")
        };
        let Some(idx) = self.inner.node_names.iter().position(|n| n == &normalized) else {
            return Err(TestVmError::UnknownSimNode(node.to_owned()));
        };
        Ok((idx, normalized))
    }

    /// Load a `.beam` module atomically across all simulated nodes, running its `-on_load` hook
    /// on each node inside the active cluster simulation context (`dreamvm_sim` / `DreamVM.Sim`),
    /// and return its module name.
    ///
    /// Module publication is staged across all nodes: if decoding or `-on_load` fails on any
    /// node, staged entries on every node are rolled back so no partial installation remains.
    ///
    /// # Errors
    ///
    /// [`TestVmError::BeamLoad`] when the image is invalid or its `-on_load` hook fails.
    pub fn load_beam(&mut self, bytes: &[u8]) -> Result<Atom, TestVmError> {
        self.inner
            .load_beam_on_all_nodes(bytes)
            .map_err(TestVmError::BeamLoad)?;
        let name = crate::validate_and_extract_beam_module_name(bytes)?;
        Ok(name.parse::<Atom>()?)
    }

    /// Read and load a `.beam` file across all simulated nodes, returning its
    /// module name.
    ///
    /// # Errors
    ///
    /// [`TestVmError::BeamRead`] or [`TestVmError::BeamLoad`].
    pub fn load(&mut self, path: impl AsRef<Path>) -> Result<Atom, TestVmError> {
        let bytes = std::fs::read(path).map_err(TestVmError::BeamRead)?;
        self.load_beam(&bytes)
    }

    /// Normalized node names (`name@sim`) in declaration order.
    #[must_use]
    pub fn node_names(&self) -> &[String] {
        &self.inner.node_names
    }

    /// Current virtual monotonic clock in milliseconds.
    #[must_use]
    pub const fn virtual_ms(&self) -> u64 {
        self.inner.virtual_ms
    }

    /// Advance the cluster virtual clock to `target_ms` and wake due timers.
    pub fn advance_timers_to(&mut self, target_ms: u64) {
        self.inner.advance_virtual_clock_to(target_ms);
    }

    /// Partition `group_a` from `group_b` (one-way `group_a -> group_b` when `asymmetric` is `true`).
    ///
    /// Bare names such as `"a"` normalize to `"a@sim"`.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::UnknownSimNode`] if any name in `group_a` or `group_b` is unknown.
    pub fn partition(
        &self,
        group_a: &[&str],
        group_b: &[&str],
        asymmetric: bool,
    ) -> Result<(), TestVmError> {
        let norm_a: Vec<String> = group_a
            .iter()
            .map(|n| self.resolve_node_idx_and_name(n).map(|(_, name)| name))
            .collect::<Result<_, _>>()?;
        let norm_b: Vec<String> = group_b
            .iter()
            .map(|n| self.resolve_node_idx_and_name(n).map(|(_, name)| name))
            .collect::<Result<_, _>>()?;
        let refs_a: Vec<&str> = norm_a.iter().map(String::as_str).collect();
        let refs_b: Vec<&str> = norm_b.iter().map(String::as_str).collect();
        self.inner.fabric.partition(&refs_a, &refs_b, asymmetric);
        Ok(())
    }

    /// Heal all simulated network partitions and link drop/delay policies.
    pub fn heal_network(&self) {
        self.inner.fabric.heal_network();
    }

    /// Reset link faults and drop active distribution state between `node_a` and `node_b`.
    ///
    /// Bare names such as `"a"` normalize to `"a@sim"`. Returns `Ok(true)` if an active
    /// connection existed and was torn down.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::UnknownSimNode`] if `node_a` or `node_b` is unknown.
    pub fn reset_link(&self, node_a: &str, node_b: &str) -> Result<bool, TestVmError> {
        let (_, norm_a) = self.resolve_node_idx_and_name(node_a)?;
        let (_, norm_b) = self.resolve_node_idx_and_name(node_b)?;
        Ok(self.inner.fabric.reset_link(&norm_a, &norm_b))
    }

    /// Configure one-way virtual propagation delay and jitter from `from` to `to`.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::UnknownSimNode`] if `from` or `to` is unknown.
    pub fn set_link_delay(
        &self,
        from: &str,
        to: &str,
        base_delay_ms: u64,
        jitter_ms: u64,
    ) -> Result<(), TestVmError> {
        let (_, norm_from) = self.resolve_node_idx_and_name(from)?;
        let (_, norm_to) = self.resolve_node_idx_and_name(to)?;
        self.inner
            .fabric
            .set_link_delay(&norm_from, &norm_to, base_delay_ms, jitter_ms);
        Ok(())
    }

    /// Configure one-way packet drop rate (`0..=10_000` basis points) from `from` to `to`.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::UnknownSimNode`] if `from` or `to` is unknown.
    pub fn set_drop_rate_bps(
        &self,
        from: &str,
        to: &str,
        drop_bps: u16,
    ) -> Result<(), TestVmError> {
        let (_, norm_from) = self.resolve_node_idx_and_name(from)?;
        let (_, norm_to) = self.resolve_node_idx_and_name(to)?;
        self.inner
            .fabric
            .set_drop_rate_bps(&norm_from, &norm_to, drop_bps);
        Ok(())
    }

    /// Drive all nodes and simulated network channels until quiescence or `max_turns`,
    /// returning the number of scheduler turns executed.
    pub fn run_until_quiescent(&mut self, max_turns: usize) -> usize {
        self.inner
            .run_until_quiescent(DEFAULT_SLICE_REDUCTIONS, max_turns)
            .turns
    }

    /// Spawn `module:function(args)` on `node`, run the cluster until quiescence
    /// (up to `max_turns`), and decode the return value as `R`.
    ///
    /// Accepts any [`CallArgs`] argument list: `()`, heterogeneous tuples such
    /// as `("hello", 42_i64)`, or homogeneous slices/arrays/vectors `&[A]`,
    /// `&[A; N]`, `Vec<A>`.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::UnknownSimNode`] when `node` is unknown,
    /// [`TestVmError::Encode`] or [`TestVmError::Decode`] for codec failures,
    /// [`TestVmError::Raised`] when the entry raises or exits abnormally, and
    /// [`TestVmError::SimDidNotFinish`] when `max_turns` elapses before completion.
    pub fn call_on<Args, R>(
        &mut self,
        node: &str,
        module: &str,
        function: &str,
        args: Args,
        max_turns: usize,
    ) -> Result<R, TestVmError>
    where
        Args: CallArgs,
        R: for<'a> Decode<'a>,
    {
        let (idx, _) = self.resolve_node_idx_and_name(node)?;
        let encoded = {
            let sim_node = &self.inner.nodes[idx];
            let mut encoder = DetachedCallArgEncoder {
                atoms: &sim_node.atoms,
                resources: &self.resources,
                code_server: &sim_node.code_server,
            };
            args.encode_with(&mut encoder)?
        };
        let pid = self.inner.nodes[idx].spawn_beam_mfa(module, function, &encoded);
        let _ = self
            .inner
            .run_until_quiescent(DEFAULT_SLICE_REDUCTIONS, max_turns);
        let Some(done) = self.inner.nodes[idx].take_completed_record(pid) else {
            self.inner.nodes[idx].abort_call_actor(pid);
            return Err(TestVmError::SimDidNotFinish {
                module: module.to_owned(),
                function: function.to_owned(),
                max_turns,
            });
        };
        let sim_node = &self.inner.nodes[idx];
        if let Some(value) = done.normal_return {
            return Ok(decode_from_detached_for_node(
                &value,
                &sim_node.atoms,
                Some(&self.resources),
                &sim_node.code_server,
            )?);
        }
        let (class, reason) = match done.uncaught_exception {
            Some((class, reason)) => (sim_node.atoms.resolve(class), reason),
            None => (Some("exit".to_owned()), done.exit_reason),
        };
        Err(TestVmError::Raised {
            class: class.unwrap_or_else(|| "error".to_owned()),
            reason: reason
                .as_atom()
                .and_then(|id| sim_node.atoms.resolve(id))
                .unwrap_or_else(|| {
                    decode_from_detached_for_node::<EtfTerm>(
                        &reason,
                        &sim_node.atoms,
                        Some(&self.resources),
                        &sim_node.code_server,
                    )
                    .map(|term| format!("{term:?}"))
                    .unwrap_or_else(|_| format!("{reason:?}"))
                }),
        })
    }

    /// Typed alias for [`SimCluster::call_on`], symmetrical with
    /// [`Vm::call_typed`](crate::Vm::call_typed),
    /// [`LiveVm::call_typed`](crate::LiveVm::call_typed), and
    /// [`SimVm::call_typed`].
    ///
    /// # Errors
    ///
    /// As [`SimCluster::call_on`].
    pub fn call_typed_on<Args, R>(
        &mut self,
        node: &str,
        module: &str,
        function: &str,
        args: Args,
        max_turns: usize,
    ) -> Result<R, TestVmError>
    where
        Args: CallArgs,
        R: for<'a> Decode<'a>,
    {
        self.call_on(node, module, function, args, max_turns)
    }
}

/// A single-threaded VM whose scheduling is fixed by a seed.
///
/// Given the same seed, scheduler count, and `.beam` inputs, process
/// interleavings, pid assignment, and timer wakeups repeat identically on
/// every run. Time is virtual: [`SimVm::advance_timers_to`] moves it without
/// sleeping.
///
/// ```no_run
/// use dreamvm_test::SimVm;
///
/// let mut sim = SimVm::new(4, 0xCAFE);
/// sim.load_beam(&std::fs::read("tests/fixtures/math.beam")?)?;
/// let doubled: i64 = sim.call("math", "double", &[21_i64], 500)?;
/// assert_eq!(doubled, 42);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub struct SimVm {
    sim: CoreSimVm,
    resources: Arc<SharedColdResourceTable>,
}

/// Largest scheduler count the simulation honors.
const MAX_SIM_SCHEDULERS: usize = 1024;

impl SimVm {
    /// Create a VM with `schedulers` simulated schedulers (at least one) and
    /// the scheduling `seed`.
    ///
    /// # Panics
    ///
    /// Panics when `schedulers` exceeds 1024, the most the simulation honors.
    #[must_use]
    pub fn new(schedulers: usize, seed: u64) -> Self {
        assert!(
            schedulers <= MAX_SIM_SCHEDULERS,
            "SimVm supports at most {MAX_SIM_SCHEDULERS} schedulers, got {schedulers}"
        );
        Self {
            sim: CoreSimVm::new(schedulers.max(1), seed),
            resources: Arc::new(SharedColdResourceTable::new()),
        }
    }

    /// Load a `.beam` image, running its `-on_load` hook, and return its module
    /// name.
    ///
    /// # Errors
    ///
    /// [`TestVmError::BeamLoad`] when the image is not a valid module.
    pub fn load_beam(&mut self, bytes: &[u8]) -> Result<Atom, TestVmError> {
        let loaded = self
            .sim
            .load_beam_bytes(bytes)
            .map_err(|error| TestVmError::BeamLoad(format!("{error:?}")))?;
        let name = self
            .sim
            .cluster
            .atoms
            .resolve(loaded.name_atom)
            .ok_or_else(|| TestVmError::BeamLoad("missing loaded module atom".to_owned()))?;
        Ok(name.parse::<Atom>()?)
    }

    /// Read and load a `.beam` file, returning its module name.
    ///
    /// # Errors
    ///
    /// [`TestVmError::BeamRead`] or [`TestVmError::BeamLoad`].
    pub fn load(&mut self, path: impl AsRef<Path>) -> Result<Atom, TestVmError> {
        let bytes = std::fs::read(path).map_err(TestVmError::BeamRead)?;
        self.load_beam(&bytes)
    }

    /// Advance virtual time to `target_ms` and wake expired timers.
    pub fn advance_timers_to(&mut self, target_ms: u64) {
        self.sim.cluster.virtual_ms = self.sim.cluster.virtual_ms.max(target_ms);
        for shard in &mut self.sim.cluster.shards {
            shard.advance_timers_to(target_ms);
        }
    }

    /// Run scheduler turns until no process is runnable or `max_turns` have
    /// run, and return the number of turns taken.
    pub fn run_until_quiescent(&mut self, max_turns: usize) -> usize {
        self.sim.run_until_quiescent(max_turns)
    }

    /// Spawn `module:function(args)`, run up to `max_turns` turns, and decode
    /// the return value as `R`.
    ///
    /// Accepts any [`CallArgs`] argument list: `()`, heterogeneous tuples such
    /// as `("hello", 42_i64)`, or homogeneous slices/arrays/vectors `&[A]`,
    /// `&[A; N]`, `Vec<A>`.
    ///
    /// # Errors
    ///
    /// [`TestVmError::SimDidNotFinish`] when the entry has not returned within
    /// `max_turns`, [`TestVmError::Raised`] when it raised, and
    /// [`TestVmError::Encode`] or [`TestVmError::Decode`] for codec failures.
    pub fn call<Args, R>(
        &mut self,
        module: &str,
        function: &str,
        args: Args,
        max_turns: usize,
    ) -> Result<R, TestVmError>
    where
        Args: CallArgs,
        R: for<'a> Decode<'a>,
    {
        let cluster = &mut self.sim.cluster;
        let args = {
            let mut encoder = DetachedCallArgEncoder {
                atoms: &cluster.atoms,
                resources: &self.resources,
                code_server: &cluster.code_server,
            };
            args.encode_with(&mut encoder)?
        };
        let pid = cluster.spawn_beam_mfa(module, function, &args);
        let _ = self.sim.run_until_quiescent(max_turns);
        let Some(done) = self.sim.cluster.take_completed_record(pid) else {
            self.sim.cluster.abort_call_actor(pid);
            return Err(TestVmError::SimDidNotFinish {
                module: module.to_owned(),
                function: function.to_owned(),
                max_turns,
            });
        };
        let cluster = &self.sim.cluster;
        if let Some(value) = done.normal_return {
            return Ok(decode_from_detached_for_node(
                &value,
                &cluster.atoms,
                Some(&self.resources),
                &cluster.code_server,
            )?);
        }
        let (class, reason) = match done.uncaught_exception {
            Some((class, reason)) => (cluster.atoms.resolve(class), reason),
            None => (Some("exit".to_owned()), done.exit_reason),
        };
        Err(TestVmError::Raised {
            class: class.unwrap_or_else(|| "error".to_owned()),
            reason: reason
                .as_atom()
                .and_then(|id| cluster.atoms.resolve(id))
                .unwrap_or_else(|| {
                    decode_from_detached_for_node::<EtfTerm>(
                        &reason,
                        &cluster.atoms,
                        Some(&self.resources),
                        &cluster.code_server,
                    )
                    .map(|term| format!("{term:?}"))
                    .unwrap_or_else(|_| format!("{reason:?}"))
                }),
        })
    }

    /// Typed alias for [`SimVm::call`], symmetrical with
    /// [`Vm::call_typed`](crate::Vm::call_typed),
    /// [`LiveVm::call_typed`](crate::LiveVm::call_typed), and
    /// [`SimCluster::call_typed_on`].
    ///
    /// # Errors
    ///
    /// As [`SimVm::call`].
    pub fn call_typed<Args, R>(
        &mut self,
        module: &str,
        function: &str,
        args: Args,
        max_turns: usize,
    ) -> Result<R, TestVmError>
    where
        Args: CallArgs,
        R: for<'a> Decode<'a>,
    {
        self.call(module, function, args, max_turns)
    }

    /// Run a unit-returning simulated test across `seed_count` deterministic
    /// seeds (replaying each seed twice to catch non-determinism).
    ///
    /// This is the expansion target of `#[dreamvm_test::test(sim, ...)]` on a
    /// `&mut SimVm` function returning `()`.
    ///
    /// # Panics
    ///
    /// Panics when `seed_count` is zero or the scenario panics.
    #[doc(hidden)]
    pub fn boot_test(schedulers: usize, seed_count: usize, mut f: impl FnMut(&mut Self)) {
        let seeds = default_seeds(seed_count);
        assert_deterministic_across_seeds(&seeds, schedulers, |sim| f(sim));
    }

    /// Run a value-returning simulated test across `seed_count` deterministic
    /// seeds, asserting both same-seed replay determinism and cross-seed value
    /// equality.
    ///
    /// This is the expansion target of `#[dreamvm_test::test(sim, ...)]` on a
    /// `&mut SimVm` function returning a non-`Result` value `R: PartialEq + Debug`.
    ///
    /// # Panics
    ///
    /// Panics when `seed_count` is zero or any two runs disagree.
    #[doc(hidden)]
    pub fn boot_test_value<R>(
        schedulers: usize,
        seed_count: usize,
        f: impl FnMut(&mut Self) -> R,
    ) -> R
    where
        R: PartialEq + std::fmt::Debug,
    {
        let seeds = default_seeds(seed_count);
        assert_deterministic_across_seeds(&seeds, schedulers, f)
    }

    /// Run a fallible simulated test across `seed_count` deterministic seeds,
    /// propagating any `Err(e)` immediately and asserting same-seed replay
    /// determinism plus cross-seed equality on `Ok(value)`.
    ///
    /// This is the expansion target of `#[dreamvm_test::test(sim, ...)]` on a
    /// `&mut SimVm` function returning `Result<T, E>`.
    ///
    /// # Errors
    ///
    /// Returns the first `Err(e)` produced by `f`.
    ///
    /// # Panics
    ///
    /// Panics when `seed_count` is zero or any two `Ok` runs disagree.
    #[doc(hidden)]
    pub fn boot_test_result<T, E>(
        schedulers: usize,
        seed_count: usize,
        mut f: impl FnMut(&mut Self) -> Result<T, E>,
    ) -> Result<(), E>
    where
        T: PartialEq + std::fmt::Debug,
        E: std::fmt::Debug,
    {
        let seeds = default_seeds(seed_count);
        let Some((&first, rest)) = seeds.split_first() else {
            panic!("SimVm::boot_test_result needs at least one seed");
        };
        let mut run_twice = |seed: u64| -> Result<T, E> {
            let a = f(&mut Self::new(schedulers, seed))?;
            let b = f(&mut Self::new(schedulers, seed))?;
            assert_eq!(a, b, "same-seed replay diverged for seed {seed:#x}");
            Ok(a)
        };
        let expected = run_twice(first)?;
        for &seed in rest {
            let outcome = run_twice(seed)?;
            assert_eq!(
                outcome, expected,
                "outcome for seed {seed:#x} differed from seed {first:#x}"
            );
        }
        Ok(())
    }
}

fn default_seeds(count: usize) -> Vec<u64> {
    assert!(count > 0, "simulated tests require at least one seed");
    (0..count as u64)
        .map(|i| {
            // SplitMix64 mixing so sequential indices produce well-spread seeds.
            let mut z = i.wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        })
        .collect()
}

/// Run `scenario` twice per seed and assert that every run returns the same
/// value; return that value.
///
/// A same-seed mismatch means the scenario is not deterministic. A mismatch
/// between seeds means its outcome depends on scheduling.
///
/// # Panics
///
/// Panics when `seeds` is empty or any two runs disagree.
pub fn assert_deterministic_across_seeds<R, F>(
    seeds: &[u64],
    schedulers: usize,
    mut scenario: F,
) -> R
where
    R: PartialEq + std::fmt::Debug,
    F: FnMut(&mut SimVm) -> R,
{
    let Some((&first, rest)) = seeds.split_first() else {
        panic!("assert_deterministic_across_seeds needs at least one seed");
    };
    let mut run_twice = |seed: u64| {
        let a = scenario(&mut SimVm::new(schedulers, seed));
        let b = scenario(&mut SimVm::new(schedulers, seed));
        assert_eq!(a, b, "same-seed replay diverged for seed {seed:#x}");
        a
    };
    let expected = run_twice(first);
    for &seed in rest {
        let outcome = run_twice(seed);
        assert_eq!(
            outcome, expected,
            "outcome for seed {seed:#x} differed from seed {first:#x}"
        );
    }
    expected
}

/// The number of live instances of resource type `T` in this process.
#[must_use]
pub fn live_resource_count<T: NifResource>() -> usize {
    load_count(T::live_count())
}

/// Assert that exactly `expected` instances of resource type `T` are live.
///
/// # Panics
///
/// Panics when the live count differs.
pub fn assert_resource_live_count<T: NifResource>(expected: usize) {
    let actual = live_resource_count::<T>();
    assert_eq!(
        actual,
        expected,
        "expected {expected} live `{}` resources, observed {actual}",
        std::any::type_name::<T>()
    );
}

/// Run `f` and assert that the live count of resource type `T` changed by
/// `expected_delta`. A delta of `0` checks a scope for leaks.
///
/// # Panics
///
/// Panics when the observed change differs.
pub fn assert_resource_live_delta<T: NifResource, R>(
    expected_delta: isize,
    f: impl FnOnce() -> R,
) -> R {
    let before = live_resource_count::<T>();
    let out = f();
    let after = live_resource_count::<T>();
    let delta = after as isize - before as isize;
    assert_eq!(
        delta,
        expected_delta,
        "expected `{}` live-count change {expected_delta}, observed {delta} (before {before}, after {after})",
        std::any::type_name::<T>()
    );
    out
}

#[cfg(test)]
mod scheduler_cap_tests {
    use super::SimVm;

    #[test]
    #[should_panic(expected = "at most 1024 schedulers")]
    fn refuses_a_scheduler_count_it_would_silently_reduce() {
        let _ = SimVm::new(1025, 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_word::RawWord;
    use erly_symbols::Atom;

    fn assert_no_retained_completed_records(sim: &SimVm) {
        for slot in 0..32_u32 {
            for gen_id in 0..8_u16 {
                let pid = RawWord::pid(slot, gen_id);
                assert!(
                    !sim.sim.cluster.has_completed_record(pid),
                    "SimVm retained a completed record for pid slot={slot} gen={gen_id}"
                );
            }
        }
    }

    #[test]
    fn call_consumes_completed_records_and_retires_abandoned_watches() {
        let mut sim = SimVm::new(1, 0xBEEF);
        let arith_mod = sim
            .load_beam(dreamvm_test_support::fixtures::fixture_bytes("arith"))
            .expect("load arith");
        assert_eq!(arith_mod.as_str(), "arith");
        let fact_mod = sim
            .load_beam(dreamvm_test_support::fixtures::fixture_bytes("factorial"))
            .expect("load factorial");
        assert_eq!(fact_mod.as_str(), "factorial");

        // Normal return (slice, array, and heterogeneous tuple) must consume its completed record.
        let sum: i64 = sim
            .call("arith", "add", [20_i64, 22_i64].as_slice(), 500)
            .expect("arith:add succeeds");
        assert_eq!(sum, 42);
        let sum_tuple: i64 = sim
            .call_typed("arith", "add", (20_i32, 22_i64), 500)
            .expect("arith:add tuple succeeds");
        assert_eq!(sum_tuple, 42);
        assert_no_retained_completed_records(&sim);

        // Raised exception must also consume its completed record.
        let err = sim
            .call::<_, i64>("arith", "div_", (10_i64, 0_i64), 500)
            .expect_err("div by zero raises");
        assert!(matches!(err, TestVmError::Raised { .. }));
        assert_no_retained_completed_records(&sim);

        // Abandoned wait (`SimDidNotFinish`) must retire its watch so a later
        // completion does not publish a stray retained record.
        let unfinished = sim
            .call::<_, i64>("factorial", "fact", (10_i64,), 0)
            .expect_err("zero turns cannot finish factorial:fact(10)");
        assert!(matches!(unfinished, TestVmError::SimDidNotFinish { .. }));
        let _ = sim.run_until_quiescent(500);
        assert_no_retained_completed_records(&sim);
    }

    #[test]
    fn simulated_calls_roundtrip_local_pids() {
        use erly_symbols::Pid;

        let bytes = dreamvm_test_support::fixtures::fixture_bytes("sim_cluster_contract");
        let mut sim = SimVm::new(1, 0xCAFE);
        let module = sim.load_beam(bytes).expect("load identity fixture");
        let module = module.as_str();
        let identity: (Atom, Pid) = sim.call(module, "identity", (), 100).unwrap();
        let (node, pid) = &identity;
        let local = sim.sim.cluster.code_server.local_vm_identity();
        assert_eq!(node.as_str(), local.node_name.as_str());
        assert_eq!(pid.node(), node);
        assert_eq!(pid.creation(), local.creation);
        let roundtrip: (Atom, Pid) = sim.call(module, "echo_pid", (pid,), 100).unwrap();
        assert_eq!(roundtrip, identity);

        let mut cluster = SimCluster::new(&["a", "b"], 1, 0xCAFE);
        cluster
            .load_beam(bytes)
            .expect("load identity fixture on both members");
        let identity: (Atom, Pid) = cluster.call_on("b", module, "identity", (), 100).unwrap();
        let (node, pid) = &identity;
        assert_eq!(node.as_str(), "b@sim");
        assert_eq!(pid.node(), node);
        assert_eq!(
            pid.creation(),
            cluster.inner.nodes[1]
                .code_server
                .local_vm_identity()
                .creation
        );
        let roundtrip: (Atom, Pid) = cluster
            .call_on("b", module, "echo_pid", (pid,), 100)
            .unwrap();
        assert_eq!(roundtrip, identity);
    }

    #[test]
    fn call_on_and_sim_vm_call_consume_completed_records_and_reap_timed_out_calls() {
        let mut cluster = SimCluster::new(&["a"], 1, 0xCAFE);
        let node_out: Atom = cluster
            .call_on("a", "erlang", "node", (), 100)
            .expect("erlang:node/0 on a@sim");
        assert_eq!(node_out.as_str(), "a@sim");
        assert_eq!(
            cluster.inner.nodes[0].result_watch_and_completed_counts(),
            (0, 0),
            "completed call_on record must be consumed rather than retained"
        );

        let err = cluster
            .call_typed_on::<_, Atom>("a", "erlang", "error", (Atom::known("boom"),), 100)
            .expect_err("erlang:error(boom) raises");
        assert!(matches!(err, TestVmError::Raised { ref class, .. } if class == "error"));
        assert_eq!(
            cluster.inner.nodes[0].result_watch_and_completed_counts(),
            (0, 0),
            "raised call_on record must also be consumed"
        );

        let timed_out = cluster
            .call_on::<_, Atom>("a", "erlang", "node", (), 0)
            .expect_err("max_turns = 0 must time out");
        assert!(matches!(
            timed_out,
            TestVmError::SimDidNotFinish { max_turns: 0, .. }
        ));
        assert_eq!(
            cluster.inner.nodes[0].result_watch_and_completed_counts(),
            (0, 0),
            "timed-out call_on must discard its result watch and record"
        );
        assert_eq!(
            cluster.run_until_quiescent(100),
            0,
            "timed-out call_on actor must be reaped before subsequent steps"
        );

        let mut sim = SimVm::new(1, 0xCAFE);
        let sum: i64 = sim
            .call("erlang", "+", [20_i64, 22_i64], 100)
            .expect("erlang:+/2");
        assert_eq!(sum, 42);
        assert_eq!(
            sim.sim.cluster.result_watch_and_completed_counts(),
            (0, 0),
            "SimVm::call must also consume completed records"
        );
        let sim_timeout = sim
            .call::<_, i64>("erlang", "+", (1_i64, 2_i64), 0)
            .expect_err("SimVm::call max_turns = 0");
        assert!(matches!(
            sim_timeout,
            TestVmError::SimDidNotFinish { max_turns: 0, .. }
        ));
        assert_eq!(sim.sim.cluster.result_watch_and_completed_counts(), (0, 0));
        assert_eq!(sim.run_until_quiescent(100), 0);
    }
}
