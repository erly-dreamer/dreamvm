//! Safe source-free term construction and bounded session advancement.
//!
//! Shared placement data and destination root binding remain in the parent
//! storage kernel, together with its checked readers, writers and installation.
//! This module publishes no process word or destination authority.

#![forbid(unsafe_code)]

use super::*;

#[cfg(any(test, feature = "map-census-consumer"))]
mod map_census_consumer;
#[cfg(feature = "map-census-consumer")]
#[doc(hidden)]
pub use map_census_consumer::run_map_census_consumer;

impl PreparedTermBuildCohortPlan {
    /// Enter the existing canonical graph installer with cohort metadata intact.
    /// Only cohort completion may consume the returned plan's result.
    #[doc(hidden)]
    pub fn into_transaction_plan(self) -> PreparedTermBuildPlan {
        self.0
    }

    /// Build ordered results with the same branded builder and source roots.
    ///
    /// # Errors
    /// Returns the ordinary graph, allocation, or result-selection rejection.
    pub fn build(
        local_root_count: usize,
        build: impl for<'build> FnOnce(
            &mut TermBuilder<'build>,
            TermBuildRootCohort<'build>,
        ) -> Result<(), RegionSetTermBuildRejection>,
    ) -> Result<Self, RegionSetTermBuildRejection> {
        let mut builder = TermBuilder::new(local_root_count);
        build(
            &mut builder,
            TermBuildRootCohort {
                len: local_root_count,
                _brand: PhantomData,
            },
        )?;
        if !builder.has_cohort_outputs() {
            return Err(RegionSetTermBuildRejection::ResultSelection);
        }
        builder.prepare().map(Self)
    }
}

impl PreparedTermBuildPlanTransfer {
    /// Restore the original recipe without allocating or qualifying source roots.
    pub fn restore(self) -> PreparedTermBuildPlan {
        PreparedTermBuildPlan { recipe: self.recipe, _thread_bound: PhantomData }
    }
}

impl<'build> TermBuilder<'build> {
    pub(super) fn seeded_active_writable_binary(
        &mut self,
        descriptor: ResidentBinaryLeaseDescriptor,
        bit_len: u64,
        source: TermBuildBinarySource,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.seeded_active_writable_binary(descriptor, bit_len, source)
    }

    pub(super) fn new(local_root_count: usize) -> Self {
        let allocator = capture_allocator();
        let state = if local_root_count == 0 {
            TermBuilderState::Empty { allocator, local_root_count }
        } else {
            TermBuilderState::Graph(GraphTermBuilder::new_in(local_root_count, allocator))
        };
        Self { state }
    }

    fn ensure_graph(&mut self) -> Result<&mut GraphTermBuilder<'build>, RegionSetTermBuildRejection> {
        if !matches!(self.state, TermBuilderState::Graph(_)) {
            let (allocator, local_root_count, cold) = match &self.state {
                TermBuilderState::Empty { allocator, local_root_count } => (allocator.clone(), *local_root_count, false),
                TermBuilderState::Leaf { plan, .. } => (plan.allocator.clone(), plan.local_root_count, matches!(plan.leaf, TermBuildLeaf::Cold(_))),
                TermBuilderState::Graph(_) => unreachable!(),
            };
            let mut graph = GraphTermBuilder::new_in(local_root_count, allocator);
            if matches!(self.state, TermBuilderState::Leaf { .. }) {
                graph.values.try_reserve(1).map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                if cold {
                    graph.nodes.try_reserve(1).map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                }
            }
            if let TermBuilderState::Leaf { plan, selected } = core::mem::replace(&mut self.state, TermBuilderState::Graph(graph)) {
                let TermBuilderState::Graph(graph) = &mut self.state else { unreachable!() };
                let value = match plan.leaf {
                    TermBuildLeaf::Small(value) => TermBuildValue::Small(value),
                    TermBuildLeaf::Atom(atom) => TermBuildValue::Atom(atom),
                    TermBuildLeaf::Nil => TermBuildValue::Nil,
                    TermBuildLeaf::EmptyTuple => TermBuildValue::EmptyTuple,
                    TermBuildLeaf::Cold(leaf) => { graph.nodes.push(leaf.into_node()); TermBuildValue::Node(0) }
                };
                graph.values.push(value);
                graph.root = selected.then_some(0);
            }
        }
        let TermBuilderState::Graph(graph) = &mut self.state else { unreachable!() };
        Ok(graph)
    }

    fn stage_leaf(&mut self, leaf: TermBuildLeaf) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if let TermBuilderState::Empty { allocator, local_root_count } = &self.state {
            self.state = TermBuilderState::Leaf {
                plan: TermBuildLeafPlan { leaf, allocator: allocator.clone(), local_root_count: *local_root_count },
                selected: false,
            };
            return Ok(BuiltTerm { value: 0, _brand: PhantomData });
        }
        let graph = self.ensure_graph()?;
        match leaf {
            TermBuildLeaf::Small(value) => graph.small(value),
            TermBuildLeaf::Atom(atom) => graph.atom(atom),
            TermBuildLeaf::Nil => graph.nil(),
            TermBuildLeaf::EmptyTuple => graph.push_value(TermBuildValue::EmptyTuple),
            TermBuildLeaf::Cold(leaf) => {
                graph.nodes.try_reserve(1).map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                graph.values.try_reserve(1).map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                let node = graph.nodes.len();
                graph.nodes.push(leaf.into_node());
                graph.push_value(TermBuildValue::Node(node))
            }
        }
    }

    pub(super) fn prepare(self) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        match self.state {
            TermBuilderState::Leaf { plan, selected: true } => {
                if let TermBuildLeaf::Cold(leaf) = &plan.leaf { leaf.allocation_words()?; }
                Ok(PreparedTermBuildPlan { recipe: TermBuildPlanRecipe::Leaf(plan), _thread_bound: PhantomData })
            }
            TermBuilderState::Graph(graph) => graph.prepare(),
            _ => Err(RegionSetTermBuildRejection::ResultSelection),
        }
    }

    pub(super) fn has_cohort_outputs(&self) -> bool {
        matches!(&self.state, TermBuilderState::Graph(graph) if graph.cohort_outputs.is_some())
    }

    /// Admit one context-supplied resident root as a child of this build.
    ///
    /// The opaque handle names only the exact continuation-local cohort. The
    /// scheduler maps it to the complete inventory before heap mutation; no
    /// global ordinal or execution word is exposed here.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when the handle is outside this local cohort
    /// or the semantic-plan value table cannot grow.
    pub fn existing(
        &mut self,
        root: TermBuildRoot<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.existing(root)
    }

    /// Stage one signed small immediate.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when `value` is outside the signed i60 range
    /// or the semantic-plan value table cannot grow.
    pub fn small(&mut self, value: i64) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        ExecutionWord::small(value).map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        self.stage_leaf(TermBuildLeaf::Small(value))
    }

    /// Stage one canonical atom without destination admission.
    ///
    /// The scheduler resolves this identity through the exact destination atom
    /// authority before it permits heap or root mutation.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when the semantic-plan value table cannot
    /// grow.
    pub fn atom(&mut self, atom: Atom) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.stage_leaf(TermBuildLeaf::Atom(atom))
    }

    /// Stage canonical nil.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when the semantic-plan value table cannot
    /// grow.
    pub fn nil(&mut self) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.stage_leaf(TermBuildLeaf::Nil)
    }

    /// Stage one canonical ordinary reference identity.
    ///
    /// The identity keeps its canonical `erly-symbols` value and either its
    /// exact VM domain or external node-incarnation lease. A local identity is
    /// qualified against the destination VM before candidate allocation.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when exact node or value storage cannot be
    /// allocated. A foreign local identity rejects later at destination
    /// installation without mutating the owner or its complete root cohort.
    pub fn reference(
        &mut self,
        identity: Ref,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.stage_leaf(TermBuildLeaf::Cold(TermBuildColdLeaf::Ref { identity }))
    }

    /// Stage one payload-bearing magic reference.
    ///
    /// The move-only payload remains inside the prepared build until the
    /// destination RegionSet installs its exact resident descriptor. This is
    /// intended for purpose-bound VM facilities which mint a private magic
    /// reference before publishing the directory entry that makes it live.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when node or value storage cannot grow. A
    /// foreign local identity rejects later at destination installation
    /// without consuming the prepared build or mutating the destination.
    pub fn magic_reference(
        &mut self,
        identity: Ref,
        payload: MagicPayload,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.stage_leaf(TermBuildLeaf::Cold(TermBuildColdLeaf::MagicRef {
            descriptor: Some(ContainedMagicRefDescriptor::new(identity, payload)),
        }))
    }

    /// Stage one canonical port identity.
    ///
    /// The identity keeps its canonical `erly-symbols` value and either its
    /// exact VM domain or external node-incarnation lease. A local identity is
    /// qualified against the destination VM before candidate allocation.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when exact node or value storage cannot be
    /// allocated. A foreign local identity rejects later at destination
    /// installation without mutating the owner or its complete root cohort.
    pub fn port(
        &mut self,
        identity: Port,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.stage_leaf(TermBuildLeaf::Cold(TermBuildColdLeaf::Port { identity }))
    }

    /// Stage one DREAM-native resource identity.
    ///
    /// The resident descriptor retains the supplied `ResourceRef` allocation
    /// identity. Build, relocation, rollback, and retirement never invoke the
    /// explicit close operation.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when exact node or value storage cannot be
    /// allocated.
    pub fn resource(
        &mut self,
        resource: ResourceRef,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let descriptor = ContainedResourceDescriptor::new(resource);
        #[cfg(test)]
        if take_term_builder_resource_reserve_fault() {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        self.stage_leaf(TermBuildLeaf::Cold(TermBuildColdLeaf::Resource {
            descriptor: Some(descriptor),
        }))
    }

    /// Stage one opaque resource handle as a magic-reference term.
    ///
    /// Built-in OTP resource emulations (`prim_buffer`, `prim_file`, `prim_socket`,
    /// `prim_tty`, `zlib`, and `crypto` cipher/streaming state) format and classify
    /// as BEAM references (`is_reference/1 == true`, `#Ref<0.x.y.z>`), while retaining
    /// their underlying `ResourceRef` payload across local VM references.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when exact node or value storage cannot be
    /// allocated.
    pub fn resource_magic_reference(
        &mut self,
        resource: ResourceRef,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if matches!(self.state, TermBuilderState::Empty { .. }) {
            let identity = Ref::placeholder_for_resource(crate::identity::magic_ref_counter_words(crate::identity::next_ref_counter()));
            let payload = MagicPayload::new(std::sync::Arc::new(resource));
            return self.magic_reference(identity, payload);
        }
        self.ensure_graph()?.resource_magic_reference(resource)
    }

    /// Stage one typed process identity in the resident PID descriptor family.
    ///
    /// External identities retain their exact node-incarnation lease. A local
    /// identity is qualified against the destination VM before candidate
    /// allocation begins.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when exact node or value storage cannot be
    /// allocated. A foreign local identity rejects later at destination
    /// installation without mutating the owner or its complete root cohort.
    pub fn pid(&mut self, identity: Pid) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.stage_leaf(TermBuildLeaf::Cold(TermBuildColdLeaf::Pid { identity }))
    }

    /// Stage one external `fun M:F/A` identity.
    #[doc(hidden)]
    pub fn external_fun(
        &mut self,
        module: Atom,
        function: Atom,
        arity: u32,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.external_fun(module, function, arity)
    }

    /// Stage one wire-decoded local fun with its exact logical identity.
    ///
    /// The descriptor remains value-only. Invocation qualifies the module,
    /// digest, index, and old uniqueness against one callable activated
    /// generation before entering code.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn local_fun(
        &mut self,
        module: Atom,
        creator: Pid,
        arity: u32,
        index: u32,
        old_index: i32,
        old_uniq: u32,
        new_uniq: [u8; 16],
        env: &[BuiltTerm<'build>],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.local_fun(module, creator, arity, index, old_index, old_uniq, new_uniq, env)
    }

    /// Stage one local fun produced by a loaded `make_fun3` instruction.
    ///
    /// Unlike [`Self::local_fun`], this path already has the callable name and
    /// entry label resolved from the exact activated module. Synthetic modules
    /// have no wire digest, so the resolved identity keeps `new_uniq` optional.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn loaded_local_fun(
        &mut self,
        module: Atom,
        function: Atom,
        creator: Pid,
        arity: u32,
        fun_label: u32,
        index: u32,
        old_index: i32,
        old_uniq: u32,
        new_uniq: Option<[u8; 16]>,
        env: &[BuiltTerm<'build>],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.loaded_local_fun(module, function, creator, arity, fun_label, index, old_index, old_uniq, new_uniq, env)
    }

    /// Stage one whole-byte binary from a move-only host payload.
    ///
    /// The payload is consumed into the semantic plan. Values through the B5
    /// 512-bit inline limit become direct inline windows. Larger values retain
    /// one exact young-generation binary lease in the same atomic install.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when the binary exceeds the system bit limit,
    /// accounting overflows, or exact plan storage cannot be allocated.
    pub fn binary(
        &mut self,
        bytes: OwnedBinaryBytes,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.binary(bytes)
    }

    /// Stage one byte window over immutable host backing.
    ///
    /// `prim_buffer:peek_head/1` retains the entire original iovec segment
    /// when its visible head is off-heap. An inline head is copied into its
    /// exact visible extent, as OTP's `enif_ioq_peek_head` does for small
    /// binaries. The large path retains the full backing for
    /// `binary:referenced_byte_size/1` even after front bytes are skipped.
    #[doc(hidden)]
    pub fn shared_binary_window(
        &mut self,
        backing: Arc<[u8]>,
        offset: usize,
        len: usize,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.shared_binary_window(backing, offset, len)
    }

    /// Stage one whole-byte binary backed by an exact native-resource lease.
    ///
    /// The lease remains the resident binary owner. No byte copy or legacy
    /// term is introduced while the selected build is prepared.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when the binary exceeds the system bit
    /// limit, owner admission fails, or exact plan storage cannot grow.
    #[doc(hidden)]
    pub fn native_resource_binary(
        &mut self,
        lease: NativeResourceBinaryLease,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.native_resource_binary(lease)
    }

    /// Stage the empty active-writable accumulator for `bs_init_writable`.
    ///
    /// The resulting direct window is always leased, including at zero
    /// length. Its writer epoch is purpose-bound to the selected binary
    /// construction transaction; ordinary builders cannot mint an active
    /// descriptor from host bytes.
    #[doc(hidden)]
    pub fn active_writable_binary(
        &mut self,
        capacity: usize,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.active_writable_binary(capacity)
    }

    /// Stage one fresh full-extent active writer for selected construction.
    ///
    /// The move-only placeholder already contains any immutable activated
    /// append prefix followed by zeroed unpublished tail bits. All owner
    /// allocation and copying completes while the term build remains
    /// reversible.
    #[doc(hidden)]
    pub fn active_writable_from_placeholder(
        &mut self,
        placeholder: &OwnedBitstringBytes,
        mode: RegionSetWritableAppendMode,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.active_writable_from_placeholder(placeholder, mode)
    }

    /// Stage one exact-capacity temporary writer for an ordinary fresh build.
    ///
    /// The scheduler fills this unpublished owner and retires its writer
    /// authority before destination publication. Exact seeding ensures that
    /// finalization exposes the ordinary result extent rather than append
    /// growth slack.
    #[doc(hidden)]
    pub fn fresh_writable_from_placeholder(
        &mut self,
        placeholder: &OwnedBitstringBytes,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.fresh_writable_from_placeholder(placeholder)
    }

    /// Stage one exact MSB-first bitstring from a move-only host payload.
    ///
    /// Whole-byte values delegate to [`Self::binary`]. Partial values through
    /// the B5 512-bit inline limit become direct bit-binary windows. Larger
    /// values retain one exact young-generation binary lease in the same
    /// atomic install.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when the bitstring exceeds the system limit,
    /// accounting overflows, or exact plan storage cannot be allocated.
    pub fn bitstring(
        &mut self,
        payload: OwnedBitstringBytes,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.bitstring(payload)
    }

    /// Stage an exact immutable binary range.
    ///
    /// Captured source values preserve their backing descriptor. Constructed
    /// ordinary binaries and checked subranges follow the small-binary copy rule.
    ///
    /// # Errors
    /// Returns a typed extent, allocation or owner-admission rejection.
    #[doc(hidden)]
    pub fn retained_binary_range(
        &mut self,
        range: &RetainedBinaryRange,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.retained_binary_range(range)
    }

    /// Stage the current cursor as one resident match-context descriptor.
    #[doc(hidden)]
    pub fn binary_match_context(
        &mut self,
        source: &PreparedResidentBinaryMatchSource,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.binary_match_context(source)
    }

    /// Publish the immutable remaining bits of a qualified match context.
    /// Large windows retain their exact backing without an unbounded repack.
    ///
    /// # Errors
    /// Returns a typed allocation or checked extent rejection.
    #[doc(hidden)]
    pub fn binary_match_tail(
        &mut self,
        source: &PreparedResidentBinaryMatchSource,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.binary_match_tail(source)
    }

    /// Stage a match view over an admitted original binary or match context.
    /// Immutable large windows alias that root's qualified carrier, preserving
    /// their original bit offset. Small extraction uses the pinned copy path.
    /// Other large sources retain their qualified backing descriptor.
    ///
    /// # Errors
    /// Returns a typed allocation, root, or checked extent rejection.
    #[doc(hidden)]
    pub fn binary_match_value_from_root(
        &mut self,
        source_root: TermBuildRoot<'build>,
        source: &PreparedResidentBinaryMatchSource,
        value: &PreparedResidentBinaryMatchValue,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.binary_match_value_from_root(source_root, source, value)
    }

    /// Stage a cursor with its immutable source carrier retained by the root.
    ///
    /// # Errors
    /// Returns a typed allocation, root, or checked extent rejection.
    #[doc(hidden)]
    pub fn binary_match_context_from_root(
        &mut self,
        source_root: TermBuildRoot<'build>,
        source: &PreparedResidentBinaryMatchSource,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.binary_match_context_from_root(source_root, source)
    }

    /// Publish a context tail over its admitted immutable source carrier.
    /// Large tails preserve their exact bit window, including unaligned tails.
    ///
    /// # Errors
    /// Returns a typed allocation, root, or checked extent rejection.
    #[doc(hidden)]
    pub fn binary_match_tail_from_root(
        &mut self,
        source_root: TermBuildRoot<'build>,
        source: &PreparedResidentBinaryMatchSource,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.binary_match_tail_from_root(source_root, source)
    }

    /// Stage one value extracted from the same prepared match source.
    #[doc(hidden)]
    pub fn binary_match_value(
        &mut self,
        source: &PreparedResidentBinaryMatchSource,
        value: &PreparedResidentBinaryMatchValue,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.binary_match_value(source, value)
    }

    /// Stage one exact copied iovec element over its common result buffer.
    ///
    /// OTP's `external.c` returns subbinaries of `result_bin`, including
    /// small windows. This path retains that owner and never substitutes an
    /// inline binary for a copied iovec element.
    #[doc(hidden)]
    pub fn etf_iovec_copied_window(
        &mut self,
        source: &PreparedResidentBinaryMatchSource,
        byte_start: usize,
        byte_len: usize,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.etf_iovec_copied_window(source, byte_start, byte_len)
    }


    fn stage_bigint(
        &mut self,
        value: &NumBigInt,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if let Some(value) = value.to_i64()
            && ExecutionWord::small(value).is_ok()
        {
            return self.small(value);
        }
        let sign = match value.sign() {
            NumBigIntSign::Plus => ResidentBigIntSign::Positive,
            NumBigIntSign::Minus => ResidentBigIntSign::Negative,
            NumBigIntSign::NoSign => return self.small(0),
        };
        let limb_count = value.iter_u64_digits().len();
        let mut limbs = Vec::new();
        limbs
            .try_reserve_exact(limb_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_capacity(&limbs, limb_count) {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        limbs.extend(value.iter_u64_digits());
        let limbs = finish_exact_box(limbs, limb_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if limbs.is_empty() || limbs.last() == Some(&0) {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        self.stage_leaf(TermBuildLeaf::Cold(TermBuildColdLeaf::BigInt { sign, limbs }))
    }

    /// Stage one canonical arbitrary-precision integer.
    ///
    /// Values that fit the execution-word small range are demoted before any
    /// descriptor storage is retained. A boxed value owns one normalized
    /// least-significant-limb-first magnitude and is published only by the
    /// surrounding atomic RegionSet transaction.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when normalized limb counts overflow or exact
    /// plan storage cannot be allocated.
    pub fn bigint(
        &mut self,
        value: NumBigInt,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.stage_bigint(&value)
    }

    /// Stage an exact signed integer from checked, little-endian u64 limbs.
    ///
    /// The caller keeps its scratch buffer across a rejected terminal. This
    /// method copies into the destination plan with fallible admission and
    /// normalizes machine-size values to the canonical scalar representation.
    ///
    /// # Errors
    ///
    /// Returns a build rejection for noncanonical limbs or allocation refusal.
    pub fn integer_from_magnitude(
        &mut self,
        negative: bool,
        limbs: &[u64],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let Some(&highest) = limbs.last() else {
            return self.small(0);
        };
        if highest == 0 {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        if limbs.len() == 1 {
            let magnitude = limbs[0];
            if !negative {
                if let Ok(value) = i64::try_from(magnitude) {
                    return self.signed_integer(value);
                }
            } else if magnitude == 1_u64 << 63 {
                return self.signed_integer(i64::MIN);
            } else if let Ok(value) = i64::try_from(magnitude) {
                return self.signed_integer(-value);
            }
        }
        let mut owned = Vec::new();
        owned
            .try_reserve_exact(limbs.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_capacity(&owned, limbs.len()) {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        owned.extend_from_slice(limbs);
        let limbs = finish_exact_box(owned, limbs.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        self.stage_leaf(TermBuildLeaf::Cold(TermBuildColdLeaf::BigInt {
            sign: if negative {
                ResidentBigIntSign::Negative
            } else {
                ResidentBigIntSign::Positive
            },
            limbs,
        }))
    }

    /// Stage one exact signed machine integer.
    ///
    /// Values in the canonical i60 execution-word range stay inline. Every
    /// other value, including [`i64::MIN`], becomes one normalized resident
    /// bigint descriptor without narrowing or sign reconstruction.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when exact node, magnitude, or value storage
    /// cannot be allocated.
    pub fn signed_integer(
        &mut self,
        value: i64,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if ExecutionWord::small(value).is_ok() {
            return self.small(value);
        }
        let sign = if value.is_negative() {
            ResidentBigIntSign::Negative
        } else {
            ResidentBigIntSign::Positive
        };
        self.stage_scalar_bigint(sign, value.unsigned_abs())
    }

    /// Stage one finite BEAM floating-point value.
    ///
    /// The exact IEEE-754 bits are retained so signed zero preserves BEAM's
    /// exact key identity. Non-finite host values are rejected before the
    /// plan can enter destination resolution.
    ///
    /// # Errors
    ///
    /// Returns a build rejection for NaN or infinity, or when exact plan
    /// storage cannot be allocated.
    pub fn float(&mut self, value: f64) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if !value.is_finite() {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        self.stage_leaf(TermBuildLeaf::Cold(TermBuildColdLeaf::Float {
            bits: value.to_bits(),
        }))
    }

    /// Stage one exact unsigned machine integer.
    ///
    /// Values in the nonnegative i60 execution-word range stay inline. Larger
    /// values, including [`u64::MAX`], become one normalized positive resident
    /// bigint descriptor without narrowing through `i64`.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when exact node, magnitude, or value storage
    /// cannot be allocated.
    pub fn unsigned_integer(
        &mut self,
        value: u64,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if let Ok(value) = i64::try_from(value)
            && ExecutionWord::small(value).is_ok()
        {
            return self.small(value);
        }
        self.stage_scalar_bigint(ResidentBigIntSign::Positive, value)
    }


    fn stage_scalar_bigint(
        &mut self,
        sign: ResidentBigIntSign,
        magnitude: u64,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if magnitude == 0 {
            return self.small(0);
        }
        let mut limbs = Vec::new();
        limbs
            .try_reserve_exact(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_capacity(&limbs, 1) {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        limbs.push(magnitude);
        let limbs =
            finish_exact_box(limbs, 1).map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        self.stage_leaf(TermBuildLeaf::Cold(TermBuildColdLeaf::BigInt { sign, limbs }))
    }

    /// Stage one cons whose children were minted by this builder.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when either child belongs to another builder
    /// or exact node and value storage cannot be allocated.
    pub fn cons(
        &mut self,
        head: BuiltTerm<'build>,
        tail: BuiltTerm<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.cons(head, tail)
    }

    /// Stage one tuple whose fields were minted by this builder.
    ///
    /// An empty slice produces the canonical empty tuple without a destination
    /// object or heap words. It retains ordinary tuple semantics and identity.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when a field belongs to another builder,
    /// tuple geometry overflows, or exact plan storage cannot be allocated.
    pub fn tuple(
        &mut self,
        fields: &[BuiltTerm<'build>],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if fields.is_empty() { return self.stage_leaf(TermBuildLeaf::EmptyTuple); }
        self.ensure_graph()?.tuple(fields)
    }

    /// Stage one tuple from a fixed source slice without an adapter buffer.
    ///
    /// `field` projects each input once, after exact child-storage admission.
    /// Every projected handle must belong to this builder. Input order and
    /// aliases are retained in the ordinary tuple recipe.
    ///
    /// # Errors
    /// Returns the same foreign-handle, geometry and allocation rejections as
    /// [`Self::tuple`], before publishing a tuple node.
    #[doc(hidden)]
    pub fn tuple_projected<T>(
        &mut self,
        fields: &[T],
        field: impl Fn(&T) -> BuiltTerm<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.tuple_projected(fields, field)
    }

    /// Stage one fresh tuple as a shallow copy of an existing tuple root.
    ///
    /// `updates` use zero-based field indices. Every source is resolved before
    /// the destination tuple is published, so a patch may name the register
    /// that will later receive the result. Duplicate indices retain the final
    /// supplied value, matching BEAM's ordered `update_record` continuation
    /// writes. Unchanged fields remain exact shallow references to the source
    /// tuple's children.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when a value belongs to another builder, an
    /// index exceeds `arity`, or exact plan storage cannot be allocated.
    #[doc(hidden)]
    pub fn tuple_update(
        &mut self,
        source: BuiltTerm<'build>,
        arity: usize,
        updates: &[(usize, BuiltTerm<'build>)],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.tuple_update(source, arity, updates)
    }

    /// Stage one native record whose metadata and fields belong to this build.
    #[doc(hidden)]
    pub fn native_record(
        &mut self,
        module: BuiltTerm<'build>,
        name: BuiltTerm<'build>,
        is_exported: bool,
        fields: &[(BuiltTerm<'build>, BuiltTerm<'build>)],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.native_record(module, name, is_exported, fields)
    }

    /// Stage a record that retains its exact original activated definition.
    ///
    /// # Errors
    /// Rejects foreign build handles or refused exact plan storage.
    #[doc(hidden)]
    pub fn native_record_with_definition(
        &mut self,
        module: BuiltTerm<'build>,
        name: BuiltTerm<'build>,
        is_exported: bool,
        fields: &[(BuiltTerm<'build>, BuiltTerm<'build>)],
        definition: BuiltTerm<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.native_record_with_definition(module, name, is_exported, fields, definition)
    }

    /// Stage a fresh native record as a shallow copy of an existing instance.
    ///
    /// Field indices come from one lexical read of the source descriptor.
    /// Every update source is resolved before the copied descriptor publishes;
    /// duplicate indices retain the final supplied value, matching OTP's
    /// ordered native-record update loop.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when a value belongs to another builder, a
    /// field index exceeds the validated source extent, or exact plan storage
    /// cannot be allocated.
    #[doc(hidden)]
    pub fn native_record_update(
        &mut self,
        source: BuiltTerm<'build>,
        module: Atom,
        name: Atom,
        is_exported: bool,
        field_count: usize,
        updates: &[(usize, BuiltTerm<'build>)],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.native_record_update(source, module, name, is_exported, field_count, updates)
    }

    /// Stage one canonical singleton map whose key and value were minted by
    /// this builder.
    ///
    /// A one-pair map has no ordering or duplicate-key ambiguity. It is the
    /// narrow general map constructor needed by EEP-54 `error_info` metadata
    /// and remains part of the enclosing atomic RegionSet transaction.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when either child belongs to another builder
    /// or exact node and value storage cannot be allocated.
    pub fn singleton_map(
        &mut self,
        key: BuiltTerm<'build>,
        value: BuiltTerm<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.singleton_map(key, value)
    }

    /// Stage one canonical map from arbitrary built key-value pairs.
    ///
    /// Keys are ordered by the same exact semantic kernel as resident and
    /// persistent maps. Exact duplicates collapse with the last input value
    /// winning, matching `maps:from_list/1` and the default NIF map encoder.
    /// Stable merge ordering, semantic comparisons, key hashes and route
    /// preparation share the supplied finite work envelope before publication.
    ///
    /// # Errors
    ///
    /// Returns [`RegionSetTermBuildRejection::Capacity`] when the pair,
    /// comparison, semantic-workspace, or representation bound is exhausted.
    /// Existing destination roots cannot be semantic map keys because this
    /// owner-free plan has no authority to observe them; such a key returns
    /// [`RegionSetTermBuildRejection::InvalidBuiltTerm`]. Allocation failure
    /// leaves the builder unchanged.
    pub fn canonical_map(
        &mut self,
        pairs: &[(BuiltTerm<'build>, BuiltTerm<'build>)],
        budget: CanonicalMapBuildBudget,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.canonical_map(pairs, budget)
    }

    /// Stage one canonical map from destination-ordered resident roots.
    ///
    /// The caller must have compared the key roots under this destination's
    /// exact BEAM term order, removed duplicates with the last source value
    /// winning, and retained the complete root cohort through installation.
    /// This constructor performs no owner-free key comparison. Large maps
    /// require closed built keys so their routes can be prepared here. Large
    /// maps containing resident keys use the destination's ordered HAMT
    /// installer, which retains their owner-qualified hashes.
    ///
    /// # Errors
    ///
    /// Returns a capacity or allocation rejection before publication, or an
    /// invalid-built-term rejection when a pair does not belong to this build.
    pub fn canonical_map_from_destination_ordered_roots(
        &mut self,
        pairs: &[(BuiltTerm<'build>, BuiltTerm<'build>)],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.canonical_map_from_destination_ordered_roots(pairs)
    }

    /// Stage one canonical map with strictly ordered canonical atom keys.
    ///
    /// This bounded constructor admits the atom-keyed map family needed by
    /// resident native results. Keys must be unique and already follow the
    /// BEAM total-term order. Validating their canonical identities before
    /// destination resolution preserves unique lexical input. Small-map
    /// preparation reorders the resolved pairs into VM atom-registry order before claiming
    /// [`FlatMapPhysicalOrder::CanonicalAtBuild`], matching loaded and detached
    /// runtime maps without exposing execution words to the caller.
    ///
    /// # Errors
    ///
    /// Returns [`RegionSetTermBuildRejection::FlatMapKeyOrder`] when adjacent
    /// keys are equal or descending. Returns another build rejection when a
    /// value belongs to another builder, geometry overflows, or exact plan
    /// storage cannot be allocated.
    pub fn ordered_atom_map(
        &mut self,
        pairs: &[(Atom, BuiltTerm<'build>)],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.ordered_atom_map(pairs)
    }

    /// Stage an ordered atom map without adapting its input into another Vec.
    ///
    /// The fixed borrowed keys are fully checked for strict canonical order
    /// before any builder mutation or value projection. `value` projects each
    /// source once after exact child-storage admission. Each resulting handle
    /// is qualified before its original key is cloned into the map recipe.
    ///
    /// # Errors
    /// Returns the same key-order, foreign-handle, geometry and allocation
    /// rejections as [`Self::ordered_atom_map`].
    #[doc(hidden)]
    pub fn ordered_atom_map_projected<T>(
        &mut self,
        pairs: &[(Atom, T)],
        value: impl Fn(&T) -> BuiltTerm<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ensure_graph()?.ordered_atom_map_projected(pairs, value)
    }

    /// Select ordered outputs for a canonical cohort plan without a heap tuple.
    /// Only [`PreparedTermBuildCohortPlan::build`] accepts this selection.
    ///
    /// # Errors
    /// Refuses empty, foreign, repeated selection or scratch admission failure.
    #[doc(hidden)]
    pub fn select_cohort_results(
        &mut self,
        values: &[BuiltTerm<'build>],
    ) -> Result<(), RegionSetTermBuildRejection> {
        self.ensure_graph()?.select_cohort_results(values)
    }

    /// Select the sole result installed by this transaction.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when the value belongs to another builder or
    /// a result was already selected.
    pub fn select_result(
        &mut self,
        value: BuiltTerm<'build>,
    ) -> Result<(), RegionSetTermBuildRejection> {
        match &mut self.state {
            TermBuilderState::Leaf { selected, .. } if value.value == 0 => {
                if core::mem::replace(selected, true) { return Err(RegionSetTermBuildRejection::ResultSelection); }
                Ok(())
            }
            TermBuilderState::Graph(graph) => graph.select_result(value),
            _ => Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
        }
    }
}

impl<'build> GraphTermBuilder<'build> {
    pub(super) fn new(local_root_count: usize) -> Self {
        Self::new_in(local_root_count, capture_allocator())
    }

    fn new_in(local_root_count: usize, allocator: OriginAllocator) -> Self {
        let values = BuildVec::new_in(allocator.clone());
        Self {
            local_root_count,
            values,
            map_census: None,
            nodes: BuildVec::new_in(allocator),
            root: None,
            cohort_outputs: None,
            _brand: PhantomData,
            _thread_bound: PhantomData,
        }
    }

    fn prepare_map_census_scratch(&mut self) -> Result<(), RegionSetTermBuildRejection> {
        if self.map_census.is_none() {
            #[cfg(test)]
            if MAP_CENSUS_ALLOCATION_FAULT.with(|armed| armed.replace(false)) {
                return Err(RegionSetTermBuildRejection::Allocation);
            }
            let scratch = ControlBox::try_new_in(
                TermBuildMapCensusScratch::new_like(&self.values),
                self.values.allocator().clone(),
            )
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            self.map_census = Some(scratch);
        }
        Ok(())
    }

    fn push_value(
        &mut self,
        value: TermBuildValue,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.values
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let index = self.values.len();
        self.values.push(value);
        Ok(BuiltTerm {
            value: index,
            _brand: PhantomData,
        })
    }

    fn validate_value(
        &self,
        value: BuiltTerm<'build>,
    ) -> Result<usize, RegionSetTermBuildRejection> {
        self.values
            .get(value.value)
            .map(|_| value.value)
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)
    }

    /// Admit one context-supplied resident root as a child of this build.
    ///
    /// The opaque handle names only the exact continuation-local cohort. The
    /// scheduler maps it to the complete inventory before heap mutation; no
    /// global ordinal or execution word is exposed here.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when the handle is outside this local cohort
    /// or the semantic-plan value table cannot grow.
    pub fn existing(
        &mut self,
        root: TermBuildRoot<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if root.local_ordinal >= self.local_root_count {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        self.push_value(TermBuildValue::ExistingRoot(root.local_ordinal))
    }

    /// Stage one signed small immediate.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when `value` is outside the signed i60 range
    /// or the semantic-plan value table cannot grow.
    pub fn small(&mut self, value: i64) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        ExecutionWord::small(value).map_err(|_| RegionSetTermBuildRejection::Capacity)?;
        self.push_value(TermBuildValue::Small(value))
    }

    /// Stage one canonical atom without destination admission.
    ///
    /// The scheduler resolves this identity through the exact destination atom
    /// authority before it permits heap or root mutation.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when the semantic-plan value table cannot
    /// grow.
    pub fn atom(&mut self, atom: Atom) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.push_value(TermBuildValue::Atom(atom))
    }

    /// Stage canonical nil.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when the semantic-plan value table cannot
    /// grow.
    pub fn nil(&mut self) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.push_value(TermBuildValue::Nil)
    }

    /// Stage one canonical ordinary reference identity.
    ///
    /// The identity keeps its canonical `erly-symbols` value and either its
    /// exact VM domain or external node-incarnation lease. A local identity is
    /// qualified against the destination VM before candidate allocation.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when exact node or value storage cannot be
    /// allocated. A foreign local identity rejects later at destination
    /// installation without mutating the owner or its complete root cohort.
    pub fn reference(
        &mut self,
        identity: Ref,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::Ref { identity });
        self.push_value(TermBuildValue::Node(node))
    }

    /// Stage one payload-bearing magic reference.
    ///
    /// The move-only payload remains inside the prepared build until the
    /// destination RegionSet installs its exact resident descriptor. This is
    /// intended for purpose-bound VM facilities which mint a private magic
    /// reference before publishing the directory entry that makes it live.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when node or value storage cannot grow. A
    /// foreign local identity rejects later at destination installation
    /// without consuming the prepared build or mutating the destination.
    pub fn magic_reference(
        &mut self,
        identity: Ref,
        payload: MagicPayload,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::MagicRef {
            descriptor: Some(ContainedMagicRefDescriptor::new(identity, payload)),
        });
        self.push_value(TermBuildValue::Node(node))
    }

    /// Stage one canonical port identity.
    ///
    /// The identity keeps its canonical `erly-symbols` value and either its
    /// exact VM domain or external node-incarnation lease. A local identity is
    /// qualified against the destination VM before candidate allocation.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when exact node or value storage cannot be
    /// allocated. A foreign local identity rejects later at destination
    /// installation without mutating the owner or its complete root cohort.
    pub fn port(
        &mut self,
        identity: Port,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::Port { identity });
        self.push_value(TermBuildValue::Node(node))
    }

    /// Stage one DREAM-native resource identity.
    ///
    /// The resident descriptor retains the supplied `ResourceRef` allocation
    /// identity. Build, relocation, rollback, and retirement never invoke the
    /// explicit close operation.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when exact node or value storage cannot be
    /// allocated.
    pub fn resource(
        &mut self,
        resource: ResourceRef,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let descriptor = ContainedResourceDescriptor::new(resource);
        #[cfg(test)]
        if take_term_builder_resource_reserve_fault() {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::Resource {
            descriptor: Some(descriptor),
        });
        self.push_value(TermBuildValue::Node(node))
    }

    /// Stage one opaque resource handle as a magic-reference term.
    ///
    /// Built-in OTP resource emulations (`prim_buffer`, `prim_file`, `prim_socket`,
    /// `prim_tty`, `zlib`, and `crypto` cipher/streaming state) format and classify
    /// as BEAM references (`is_reference/1 == true`, `#Ref<0.x.y.z>`), while retaining
    /// their underlying `ResourceRef` payload across local VM references.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when exact node or value storage cannot be
    /// allocated.
    pub fn resource_magic_reference(
        &mut self,
        resource: ResourceRef,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let candidate_words = self
            .nodes
            .iter()
            .find_map(|node| match node {
                TermBuildNode::MagicRef {
                    descriptor: Some(desc),
                } => {
                    let descriptor = desc.get();
                    let existing = descriptor.payload.downcast_ref::<ResourceRef>()?;
                    existing
                        .ptr_eq(&resource)
                        .then(|| descriptor.identity.words())
                }
                _ => None,
            })
            .unwrap_or_else(|| {
                crate::identity::magic_ref_counter_words(crate::identity::next_ref_counter())
            });
        let identity = Ref::placeholder_for_resource(candidate_words);
        let payload = MagicPayload::new(std::sync::Arc::new(resource));
        self.magic_reference(identity, payload)
    }

    /// Stage one typed process identity in the resident PID descriptor family.
    ///
    /// External identities retain their exact node-incarnation lease. A local
    /// identity is qualified against the destination VM before candidate
    /// allocation begins.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when exact node or value storage cannot be
    /// allocated. A foreign local identity rejects later at destination
    /// installation without mutating the owner or its complete root cohort.
    pub fn pid(&mut self, identity: Pid) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::Pid { identity });
        self.push_value(TermBuildValue::Node(node))
    }

    /// Stage one external `fun M:F/A` identity.
    #[doc(hidden)]
    pub fn external_fun(
        &mut self,
        module: Atom,
        function: Atom,
        arity: u32,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let module = self.atom(module)?;
        let function = self.atom(function)?;
        self.stage_fun(
            module,
            function,
            None,
            &[],
            None,
            arity,
            u32::MAX,
            0,
            0,
            0,
            FunKind::External,
        )
    }

    /// Stage one wire-decoded local fun with its exact logical identity.
    ///
    /// The descriptor remains value-only. Invocation qualifies the module,
    /// digest, index, and old uniqueness against one callable activated
    /// generation before entering code.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn local_fun(
        &mut self,
        module: Atom,
        creator: Pid,
        arity: u32,
        index: u32,
        old_index: i32,
        old_uniq: u32,
        new_uniq: [u8; 16],
        env: &[BuiltTerm<'build>],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if arity > u32::from(u8::MAX) || env.len() > usize::from(u8::MAX) {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        let module = self.atom(module)?;
        let function = module;
        self.stage_fun(
            module,
            function,
            Some(creator),
            env,
            Some(new_uniq),
            arity,
            u32::MAX,
            index,
            old_index,
            old_uniq,
            FunKind::Local,
        )
    }

    /// Stage one local fun produced by a loaded `make_fun3` instruction.
    ///
    /// Unlike [`Self::local_fun`], this path already has the callable name and
    /// entry label resolved from the exact activated module. Synthetic modules
    /// have no wire digest, so the resolved identity keeps `new_uniq` optional.
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn loaded_local_fun(
        &mut self,
        module: Atom,
        function: Atom,
        creator: Pid,
        arity: u32,
        fun_label: u32,
        index: u32,
        old_index: i32,
        old_uniq: u32,
        new_uniq: Option<[u8; 16]>,
        env: &[BuiltTerm<'build>],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if arity > u32::from(u8::MAX) || env.len() > usize::from(u8::MAX) {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        let module = self.atom(module)?;
        let function = self.atom(function)?;
        self.stage_fun(
            module,
            function,
            Some(creator),
            env,
            new_uniq,
            arity,
            fun_label,
            index,
            old_index,
            old_uniq,
            FunKind::Local,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn stage_fun(
        &mut self,
        module: BuiltTerm<'build>,
        function: BuiltTerm<'build>,
        creator: Option<Pid>,
        env: &[BuiltTerm<'build>],
        new_uniq: Option<[u8; 16]>,
        arity: u32,
        fun_label: u32,
        index: u32,
        old_index: i32,
        old_uniq: u32,
        kind: FunKind,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let module = self.validate_value(module)?;
        let function = self.validate_value(function)?;
        let mut children = BuildVec::new_in(self.values.allocator().clone());
        children
            .try_reserve_exact(env.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_build_capacity(&children, env.len()) {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        for child in env.iter().copied() {
            children.push(self.validate_value(child)?);
        }
        let env = finish_exact_build_box(children, env.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::Fun {
            module,
            function,
            creator,
            env,
            new_uniq,
            arity,
            fun_label,
            index,
            old_index,
            old_uniq,
            carrier: FunCarrier::ordinary(kind),
        });
        self.push_value(TermBuildValue::Node(node))
    }

    /// Stage one whole-byte binary from a move-only host payload.
    ///
    /// The payload is consumed into the semantic plan. Values through the B5
    /// 512-bit inline limit become direct inline windows. Larger values retain
    /// one exact young-generation binary lease in the same atomic install.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when the binary exceeds the system bit limit,
    /// accounting overflows, or exact plan storage cannot be allocated.
    pub fn binary(
        &mut self,
        bytes: OwnedBinaryBytes,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let bit_len = u64::try_from(bytes.bytes.len())
            .ok()
            .and_then(|len| len.checked_mul(8))
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if bit_len > BINARY_SYSTEM_LIMIT_BITS {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        self.stage_binary(ObjectKind::Binary, bit_len, bytes)
    }

    /// Stage one byte window over immutable host backing.
    ///
    /// `prim_buffer:peek_head/1` retains the entire original iovec segment
    /// when its visible head is off-heap. An inline head is copied into its
    /// exact visible extent, as OTP's `enif_ioq_peek_head` does for small
    /// binaries. The large path retains the full backing for
    /// `binary:referenced_byte_size/1` even after front bytes are skipped.
    #[doc(hidden)]
    pub fn shared_binary_window(
        &mut self,
        backing: Arc<[u8]>,
        offset: usize,
        len: usize,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let end = offset
            .checked_add(len)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if end > backing.len() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let bit_len = u64::try_from(len)
            .ok()
            .and_then(|len| len.checked_mul(8))
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if bit_len > BINARY_SYSTEM_LIMIT_BITS {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        if bit_len <= BINARY_INLINE_BITS_LIMIT {
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(len)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            bytes.extend_from_slice(&backing[offset..end]);
            return self.binary(OwnedBinaryBytes::from_vec(bytes));
        }
        let bit_start = u64::try_from(offset)
            .ok()
            .and_then(|offset| offset.checked_mul(8))
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let owner = BinaryOwnerLease::try_from_storage(BinaryStorage::ordinary(backing)).map_err(
            |failure| match failure.rejection {
                BinaryOwnerLeaseRejection::BitExtentOverflow
                | BinaryOwnerLeaseRejection::BitExtentLimit => {
                    RegionSetTermBuildRejection::Capacity
                }
                _ => RegionSetTermBuildRejection::OwnerStorageInvariant,
            },
        )?;
        let descriptor = ResidentBinaryLeaseDescriptor::from_validated_owner(
            BinaryLeaseGeneration::Young,
            owner,
        );
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::Binary {
            kind: ObjectKind::Binary,
            bit_start,
            bit_len,
            payload: Some(TermBuildBinaryPayload::Leased(descriptor)),
            source: TermBuildBinarySource::Refc,
        });
        self.push_value(TermBuildValue::Node(node))
    }

    /// Stage one whole-byte binary backed by an exact native-resource lease.
    ///
    /// The lease remains the resident binary owner. No byte copy or legacy
    /// term is introduced while the selected build is prepared.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when the binary exceeds the system bit
    /// limit, owner admission fails, or exact plan storage cannot grow.
    #[doc(hidden)]
    pub fn native_resource_binary(
        &mut self,
        lease: NativeResourceBinaryLease,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let bit_len = u64::try_from(lease.as_slice().len())
            .ok()
            .and_then(|len| len.checked_mul(8))
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if bit_len > BINARY_SYSTEM_LIMIT_BITS {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        let descriptor = ResidentBinaryLeaseDescriptor::try_from_storage(
            BinaryLeaseGeneration::Young,
            BinaryStorage::native_resource(lease),
        )
        .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::Binary {
            kind: ObjectKind::Binary,
            bit_start: 0,
            bit_len,
            payload: Some(TermBuildBinaryPayload::Leased(descriptor)),
            source: TermBuildBinarySource::Refc,
        });
        self.push_value(TermBuildValue::Node(node))
    }

    /// Stage the empty active-writable accumulator for `bs_init_writable`.
    ///
    /// The resulting direct window is always leased, including at zero
    /// length. Its writer epoch is purpose-bound to the selected binary
    /// construction transaction; ordinary builders cannot mint an active
    /// descriptor from host bytes.
    #[doc(hidden)]
    pub fn active_writable_binary(
        &mut self,
        capacity: usize,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let bit_capacity = u64::try_from(capacity)
            .ok()
            .and_then(|bytes| bytes.checked_mul(8))
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if bit_capacity > BINARY_SYSTEM_LIMIT_BITS {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        let descriptor = ResidentBinaryLeaseDescriptor::try_active_writable(capacity)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::Binary {
            kind: ObjectKind::Binary,
            bit_start: 0,
            bit_len: 0,
            payload: Some(TermBuildBinaryPayload::Leased(descriptor)),
            source: TermBuildBinarySource::Refc,
        });
        self.push_value(TermBuildValue::Node(node))
    }

    pub(super) fn seeded_active_writable_binary(
        &mut self,
        descriptor: ResidentBinaryLeaseDescriptor,
        bit_len: u64,
        source: TermBuildBinarySource,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if !descriptor.writable_active
            || descriptor.writable_epoch != 1
            || descriptor.owner.accessible_bit_len() != Some(bit_len)
        {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
        }
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::Binary {
            kind: if bit_len.is_multiple_of(8) {
                ObjectKind::Binary
            } else {
                ObjectKind::BitBinary
            },
            bit_start: 0,
            bit_len,
            payload: Some(TermBuildBinaryPayload::Leased(descriptor)),
            source,
        });
        self.push_value(TermBuildValue::Node(node))
    }

    /// Stage one fresh full-extent active writer for selected construction.
    ///
    /// The move-only placeholder already contains any immutable activated
    /// append prefix followed by zeroed unpublished tail bits. All owner
    /// allocation and copying completes while the term build remains
    /// reversible.
    #[doc(hidden)]
    pub fn active_writable_from_placeholder(
        &mut self,
        placeholder: &OwnedBitstringBytes,
        mode: RegionSetWritableAppendMode,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let bit_len = placeholder.bit_len;
        let owner = BinaryOwnerLease::try_seed_active_writable(
            &[],
            0,
            0,
            &placeholder.bytes,
            bit_len,
            bit_len,
            match mode {
                RegionSetWritableAppendMode::Checked => ActiveWritableSeedCapacity::Checked,
                RegionSetWritableAppendMode::Private => ActiveWritableSeedCapacity::Private,
            },
        )
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let descriptor = ResidentBinaryLeaseDescriptor::from_seeded_active_writable(owner)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        self.seeded_active_writable_binary(descriptor, bit_len, TermBuildBinarySource::Refc)
    }

    /// Stage one exact-capacity temporary writer for an ordinary fresh build.
    ///
    /// The scheduler fills this unpublished owner and retires its writer
    /// authority before destination publication. Exact seeding ensures that
    /// finalization exposes the ordinary result extent rather than append
    /// growth slack.
    #[doc(hidden)]
    pub fn fresh_writable_from_placeholder(
        &mut self,
        placeholder: &OwnedBitstringBytes,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let bit_len = placeholder.bit_len;
        let owner = BinaryOwnerLease::try_seed_active_writable(
            &[],
            0,
            0,
            &placeholder.bytes,
            bit_len,
            bit_len,
            ActiveWritableSeedCapacity::FreshExact,
        )
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let mut descriptor = ResidentBinaryLeaseDescriptor::from_seeded_active_writable(owner)
            .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        if bit_len <= BINARY_INLINE_BITS_LIMIT {
            descriptor.purpose = BinaryLeasePurpose::TemporaryInline;
            descriptor.policy_credited_words = 0;
        }
        self.seeded_active_writable_binary(
            descriptor,
            bit_len,
            TermBuildBinarySource::TemporaryWritable,
        )
    }

    /// Stage one exact MSB-first bitstring from a move-only host payload.
    ///
    /// Whole-byte values delegate to [`Self::binary`]. Partial values through
    /// the B5 512-bit inline limit become direct bit-binary windows. Larger
    /// values retain one exact young-generation binary lease in the same
    /// atomic install.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when the bitstring exceeds the system limit,
    /// accounting overflows, or exact plan storage cannot be allocated.
    pub fn bitstring(
        &mut self,
        payload: OwnedBitstringBytes,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.bitstring_with_source(payload, TermBuildBinarySource::Refc)
    }

    fn bitstring_with_source(
        &mut self,
        payload: OwnedBitstringBytes,
        source: TermBuildBinarySource,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let OwnedBitstringBytes { bytes, bit_len } = payload;
        if bit_len > BINARY_SYSTEM_LIMIT_BITS {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        let kind = if bit_len.is_multiple_of(8) {
            ObjectKind::Binary
        } else {
            ObjectKind::BitBinary
        };
        self.stage_binary_with_source(kind, bit_len, OwnedBinaryBytes::from_vec(bytes), source)
    }

    fn stage_binary(
        &mut self,
        kind: ObjectKind,
        bit_len: u64,
        bytes: OwnedBinaryBytes,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.stage_binary_with_source(kind, bit_len, bytes, TermBuildBinarySource::Refc)
    }

    fn stage_binary_with_source(
        &mut self,
        kind: ObjectKind,
        bit_len: u64,
        bytes: OwnedBinaryBytes,
        source: TermBuildBinarySource,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let payload = if bit_len <= BINARY_INLINE_BITS_LIMIT {
            TermBuildBinaryPayload::Inline(bytes)
        } else {
            let owner = BinaryOwnerLease::try_from_prepared_bytes(bytes.bytes)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            let descriptor = ResidentBinaryLeaseDescriptor::from_validated_owner(
                BinaryLeaseGeneration::Young,
                owner,
            );
            TermBuildBinaryPayload::Leased(descriptor)
        };
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::Binary {
            kind,
            bit_start: 0,
            bit_len,
            payload: Some(payload),
            source,
        });
        self.push_value(TermBuildValue::Node(node))
    }

    /// Stage an exact immutable binary range.
    ///
    /// Captured source values preserve their backing descriptor. Constructed
    /// ordinary binaries and checked subranges follow the small-binary copy rule.
    ///
    /// # Errors
    /// Returns a typed extent, allocation or owner-admission rejection.
    #[doc(hidden)]
    pub fn retained_binary_range(
        &mut self,
        range: &RetainedBinaryRange,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if matches!(range.origin, RetainedBinaryRangeOrigin::Source)
            && let PreparedResidentBinaryMatchBacking::Leased {
                descriptor,
                bit_start,
            } = &range.source.backing
        {
            self.nodes
                .try_reserve(1)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            let bit_start = bit_start
                .checked_add(range.bit_start)
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            let node = self.nodes.len();
            self.nodes.push(TermBuildNode::Binary {
                kind: if range.bit_len.is_multiple_of(8) {
                    ObjectKind::Binary
                } else {
                    ObjectKind::BitBinary
                },
                bit_start,
                bit_len: range.bit_len,
                payload: Some(TermBuildBinaryPayload::Leased(
                    ResidentBinaryLeaseDescriptor::from_validated_owner(
                        BinaryLeaseGeneration::Young,
                        descriptor.owner.clone_exact(),
                    ),
                )),
                source: TermBuildBinarySource::ExtractedSlice,
            });
            return self.push_value(TermBuildValue::Node(node));
        }
        self.stage_binary_match_range(
            &range.source,
            range.bit_start,
            range.bit_len,
            TermBuildBinarySource::ExtractedSlice,
        )
    }

    fn stage_binary_match_range(
        &mut self,
        source: &PreparedResidentBinaryMatchSource,
        bit_start: u64,
        bit_len: u64,
        source_provenance: TermBuildBinarySource,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let end = bit_start
            .checked_add(bit_len)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if end > source.bit_len {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let absolute_start = source
            .backing_bit_start()
            .checked_add(bit_start)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let inline_result = bit_len <= BINARY_INLINE_BITS_LIMIT;
        if matches!(
            source.backing,
            PreparedResidentBinaryMatchBacking::Inline(_)
        ) || inline_result
        {
            let byte_len = usize::try_from(bit_len.div_ceil(8))
                .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(byte_len)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            if !has_exact_capacity(&bytes, byte_len) {
                return Err(RegionSetTermBuildRejection::Allocation);
            }
            bytes.resize(byte_len, 0);
            copy_bits(&mut bytes, 0, source.bytes(), absolute_start, bit_len);
            return self.bitstring_with_source(
                OwnedBitstringBytes::try_from_vec(bytes, bit_len)
                    .map_err(|_| RegionSetTermBuildRejection::OwnerStorageInvariant)?,
                source_provenance,
            );
        }
        let PreparedResidentBinaryMatchBacking::Leased { descriptor, .. } = &source.backing else {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
        };
        let descriptor = ResidentBinaryLeaseDescriptor::from_validated_owner(
            BinaryLeaseGeneration::Young,
            descriptor.owner.clone_exact(),
        );
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::Binary {
            kind: if bit_len.is_multiple_of(8) {
                ObjectKind::Binary
            } else {
                ObjectKind::BitBinary
            },
            bit_start: absolute_start,
            bit_len,
            payload: Some(TermBuildBinaryPayload::Leased(descriptor)),
            source: source_provenance,
        });
        self.push_value(TermBuildValue::Node(node))
    }

    /// Stage the current cursor as one resident match-context descriptor.
    #[doc(hidden)]
    pub fn binary_match_context(
        &mut self,
        source: &PreparedResidentBinaryMatchSource,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let binary =
            self.stage_binary_match_range(source, 0, source.bit_len, TermBuildBinarySource::Refc)?;
        let binary = self.validate_value(binary)?;
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::MatchContext {
            source: binary,
            expected: None,
            bit_position: source.bit_position,
            bit_end: source.bit_end,
        });
        self.push_value(TermBuildValue::Node(node))
    }

    /// Publish the immutable remaining bits of a qualified match context.
    /// Large windows retain their exact backing without an unbounded repack.
    ///
    /// # Errors
    /// Returns a typed allocation or checked extent rejection.
    #[doc(hidden)]
    pub fn binary_match_tail(
        &mut self,
        source: &PreparedResidentBinaryMatchSource,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let bit_len = source.bits_remaining();
        if bit_len <= BINARY_INLINE_BITS_LIMIT {
            return self.stage_binary_match_range(
                source,
                source.bit_position,
                bit_len,
                TermBuildBinarySource::ExtractedSlice,
            );
        }
        let PreparedResidentBinaryMatchBacking::Leased { descriptor, .. } = &source.backing else {
            return Err(RegionSetTermBuildRejection::OwnerStorageInvariant);
        };
        let bit_start = source
            .backing_bit_start()
            .checked_add(source.bit_position)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::Binary {
            kind: if bit_len.is_multiple_of(8) {
                ObjectKind::Binary
            } else {
                ObjectKind::BitBinary
            },
            bit_start,
            bit_len,
            payload: Some(TermBuildBinaryPayload::Leased(
                ResidentBinaryLeaseDescriptor::from_validated_owner(
                    BinaryLeaseGeneration::Young,
                    descriptor.owner.clone_exact(),
                ),
            )),
            source: TermBuildBinarySource::ExtractedSlice,
        });
        self.push_value(TermBuildValue::Node(node))
    }

    /// Stage a match view over an admitted original binary or match context.
    /// Immutable large windows alias that root's qualified carrier, preserving
    /// their original bit offset. Small extraction uses the pinned copy path.
    /// Other large sources retain their qualified backing descriptor.
    ///
    /// # Errors
    /// Returns a typed allocation, root, or checked extent rejection.
    #[doc(hidden)]
    pub fn binary_match_value_from_root(
        &mut self,
        source_root: TermBuildRoot<'build>,
        source: &PreparedResidentBinaryMatchSource,
        value: &PreparedResidentBinaryMatchValue,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let PreparedResidentBinaryMatchValue::Binary { bit_start, bit_len } = value else {
            return self.binary_match_value(source, value);
        };
        if !source.root_alias_eligible || *bit_len <= BINARY_INLINE_BITS_LIMIT {
            return self.stage_binary_match_range(
                source,
                *bit_start,
                *bit_len,
                TermBuildBinarySource::ExtractedSlice,
            );
        }
        self.stage_binary_view(source_root, source, *bit_start, *bit_len, false)
    }

    fn stage_binary_view(
        &mut self,
        source_root: TermBuildRoot<'build>,
        source: &PreparedResidentBinaryMatchSource,
        bit_start: u64,
        bit_len: u64,
        is_match_context_backing: bool,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if bit_start
            .checked_add(bit_len)
            .is_none_or(|end| end > source.bit_len)
        {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let original = self.existing(source_root)?;
        let original = self.validate_value(original)?;
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        let PreparedResidentBinaryMatchBacking::Leased {
            descriptor,
            bit_start: backing_start,
        } = &source.backing
        else {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        };
        self.nodes.push(TermBuildNode::BinaryView {
            expected: BinaryViewSourceExpectation {
                owner: descriptor.owner.clone_exact(),
                bit_start: *backing_start,
                bit_len: source.bit_len,
                context_cursor: source.original_context_cursor,
            },
            source: original,
            kind: if bit_len.is_multiple_of(8) {
                ObjectKind::Binary
            } else {
                ObjectKind::BitBinary
            },
            bit_start,
            bit_len,
            is_match_context_backing,
        });
        self.push_value(TermBuildValue::Node(node))
    }

    /// Stage a cursor with its immutable source carrier retained by the root.
    ///
    /// # Errors
    /// Returns a typed allocation, root, or checked extent rejection.
    #[doc(hidden)]
    pub fn binary_match_context_from_root(
        &mut self,
        source_root: TermBuildRoot<'build>,
        source: &PreparedResidentBinaryMatchSource,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if source.match_area_root {
            let backing = match &source.backing {
                PreparedResidentBinaryMatchBacking::Inline(payload) => {
                    let mut bytes = [0; 64];
                    bytes
                        .get_mut(..payload.bytes.len())
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
                        .copy_from_slice(&payload.bytes);
                    MatchAreaBackingExpectation::Inline(bytes)
                }
                PreparedResidentBinaryMatchBacking::Leased {
                    descriptor,
                    bit_start,
                } => MatchAreaBackingExpectation::Leased {
                    owner: descriptor.owner.clone_exact(),
                    bit_start: *bit_start,
                },
            };
            let original = self.existing(source_root)?;
            let original = self.validate_value(original)?;
            self.nodes
                .try_reserve(1)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            let node = self.nodes.len();
            self.nodes.push(TermBuildNode::MatchContext {
                source: original,
                expected: Some(MatchContextSourceExpectation::Area {
                    bit_len: source.bit_len,
                    context_cursor: source.original_context_cursor,
                    backing,
                }),
                bit_position: source.bit_position,
                bit_end: source.bit_end,
            });
            return self.push_value(TermBuildValue::Node(node));
        }
        if let PreparedResidentBinaryMatchBacking::Inline(payload) = &source.backing {
            let mut bytes = [0; 64];
            let destination = bytes
                .get_mut(..payload.bytes.len())
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            destination.copy_from_slice(&payload.bytes);
            let original = self.existing(source_root)?;
            let original = self.validate_value(original)?;
            self.nodes
                .try_reserve(1)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            let node = self.nodes.len();
            self.nodes.push(TermBuildNode::MatchContext {
                source: original,
                expected: Some(MatchContextSourceExpectation::Inline {
                    bytes,
                    bit_len: source.bit_len,
                    context_cursor: source.original_context_cursor,
                }),
                bit_position: source.bit_position,
                bit_end: source.bit_end,
            });
            return self.push_value(TermBuildValue::Node(node));
        }
        if !source.match_root_eligible {
            return self.binary_match_context(source);
        }
        let (binary, expected) = if source.original_context_cursor.is_some() {
            let PreparedResidentBinaryMatchBacking::Leased {
                descriptor,
                bit_start,
            } = &source.backing
            else {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            };
            let original = self.existing(source_root)?;
            (
                self.validate_value(original)?,
                Some(MatchContextSourceExpectation::Leased(
                    BinaryViewSourceExpectation {
                        owner: descriptor.owner.clone_exact(),
                        bit_start: *bit_start,
                        bit_len: source.bit_len,
                        context_cursor: source.original_context_cursor,
                    },
                )),
            )
        } else {
            let binary = self.stage_binary_view(source_root, source, 0, source.bit_len, true)?;
            (self.validate_value(binary)?, None)
        };
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::MatchContext {
            source: binary,
            expected,
            bit_position: source.bit_position,
            bit_end: source.bit_end,
        });
        self.push_value(TermBuildValue::Node(node))
    }

    /// Publish a context tail over its admitted immutable source carrier.
    /// Large tails preserve their exact bit window, including unaligned tails.
    ///
    /// # Errors
    /// Returns a typed allocation, root, or checked extent rejection.
    #[doc(hidden)]
    pub fn binary_match_tail_from_root(
        &mut self,
        source_root: TermBuildRoot<'build>,
        source: &PreparedResidentBinaryMatchSource,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if source.root_alias_eligible && source.bits_remaining() > BINARY_INLINE_BITS_LIMIT {
            self.stage_binary_view(
                source_root,
                source,
                source.bit_position,
                source.bits_remaining(),
                false,
            )
        } else {
            self.binary_match_tail(source)
        }
    }

    /// Stage one value extracted from the same prepared match source.
    #[doc(hidden)]
    pub fn binary_match_value(
        &mut self,
        source: &PreparedResidentBinaryMatchSource,
        value: &PreparedResidentBinaryMatchValue,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        match value {
            PreparedResidentBinaryMatchValue::Small(value) => self.small(*value),
            PreparedResidentBinaryMatchValue::Integer(value) => self.stage_bigint(value),
            PreparedResidentBinaryMatchValue::Float(value) => self.float(*value),
            PreparedResidentBinaryMatchValue::Binary { bit_start, bit_len } => self
                .stage_binary_match_range(
                    source,
                    *bit_start,
                    *bit_len,
                    TermBuildBinarySource::ExtractedSlice,
                ),
        }
    }

    /// Stage one exact copied iovec element over its common result buffer.
    ///
    /// OTP's `external.c` returns subbinaries of `result_bin`, including
    /// small windows. This path retains that owner and never substitutes an
    /// inline binary for a copied iovec element.
    #[doc(hidden)]
    pub fn etf_iovec_copied_window(
        &mut self,
        source: &PreparedResidentBinaryMatchSource,
        byte_start: usize,
        byte_len: usize,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let bit_start = u64::try_from(byte_start)
            .ok()
            .and_then(|start| start.checked_mul(8))
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let bit_len = u64::try_from(byte_len)
            .ok()
            .and_then(|len| len.checked_mul(8))
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let end = bit_start
            .checked_add(bit_len)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if end > source.bit_len {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let PreparedResidentBinaryMatchBacking::Leased {
            descriptor,
            bit_start: backing_start,
        } = &source.backing
        else {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        };
        if !descriptor.owner.is_iovec_copied() || *backing_start != 0 {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::Binary {
            kind: ObjectKind::Binary,
            bit_start,
            bit_len,
            payload: Some(TermBuildBinaryPayload::Leased(
                ResidentBinaryLeaseDescriptor::from_validated_owner(
                    BinaryLeaseGeneration::Young,
                    descriptor.owner.clone_exact(),
                ),
            )),
            source: TermBuildBinarySource::ExtractedSlice,
        });
        self.push_value(TermBuildValue::Node(node))
    }

    fn stage_bigint(
        &mut self,
        value: &NumBigInt,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if let Some(value) = value.to_i64()
            && ExecutionWord::small(value).is_ok()
        {
            return self.small(value);
        }
        let sign = match value.sign() {
            NumBigIntSign::Plus => ResidentBigIntSign::Positive,
            NumBigIntSign::Minus => ResidentBigIntSign::Negative,
            NumBigIntSign::NoSign => return self.small(0),
        };
        let limb_count = value.iter_u64_digits().len();
        let mut limbs = Vec::new();
        limbs
            .try_reserve_exact(limb_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_capacity(&limbs, limb_count) {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        limbs.extend(value.iter_u64_digits());
        let limbs = finish_exact_box(limbs, limb_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if limbs.is_empty() || limbs.last() == Some(&0) {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::BigInt { sign, limbs });
        self.push_value(TermBuildValue::Node(node))
    }

    /// Stage one canonical arbitrary-precision integer.
    ///
    /// Values that fit the execution-word small range are demoted before any
    /// descriptor storage is retained. A boxed value owns one normalized
    /// least-significant-limb-first magnitude and is published only by the
    /// surrounding atomic RegionSet transaction.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when normalized limb counts overflow or exact
    /// plan storage cannot be allocated.
    pub fn bigint(
        &mut self,
        value: NumBigInt,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.stage_bigint(&value)
    }

    /// Stage an exact signed integer from checked, little-endian u64 limbs.
    ///
    /// The caller keeps its scratch buffer across a rejected terminal. This
    /// method copies into the destination plan with fallible admission and
    /// normalizes machine-size values to the canonical scalar representation.
    ///
    /// # Errors
    ///
    /// Returns a build rejection for noncanonical limbs or allocation refusal.
    pub fn integer_from_magnitude(
        &mut self,
        negative: bool,
        limbs: &[u64],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let Some(&highest) = limbs.last() else {
            return self.small(0);
        };
        if highest == 0 {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        if limbs.len() == 1 {
            let magnitude = limbs[0];
            if !negative {
                if let Ok(value) = i64::try_from(magnitude) {
                    return self.signed_integer(value);
                }
            } else if magnitude == 1_u64 << 63 {
                return self.signed_integer(i64::MIN);
            } else if let Ok(value) = i64::try_from(magnitude) {
                return self.signed_integer(-value);
            }
        }
        let mut owned = Vec::new();
        owned
            .try_reserve_exact(limbs.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_capacity(&owned, limbs.len()) {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        owned.extend_from_slice(limbs);
        let limbs = finish_exact_box(owned, limbs.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::BigInt {
            sign: if negative {
                ResidentBigIntSign::Negative
            } else {
                ResidentBigIntSign::Positive
            },
            limbs,
        });
        self.push_value(TermBuildValue::Node(node))
    }

    /// Stage one exact signed machine integer.
    ///
    /// Values in the canonical i60 execution-word range stay inline. Every
    /// other value, including [`i64::MIN`], becomes one normalized resident
    /// bigint descriptor without narrowing or sign reconstruction.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when exact node, magnitude, or value storage
    /// cannot be allocated.
    pub fn signed_integer(
        &mut self,
        value: i64,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if ExecutionWord::small(value).is_ok() {
            return self.small(value);
        }
        let sign = if value.is_negative() {
            ResidentBigIntSign::Negative
        } else {
            ResidentBigIntSign::Positive
        };
        self.stage_scalar_bigint(sign, value.unsigned_abs())
    }

    /// Stage one finite BEAM floating-point value.
    ///
    /// The exact IEEE-754 bits are retained so signed zero preserves BEAM's
    /// exact key identity. Non-finite host values are rejected before the
    /// plan can enter destination resolution.
    ///
    /// # Errors
    ///
    /// Returns a build rejection for NaN or infinity, or when exact plan
    /// storage cannot be allocated.
    pub fn float(&mut self, value: f64) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if !value.is_finite() {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::Float {
            bits: value.to_bits(),
        });
        self.push_value(TermBuildValue::Node(node))
    }

    /// Stage one exact unsigned machine integer.
    ///
    /// Values in the nonnegative i60 execution-word range stay inline. Larger
    /// values, including [`u64::MAX`], become one normalized positive resident
    /// bigint descriptor without narrowing through `i64`.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when exact node, magnitude, or value storage
    /// cannot be allocated.
    pub fn unsigned_integer(
        &mut self,
        value: u64,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if let Ok(value) = i64::try_from(value)
            && ExecutionWord::small(value).is_ok()
        {
            return self.small(value);
        }
        self.stage_scalar_bigint(ResidentBigIntSign::Positive, value)
    }

    fn stage_scalar_bigint(
        &mut self,
        sign: ResidentBigIntSign,
        magnitude: u64,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if magnitude == 0 {
            return self.small(0);
        }
        let mut limbs = Vec::new();
        limbs
            .try_reserve_exact(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_capacity(&limbs, 1) {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        limbs.push(magnitude);
        let limbs =
            finish_exact_box(limbs, 1).map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::BigInt { sign, limbs });
        self.push_value(TermBuildValue::Node(node))
    }

    /// Stage one cons whose children were minted by this builder.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when either child belongs to another builder
    /// or exact node and value storage cannot be allocated.
    pub fn cons(
        &mut self,
        head: BuiltTerm<'build>,
        tail: BuiltTerm<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let head = self.validate_value(head)?;
        let tail = self.validate_value(tail)?;
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::Cons { head, tail });
        self.push_value(TermBuildValue::Node(node))
    }

    /// Stage one tuple whose fields were minted by this builder.
    ///
    /// An empty slice produces the canonical empty tuple without a destination
    /// object or heap words. It retains ordinary tuple semantics and identity.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when a field belongs to another builder,
    /// tuple geometry overflows, or exact plan storage cannot be allocated.
    pub fn tuple(
        &mut self,
        fields: &[BuiltTerm<'build>],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.tuple_projected(fields, |field| *field)
    }

    /// Stage one tuple from a fixed source slice without an adapter buffer.
    ///
    /// `field` projects each input once, after exact child-storage admission.
    /// Every projected handle must belong to this builder. Input order and
    /// aliases are retained in the ordinary tuple recipe.
    ///
    /// # Errors
    /// Returns the same foreign-handle, geometry and allocation rejections as
    /// [`Self::tuple`], before publishing a tuple node.
    #[doc(hidden)]
    pub fn tuple_projected<T>(
        &mut self,
        fields: &[T],
        field: impl Fn(&T) -> BuiltTerm<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let mut values = BuildVec::new_in(self.values.allocator().clone());
        values
            .try_reserve_exact(fields.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_build_capacity(&values, fields.len()) {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        for source in fields {
            values.push(self.validate_value(field(source))?);
        }
        self.tuple_from_prepared_children(values)
    }

    fn tuple_from_prepared_children(
        &mut self,
        values: BuildVec<usize>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let field_count = values.len();
        if field_count == 0 {
            return self.push_value(TermBuildValue::EmptyTuple);
        }
        let values = finish_exact_build_box(values, field_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::Tuple { fields: values });
        self.push_value(TermBuildValue::Node(node))
    }

    /// Stage one fresh tuple as a shallow copy of an existing tuple root.
    ///
    /// `updates` use zero-based field indices. Every source is resolved before
    /// the destination tuple is published, so a patch may name the register
    /// that will later receive the result. Duplicate indices retain the final
    /// supplied value, matching BEAM's ordered `update_record` continuation
    /// writes. Unchanged fields remain exact shallow references to the source
    /// tuple's children.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when a value belongs to another builder, an
    /// index exceeds `arity`, or exact plan storage cannot be allocated.
    #[doc(hidden)]
    pub fn tuple_update(
        &mut self,
        source: BuiltTerm<'build>,
        arity: usize,
        updates: &[(usize, BuiltTerm<'build>)],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let source = self.validate_value(source)?;
        if !matches!(
            self.values.get(source),
            Some(TermBuildValue::ExistingRoot(_))
        ) {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let mut fields = BuildVec::new_in(self.values.allocator().clone());
        fields
            .try_reserve_exact(arity)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_build_capacity(&fields, arity) {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        fields.resize(arity, None);
        for (index, value) in updates.iter().copied() {
            let value = self.validate_value(value)?;
            if !matches!(
                self.values.get(value),
                Some(TermBuildValue::ExistingRoot(_))
            ) {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let field = fields
                .get_mut(index)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            *field = Some(value);
        }
        let fields = finish_exact_build_box(fields, arity)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes
            .push(TermBuildNode::TupleUpdate { source, fields });
        self.push_value(TermBuildValue::Node(node))
    }

    /// Stage one native record whose metadata and fields belong to this build.
    #[doc(hidden)]
    pub fn native_record(
        &mut self,
        module: BuiltTerm<'build>,
        name: BuiltTerm<'build>,
        is_exported: bool,
        fields: &[(BuiltTerm<'build>, BuiltTerm<'build>)],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.native_record_with_optional_definition(module, name, is_exported, fields, None)
    }

    /// Stage a record that retains its exact original activated definition.
    ///
    /// # Errors
    /// Rejects foreign build handles or refused exact plan storage.
    #[doc(hidden)]
    pub fn native_record_with_definition(
        &mut self,
        module: BuiltTerm<'build>,
        name: BuiltTerm<'build>,
        is_exported: bool,
        fields: &[(BuiltTerm<'build>, BuiltTerm<'build>)],
        definition: BuiltTerm<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.native_record_with_optional_definition(
            module,
            name,
            is_exported,
            fields,
            Some(definition),
        )
    }

    fn native_record_with_optional_definition(
        &mut self,
        module: BuiltTerm<'build>,
        name: BuiltTerm<'build>,
        is_exported: bool,
        fields: &[(BuiltTerm<'build>, BuiltTerm<'build>)],
        definition: Option<BuiltTerm<'build>>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let definition = definition
            .map(|value| self.validate_value(value))
            .transpose()?;
        if definition.is_some_and(|definition| {
            !matches!(
                self.values.get(definition),
                Some(TermBuildValue::ExistingRoot(_))
            )
        }) {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let module = self.validate_value(module)?;
        let name = self.validate_value(name)?;
        let mut field_names = BuildVec::new_in(self.values.allocator().clone());
        let mut field_values = BuildVec::new_in(self.values.allocator().clone());
        field_names
            .try_reserve_exact(fields.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        field_values
            .try_reserve_exact(fields.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_build_capacity(&field_names, fields.len())
            || !has_exact_build_capacity(&field_values, fields.len())
        {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        for (field_name, field_value) in fields.iter().copied() {
            field_names.push(self.validate_value(field_name)?);
            field_values.push(self.validate_value(field_value)?);
        }
        self.native_record_from_prepared_children(
            module,
            name,
            is_exported,
            field_names,
            field_values,
            definition,
        )
    }

    fn native_record_from_prepared_children(
        &mut self,
        module: usize,
        name: usize,
        is_exported: bool,
        field_names: BuildVec<usize>,
        field_values: BuildVec<usize>,
        definition: Option<usize>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let field_count = field_names.len();
        if field_values.len() != field_count {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let definition = match definition {
            Some(definition) => definition,
            None => self.stage_native_record_definition(module, name, is_exported, &field_names)?,
        };
        let mut definition_fields = BuildVec::new_in(self.values.allocator().clone());
        definition_fields
            .try_reserve_exact(field_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for (original, (&name, &value)) in field_names.iter().zip(field_values.iter()).enumerate() {
            definition_fields.push(NativeRecordDefinitionField {
                name,
                value,
                original,
            });
        }
        let definition_fields = finish_exact_build_box(definition_fields, field_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let field_names = finish_exact_build_box(field_names, field_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let fields = finish_exact_build_box(field_values, field_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::NativeRecord {
            definition,
            definition_fields: Some(definition_fields),
            module,
            name,
            is_exported,
            field_names,
            fields,
        });
        self.push_value(TermBuildValue::Node(node))
    }

    fn stage_native_record_definition(
        &mut self,
        module: usize,
        name: usize,
        is_exported: bool,
        names: &[usize],
    ) -> Result<usize, RegionSetTermBuildRejection> {
        let atom = |value| match self.values.get(value) {
            Some(TermBuildValue::Atom(atom)) => Ok(atom),
            _ => Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
        };
        let module_atom = atom(module)?;
        let name_atom = atom(name)?;
        for value in names {
            atom(*value)?;
        }
        let hash = crate::execution_word::native_record_definition_hash(
            module_atom,
            name_atom,
            is_exported,
            names.len(),
            names
                .iter()
                .map(|value| atom(*value).expect("field atoms were validated")),
        )
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let mut order = BuildVec::new_in(self.values.allocator().clone());
        order
            .try_reserve_exact(names.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for ordinal in 0..names.len() {
            let value = self.small(
                i64::try_from(ordinal).map_err(|_| RegionSetTermBuildRejection::Capacity)?,
            )?;
            order.push(value.value);
        }
        let order = self.tuple_from_prepared_children(order)?;
        let hash = self.small(i64::from(hash))?;
        let exported = self.atom(Atom::known(if is_exported { "true" } else { "false" }))?;
        let mut fields = BuildVec::new_in(self.values.allocator().clone());
        fields
            .try_reserve_exact(names.len() + 5)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        fields.extend([order.value, hash.value, module, name, exported.value]);
        fields.extend_from_slice(names);
        Ok(self.tuple_from_prepared_children(fields)?.value)
    }

    /// Stage a fresh native record as a shallow copy of an existing instance.
    ///
    /// Field indices come from one lexical read of the source descriptor.
    /// Every update source is resolved before the copied descriptor publishes;
    /// duplicate indices retain the final supplied value, matching OTP's
    /// ordered native-record update loop.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when a value belongs to another builder, a
    /// field index exceeds the validated source extent, or exact plan storage
    /// cannot be allocated.
    #[doc(hidden)]
    pub fn native_record_update(
        &mut self,
        source: BuiltTerm<'build>,
        module: Atom,
        name: Atom,
        is_exported: bool,
        field_count: usize,
        updates: &[(usize, BuiltTerm<'build>)],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let source = self.validate_value(source)?;
        if !matches!(
            self.values.get(source),
            Some(TermBuildValue::ExistingRoot(_))
        ) {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let module = self.atom(module)?;
        let module = self.validate_value(module)?;
        let name = self.atom(name)?;
        let name = self.validate_value(name)?;
        let mut staged = BuildVec::new_in(self.values.allocator().clone());
        staged
            .try_reserve_exact(updates.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_build_capacity(&staged, updates.len()) {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        for (field, value) in updates.iter().copied() {
            if field >= field_count {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            let value = self.validate_value(value)?;
            if !matches!(
                self.values.get(value),
                Some(TermBuildValue::ExistingRoot(_))
            ) {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            staged.push((field, value));
        }
        let updates = finish_exact_build_box(staged, updates.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::NativeRecordUpdate {
            source,
            module,
            name,
            is_exported,
            field_count,
            updates,
        });
        self.push_value(TermBuildValue::Node(node))
    }

    /// Stage one canonical singleton map whose key and value were minted by
    /// this builder.
    ///
    /// A one-pair map has no ordering or duplicate-key ambiguity. It is the
    /// narrow general map constructor needed by EEP-54 `error_info` metadata
    /// and remains part of the enclosing atomic RegionSet transaction.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when either child belongs to another builder
    /// or exact node and value storage cannot be allocated.
    pub fn singleton_map(
        &mut self,
        key: BuiltTerm<'build>,
        value: BuiltTerm<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let key = self.validate_value(key)?;
        let value = self.validate_value(value)?;
        let mut children = BuildVec::new_in(self.values.allocator().clone());
        children
            .try_reserve_exact(2)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_build_capacity(&children, 2) {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        children.extend([key, value]);
        let children = finish_exact_build_box(children, 2)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(TermBuildNode::FlatMap {
            pair_count: 1,
            children,
        });
        self.push_value(TermBuildValue::Node(node))
    }

    /// Stage one canonical map from arbitrary built key-value pairs.
    ///
    /// Keys are ordered by the same exact semantic kernel as resident and
    /// persistent maps. Exact duplicates collapse with the last input value
    /// winning, matching `maps:from_list/1` and the default NIF map encoder.
    /// Stable merge ordering, semantic comparisons, key hashes and route
    /// preparation share the supplied finite work envelope before publication.
    ///
    /// # Errors
    ///
    /// Returns [`RegionSetTermBuildRejection::Capacity`] when the pair,
    /// comparison, semantic-workspace, or representation bound is exhausted.
    /// Existing destination roots cannot be semantic map keys because this
    /// owner-free plan has no authority to observe them; such a key returns
    /// [`RegionSetTermBuildRejection::InvalidBuiltTerm`]. Allocation failure
    /// leaves the builder unchanged.
    pub fn canonical_map(
        &mut self,
        pairs: &[(BuiltTerm<'build>, BuiltTerm<'build>)],
        budget: CanonicalMapBuildBudget,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let route_work_limit = self.check_canonical_map_budget(pairs, budget)?;

        let mut indices = BuildVec::new_in(self.values.allocator().clone());
        let mut scratch = BuildVec::new_in(self.values.allocator().clone());
        indices
            .try_reserve_exact(pairs.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        scratch
            .try_reserve_exact(pairs.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_build_capacity(&indices, pairs.len())
            || !has_exact_build_capacity(&scratch, pairs.len())
        {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        indices.extend(0..pairs.len());
        scratch.resize(pairs.len(), 0);

        let mut comparisons = 0usize;
        let mut compare = |left: usize, right: usize| {
            if comparisons >= budget.maximum_comparisons {
                return Err(RegionSetTermBuildRejection::Capacity);
            }
            comparisons = comparisons
                .checked_add(1)
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            let left = TermBuildSemanticSource {
                values: &self.values,
                nodes: &self.nodes,
                root: pairs[left].0.value,
            };
            let right = TermBuildSemanticSource {
                values: &self.values,
                nodes: &self.nodes,
                root: pairs[right].0.value,
            };
            let operation = PreparedSemanticOperation::try_prepare_with_limit(
                |_semantic_budget| Ok((left, right)),
                budget.semantic_workspace_bytes,
            )
            .map_err(map_term_build_semantic_rejection)?;
            semantic_compare_prepared_operation(&operation)
                .map(|(order, _work)| order)
                .map_err(map_term_build_semantic_rejection)
        };

        let mut width = 1usize;
        while width < indices.len() {
            let stride = width
                .checked_mul(2)
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            let mut start = 0usize;
            while start < indices.len() {
                let middle = start.saturating_add(width).min(indices.len());
                let end = start.saturating_add(stride).min(indices.len());
                let mut left = start;
                let mut right = middle;
                let mut output = start;
                while left < middle && right < end {
                    let take_left = compare(indices[left], indices[right])? != Ordering::Greater;
                    scratch[output] = if take_left {
                        let selected = indices[left];
                        left += 1;
                        selected
                    } else {
                        let selected = indices[right];
                        right += 1;
                        selected
                    };
                    output += 1;
                }
                while left < middle {
                    scratch[output] = indices[left];
                    left += 1;
                    output += 1;
                }
                while right < end {
                    scratch[output] = indices[right];
                    right += 1;
                    output += 1;
                }
                start = end;
            }
            indices.copy_from_slice(&scratch);
            width = stride;
        }

        let mut read = 0usize;
        let mut write = 0usize;
        while read < indices.len() {
            let mut last = read;
            while last + 1 < indices.len()
                && compare(indices[last], indices[last + 1])? == Ordering::Equal
            {
                last += 1;
            }
            indices[write] = indices[last];
            write += 1;
            read = last + 1;
        }
        indices.truncate(write);

        let child_count = indices
            .len()
            .checked_mul(2)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let mut children = BuildVec::new_in(self.values.allocator().clone());
        children
            .try_reserve_exact(child_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_build_capacity(&children, child_count) {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        for pair in indices {
            children.push(pairs[pair].0.value);
            children.push(pairs[pair].1.value);
        }
        self.canonical_map_from_prepared_children(
            children,
            CanonicalMapBuildBudget {
                maximum_semantic_work: route_work_limit,
                ..budget
            },
        )
    }

    fn check_canonical_map_budget(
        &mut self,
        pairs: &[(BuiltTerm<'build>, BuiltTerm<'build>)],
        budget: CanonicalMapBuildBudget,
    ) -> Result<usize, RegionSetTermBuildRejection> {
        if pairs.len() > budget.maximum_pairs {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        for (key, value) in pairs.iter().copied() {
            self.validate_value(key)?;
            self.validate_value(value)?;
        }

        let comparison_bound = canonical_map_comparison_bound(pairs.len())?;
        if comparison_bound > budget.maximum_comparisons {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        if self.values.len().saturating_add(self.nodes.len()) > budget.maximum_semantic_work {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        if pairs.is_empty() {
            return Self::check_canonical_map_budget_after_source_work(
                0,
                budget,
                CanonicalMapSourceWork {
                    total: 0,
                    largest_key: 0,
                },
            );
        }
        self.prepare_map_census_scratch()?;
        let source_work = canonical_map_semantic_source_work(
            &self.values,
            &self.nodes,
            self.map_census
                .as_deref_mut()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            pairs.iter().map(|(key, _value)| key.value),
            budget.maximum_semantic_work,
        )?;
        Self::check_canonical_map_budget_after_source_work(pairs.len(), budget, source_work)
    }

    fn check_canonical_map_budget_after_source_work(
        pair_count: usize,
        budget: CanonicalMapBuildBudget,
        source_work: CanonicalMapSourceWork,
    ) -> Result<usize, RegionSetTermBuildRejection> {
        if pair_count > budget.maximum_pairs {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        let comparison_bound = canonical_map_comparison_bound(pair_count)?;
        if comparison_bound > budget.maximum_comparisons {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        // One comparison pairs objects of two keys, memoized by pair, so it
        // visits at most the product of those keys' own source work. Overflow
        // of this conservative estimate is not an actual source/work overflow.
        let per_comparison_work = source_work
            .largest_key
            .saturating_mul(source_work.largest_key)
            .max(1);
        let ordering_moves = pair_count
            .checked_mul(if pair_count <= 1 {
                0
            } else {
                usize::BITS as usize - (pair_count - 1).leading_zeros() as usize
            })
            .and_then(|moves| moves.checked_add(pair_count))
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let required_semantic_work = comparison_bound
            .saturating_mul(per_comparison_work)
            .saturating_add(source_work.total)
            .saturating_add(ordering_moves);
        if required_semantic_work > budget.maximum_semantic_work {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        // Hash events and route placement use the unspent finite envelope.
        // MAX keeps the existing saturating-estimate convention.
        Ok(if budget.maximum_semantic_work == usize::MAX {
            usize::MAX
        } else {
            budget.maximum_semantic_work - required_semantic_work
        })
    }

    fn canonical_map_from_prepared_children(
        &mut self,
        children: BuildVec<usize>,
        budget: CanonicalMapBuildBudget,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let child_count = children.len();
        if !child_count.is_multiple_of(2) {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let route = if child_count / 2 > PERSISTENT_FLAT_MAP_LIMIT {
            let mut preparation = TermBuildMapRoutePreparation::new(child_count / 2, budget)?;
            loop {
                if let (Some(route), _) = preparation.advance(self, &children, usize::MAX)? {
                    break Some(route);
                }
            }
        } else {
            None
        };
        self.canonical_map_from_routed_children(children, route)
    }

    fn canonical_map_from_routed_children(
        &mut self,
        children: BuildVec<usize>,
        route: Option<map_allocation::DirectHamtRouteLayout>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let child_count = children.len();
        let children = finish_exact_build_box(children, child_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;

        self.nodes
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        self.values
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let node = self.nodes.len();
        self.nodes.push(match route {
            Some(route) => TermBuildNode::HamtMap { children, route },
            None => TermBuildNode::FlatMap {
                pair_count: child_count / 2,
                children,
            },
        });
        let value = self.values.len();
        self.values.push(TermBuildValue::Node(node));
        Ok(BuiltTerm {
            value,
            _brand: PhantomData,
        })
    }

    /// Stage one canonical map from destination-ordered resident roots.
    ///
    /// The caller must have compared the key roots under this destination's
    /// exact BEAM term order, removed duplicates with the last source value
    /// winning, and retained the complete root cohort through installation.
    /// This constructor performs no owner-free key comparison. Large maps
    /// require closed built keys so their routes can be prepared here. Large
    /// maps containing resident keys use the destination's ordered HAMT
    /// installer, which retains their owner-qualified hashes.
    ///
    /// # Errors
    ///
    /// Returns a capacity or allocation rejection before publication, or an
    /// invalid-built-term rejection when a pair does not belong to this build.
    pub fn canonical_map_from_destination_ordered_roots(
        &mut self,
        pairs: &[(BuiltTerm<'build>, BuiltTerm<'build>)],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let child_count = pairs
            .len()
            .checked_mul(2)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let mut children = BuildVec::new_in(self.values.allocator().clone());
        children
            .try_reserve_exact(child_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_build_capacity(&children, child_count) {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        for (key, value) in pairs.iter().copied() {
            children.push(self.validate_value(key)?);
            children.push(self.validate_value(value)?);
        }
        self.canonical_map_from_prepared_children(
            children,
            CanonicalMapBuildBudget::new(
                usize::MAX,
                usize::MAX,
                usize::MAX,
                MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
            ),
        )
    }

    /// Stage one canonical map with strictly ordered canonical atom keys.
    ///
    /// This bounded constructor admits the atom-keyed map family needed by
    /// resident native results. Keys must be unique and already follow the
    /// BEAM total-term order. Validating their canonical identities before
    /// destination resolution preserves unique lexical input. Small-map
    /// preparation reorders the resolved pairs into VM atom-registry order before claiming
    /// [`FlatMapPhysicalOrder::CanonicalAtBuild`], matching loaded and detached
    /// runtime maps without exposing execution words to the caller.
    ///
    /// # Errors
    ///
    /// Returns [`RegionSetTermBuildRejection::FlatMapKeyOrder`] when adjacent
    /// keys are equal or descending. Returns another build rejection when a
    /// value belongs to another builder, geometry overflows, or exact plan
    /// storage cannot be allocated.
    pub fn ordered_atom_map(
        &mut self,
        pairs: &[(Atom, BuiltTerm<'build>)],
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        self.ordered_atom_map_projected(pairs, |value| *value)
    }

    /// Stage an ordered atom map without adapting its input into another Vec.
    ///
    /// The fixed borrowed keys are fully checked for strict canonical order
    /// before any builder mutation or value projection. `value` projects each
    /// source once after exact child-storage admission. Each resulting handle
    /// is qualified before its original key is cloned into the map recipe.
    ///
    /// # Errors
    /// Returns the same key-order, foreign-handle, geometry and allocation
    /// rejections as [`Self::ordered_atom_map`].
    #[doc(hidden)]
    pub fn ordered_atom_map_projected<T>(
        &mut self,
        pairs: &[(Atom, T)],
        value: impl Fn(&T) -> BuiltTerm<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if pairs.windows(2).any(|pair| pair[0].0 >= pair[1].0) {
            return Err(RegionSetTermBuildRejection::FlatMapKeyOrder);
        }
        let child_count = pairs
            .len()
            .checked_mul(2)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let mut children = BuildVec::new_in(self.values.allocator().clone());
        children
            .try_reserve_exact(child_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_build_capacity(&children, child_count) {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        for (key, source) in pairs {
            let value = self.validate_value(value(source))?;
            self.values
                .try_reserve(1)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            let key_index = self.values.len();
            self.values.push(TermBuildValue::Atom(key.clone()));
            children.push(key_index);
            children.push(value);
        }
        self.canonical_map_from_prepared_children(
            children,
            CanonicalMapBuildBudget::new(
                usize::MAX,
                usize::MAX,
                usize::MAX,
                MAX_SEMANTIC_WORKSPACE_KNOWN_PAYLOAD_BYTES,
            ),
        )
    }

    /// Select ordered outputs for a canonical cohort plan without a heap tuple.
    /// Only [`PreparedTermBuildCohortPlan::build`] accepts this selection.
    ///
    /// # Errors
    /// Refuses empty, foreign, repeated selection or scratch admission failure.
    #[doc(hidden)]
    pub fn select_cohort_results(
        &mut self,
        values: &[BuiltTerm<'build>],
    ) -> Result<(), RegionSetTermBuildRejection> {
        if values.is_empty() || self.root.is_some() || self.cohort_outputs.is_some() {
            return Err(RegionSetTermBuildRejection::ResultSelection);
        }
        let mut indices = BuildVec::new_in(self.values.allocator().clone());
        indices
            .try_reserve_exact(values.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_build_capacity(&indices, values.len()) {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        for value in values {
            indices.push(self.validate_value(*value)?);
        }
        let indices = finish_exact_build_box(indices, values.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        self.root = Some(indices[0]);
        self.cohort_outputs = Some(PreparedTermBuildCohortOutputs { values: indices });
        Ok(())
    }

    /// Select the sole result installed by this transaction.
    ///
    /// # Errors
    ///
    /// Returns a build rejection when the value belongs to another builder or
    /// a result was already selected.
    pub fn select_result(
        &mut self,
        value: BuiltTerm<'build>,
    ) -> Result<(), RegionSetTermBuildRejection> {
        let value = self.validate_value(value)?;
        if self.cohort_outputs.is_some() {
            return Err(RegionSetTermBuildRejection::ResultSelection);
        }
        if self.root.replace(value).is_some() {
            return Err(RegionSetTermBuildRejection::ResultSelection);
        }
        Ok(())
    }

    pub(super) fn prepare(self) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        let root = self
            .root
            .ok_or(RegionSetTermBuildRejection::ResultSelection)?;
        let node_count = self.nodes.len();
        let result_values = self
            .cohort_outputs
            .as_ref()
            .map(|outputs| outputs.values.as_ref())
            .unwrap_or(core::slice::from_ref(&root));
        // A sole childless node needs no reachability worklist when a result
        // selects it. All other graphs use the ordinary bounded tables.
        let selected_leaf = matches!(
            self.nodes.as_slice(),
            [TermBuildNode::Ref { .. }
                | TermBuildNode::MagicRef { .. }
                | TermBuildNode::Port { .. }
                | TermBuildNode::Resource { .. }
                | TermBuildNode::Pid { .. }
                | TermBuildNode::BigInt { .. }
                | TermBuildNode::Float { .. }
                | TermBuildNode::Binary { .. }]
        ) && result_values
            .iter()
            .any(|result| matches!(self.values[*result], TermBuildValue::Node(0)));
        if !selected_leaf {
            let mut marks = BuildVec::new_in(self.values.allocator().clone());
            marks
                .try_reserve_exact(node_count)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            if !has_exact_build_capacity(&marks, node_count) {
                return Err(RegionSetTermBuildRejection::Allocation);
            }
            marks.resize(node_count, 0_u8);
            let mut work = BuildVec::new_in(self.values.allocator().clone());
            work.try_reserve_exact(node_count)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            if !has_exact_build_capacity(&work, node_count) {
                return Err(RegionSetTermBuildRejection::Allocation);
            }
            for result in result_values {
                if let TermBuildValue::Node(node) = &self.values[*result]
                    && marks[*node] == 0
                {
                    marks[*node] = 1;
                    work.push(*node);
                }
            }
            while let Some(node) = work.pop() {
                let mut visit = |value: usize| -> Result<(), RegionSetTermBuildRejection> {
                    let Some(value) = self.values.get(value) else {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    };
                    if let TermBuildValue::Node(child) = value {
                        let child = *child;
                        if child >= node || child >= node_count {
                            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                        }
                        if marks[child] == 0 {
                            marks[child] = 1;
                            work.push(child);
                        }
                    }
                    Ok(())
                };
                match &self.nodes[node] {
                    TermBuildNode::Cons { head, tail } => {
                        visit(*head)?;
                        visit(*tail)?;
                    }
                    TermBuildNode::Tuple { fields } => {
                        for field in fields.iter().copied() {
                            visit(field)?;
                        }
                    }
                    TermBuildNode::TupleUpdate { source, fields } => {
                        visit(*source)?;
                        for field in fields.iter().copied().flatten() {
                            visit(field)?;
                        }
                    }
                    TermBuildNode::Fun {
                        module,
                        function,
                        env,
                        ..
                    } => {
                        visit(*module)?;
                        visit(*function)?;
                        for child in env.iter().copied() {
                            visit(child)?;
                        }
                    }
                    TermBuildNode::NativeRecord {
                        definition,
                        module,
                        name,
                        field_names,
                        fields,
                        ..
                    } => {
                        visit(*definition)?;
                        visit(*module)?;
                        visit(*name)?;
                        for value in field_names.iter().chain(fields.iter()).copied() {
                            visit(value)?;
                        }
                    }
                    TermBuildNode::NativeRecordUpdate {
                        source,
                        module,
                        name,
                        updates,
                        ..
                    } => {
                        visit(*source)?;
                        visit(*module)?;
                        visit(*name)?;
                        for (_, value) in updates.iter().copied() {
                            visit(value)?;
                        }
                    }
                    TermBuildNode::FlatMap { children, .. }
                    | TermBuildNode::HamtMap { children, .. } => {
                        for child in children.iter().copied() {
                            visit(child)?;
                        }
                    }
                    TermBuildNode::Ref { .. }
                    | TermBuildNode::MagicRef { .. }
                    | TermBuildNode::Port { .. }
                    | TermBuildNode::Resource { .. }
                    | TermBuildNode::Pid { .. }
                    | TermBuildNode::BigInt { .. }
                    | TermBuildNode::Float { .. }
                    | TermBuildNode::Binary { .. } => {}
                    TermBuildNode::MatchContext { source, .. }
                    | TermBuildNode::BinaryView { source, .. } => visit(*source)?,
                }
            }
            if marks.contains(&0) {
                return Err(RegionSetTermBuildRejection::UnreachableNode);
            }
        }

        let mut placements = BuildVec::new_in(self.values.allocator().clone());
        placements
            .try_reserve_exact(node_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_build_capacity(&placements, node_count) {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        let mut direct_words = 0usize;
        let mut allocation_words = 0usize;
        let mut cold_descriptors = 0usize;
        let mut young_binary_words = 0usize;
        for node in &self.nodes {
            allocation_words = allocation_words
                .checked_add(node.allocation_words()?)
                .ok_or(RegionSetTermBuildRejection::Capacity)?;
            match node {
                TermBuildNode::Tuple { fields } if fields.is_empty() => {
                    placements.push(TermBuildNodePlacement::EmptyTuple);
                }
                TermBuildNode::TupleUpdate { fields, .. } if fields.is_empty() => {
                    placements.push(TermBuildNodePlacement::EmptyTuple);
                }
                TermBuildNode::Cons { .. } => {
                    placements.push(TermBuildNodePlacement::Direct {
                        offset: direct_words,
                        kind: DirectKind::Cons,
                    });
                    direct_words = direct_words
                        .checked_add(2)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                }
                TermBuildNode::Tuple { fields } => {
                    placements.push(TermBuildNodePlacement::Direct {
                        offset: direct_words,
                        kind: DirectKind::Boxed,
                    });
                    direct_words = direct_words
                        .checked_add(
                            fields
                                .len()
                                .checked_add(1)
                                .ok_or(RegionSetTermBuildRejection::Capacity)?,
                        )
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                }
                TermBuildNode::TupleUpdate { fields, .. } => {
                    placements.push(TermBuildNodePlacement::Direct {
                        offset: direct_words,
                        kind: DirectKind::Boxed,
                    });
                    direct_words = direct_words
                        .checked_add(
                            fields
                                .len()
                                .checked_add(1)
                                .ok_or(RegionSetTermBuildRejection::Capacity)?,
                        )
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                }
                TermBuildNode::Ref { .. }
                | TermBuildNode::MagicRef { .. }
                | TermBuildNode::Port { .. }
                | TermBuildNode::Resource { .. }
                | TermBuildNode::Pid { .. }
                | TermBuildNode::Fun { .. } => {
                    placements.push(TermBuildNodePlacement::Cold {
                        ordinal: cold_descriptors,
                    });
                    cold_descriptors = cold_descriptors
                        .checked_add(1)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                }
                TermBuildNode::BigInt { .. } => {
                    placements.push(TermBuildNodePlacement::Cold {
                        ordinal: cold_descriptors,
                    });
                    cold_descriptors = cold_descriptors
                        .checked_add(1)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                }
                TermBuildNode::Float { .. } => {
                    placements.push(TermBuildNodePlacement::Cold {
                        ordinal: cold_descriptors,
                    });
                    cold_descriptors = cold_descriptors
                        .checked_add(1)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                }
                TermBuildNode::HamtMap { .. } => placements.push(node.selected_seal_placement(
                    &mut direct_words,
                    &mut cold_descriptors,
                    &mut young_binary_words,
                )?),
                TermBuildNode::FlatMap { pair_count, .. } => {
                    placements.push(TermBuildNodePlacement::Direct {
                        offset: direct_words,
                        kind: DirectKind::Boxed,
                    });
                    let map_words = pair_count
                        .checked_add(3)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    let key_tuple_words = if *pair_count == 0 {
                        0
                    } else {
                        pair_count
                            .checked_add(1)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?
                    };
                    direct_words = direct_words
                        .checked_add(map_words)
                        .and_then(|words| words.checked_add(key_tuple_words))
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                }
                TermBuildNode::NativeRecord { .. } | TermBuildNode::NativeRecordUpdate { .. } => {
                    placements.push(TermBuildNodePlacement::Cold {
                        ordinal: cold_descriptors,
                    });
                    cold_descriptors = cold_descriptors
                        .checked_add(1)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                }
                TermBuildNode::BinaryView { .. } => {
                    placements.push(TermBuildNodePlacement::Direct {
                        offset: direct_words,
                        kind: DirectKind::Boxed,
                    });
                    direct_words = direct_words
                        .checked_add(6)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                }
                TermBuildNode::MatchContext { .. } => {
                    placements.push(TermBuildNodePlacement::Cold {
                        ordinal: cold_descriptors,
                    });
                    cold_descriptors = cold_descriptors
                        .checked_add(1)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                }
                TermBuildNode::Binary {
                    payload,
                    source,
                    bit_len,
                    ..
                } => {
                    let payload = payload
                        .as_ref()
                        .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    let lease_ordinal = if payload.is_leased() {
                        let ordinal = cold_descriptors;
                        cold_descriptors = cold_descriptors
                            .checked_add(1)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?;
                        young_binary_words = young_binary_words
                            .checked_add(payload.retained_words())
                            .ok_or(RegionSetTermBuildRejection::Capacity)?;
                        Some(ordinal)
                    } else {
                        None
                    };
                    placements.push(TermBuildNodePlacement::Binary {
                        offset: direct_words,
                        lease_ordinal,
                    });
                    let binary_words = if lease_ordinal.is_some() {
                        if *source == TermBuildBinarySource::TemporaryWritable
                            && *bit_len <= BINARY_INLINE_BITS_LIMIT
                        {
                            fresh_inline_writer_words(*bit_len)
                                .ok_or(RegionSetTermBuildRejection::Capacity)?
                        } else if payload.active_writable_epoch().is_some() {
                            7
                        } else {
                            6
                        }
                    } else {
                        3_usize
                            .checked_add(payload.bytes().len().div_ceil(BEAM_WORD_BYTES))
                            .ok_or(RegionSetTermBuildRejection::Capacity)?
                    };
                    direct_words = direct_words
                        .checked_add(binary_words)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                }
            }
        }
        let node_placements = finish_exact_build_box(placements, node_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let mut starts = BuildVec::new_in(self.values.allocator().clone());
        starts
            .try_reserve_exact(direct_words)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_build_capacity(&starts, direct_words) {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        for node in &self.nodes {
            let (first, words) = match node {
                TermBuildNode::Tuple { fields } if fields.is_empty() => continue,
                TermBuildNode::TupleUpdate { fields, .. } if fields.is_empty() => continue,
                TermBuildNode::Cons { .. } => (DirectStartShape::Cons, 2),
                TermBuildNode::Tuple { fields } => (
                    DirectStartShape::Boxed,
                    fields
                        .len()
                        .checked_add(1)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?,
                ),
                TermBuildNode::TupleUpdate { fields, .. } => (
                    DirectStartShape::Boxed,
                    fields
                        .len()
                        .checked_add(1)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?,
                ),
                TermBuildNode::Ref { .. }
                | TermBuildNode::MagicRef { .. }
                | TermBuildNode::Port { .. }
                | TermBuildNode::Resource { .. }
                | TermBuildNode::Pid { .. }
                | TermBuildNode::Fun { .. } => continue,
                TermBuildNode::BigInt { .. } => continue,
                TermBuildNode::Float { .. } => continue,
                TermBuildNode::HamtMap { route, .. } => {
                    let base = starts.len();
                    starts.resize(
                        base + route.physical_words(),
                        PlannedDirectStart::public(DirectStartShape::Interior),
                    );
                    for start in route.starts() {
                        let shape = if start.shape == FragmentObjectShape::Cons {
                            DirectStartShape::Cons
                        } else {
                            DirectStartShape::Boxed
                        };
                        starts[base + start.offset] = if start.private {
                            PlannedDirectStart::private(shape)
                        } else {
                            PlannedDirectStart::public(shape)
                        };
                    }
                    continue;
                }
                TermBuildNode::FlatMap { pair_count, .. } => {
                    let map_words = pair_count
                        .checked_add(3)
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    let key_tuple_words = if *pair_count == 0 {
                        0
                    } else {
                        pair_count
                            .checked_add(1)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?
                    };
                    starts.push(PlannedDirectStart::public(DirectStartShape::Boxed));
                    starts.extend(core::iter::repeat_n(
                        PlannedDirectStart::public(DirectStartShape::Interior),
                        map_words - 1,
                    ));
                    if key_tuple_words != 0 {
                        starts.push(PlannedDirectStart::public(DirectStartShape::Boxed));
                        starts.extend(core::iter::repeat_n(
                            PlannedDirectStart::public(DirectStartShape::Interior),
                            key_tuple_words - 1,
                        ));
                    }
                    continue;
                }
                TermBuildNode::NativeRecord { .. } | TermBuildNode::NativeRecordUpdate { .. } => {
                    continue;
                }
                TermBuildNode::BinaryView { .. } => (DirectStartShape::Boxed, 6),
                TermBuildNode::MatchContext { .. } => continue,
                TermBuildNode::Binary {
                    payload,
                    source,
                    bit_len,
                    ..
                } => {
                    let payload = payload
                        .as_ref()
                        .ok_or(RegionSetTermBuildRejection::OwnerStorageInvariant)?;
                    let words = if payload.is_leased() {
                        if *source == TermBuildBinarySource::TemporaryWritable
                            && *bit_len <= BINARY_INLINE_BITS_LIMIT
                        {
                            fresh_inline_writer_words(*bit_len)
                                .ok_or(RegionSetTermBuildRejection::Capacity)?
                        } else if payload.active_writable_epoch().is_some() {
                            7
                        } else {
                            6
                        }
                    } else {
                        3_usize
                            .checked_add(payload.bytes().len().div_ceil(BEAM_WORD_BYTES))
                            .ok_or(RegionSetTermBuildRejection::Capacity)?
                    };
                    (DirectStartShape::Boxed, words)
                }
            };
            starts.push(PlannedDirectStart::public(first));
            starts.extend(core::iter::repeat_n(
                PlannedDirectStart::public(DirectStartShape::Interior),
                words - 1,
            ));
        }
        let direct_starts = finish_exact_build_box(starts, direct_words)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        Ok(PreparedTermBuildPlan { recipe: TermBuildPlanRecipe::Graph(GraphTermBuildPlan {
            cohort_outputs: self.cohort_outputs,
            values: self.values,
            nodes: self.nodes,
            root,
            local_root_count: self.local_root_count,
            node_placements,
            direct_starts,
            direct_words,
            allocation_words,
            cold_descriptors,
            young_binary_words,
        }), _thread_bound: PhantomData })
    }
}

/// One portable decoded-graph instruction. Built handles remain inside the
/// term-owned session and never cross a yielding boundary as raw indices.
#[doc(hidden)]
#[allow(missing_docs, reason = "private selected ETF instruction carrier")]
pub enum SelectedTermBuildStep<'a> {
    Nil,
    Small(i64),
    IntegerMagnitude {
        negative: bool,
        limbs: &'a [u64],
    },
    Float(f64),
    Atom(&'a Atom),
    Binary(&'a [u8]),
    BitBinary {
        bytes: &'a [u8],
        bit_len: u64,
    },
    Pid(&'a Pid),
    Port(&'a Port),
    Reference(&'a Ref),
    MagicReference {
        reference: &'a Ref,
        payload: &'a MagicPayload,
    },
    Tuple(usize),
    List(usize),
    Map {
        pair_count: usize,
        budget: CanonicalMapBuildBudget,
    },
    NativeRecord {
        module: &'a Atom,
        name: &'a Atom,
        is_exported: bool,
        field_names: &'a [Atom],
    },
    ExternalFun {
        module: &'a Atom,
        function: &'a Atom,
        arity: u32,
    },
    LocalFun {
        module: &'a Atom,
        creator: &'a Pid,
        arity: u32,
        index: u32,
        old_index: i32,
        old_uniq: u32,
        new_uniq: [u8; 16],
        environment_count: usize,
    },
}

/// Rootless portable build holder for one yielded decoded graph.
///
/// The private builder and its branded handles live in the same owner. A
/// rejected step invalidates this partial holder; the caller retains its
/// immutable recipe and starts a fresh holder on retry.
#[doc(hidden)]
pub struct SelectedTermBuildSession {
    pub(super) builder: GraphTermBuilder<'static>,
    pub(super) stack: BuildVec<BuiltTerm<'static>>,
    pub(super) pending: Option<SelectedTermBuildPending>,
    seal: Option<SelectedTermBuildSeal>,
}

/// Move-only inert custody of one partial selected semantic recipe build.
///
/// Branded handles, pending opcode work, partial sealing, retained backing and
/// their allocation origins move together. No builder operation, term word,
/// heap coordinate or destination authority is exposed. Restoration recovers
/// the original thread-bound session and its private handles without allocation.
/// The caller must retain the same immutable recipe and exact source cohort;
/// destination installation still requires ordinary complete-root admission.
#[doc(hidden)]
#[must_use = "a transferred partial build must restore or retire"]
pub struct SelectedTermBuildSessionTransfer {
    cohort_outputs: Option<PreparedTermBuildCohortOutputs>,
    local_root_count: usize,
    values: BuildVec<TermBuildValue>,
    nodes: BuildVec<TermBuildNode>,
    map_census: Option<ControlBox<TermBuildMapCensusScratch, OriginAllocator>>,
    root: Option<usize>,
    stack: BuildVec<BuiltTerm<'static>>,
    pending: Option<SelectedTermBuildPending>,
    seal: Option<SelectedTermBuildSeal>,
}

const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<SelectedTermBuildSessionTransfer>();
};

impl SelectedTermBuildSessionTransfer {
    /// Restore the same partial recipe and private handles on this thread.
    ///
    /// This move allocates nothing and qualifies no source or destination.
    /// Continue only with the original recipe and source-cohort ordinals.
    #[must_use]
    pub fn restore(self) -> SelectedTermBuildSession {
        let Self {
            cohort_outputs,
            local_root_count,
            values,
            nodes,
            map_census,
            root,
            stack,
            pending,
            seal,
        } = self;
        SelectedTermBuildSession {
            builder: GraphTermBuilder {
                cohort_outputs,
                local_root_count,
                values,
                nodes,
                map_census,
                root,
                _brand: PhantomData,
                _thread_bound: PhantomData,
            },
            stack,
            pending,
            seal,
        }
    }
}

struct SelectedTermBuildSeal {
    root: usize,
    marks: BuildVec<u8>,
    work: BuildVec<SelectedTermBuildSealTask>,
    placements: BuildVec<TermBuildNodePlacement>,
    starts: BuildVec<PlannedDirectStart>,
    direct_words: usize,
    allocation_words: usize,
    cold_descriptors: usize,
    young_binary_words: usize,
    phase: SelectedTermBuildSealPhase,
}

enum SelectedTermBuildSealTask {
    Children { node: usize, next: usize },
}

enum SelectedTermBuildSealPhase {
    Initialize {
        next: usize,
    },
    Traverse,
    CheckMarks {
        next: usize,
    },
    Place {
        next: usize,
    },
    Starts {
        node: usize,
        shape: usize,
        interior: usize,
    },
    Done,
}

impl SelectedTermBuildSeal {
    fn new(
        builder: &GraphTermBuilder<'static>,
        root: usize,
    ) -> Result<Self, RegionSetTermBuildRejection> {
        let node_count = builder.nodes.len();
        let mut marks = BuildVec::new_in(builder.values.allocator().clone());
        let mut work = BuildVec::new_in(builder.values.allocator().clone());
        let mut placements = BuildVec::new_in(builder.values.allocator().clone());
        marks
            .try_reserve_exact(node_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        work.try_reserve_exact(node_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        placements
            .try_reserve_exact(node_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        if !has_exact_build_capacity(&marks, node_count)
            || !has_exact_build_capacity(&work, node_count)
            || !has_exact_build_capacity(&placements, node_count)
        {
            return Err(RegionSetTermBuildRejection::Allocation);
        }
        Ok(Self {
            root,
            marks,
            work,
            placements,
            starts: BuildVec::new_in(builder.values.allocator().clone()),
            direct_words: 0,
            allocation_words: 0,
            cold_descriptors: 0,
            young_binary_words: 0,
            phase: SelectedTermBuildSealPhase::Initialize { next: 0 },
        })
    }

    fn advance(
        &mut self,
        builder: &GraphTermBuilder<'static>,
        budget: usize,
    ) -> Result<(bool, usize), RegionSetTermBuildRejection> {
        let node_count = builder.nodes.len();
        let mut charged = 0usize;
        while charged < budget {
            let phase = std::mem::replace(&mut self.phase, SelectedTermBuildSealPhase::Done);
            match phase {
                SelectedTermBuildSealPhase::Initialize { mut next } => {
                    let take = (node_count - next).min(budget - charged);
                    self.marks.extend(core::iter::repeat_n(0_u8, take));
                    next += take;
                    charged += take;
                    if next < node_count {
                        self.phase = SelectedTermBuildSealPhase::Initialize { next };
                        continue;
                    }
                    if let Some(TermBuildValue::Node(root_node)) = builder.values.get(self.root) {
                        self.marks[*root_node] = 1;
                        self.work
                            .try_reserve(1)
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                        self.work.push(SelectedTermBuildSealTask::Children {
                            node: *root_node,
                            next: 0,
                        });
                    }
                    self.phase = SelectedTermBuildSealPhase::Traverse;
                }
                SelectedTermBuildSealPhase::Traverse => {
                    let Some(SelectedTermBuildSealTask::Children { node, next }) = self.work.pop()
                    else {
                        self.phase = SelectedTermBuildSealPhase::CheckMarks { next: 0 };
                        continue;
                    };
                    let node_ref = builder
                        .nodes
                        .get(node)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let count = node_ref.selected_census_child_count()?;
                    if next < count {
                        let child_value = node_ref.selected_census_child(next);
                        self.work
                            .try_reserve(2)
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                        if next + 1 < count {
                            self.work.push(SelectedTermBuildSealTask::Children {
                                node,
                                next: next + 1,
                            });
                        }
                        if let Some(child_value) = child_value {
                            let child_value = builder
                                .values
                                .get(child_value)
                                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                            if let TermBuildValue::Node(child) = child_value {
                                if *child >= node || *child >= node_count {
                                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                                }
                                if self.marks[*child] == 0 {
                                    self.marks[*child] = 1;
                                    self.work.push(SelectedTermBuildSealTask::Children {
                                        node: *child,
                                        next: 0,
                                    });
                                }
                            }
                        }
                    }
                    self.phase = SelectedTermBuildSealPhase::Traverse;
                    charged += 1;
                }
                SelectedTermBuildSealPhase::CheckMarks { mut next } => {
                    let end = node_count.min(next.saturating_add(budget - charged));
                    if self.marks[next..end].contains(&0) {
                        return Err(RegionSetTermBuildRejection::UnreachableNode);
                    }
                    charged += end - next;
                    next = end;
                    self.phase = if next < node_count {
                        SelectedTermBuildSealPhase::CheckMarks { next }
                    } else {
                        SelectedTermBuildSealPhase::Place { next: 0 }
                    };
                }
                SelectedTermBuildSealPhase::Place { mut next } => {
                    if let Some(node) = builder.nodes.get(next) {
                        self.allocation_words = self
                            .allocation_words
                            .checked_add(node.allocation_words()?)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?;
                        self.placements.push(node.selected_seal_placement(
                            &mut self.direct_words,
                            &mut self.cold_descriptors,
                            &mut self.young_binary_words,
                        )?);
                        next += 1;
                        charged += 1;
                        self.phase = SelectedTermBuildSealPhase::Place { next };
                    } else {
                        self.starts
                            .try_reserve_exact(self.direct_words)
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                        if !has_exact_build_capacity(&self.starts, self.direct_words) {
                            return Err(RegionSetTermBuildRejection::Allocation);
                        }
                        self.phase = SelectedTermBuildSealPhase::Starts {
                            node: 0,
                            shape: 0,
                            interior: 0,
                        };
                    }
                }
                SelectedTermBuildSealPhase::Starts {
                    mut node,
                    mut shape,
                    mut interior,
                } => {
                    if interior != 0 {
                        let take = interior.min(budget - charged);
                        self.starts.extend(core::iter::repeat_n(
                            PlannedDirectStart::public(DirectStartShape::Interior),
                            take,
                        ));
                        interior -= take;
                        charged += take;
                    } else if let Some(TermBuildNode::HamtMap { route, .. }) =
                        builder.nodes.get(node)
                    {
                        let start = route
                            .starts()
                            .get(shape)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        let end = route
                            .starts()
                            .get(shape + 1)
                            .map_or(route.physical_words(), |start| start.offset);
                        let first = if start.shape == FragmentObjectShape::Cons {
                            DirectStartShape::Cons
                        } else {
                            DirectStartShape::Boxed
                        };
                        self.starts.push(if start.private {
                            PlannedDirectStart::private(first)
                        } else {
                            PlannedDirectStart::public(first)
                        });
                        interior = end - start.offset - 1;
                        shape += 1;
                        if shape == route.starts().len() {
                            node += 1;
                            shape = 0;
                        }
                        charged += 1;
                    } else if let Some(selected) = builder.nodes.get(node) {
                        let shapes = selected.selected_seal_direct_shapes()?;
                        let (first, words) = shapes
                            .get(shape)
                            .copied()
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                        if words != 0 {
                            self.starts.push(PlannedDirectStart::public(first));
                            interior = words - 1;
                        }
                        shape += 1;
                        if shape == shapes.len() {
                            node += 1;
                            shape = 0;
                        }
                        charged += 1;
                    } else {
                        if self.starts.len() != self.direct_words {
                            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                        }
                        self.phase = SelectedTermBuildSealPhase::Done;
                        return Ok((true, charged.max(1)));
                    }
                    self.phase = SelectedTermBuildSealPhase::Starts {
                        node,
                        shape,
                        interior,
                    };
                }
                SelectedTermBuildSealPhase::Done => {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
            }
        }
        Ok((false, charged.max(1)))
    }

    fn into_plan(
        self,
        builder: GraphTermBuilder<'static>,
    ) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        if !matches!(self.phase, SelectedTermBuildSealPhase::Done) {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let node_count = builder.nodes.len();
        let node_placements = finish_exact_build_box(self.placements, node_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let direct_starts = finish_exact_build_box(self.starts, self.direct_words)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        Ok(PreparedTermBuildPlan { recipe: TermBuildPlanRecipe::Graph(GraphTermBuildPlan {
            cohort_outputs: builder.cohort_outputs,
            values: builder.values,
            nodes: builder.nodes,
            root: self.root,
            local_root_count: builder.local_root_count,
            node_placements,
            direct_starts,
            direct_words: self.direct_words,
            allocation_words: self.allocation_words,
            cold_descriptors: self.cold_descriptors,
            young_binary_words: self.young_binary_words,
        }), _thread_bound: PhantomData })
    }
}

pub(super) enum SelectedTermBuildPending {
    Binary {
        source_len: usize,
        bit_len: Option<u64>,
        next: usize,
        bytes: Vec<u8>,
    },
    Tuple {
        start: usize,
        next: usize,
        fields: BuildVec<usize>,
    },
    List {
        start: usize,
        next: usize,
        tail: BuiltTerm<'static>,
    },
    Map {
        start: usize,
        next: usize,
        pairs: BuildVec<(BuiltTerm<'static>, BuiltTerm<'static>)>,
    },
    MapCensus(SelectedTermBuildMapCensus),
    MapSort(SelectedTermBuildMapSort),
    NativeRecord {
        start: usize,
        next: usize,
        module: usize,
        name: usize,
        field_names: BuildVec<usize>,
        fields: BuildVec<usize>,
    },
}

#[cfg(test)]
thread_local! {
    static MAP_CENSUS_ALLOCATION_FAULT: Cell<bool> = const { Cell::new(false) };
}

/// Private marks survive sibling maps, but never enter a sealed plan.
/// Every key reserves a fresh stamp; only stamp exhaustion clears old marks.
pub(super) struct TermBuildMapCensusScratch {
    pub(super) seen_values: BuildVec<usize>,
    pub(super) seen_nodes: BuildVec<usize>,
    last_stamp: usize,
    reset_remaining: usize,
}

impl TermBuildMapCensusScratch {
    fn new_like(values: &BuildVec<TermBuildValue>) -> Self {
        Self {
            seen_values: BuildVec::new_in(values.allocator().clone()),
            seen_nodes: BuildVec::new_in(values.allocator().clone()),
            last_stamp: 0,
            reset_remaining: 0,
        }
    }

    pub(super) fn reserve_key_stamps(
        &mut self,
        count: usize,
    ) -> Result<usize, RegionSetTermBuildRejection> {
        let base = self.last_stamp;
        if let Some(last) = base.checked_add(count) {
            self.last_stamp = last;
            return Ok(base);
        }
        // A refused cursor still burns its range. Reset progress belongs to
        // the builder, so replacing that cursor cannot expose old stamps.
        self.reset_remaining = self
            .seen_values
            .len()
            .checked_add(self.seen_nodes.len())
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        self.last_stamp = count;
        Ok(0)
    }

    pub(super) fn initialize_one(
        &mut self,
        values: usize,
        nodes: usize,
    ) -> Result<bool, RegionSetTermBuildRejection> {
        if self.reset_remaining != 0 {
            // Finish clearing the fixed old extents before growing either
            // vector, keeping this flattened boundary stable across refusal.
            self.reset_remaining -= 1;
            let index = self.reset_remaining;
            if index < self.seen_values.len() {
                self.seen_values[index] = 0;
            } else {
                self.seen_nodes[index - self.seen_values.len()] = 0;
            }
        } else if self.seen_values.len() < values {
            self.seen_values
                .try_reserve(1)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            self.seen_values.push(0);
        } else if self.seen_nodes.len() < nodes {
            self.seen_nodes
                .try_reserve(1)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            self.seen_nodes.push(0);
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    pub(super) fn visit(
        marks: &mut BuildVec<usize>,
        index: usize,
        stamp: usize,
    ) -> Result<bool, RegionSetTermBuildRejection> {
        let mark = marks
            .get_mut(index)
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        Ok(core::mem::replace(mark, stamp) != stamp)
    }
}

pub(super) struct SelectedTermBuildMapCensus {
    start: usize,
    budget: CanonicalMapBuildBudget,
    pairs: BuildVec<(BuiltTerm<'static>, BuiltTerm<'static>)>,
    initialization_remaining: usize,
    stamp_base: usize,
    stack: BuildVec<SelectedTermBuildCensusTask>,
    next_root: usize,
    /// Work of the key being walked; folded into `source_work` when it ends.
    key_work: usize,
    source_work: CanonicalMapSourceWork,
}

enum SelectedTermBuildCensusTask {
    Value(usize),
    Children { node: usize, next: usize },
}

impl SelectedTermBuildMapCensus {
    fn new(
        start: usize,
        pairs: BuildVec<(BuiltTerm<'static>, BuiltTerm<'static>)>,
        budget: CanonicalMapBuildBudget,
        builder: &mut GraphTermBuilder<'static>,
    ) -> Result<Self, RegionSetTermBuildRejection> {
        if builder.values.len().saturating_add(builder.nodes.len()) > budget.maximum_semantic_work {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        let mut stack = BuildVec::new_in(builder.values.allocator().clone());
        let stamp_base = if pairs.is_empty() {
            0
        } else {
            builder.prepare_map_census_scratch()?;
            let base = builder
                .map_census
                .as_deref_mut()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
                .reserve_key_stamps(pairs.len())?;
            stack
                .try_reserve_exact(builder.values.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            base
        };
        Ok(Self {
            start,
            budget,
            pairs,
            initialization_remaining: builder.values.len().saturating_add(builder.nodes.len()),
            stamp_base,
            stack,
            next_root: 0,
            key_work: 0,
            source_work: CanonicalMapSourceWork {
                total: 0,
                largest_key: 0,
            },
        })
    }

    fn charge(&mut self, additional: usize) -> Result<(), RegionSetTermBuildRejection> {
        self.key_work = self
            .key_work
            .checked_add(additional)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        if self.key_work > self.budget.maximum_semantic_work {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        Ok(())
    }

    fn resume(
        &mut self,
        builder: &mut GraphTermBuilder<'static>,
        budget: usize,
    ) -> Result<(Option<CanonicalMapSourceWork>, usize), RegionSetTermBuildRejection> {
        let mut work = 0usize;
        while work < budget {
            // Overflow clears only old initialized marks, before suffix
            // growth. Together these physical steps fit the original prefix
            // charge; ordinary maps skip already initialized marks.
            if self.initialization_remaining != 0 {
                if !self.pairs.is_empty()
                    && builder
                        .map_census
                        .as_deref_mut()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
                        .initialize_one(builder.values.len(), builder.nodes.len())?
                {
                    self.initialization_remaining -= 1;
                    work += 1;
                } else {
                    let skipped = self.initialization_remaining.min(budget - work);
                    self.initialization_remaining -= skipped;
                    work += skipped;
                }
                continue;
            }
            if self.stack.is_empty() {
                self.source_work.total = self
                    .source_work
                    .total
                    .checked_add(self.key_work)
                    .ok_or(RegionSetTermBuildRejection::Capacity)?;
                if self.source_work.total > self.budget.maximum_semantic_work {
                    return Err(RegionSetTermBuildRejection::Capacity);
                }
                self.source_work.largest_key = self.source_work.largest_key.max(self.key_work);
                self.key_work = 0;
                if let Some((key, _value)) = self.pairs.get(self.next_root) {
                    self.stack
                        .try_reserve(1)
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    self.stack
                        .push(SelectedTermBuildCensusTask::Value(key.value));
                    self.next_root += 1;
                    work += 1;
                    continue;
                }
                return Ok((Some(self.source_work), work.max(1)));
            }
            match self.stack.pop().expect("nonempty census stack") {
                SelectedTermBuildCensusTask::Value(value) => {
                    let stamp = self.stamp_base + self.next_root;
                    let scratch = builder
                        .map_census
                        .as_deref_mut()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    if TermBuildMapCensusScratch::visit(&mut scratch.seen_values, value, stamp)? {
                        self.charge(1)?;
                        match builder
                            .values
                            .get(value)
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
                        {
                            TermBuildValue::ExistingRoot(_) => {
                                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                            }
                            TermBuildValue::Small(_)
                            | TermBuildValue::EmptyTuple
                            | TermBuildValue::Nil => {}
                            TermBuildValue::Atom(atom) => self.charge(atom.as_str().len())?,
                            TermBuildValue::Node(node_index) => {
                                let node_index = *node_index;
                                let scratch = builder
                                    .map_census
                                    .as_deref_mut()
                                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                                if TermBuildMapCensusScratch::visit(
                                    &mut scratch.seen_nodes,
                                    node_index,
                                    stamp,
                                )? {
                                    self.charge(1)?;
                                    let node = builder
                                        .nodes
                                        .get(node_index)
                                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                                    self.charge(node.selected_census_extra_work()?)?;
                                    if node.selected_census_child_count()? != 0 {
                                        self.stack
                                            .try_reserve(1)
                                            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                                        self.stack.push(SelectedTermBuildCensusTask::Children {
                                            node: node_index,
                                            next: 0,
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
                SelectedTermBuildCensusTask::Children { node, next } => {
                    let node_ref = builder
                        .nodes
                        .get(node)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let count = node_ref.selected_census_child_count()?;
                    if next >= count {
                        return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                    }
                    let child = node_ref.selected_census_child(next);
                    self.stack
                        .try_reserve(2)
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    if next + 1 < count {
                        self.stack.push(SelectedTermBuildCensusTask::Children {
                            node,
                            next: next + 1,
                        });
                    }
                    if let Some(child) = child {
                        self.charge(1)?;
                        self.stack.push(SelectedTermBuildCensusTask::Value(child));
                    }
                }
            }
            work += 1;
        }
        Ok((None, work.max(1)))
    }
}

// Canonical route preparation is shared by synchronous builders and selected
// sessions. Only source-free hash tasks and the actual writer layout survive
// an advance; no destination word or alternate map topology is retained.
struct TermBuildMapRoutePreparation {
    tasks: Vec<OtpHashTask<usize>>,
    visits: HashMap<usize, OtpHashVisit>,
    stream: OtpHashStream,
    workspace: super::super::super::persistent_map_store::SemanticWorkspaceBudget,
    hashes: Vec<u64>,
    order: Vec<usize>,
    route: Option<super::super::super::hamt_layout::HamtRouteLayoutPreparation>,
    remaining_work: usize,
}

impl TermBuildMapRoutePreparation {
    fn new(
        pair_count: usize,
        budget: CanonicalMapBuildBudget,
    ) -> Result<Self, RegionSetTermBuildRejection> {
        let mut hashes = Vec::new();
        let mut order = Vec::new();
        hashes
            .try_reserve_exact(pair_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        order
            .try_reserve_exact(pair_count)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        Ok(Self {
            tasks: Vec::new(),
            visits: HashMap::new(),
            stream: OtpHashStream::default(),
            workspace: super::super::super::persistent_map_store::SemanticWorkspaceBudget::new(
                budget.semantic_workspace_bytes,
            ),
            hashes,
            order,
            route: None,
            remaining_work: budget.maximum_semantic_work,
        })
    }

    fn advance(
        &mut self,
        builder: &GraphTermBuilder<'_>,
        children: &[usize],
        budget: usize,
    ) -> Result<(Option<map_allocation::DirectHamtRouteLayout>, usize), RegionSetTermBuildRejection>
    {
        use super::super::super::otp_internal_hash::{
            OtpDirectPositions, OtpHashStep, OtpHashValueLocation, otp_hash_step,
        };
        let mut work = 0;
        while work < budget {
            if self.remaining_work == 0 {
                return Err(RegionSetTermBuildRejection::Capacity);
            }
            if let Some(route) = &mut self.route {
                let (layout, charged) = route
                    .advance(
                        &self.hashes,
                        &self.order,
                        (budget - work).min(self.remaining_work),
                    )
                    .map_err(map_term_build_hamt_layout_rejection)?;
                self.remaining_work -= charged;
                work += charged;
                if let Some(layout) = layout {
                    return Ok((
                        Some(map_allocation::DirectHamtRouteLayout::from_layout(layout)),
                        work,
                    ));
                }
                continue;
            }
            let next = self.hashes.len();
            if next == children.len() / 2 {
                self.route = Some(
                    super::super::super::hamt_layout::HamtRouteLayoutPreparation::new(next)
                        .map_err(map_term_build_hamt_layout_rejection)?,
                );
            } else {
                if self.tasks.is_empty() {
                    self.stream = OtpHashStream::default();
                    super::super::super::persistent_map_store::reserve_semantic_vec_with_budget(
                        &mut self.tasks,
                        1,
                        false,
                        "term-build key hash",
                        Some(&self.workspace),
                    )
                    .map_err(map_term_build_semantic_rejection)?;
                    self.tasks
                        .push(OtpHashTask::RootValue(OtpHashValueLocation::BorrowedRoot));
                }
                let source = TermBuildSemanticSource {
                    values: &builder.values,
                    nodes: &builder.nodes,
                    root: children[next * 2],
                };
                let root = source
                    .root_value()
                    .map_err(map_term_build_semantic_rejection)?;
                match otp_hash_step(
                    &source,
                    Some(&root),
                    &OtpDirectPositions,
                    &mut self.stream,
                    &mut self.tasks,
                    &mut self.visits,
                    true,
                    Some(&self.workspace),
                )
                .map_err(map_term_build_semantic_rejection)?
                {
                    OtpHashStep::Pending => {}
                    OtpHashStep::Done { hash, .. } => {
                        self.hashes.push(hash);
                        self.order.push(next);
                    }
                    OtpHashStep::NeedCapacity { .. } => {
                        unreachable!("growing hash event reserves before mutation")
                    }
                }
            }
            self.remaining_work -= 1;
            work += 1;
        }
        Ok((None, work))
    }
}

pub(super) struct SelectedTermBuildMapSort {
    start: usize,
    budget: CanonicalMapBuildBudget,
    pairs: BuildVec<(BuiltTerm<'static>, BuiltTerm<'static>)>,
    indices: BuildVec<usize>,
    scratch: BuildVec<usize>,
    comparisons: usize,
    route_work_limit: usize,
    pair_cursor: OwnedSemanticPairCursor<usize>,
    map_route: Option<ControlBox<TermBuildMapRoutePreparation, OriginAllocator>>,
    pub(super) phase: SelectedTermBuildMapPhase,
}

pub(super) enum SelectedTermBuildMapPhase {
    Initialize {
        next: usize,
    },
    Merge {
        width: usize,
        start: usize,
        left: usize,
        right: usize,
        output: usize,
    },
    Copy {
        width: usize,
        next: usize,
    },
    Dedup {
        read: usize,
        last: usize,
        write: usize,
    },
    Children {
        next: usize,
        unique: usize,
        children: BuildVec<usize>,
    },
    Hash {
        children: BuildVec<usize>,
    },
    Route {
        children: BuildVec<usize>,
    },
    Done,
}

enum SelectedTermBuildMapComparison {
    Pending { work: usize },
    Ready { work: usize, ordering: Ordering },
}

impl SelectedTermBuildMapSort {
    fn new(
        start: usize,
        pairs: BuildVec<(BuiltTerm<'static>, BuiltTerm<'static>)>,
        budget: CanonicalMapBuildBudget,
        route_work_limit: usize,
    ) -> Result<Self, RegionSetTermBuildRejection> {
        let mut indices = BuildVec::new_in(pairs.allocator().clone());
        let mut scratch = BuildVec::new_in(pairs.allocator().clone());
        indices
            .try_reserve_exact(pairs.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        scratch
            .try_reserve_exact(pairs.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        Ok(Self {
            start,
            budget,
            pairs,
            indices,
            scratch,
            comparisons: 0,
            route_work_limit,
            pair_cursor: OwnedSemanticPairCursor::new(),
            map_route: None,
            phase: SelectedTermBuildMapPhase::Initialize { next: 0 },
        })
    }

    fn compare(
        &mut self,
        builder: &GraphTermBuilder<'static>,
        left: usize,
        right: usize,
        budget: usize,
    ) -> Result<SelectedTermBuildMapComparison, RegionSetTermBuildRejection> {
        if self.comparisons >= self.budget.maximum_comparisons {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        let left = TermBuildSemanticSource {
            values: &builder.values,
            nodes: &builder.nodes,
            root: self.pairs[left].0.value,
        };
        let right = TermBuildSemanticSource {
            values: &builder.values,
            nodes: &builder.nodes,
            root: self.pairs[right].0.value,
        };
        match self
            .pair_cursor
            .resume(&left, &right, budget)
            .map_err(map_term_build_semantic_rejection)?
        {
            OwnedSemanticPairProgress::Pending { work_charged } => {
                Ok(SelectedTermBuildMapComparison::Pending { work: work_charged })
            }
            OwnedSemanticPairProgress::NeedCapacity {
                work_charged,
                required_tasks,
                required_seen,
            } => {
                self.pair_cursor
                    .reserve_capacity_with_limit(
                        required_tasks,
                        required_seen,
                        self.budget.semantic_workspace_bytes,
                    )
                    .map_err(map_term_build_semantic_rejection)?;
                Ok(SelectedTermBuildMapComparison::Pending {
                    work: work_charged.max(1),
                })
            }
            OwnedSemanticPairProgress::Ready {
                work_charged,
                ordering,
            } => Ok(SelectedTermBuildMapComparison::Ready {
                work: work_charged,
                ordering,
            }),
        }
    }

    fn finish_comparison(&mut self) -> Result<(), RegionSetTermBuildRejection> {
        self.comparisons = self
            .comparisons
            .checked_add(1)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        self.pair_cursor
            .reset_after_ready()
            .map_err(map_term_build_semantic_rejection)
    }

    fn resume(
        &mut self,
        builder: &mut GraphTermBuilder<'static>,
        budget: usize,
    ) -> Result<(Option<BuiltTerm<'static>>, usize), RegionSetTermBuildRejection> {
        let mut work = 0usize;
        let count = self.pairs.len();
        while work < budget {
            let phase = std::mem::replace(&mut self.phase, SelectedTermBuildMapPhase::Done);
            match phase {
                SelectedTermBuildMapPhase::Initialize { mut next } => {
                    let take = (count - next).min(budget - work);
                    for index in next..next + take {
                        self.indices.push(index);
                        self.scratch.push(0);
                    }
                    next += take;
                    work += take;
                    self.phase = if next < count {
                        SelectedTermBuildMapPhase::Initialize { next }
                    } else if count <= 1 {
                        SelectedTermBuildMapPhase::Dedup {
                            read: 0,
                            last: 0,
                            write: 0,
                        }
                    } else {
                        SelectedTermBuildMapPhase::Merge {
                            width: 1,
                            start: 0,
                            left: 0,
                            right: 1,
                            output: 0,
                        }
                    };
                    if count == 0 {
                        work += 1;
                    }
                }
                SelectedTermBuildMapPhase::Merge {
                    width,
                    mut start,
                    mut left,
                    mut right,
                    mut output,
                } => {
                    if start >= count {
                        self.phase = SelectedTermBuildMapPhase::Copy { width, next: 0 };
                        continue;
                    }
                    let middle = start.saturating_add(width).min(count);
                    let end = start.saturating_add(width.saturating_mul(2)).min(count);
                    if left == middle && right == end {
                        start = end;
                        left = start;
                        right = start.saturating_add(width).min(count);
                        output = start;
                        self.phase = SelectedTermBuildMapPhase::Merge {
                            width,
                            start,
                            left,
                            right,
                            output,
                        };
                        continue;
                    }
                    if left < middle && right < end {
                        match self.compare(
                            builder,
                            self.indices[left],
                            self.indices[right],
                            budget - work,
                        )? {
                            SelectedTermBuildMapComparison::Pending { work: charged } => {
                                work += charged.max(1);
                                self.phase = SelectedTermBuildMapPhase::Merge {
                                    width,
                                    start,
                                    left,
                                    right,
                                    output,
                                };
                                break;
                            }
                            SelectedTermBuildMapComparison::Ready {
                                work: charged,
                                ordering,
                            } => {
                                work += charged;
                                if work >= budget {
                                    self.phase = SelectedTermBuildMapPhase::Merge {
                                        width,
                                        start,
                                        left,
                                        right,
                                        output,
                                    };
                                    break;
                                }
                                self.finish_comparison()?;
                                let take_left = ordering != Ordering::Greater;
                                self.scratch[output] = if take_left {
                                    let chosen = self.indices[left];
                                    left += 1;
                                    chosen
                                } else {
                                    let chosen = self.indices[right];
                                    right += 1;
                                    chosen
                                };
                            }
                        }
                    } else if left < middle {
                        self.scratch[output] = self.indices[left];
                        left += 1;
                    } else {
                        self.scratch[output] = self.indices[right];
                        right += 1;
                    }
                    output += 1;
                    work += 1;
                    self.phase = SelectedTermBuildMapPhase::Merge {
                        width,
                        start,
                        left,
                        right,
                        output,
                    };
                }
                SelectedTermBuildMapPhase::Copy { width, mut next } => {
                    let end = count.min(next.saturating_add(budget - work));
                    self.indices[next..end].copy_from_slice(&self.scratch[next..end]);
                    work += end - next;
                    next = end;
                    self.phase = if next < count {
                        SelectedTermBuildMapPhase::Copy { width, next }
                    } else {
                        let width = width
                            .checked_mul(2)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?;
                        if width >= count {
                            SelectedTermBuildMapPhase::Dedup {
                                read: 0,
                                last: 0,
                                write: 0,
                            }
                        } else {
                            SelectedTermBuildMapPhase::Merge {
                                width,
                                start: 0,
                                left: 0,
                                right: width,
                                output: 0,
                            }
                        }
                    };
                }
                SelectedTermBuildMapPhase::Dedup {
                    mut read,
                    mut last,
                    mut write,
                } => {
                    if read >= count {
                        let child_count = write
                            .checked_mul(2)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?;
                        let mut children = BuildVec::new_in(builder.values.allocator().clone());
                        children
                            .try_reserve_exact(child_count)
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                        if !has_exact_build_capacity(&children, child_count) {
                            return Err(RegionSetTermBuildRejection::Allocation);
                        }
                        self.phase = SelectedTermBuildMapPhase::Children {
                            next: 0,
                            unique: write,
                            children,
                        };
                        work += 1;
                        continue;
                    }
                    if last + 1 < count {
                        match self.compare(
                            builder,
                            self.indices[last],
                            self.indices[last + 1],
                            budget - work,
                        )? {
                            SelectedTermBuildMapComparison::Pending { work: charged } => {
                                work += charged.max(1);
                                self.phase = SelectedTermBuildMapPhase::Dedup { read, last, write };
                                break;
                            }
                            SelectedTermBuildMapComparison::Ready {
                                work: charged,
                                ordering,
                            } => {
                                work += charged;
                                if work >= budget {
                                    self.phase =
                                        SelectedTermBuildMapPhase::Dedup { read, last, write };
                                    break;
                                }
                                self.finish_comparison()?;
                                if ordering == Ordering::Equal {
                                    last += 1;
                                    self.phase =
                                        SelectedTermBuildMapPhase::Dedup { read, last, write };
                                    work += 1;
                                    continue;
                                }
                            }
                        }
                    }
                    self.indices[write] = self.indices[last];
                    write += 1;
                    read = last + 1;
                    last = read;
                    self.phase = SelectedTermBuildMapPhase::Dedup { read, last, write };
                    work += 1;
                }
                SelectedTermBuildMapPhase::Children {
                    mut next,
                    unique,
                    mut children,
                } => {
                    while next < unique && work < budget {
                        let pair = self.indices[next];
                        children.push(self.pairs[pair].0.value);
                        children.push(self.pairs[pair].1.value);
                        next += 1;
                        work += 1;
                    }
                    if next == unique {
                        if unique <= PERSISTENT_FLAT_MAP_LIMIT {
                            let value =
                                builder.canonical_map_from_routed_children(children, None)?;
                            return Ok((Some(value), work.max(1)));
                        }
                        self.map_route = Some(
                            ControlBox::try_new_in(
                                TermBuildMapRoutePreparation::new(
                                    unique,
                                    CanonicalMapBuildBudget {
                                        maximum_semantic_work: self.route_work_limit,
                                        ..self.budget
                                    },
                                )?,
                                self.pairs.allocator().clone(),
                            )
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
                        );
                        self.phase = SelectedTermBuildMapPhase::Hash { children };
                    } else {
                        self.phase = SelectedTermBuildMapPhase::Children {
                            next,
                            unique,
                            children,
                        };
                    }
                }
                SelectedTermBuildMapPhase::Hash { children }
                | SelectedTermBuildMapPhase::Route { children } => {
                    let preparation = self
                        .map_route
                        .as_mut()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let (route, charged) =
                        preparation.advance(builder, &children, budget - work)?;
                    work += charged;
                    if let Some(route) = route {
                        let value =
                            builder.canonical_map_from_routed_children(children, Some(route))?;
                        return Ok((Some(value), work));
                    }
                    self.phase = if preparation.route.is_some() {
                        SelectedTermBuildMapPhase::Route { children }
                    } else {
                        SelectedTermBuildMapPhase::Hash { children }
                    };
                }
                SelectedTermBuildMapPhase::Done => {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
            }
        }
        Ok((None, work.max(1)))
    }
}

/// Progress after one bounded selected decoded-child staging slice.
#[doc(hidden)]
pub enum SelectedTermBuildProgress {
    Pending { work: usize },
    Complete { work: usize },
}

impl SelectedTermBuildSession {
    /// Move the whole partial build into inert custody without allocating.
    ///
    /// All branded handles stay private beside their original recipe fields.
    /// The transfer grants no heap access or complete-root qualification.
    pub fn into_transfer(self) -> SelectedTermBuildSessionTransfer {
        let Self {
            builder,
            stack,
            pending,
            seal,
        } = self;
        let GraphTermBuilder {
            cohort_outputs,
            local_root_count,
            values,
            nodes,
            map_census,
            root,
            _brand: _,
            _thread_bound: _,
        } = builder;
        SelectedTermBuildSessionTransfer {
            cohort_outputs,
            local_root_count,
            values,
            nodes,
            map_census,
            root,
            stack,
            pending,
            seal,
        }
    }

    /// Start one zero-root decoded graph build.
    #[must_use]
    pub fn new() -> Self {
        Self::with_source_root_count(0)
    }

    /// Start a bounded postfix build over an exact canonical source cohort.
    ///
    /// Source ordinals address only this plan's retained input cohort. The
    /// selected installer resolves that same cohort before publication; no
    /// execution word or builder-branded root handle enters this session.
    #[must_use]
    pub fn with_source_root_count(source_root_count: usize) -> Self {
        let builder = GraphTermBuilder::new(source_root_count);
        let stack = BuildVec::new_in(builder.values.allocator().clone());
        Self {
            builder,
            stack,
            pending: None,
            seal: None,
        }
    }

    /// Inspect the pair count of the completed map at the top of this session.
    ///
    /// Pending work and non-map values return `None`. This exposes no builder
    /// handle or destination word. Source transformations can use the count to
    /// refuse accidental key collapse after canonical map construction.
    #[doc(hidden)]
    #[must_use]
    pub fn completed_map_pair_count(&self) -> Option<usize> {
        if self.pending.is_some() || self.seal.is_some() {
            return None;
        }
        let value = self.stack.last()?;
        let TermBuildValue::Node(node) = self.builder.values.get(value.value)? else {
            return None;
        };
        match self.builder.nodes.get(*node)? {
            TermBuildNode::FlatMap { pair_count, .. } => Some(*pair_count),
            TermBuildNode::HamtMap { children, .. } => Some(children.len() / 2),
            _ => None,
        }
    }

    /// Push one retained canonical source root as one bounded postfix step.
    ///
    /// Refusal leaves the stack and source mapping unchanged, allowing the
    /// exact ordinal to retry after storage becomes available.
    ///
    /// # Errors
    ///
    /// Rejects an ordinal outside the exact source cohort, an unfinished
    /// instruction or seal, or planning storage that cannot be reserved.
    pub fn apply_existing_source_root(
        &mut self,
        ordinal: usize,
    ) -> Result<(), RegionSetTermBuildRejection> {
        if self.pending.is_some() || self.seal.is_some() || ordinal >= self.builder.local_root_count
        {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        self.stack
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        let value = self
            .builder
            .push_value(TermBuildValue::ExistingRoot(ordinal))?;
        self.stack.push(value);
        Ok(())
    }

    /// Adopt one exact-capacity signed magnitude without copying its limbs.
    ///
    /// Only the highest limb and a machine-size magnitude need normalization;
    /// every lower limb already has its canonical unsigned representation.
    /// Planning storage is admitted before the source changes ownership.
    ///
    /// # Errors
    ///
    /// Returns the same magnitude on noncanonical input, a pending instruction,
    /// excess vector capacity, or storage refusal. The same step can retry.
    pub fn apply_owned_integer_magnitude(
        &mut self,
        negative: bool,
        limbs: Vec<u64>,
    ) -> Result<(), (Vec<u64>, RegionSetTermBuildRejection)> {
        if self.pending.is_some() || self.seal.is_some() {
            return Err((limbs, RegionSetTermBuildRejection::InvalidBuiltTerm));
        }
        if limbs.last().is_some_and(|limb| *limb == 0) {
            return Err((limbs, RegionSetTermBuildRejection::Capacity));
        }
        for admission in [
            self.stack.try_reserve(1),
            self.builder.values.try_reserve(1),
            self.builder.nodes.try_reserve(1),
        ] {
            if admission.is_err() {
                return Err((limbs, RegionSetTermBuildRejection::Allocation));
            }
        }
        if limbs.len() <= 1 {
            let value = match self.builder.integer_from_magnitude(negative, &limbs) {
                Ok(value) => value,
                Err(failure) => return Err((limbs, failure)),
            };
            self.stack.push(value);
            return Ok(());
        }
        let count = limbs.len();
        if !has_exact_capacity(&limbs, count) {
            return Err((limbs, RegionSetTermBuildRejection::Allocation));
        }
        let limbs = finish_exact_box(limbs, count)
            .map_err(|limbs| (limbs, RegionSetTermBuildRejection::Allocation))?;
        let node = self.builder.nodes.len();
        self.builder.nodes.push(TermBuildNode::BigInt {
            sign: if negative {
                ResidentBigIntSign::Negative
            } else {
                ResidentBigIntSign::Positive
            },
            limbs,
        });
        match self.builder.push_value(TermBuildValue::Node(node)) {
            Ok(value) => {
                self.stack.push(value);
                Ok(())
            }
            Err(failure) => {
                let Some(TermBuildNode::BigInt { limbs, .. }) = self.builder.nodes.pop() else {
                    unreachable!("new magnitude node retains its source");
                };
                Err((limbs.into_vec(), failure))
            }
        }
    }

    /// Advance one postfix instruction, staging at most `budget` wide children.
    ///
    /// # Errors
    ///
    /// Returns a term build rejection. The caller discards this partial
    /// session and retries from its retained recipe.
    pub fn apply_bounded(
        &mut self,
        step: SelectedTermBuildStep<'_>,
        budget: usize,
    ) -> Result<SelectedTermBuildProgress, RegionSetTermBuildRejection> {
        if self.seal.is_some() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let budget = budget.max(1);
        match step {
            SelectedTermBuildStep::Binary(bytes) => self.resume_binary(bytes, None, budget),
            SelectedTermBuildStep::BitBinary { bytes, bit_len } => {
                self.resume_binary(bytes, Some(bit_len), budget)
            }
            SelectedTermBuildStep::Tuple(count) => self.resume_tuple(count, budget),
            SelectedTermBuildStep::List(count) => self.resume_list(count, budget),
            SelectedTermBuildStep::Map {
                pair_count,
                budget: map_budget,
            } => self.resume_map(pair_count, map_budget, budget),
            SelectedTermBuildStep::NativeRecord {
                module,
                name,
                is_exported,
                field_names,
            } => self.resume_native_record(module, name, is_exported, field_names, budget),
            step => {
                if self.pending.is_some() {
                    return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                }
                self.apply_simple(step)?;
                Ok(SelectedTermBuildProgress::Complete { work: 1 })
            }
        }
    }

    fn finish_stack_step(
        &mut self,
        start: usize,
        value: BuiltTerm<'static>,
    ) -> Result<(), RegionSetTermBuildRejection> {
        if start == self.stack.len() {
            self.stack
                .try_reserve(1)
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        }
        self.stack.truncate(start);
        self.stack.push(value);
        Ok(())
    }

    fn resume_binary(
        &mut self,
        source: &[u8],
        bit_len: Option<u64>,
        budget: usize,
    ) -> Result<SelectedTermBuildProgress, RegionSetTermBuildRejection> {
        let (mut next, mut bytes) = match self.pending.take() {
            Some(SelectedTermBuildPending::Binary {
                source_len,
                bit_len: pending_bit_len,
                next,
                bytes,
            }) if source_len == source.len()
                && pending_bit_len == bit_len
                && next <= source_len
                && bytes.len() == next =>
            {
                (next, bytes)
            }
            None => {
                let mut bytes = Vec::new();
                dreamvm_alloc::with_current_category(
                    dreamvm_alloc::AllocationCategory::Binary,
                    || bytes.try_reserve_exact(source.len()),
                )
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                (0, bytes)
            }
            _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
        };
        let end = source.len().min(next.saturating_add(budget));
        bytes.extend_from_slice(&source[next..end]);
        let work = end - next;
        next = end;
        if next < source.len() {
            self.pending = Some(SelectedTermBuildPending::Binary {
                source_len: source.len(),
                bit_len,
                next,
                bytes,
            });
            return Ok(SelectedTermBuildProgress::Pending { work });
        }
        let value = match bit_len {
            None => self.builder.binary(OwnedBinaryBytes::from_vec(bytes))?,
            Some(bit_len) => {
                let bytes = OwnedBitstringBytes::try_from_vec(bytes, bit_len)
                    .map_err(|_| RegionSetTermBuildRejection::Capacity)?;
                self.builder.bitstring(bytes)?
            }
        };
        self.finish_stack_step(self.stack.len(), value)?;
        Ok(SelectedTermBuildProgress::Complete { work: work.max(1) })
    }

    fn resume_tuple(
        &mut self,
        count: usize,
        budget: usize,
    ) -> Result<SelectedTermBuildProgress, RegionSetTermBuildRejection> {
        let (start, mut next, mut fields) = match self.pending.take() {
            Some(SelectedTermBuildPending::Tuple {
                start,
                next,
                fields,
            }) if fields.capacity() == count && fields.len() == next && next <= count => {
                (start, next, fields)
            }
            None => {
                let start = self
                    .stack
                    .len()
                    .checked_sub(count)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                let mut fields = BuildVec::new_in(self.builder.values.allocator().clone());
                fields
                    .try_reserve_exact(count)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                if !has_exact_build_capacity(&fields, count) {
                    return Err(RegionSetTermBuildRejection::Allocation);
                }
                (start, 0, fields)
            }
            _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
        };
        let mut work = 0;
        while next < count && work < budget {
            fields.push(self.builder.validate_value(self.stack[start + next])?);
            next += 1;
            work += 1;
        }
        if next < count {
            self.pending = Some(SelectedTermBuildPending::Tuple {
                start,
                next,
                fields,
            });
            return Ok(SelectedTermBuildProgress::Pending { work });
        }
        let value = self.builder.tuple_from_prepared_children(fields)?;
        self.finish_stack_step(start, value)?;
        Ok(SelectedTermBuildProgress::Complete { work: work.max(1) })
    }

    fn resume_list(
        &mut self,
        count: usize,
        budget: usize,
    ) -> Result<SelectedTermBuildProgress, RegionSetTermBuildRejection> {
        let (start, mut next, mut tail) = match self.pending.take() {
            Some(SelectedTermBuildPending::List { start, next, tail }) if next <= count => {
                (start, next, tail)
            }
            None => {
                let tail_index = self
                    .stack
                    .len()
                    .checked_sub(1)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                let start = tail_index
                    .checked_sub(count)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                (start, count, self.stack[tail_index])
            }
            _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
        };
        let mut work = 0;
        while next != 0 && work < budget {
            tail = self.builder.cons(self.stack[start + next - 1], tail)?;
            next -= 1;
            work += 1;
        }
        if next != 0 {
            self.pending = Some(SelectedTermBuildPending::List { start, next, tail });
            return Ok(SelectedTermBuildProgress::Pending { work });
        }
        self.finish_stack_step(start, tail)?;
        Ok(SelectedTermBuildProgress::Complete { work: work.max(1) })
    }

    fn resume_map(
        &mut self,
        pair_count: usize,
        map_budget: CanonicalMapBuildBudget,
        budget: usize,
    ) -> Result<SelectedTermBuildProgress, RegionSetTermBuildRejection> {
        let child_count = pair_count
            .checked_mul(2)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        let (start, mut next, mut pairs) = match self.pending.take() {
            Some(SelectedTermBuildPending::MapCensus(mut census))
                if census.pairs.len() == pair_count && census.budget == map_budget =>
            {
                let (source_work, work) = census.resume(&mut self.builder, budget)?;
                if let Some(source_work) = source_work {
                    let route_work_limit =
                        GraphTermBuilder::check_canonical_map_budget_after_source_work(
                            pair_count,
                            map_budget,
                            source_work,
                        )?;
                    self.pending = Some(SelectedTermBuildPending::MapSort(
                        SelectedTermBuildMapSort::new(
                            census.start,
                            census.pairs,
                            map_budget,
                            route_work_limit,
                        )?,
                    ));
                } else {
                    self.pending = Some(SelectedTermBuildPending::MapCensus(census));
                }
                return Ok(SelectedTermBuildProgress::Pending { work });
            }
            Some(SelectedTermBuildPending::MapSort(mut sort))
                if sort.pairs.len() == pair_count && sort.budget == map_budget =>
            {
                let (value, work) = sort.resume(&mut self.builder, budget)?;
                if let Some(value) = value {
                    self.finish_stack_step(sort.start, value)?;
                    return Ok(SelectedTermBuildProgress::Complete { work });
                }
                self.pending = Some(SelectedTermBuildPending::MapSort(sort));
                return Ok(SelectedTermBuildProgress::Pending { work });
            }
            Some(SelectedTermBuildPending::Map { start, next, pairs })
                if next <= pair_count && pairs.len() == next =>
            {
                (start, next, pairs)
            }
            None => {
                let start = self
                    .stack
                    .len()
                    .checked_sub(child_count)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                let mut pairs = BuildVec::new_in(self.builder.values.allocator().clone());
                pairs
                    .try_reserve_exact(pair_count)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                (start, 0, pairs)
            }
            _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
        };
        let mut work = 0;
        while next < pair_count && work < budget {
            let index = start + next * 2;
            self.builder.validate_value(self.stack[index])?;
            self.builder.validate_value(self.stack[index + 1])?;
            pairs.push((self.stack[index], self.stack[index + 1]));
            next += 1;
            work += 1;
        }
        if next < pair_count {
            self.pending = Some(SelectedTermBuildPending::Map { start, next, pairs });
            return Ok(SelectedTermBuildProgress::Pending { work });
        }
        if pair_count > map_budget.maximum_pairs
            || canonical_map_comparison_bound(pair_count)? > map_budget.maximum_comparisons
        {
            return Err(RegionSetTermBuildRejection::Capacity);
        }
        let census = SelectedTermBuildMapCensus::new(start, pairs, map_budget, &mut self.builder)?;
        self.pending = Some(SelectedTermBuildPending::MapCensus(census));
        Ok(SelectedTermBuildProgress::Pending { work: work.max(1) })
    }

    fn resume_native_record(
        &mut self,
        module_atom: &Atom,
        name_atom: &Atom,
        is_exported: bool,
        source_names: &[Atom],
        budget: usize,
    ) -> Result<SelectedTermBuildProgress, RegionSetTermBuildRejection> {
        let count = source_names.len();
        let (start, mut next, module, name, mut field_names, mut fields) = match self.pending.take()
        {
            Some(SelectedTermBuildPending::NativeRecord {
                start,
                next,
                module,
                name,
                field_names,
                fields,
            }) if field_names.capacity() == count
                && fields.capacity() == count
                && field_names.len() == next
                && fields.len() == next
                && next <= count =>
            {
                (start, next, module, name, field_names, fields)
            }
            None => {
                let start = self
                    .stack
                    .len()
                    .checked_sub(count)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                let module = self.builder.atom(module_atom.clone())?;
                let module = self.builder.validate_value(module)?;
                let name = self.builder.atom(name_atom.clone())?;
                let name = self.builder.validate_value(name)?;
                let mut field_names = BuildVec::new_in(self.builder.values.allocator().clone());
                let mut fields = BuildVec::new_in(self.builder.values.allocator().clone());
                field_names
                    .try_reserve_exact(count)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                fields
                    .try_reserve_exact(count)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                if !has_exact_build_capacity(&field_names, count)
                    || !has_exact_build_capacity(&fields, count)
                {
                    return Err(RegionSetTermBuildRejection::Allocation);
                }
                (start, 0, module, name, field_names, fields)
            }
            _ => return Err(RegionSetTermBuildRejection::InvalidBuiltTerm),
        };
        let mut work = 0;
        while next < count && work < budget {
            let field_name = self.builder.atom(source_names[next].clone())?;
            field_names.push(self.builder.validate_value(field_name)?);
            fields.push(self.builder.validate_value(self.stack[start + next])?);
            next += 1;
            work += 1;
        }
        if next < count {
            self.pending = Some(SelectedTermBuildPending::NativeRecord {
                start,
                next,
                module,
                name,
                field_names,
                fields,
            });
            return Ok(SelectedTermBuildProgress::Pending { work });
        }
        let value = self.builder.native_record_from_prepared_children(
            module,
            name,
            is_exported,
            field_names,
            fields,
            None,
        )?;
        self.finish_stack_step(start, value)?;
        Ok(SelectedTermBuildProgress::Complete { work: work.max(1) })
    }

    /// Apply one portable postfix instruction without publishing a word.
    ///
    /// # Errors
    ///
    /// Returns a plan rejection. The caller must discard this holder on
    /// rejection and retry from its retained immutable source.
    fn apply_simple(
        &mut self,
        step: SelectedTermBuildStep<'_>,
    ) -> Result<(), RegionSetTermBuildRejection> {
        let mut consumed = 0;
        let value = match step {
            SelectedTermBuildStep::Nil => self.builder.nil()?,
            SelectedTermBuildStep::Small(value) => self.builder.small(value)?,
            SelectedTermBuildStep::IntegerMagnitude { negative, limbs } => {
                self.builder.integer_from_magnitude(negative, limbs)?
            }
            SelectedTermBuildStep::Float(value) => self.builder.float(value)?,
            SelectedTermBuildStep::Atom(atom) => self.builder.atom(atom.clone())?,
            SelectedTermBuildStep::Binary(_) | SelectedTermBuildStep::BitBinary { .. } => {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            SelectedTermBuildStep::Pid(pid) => self.builder.pid(pid.clone())?,
            SelectedTermBuildStep::Port(port) => self.builder.port(port.clone())?,
            SelectedTermBuildStep::Reference(reference) => {
                self.builder.reference(reference.clone())?
            }
            SelectedTermBuildStep::MagicReference { reference, payload } => self
                .builder
                .magic_reference(reference.clone(), payload.clone())?,
            SelectedTermBuildStep::Tuple(_)
            | SelectedTermBuildStep::List(_)
            | SelectedTermBuildStep::Map { .. }
            | SelectedTermBuildStep::NativeRecord { .. } => {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
            SelectedTermBuildStep::ExternalFun {
                module,
                function,
                arity,
            } => self
                .builder
                .external_fun(module.clone(), function.clone(), arity)?,
            SelectedTermBuildStep::LocalFun {
                module,
                creator,
                arity,
                index,
                old_index,
                old_uniq,
                new_uniq,
                environment_count,
            } => {
                let start = self
                    .stack
                    .len()
                    .checked_sub(environment_count)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                consumed = environment_count;
                self.builder.local_fun(
                    module.clone(),
                    creator.clone(),
                    arity,
                    index,
                    old_index,
                    old_uniq,
                    new_uniq,
                    &self.stack[start..],
                )?
            }
        };
        self.stack
            .try_reserve(1)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        self.stack.truncate(self.stack.len() - consumed);
        self.stack.push(value);
        Ok(())
    }

    /// Seal the completed graph as one atomic destination plan.
    ///
    /// # Errors
    ///
    /// Returns the term builder's reachability, capacity, or allocation
    /// rejection; the caller retains its recipe for a complete retry.
    pub fn finish(mut self) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        loop {
            if let (Some(plan), _) = self.finish_bounded(usize::MAX)? {
                return Ok(plan);
            }
        }
    }

    /// Advance final reachability and placement sealing without publishing a
    /// destination term. A rejected partial seal leaves the caller's immutable
    /// ETF recipe available for a complete source-free retry.
    ///
    /// # Errors
    ///
    /// Returns a build rejection if the value stack is incomplete or result
    /// selection, reachability, capacity, allocation, or placement sealing
    /// cannot complete.
    pub fn finish_bounded(
        &mut self,
        budget: usize,
    ) -> Result<(Option<PreparedTermBuildPlan>, usize), RegionSetTermBuildRejection> {
        if self.pending.is_some() || self.stack.len() != 1 {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        if self.seal.is_none() {
            self.builder.select_result(self.stack[0])?;
            let root = self
                .builder
                .root
                .ok_or(RegionSetTermBuildRejection::ResultSelection)?;
            self.seal = Some(SelectedTermBuildSeal::new(&self.builder, root)?);
        }
        let seal = self
            .seal
            .as_mut()
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
        let (done, work) = seal.advance(&self.builder, budget.max(1))?;
        if done {
            let seal = self
                .seal
                .take()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            let builder = std::mem::replace(&mut self.builder, GraphTermBuilder::new(0));
            return Ok((Some(seal.into_plan(builder)?), work));
        }
        Ok((None, work))
    }
}

impl Default for SelectedTermBuildSession {
    fn default() -> Self {
        Self::new()
    }
}

fn map_term_build_hamt_layout_rejection(
    rejection: super::super::super::hamt_layout::HamtLayoutRejection,
) -> RegionSetTermBuildRejection {
    use super::super::super::hamt_layout::HamtLayoutRejection;
    match rejection {
        HamtLayoutRejection::Allocation => RegionSetTermBuildRejection::Allocation,
        HamtLayoutRejection::Capacity => RegionSetTermBuildRejection::Capacity,
        HamtLayoutRejection::InvalidInput => RegionSetTermBuildRejection::InvalidBuiltTerm,
    }
}

#[cfg(test)]
mod tests {
    use super::map_census_consumer::map_census_consumer;
    use super::*;

    // Prefix initialization remains logical work even when the retained
    // marks are already initialized. This is the original unit-budget trace.
    #[test]
    fn map_census_preserves_prefix_initialization_receipts() {
        for empty in [false, true] {
            let mut builder = GraphTermBuilder::new(0);
            let key = builder.small(7).unwrap();
            let value = builder.small(9).unwrap();
            for _ in 0..2 {
                let mut pairs = BuildVec::new_in(capture_allocator());
                if !empty {
                    pairs.push((key, value));
                }
                let mut census = SelectedTermBuildMapCensus::new(
                    0,
                    pairs,
                    CanonicalMapBuildBudget::new(1, 1, 100, 4096),
                    &mut builder,
                )
                .unwrap();
                let mut receipts = Vec::new();
                loop {
                    let (result, work) = census.resume(&mut builder, 1).unwrap();
                    receipts.push(work);
                    if let Some(result) = result {
                        assert_eq!(result.total, usize::from(!empty));
                        assert_eq!(result.largest_key, usize::from(!empty));
                        break;
                    }
                }
                assert_eq!(receipts, vec![1; if empty { 3 } else { 5 }]);
            }
        }
    }

    #[test]
    fn map_census_refusal_does_not_poison_reused_marks() {
        let mut builder = GraphTermBuilder::new(1);
        let key = builder.push_value(TermBuildValue::ExistingRoot(0)).unwrap();
        let value = builder.small(9).unwrap();
        assert!(matches!(
            builder.canonical_map(
                &[(key, value)],
                CanonicalMapBuildBudget::new(1, 1, 100, 4096)
            ),
            Err(RegionSetTermBuildRejection::InvalidBuiltTerm)
        ));
        let key = builder.small(7).unwrap();
        assert!(
            builder
                .canonical_map(
                    &[(key, value)],
                    CanonicalMapBuildBudget::new(1, 1, 100, 4096)
                )
                .is_ok()
        );
        let work = census_source_work(&mut builder, &[key.value]);
        assert_eq!((work.total, work.largest_key), (1, 1));
        assert_eq!(builder.map_census.as_ref().unwrap().last_stamp, 3);
    }

    fn census_source_work(
        builder: &mut GraphTermBuilder<'_>,
        roots: &[usize],
    ) -> CanonicalMapSourceWork {
        builder.prepare_map_census_scratch().unwrap();
        canonical_map_semantic_source_work(
            &builder.values,
            &builder.nodes,
            builder.map_census.as_deref_mut().unwrap(),
            roots.iter().copied(),
            usize::MAX,
        )
        .unwrap()
    }

    #[test]
    fn map_census_keyless_preserves_allocation_fault_and_reset_progress() {
        let budget = CanonicalMapBuildBudget::new(1, 1, 1000, 4096);
        let mut builder = GraphTermBuilder::new(0);
        let key = builder.small(7).unwrap();
        MAP_CENSUS_ALLOCATION_FAULT.with(|armed| armed.set(true));
        builder.canonical_map(&[], budget).unwrap();
        assert!(builder.map_census.is_none());
        assert!(matches!(
            builder.canonical_map(&[(key, key)], budget),
            Err(RegionSetTermBuildRejection::Allocation)
        ));
        builder.canonical_map(&[(key, key)], budget).unwrap();
        let work = census_source_work(&mut builder, &[key.value]);
        assert_eq!((work.total, work.largest_key), (1, 1));

        let mut builder = GraphTermBuilder::new(0);
        let key = builder.small(7).unwrap();
        builder.small(9).unwrap();
        MAP_CENSUS_ALLOCATION_FAULT.with(|armed| armed.set(true));
        let mut census = SelectedTermBuildMapCensus::new(
            0,
            BuildVec::new_in(capture_allocator()),
            budget,
            &mut builder,
        )
        .unwrap();
        assert_eq!(census.stack.capacity(), 0);
        let mut receipts = Vec::new();
        loop {
            let (result, work) = census.resume(&mut builder, 1).unwrap();
            receipts.push(work);
            if let Some(result) = result {
                assert_eq!((result.total, result.largest_key), (0, 0));
                break;
            }
        }
        assert_eq!(receipts, vec![1; 3]);
        assert!(builder.map_census.is_none());
        assert!(matches!(
            builder.canonical_map(&[(key, key)], budget),
            Err(RegionSetTermBuildRejection::Allocation)
        ));
        builder.canonical_map(&[(key, key)], budget).unwrap();
        let work = census_source_work(&mut builder, &[key.value]);
        assert_eq!((work.total, work.largest_key), (1, 1));

        let scratch = builder.map_census.as_deref_mut().unwrap();
        scratch.last_stamp = usize::MAX;
        scratch.reserve_key_stamps(1).unwrap();
        let state = (scratch.last_stamp, scratch.reset_remaining);
        assert!(state.1 > 0);
        let mut census = SelectedTermBuildMapCensus::new(
            0,
            BuildVec::new_in(capture_allocator()),
            budget,
            &mut builder,
        )
        .unwrap();
        while census.resume(&mut builder, 1).unwrap().0.is_none() {}
        let scratch = builder.map_census.as_ref().unwrap();
        assert_eq!((scratch.last_stamp, scratch.reset_remaining), state);
        builder.canonical_map(&[], budget).unwrap();
        let scratch = builder.map_census.as_ref().unwrap();
        assert_eq!((scratch.last_stamp, scratch.reset_remaining), state);
        let work = census_source_work(&mut builder, &[key.value]);
        assert_eq!((work.total, work.largest_key), (1, 1));
        assert_eq!(builder.map_census.as_ref().unwrap().reset_remaining, 0);
    }

    #[test]
    fn map_census_lazy_owner_refuses_without_changing_recipe() {
        let mut builder = GraphTermBuilder::new(0);
        assert!(builder.map_census.is_none());
        let key = builder.small(1).unwrap();
        let value = builder.small(9).unwrap();
        assert!(builder.map_census.is_none());
        let geometry = (builder.values.len(), builder.nodes.len());
        MAP_CENSUS_ALLOCATION_FAULT.with(|armed| armed.set(true));
        assert!(matches!(
            builder.canonical_map(
                &[(key, value)],
                CanonicalMapBuildBudget::new(1, 1, 100, 4096)
            ),
            Err(RegionSetTermBuildRejection::Allocation)
        ));
        assert!(builder.map_census.is_none());
        assert_eq!((builder.values.len(), builder.nodes.len()), geometry);
        builder
            .canonical_map(
                &[(key, value)],
                CanonicalMapBuildBudget::new(1, 1, 100, 4096),
            )
            .unwrap();
        let work = census_source_work(&mut builder, &[key.value]);
        assert_eq!((work.total, work.largest_key), (1, 1));

        let mut session = SelectedTermBuildSession::new().into_transfer().restore();
        assert!(session.builder.map_census.is_none());
        session
            .apply_bounded(SelectedTermBuildStep::Small(1), 1)
            .unwrap();
        session
            .apply_bounded(SelectedTermBuildStep::Small(9), 1)
            .unwrap();
        let mut retained = false;
        loop {
            let progress = session
                .apply_bounded(
                    SelectedTermBuildStep::Map {
                        pair_count: 1,
                        budget: CanonicalMapBuildBudget::new(1, 1, 100, 4096),
                    },
                    1,
                )
                .unwrap();
            retained |= session.builder.map_census.is_some();
            if matches!(progress, SelectedTermBuildProgress::Complete { .. }) {
                break;
            }
            session = session.into_transfer().restore();
        }
        assert!(retained);
        loop {
            if let (Some(plan), _) = session.finish_bounded(1).unwrap() {
                drop(plan);
                // Completion installs a fresh builder for the next session.
                // The sealed plan has no census field; RAII owns retirement
                // of the previous builder's private scratch.
                assert!(session.builder.map_census.is_none());
                break;
            }
            session = session.into_transfer().restore();
        }
    }

    #[test]
    fn map_census_stamp_rollover_retains_partial_reset_across_custody() {
        let mut builder = GraphTermBuilder::new(0);
        let scalar = builder.small(1).unwrap();
        let key = builder.tuple(&[scalar, scalar]).unwrap();
        let work = census_source_work(&mut builder, &[key.value]);
        assert_eq!((work.total, work.largest_key), (5, 5));
        let pairs = || {
            let mut pairs = BuildVec::new_in(capture_allocator());
            pairs.push((key, scalar));
            pairs
        };
        let budget = CanonicalMapBuildBudget::new(1, 1, 1000, 4096);
        builder.map_census.as_mut().unwrap().last_stamp = usize::MAX;
        let mut census = SelectedTermBuildMapCensus::new(0, pairs(), budget, &mut builder).unwrap();
        assert_eq!(census.stamp_base, 0);
        assert_eq!(builder.map_census.as_ref().unwrap().last_stamp, 1);
        assert!(matches!(census.resume(&mut builder, 1).unwrap(), (None, 1)));
        assert_eq!(builder.map_census.as_ref().unwrap().reset_remaining, 2);

        let mut session = SelectedTermBuildSession::new();
        session.builder = builder;
        session.pending = Some(SelectedTermBuildPending::MapCensus(census));
        let mut session = session.into_transfer().restore();
        assert_eq!(
            session.builder.map_census.as_ref().unwrap().reset_remaining,
            2
        );
        // Retiring this private cursor leaves its unfinished reset in the
        // builder. An independently refused recipe cannot discard that state.
        drop(session.pending.take());
        let refused = SelectedTermBuildMapCensus::new(
            0,
            pairs(),
            CanonicalMapBuildBudget::new(1, 1, 2, 4096),
            &mut session.builder,
        );
        assert!(matches!(
            refused,
            Err(RegionSetTermBuildRejection::Capacity)
        ));
        assert_eq!(
            session.builder.map_census.as_ref().unwrap().reset_remaining,
            2
        );
        assert_eq!(session.builder.map_census.as_ref().unwrap().last_stamp, 1);

        // Another rollover during a partial reset restarts the complete old
        // extents. It still fits this new cursor's original prefix charge.
        session.builder.map_census.as_mut().unwrap().last_stamp = usize::MAX;
        let census =
            SelectedTermBuildMapCensus::new(0, pairs(), budget, &mut session.builder).unwrap();
        assert_eq!(
            session.builder.map_census.as_ref().unwrap().reset_remaining,
            3
        );
        session.pending = Some(SelectedTermBuildPending::MapCensus(census));
        let mut receipts = Vec::new();
        loop {
            let (result, work) = {
                let SelectedTermBuildSession {
                    builder, pending, ..
                } = &mut session;
                let Some(SelectedTermBuildPending::MapCensus(census)) = pending else {
                    panic!("map census cursor")
                };
                census.resume(builder, 1).unwrap()
            };
            receipts.push(work);
            if let Some(result) = result {
                assert_eq!((result.total, result.largest_key), (5, 5));
                break;
            }
            session = session.into_transfer().restore();
        }
        assert_eq!(receipts, vec![1; 10]);
        assert_eq!(
            session.builder.map_census.as_ref().unwrap().reset_remaining,
            0
        );
        assert_eq!(session.builder.map_census.as_ref().unwrap().last_stamp, 1);
        drop(session.pending.take());
        let work = census_source_work(&mut session.builder, &[key.value]);
        assert_eq!((work.total, work.largest_key), (5, 5));
        assert_eq!(session.builder.map_census.as_ref().unwrap().last_stamp, 2);
    }

    #[test]
    fn map_census_counts_overlapping_roots_independently() {
        let mut builder = GraphTermBuilder::new(0);
        let scalar = builder.small(1).unwrap();
        let first = builder.tuple(&[scalar, scalar]).unwrap();
        let second = builder.tuple(&[first, scalar]).unwrap();
        for _ in 0..2 {
            let work = census_source_work(&mut builder, &[first.value, second.value]);
            assert_eq!((work.total, work.largest_key), (14, 9));
        }
        let mut pairs = BuildVec::new_in(capture_allocator());
        pairs.push((first, scalar));
        pairs.push((second, scalar));
        let mut census = SelectedTermBuildMapCensus::new(
            0,
            pairs,
            CanonicalMapBuildBudget::new(2, 100, 10000, 1 << 20),
            &mut builder,
        )
        .unwrap();
        loop {
            if let (Some(work), _) = census.resume(&mut builder, 1).unwrap() {
                assert_eq!((work.total, work.largest_key), (14, 9));
                break;
            }
        }
    }

    #[test]
    fn map_census_decoded_multiple_key_roots_keep_payloads() {
        let mut session = SelectedTermBuildSession::new();
        for key in [1, 2] {
            session
                .apply_bounded(SelectedTermBuildStep::Small(key), 1)
                .unwrap();
            loop {
                if matches!(
                    session
                        .apply_bounded(SelectedTermBuildStep::Tuple(1), 1)
                        .unwrap(),
                    SelectedTermBuildProgress::Complete { .. }
                ) {
                    break;
                }
            }
            session
                .apply_bounded(SelectedTermBuildStep::Small(key + 10), 1)
                .unwrap();
        }
        loop {
            let progress = session
                .apply_bounded(
                    SelectedTermBuildStep::Map {
                        pair_count: 2,
                        budget: CanonicalMapBuildBudget::new(2, 100, 10000, 1 << 20),
                    },
                    1,
                )
                .unwrap();
            if matches!(progress, SelectedTermBuildProgress::Complete { .. }) {
                break;
            }
            session = session.into_transfer().restore();
        }
        let plan = session.finish().unwrap();
        let TermBuildValue::Node(root) = plan.values[plan.root] else {
            panic!("map root")
        };
        let TermBuildNode::FlatMap {
            pair_count,
            children,
        } = &plan.nodes[root]
        else {
            panic!("map root")
        };
        assert_eq!(*pair_count, 2);
        for (index, pair) in children.chunks_exact(2).enumerate() {
            let TermBuildValue::Node(key) = plan.values[pair[0]] else {
                panic!("tuple key")
            };
            let TermBuildNode::Tuple { fields } = &plan.nodes[key] else {
                panic!("tuple key")
            };
            assert_eq!(fields.len(), 1);
            assert!(
                matches!(plan.values[fields[0]], TermBuildValue::Small(value) if value == index as i64 + 1)
            );
            assert!(
                matches!(plan.values[pair[1]], TermBuildValue::Small(value) if value == index as i64 + 11)
            );
        }
    }

    #[test]
    fn map_census_workspace_refusal_allows_clean_retry() {
        let mut builder = GraphTermBuilder::new(0);
        let first = builder.small(1).unwrap();
        let second = builder.small(2).unwrap();
        let deep = builder.tuple(&[first, first]).unwrap();
        let pairs = [(deep, first), (second, first)];
        assert!(matches!(
            builder.canonical_map(&pairs, CanonicalMapBuildBudget::new(2, 100, 10000, 0)),
            Err(RegionSetTermBuildRejection::Capacity)
        ));
        assert!(
            builder
                .canonical_map(&pairs, CanonicalMapBuildBudget::new(2, 100, 10000, 1 << 20))
                .is_ok()
        );
        let work = census_source_work(&mut builder, &[deep.value, second.value]);
        assert_eq!((work.total, work.largest_key), (6, 5));
    }

    #[test]
    fn map_census_consumer_controls() {
        for producer in ["sync", "decoded"] {
            map_census_consumer(producer, "sibling", 0, 0, 1, 1, true);
        }

        for family in ["sibling", "deep", "empty", "nonmap"] {
            let (sync, _, _, _) = map_census_consumer("sync", family, 3, 3, 1, 2, false);
            let (decoded, _, _, _) = map_census_consumer("decoded", family, 3, 3, 1, 2, false);
            assert_eq!(sync, decoded);
            let (ordinary, work, _, _) = map_census_consumer("decoded", family, 3, 3, 1, 2, false);
            let (transferred, transferred_work, _, _) =
                map_census_consumer("decoded", family, 3, 3, 1, 2, true);
            assert_eq!(ordinary, transferred);
            assert_eq!(work, transferred_work);
        }
        for family in ["sibling", "deep", "shared", "empty", "nonmap"] {
            map_census_consumer("sync", family, 3, 3, 1, 2, false);
        }
    }

    #[test]
    #[ignore = "matched owning-crate map construction fixed-work consumer"]
    fn measure_map_census() {
        super::map_census_consumer::run_map_census_consumer();
    }

    #[test]
    fn large_map_routes_use_only_the_unspent_semantic_work_envelope() {
        let mut builder = GraphTermBuilder::new(0);
        let mut pairs = Vec::new();
        for key in 0..33 {
            pairs.push((builder.small(key).unwrap(), builder.nil().unwrap()));
        }
        let budget = |maximum_semantic_work| {
            CanonicalMapBuildBudget::new(33, 4096, maximum_semantic_work, 1 << 20)
        };
        let (mut lower, mut upper) = (0, 100_000);
        while lower < upper {
            let middle = lower + (upper - lower) / 2;
            if builder
                .check_canonical_map_budget(&pairs, budget(middle))
                .is_ok()
            {
                upper = middle;
            } else {
                lower = middle + 1;
            }
        }
        assert_eq!(
            builder.check_canonical_map_budget(&pairs, budget(lower)),
            Ok(0)
        );
        let before = (builder.values.len(), builder.nodes.len());
        assert!(matches!(
            builder.canonical_map(&pairs, budget(lower)),
            Err(RegionSetTermBuildRejection::Capacity)
        ));
        assert_eq!((builder.values.len(), builder.nodes.len()), before);
        builder.canonical_map(&pairs, budget(lower + 4096)).unwrap();
        assert!(matches!(
            builder.nodes.last(),
            Some(TermBuildNode::HamtMap { .. })
        ));
    }

    #[test]
    fn canonical_map_saturates_only_the_conservative_work_estimate() {
        let count = 1_000_001;
        let estimate = |ceiling| {
            GraphTermBuilder::check_canonical_map_budget_after_source_work(
                count,
                CanonicalMapBuildBudget::new(count, count * 65, ceiling, 0),
                CanonicalMapSourceWork {
                    total: count * 2 + 1,
                    largest_key: count + 1,
                },
            )
        };
        assert_eq!(estimate(usize::MAX), Ok(usize::MAX));
        assert_eq!(
            estimate(usize::MAX - 1),
            Err(RegionSetTermBuildRejection::Capacity)
        );
        let mut builder = GraphTermBuilder::new(0);
        let mut census = SelectedTermBuildMapCensus::new(
            0,
            BuildVec::new_in(capture_allocator()),
            CanonicalMapBuildBudget::new(0, 0, usize::MAX, 0),
            &mut builder,
        )
        .unwrap();
        census.key_work = usize::MAX;
        assert_eq!(census.charge(1), Err(RegionSetTermBuildRejection::Capacity));
    }
}
