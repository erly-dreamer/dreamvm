use std::any::Any;
use std::sync::Arc;

use dreamvm_core_bif::registry::fallback_ets_registry;
use dreamvm_core_bif::yielding::ExcClass;
use dreamvm_core_bif::{
    AtomMapSchema, BIF_RAW, BifCtx, BifErr, BifRet, BifVal, CoreBifEnv, CoreBifMeta,
    ExtensionError, FlatMapValues, RegionOwnerBifExt, TermView,
};
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_heap::cold_resources::{SharedColdResourceTable, read_cold_handle_in_heap};
use dreamvm_core_word::{AtomTable, NodeIdentityTable, RawWord};
use dreamvm_resources::core_resource::{CoreResource, ResourceState};
use erly_symbols::Atom;

use crate::ExceptionClass;
use crate::core_codec::{
    BeamDecode, BeamEncode, BifCtxSink, CoreDecodeError, CoreEncodeError, TurnByteScratch,
};
use crate::typed_bif::{TypedBifNodeCtx, TypedBifRaiseError, make_typed_bif_decoder};

/// The calling process's heap, work budget, and VM services.
///
/// **Use `&mut BifEnv<'_, 'call>` in callback signatures.** The borrow of the
/// environment needs its own lifetime. Writing `&'a mut BifEnv<'a, 'call>`
/// forces the borrow to last as long as the environment's access to the heap.
///
/// Values built or read through this environment stay valid for the call.
/// Borrowed views hold a read borrow until their last use.
pub struct BifEnv<'a, 'call> {
    ctx: &'a mut BifCtx<'call>,
    bad_culprit: &'a mut RawWord,
    meta: &'a CoreBifMeta<'a>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<BifEnv<'static, 'static>>() <= 24);

impl<'a, 'call> BifEnv<'a, 'call> {
    /// Lends the public environment to a generated BIF shim.
    #[doc(hidden)]
    #[inline]
    pub fn from_core(env: &'a mut CoreBifEnv<'_, 'call, '_>) -> Self {
        Self {
            ctx: env.ctx,
            bad_culprit: &mut env.bad_culprit,
            meta: &env.meta,
        }
    }

    /// Lends the reader and VM tables to the generated typed decoder.
    #[doc(hidden)]
    pub fn decoder_parts(
        &self,
    ) -> (
        dreamvm_core_heap::TurnRead<'_, 'call>,
        &AtomTable,
        &SharedColdResourceTable,
    ) {
        (
            self.ctx.heap.turn_read(),
            self.meta.atoms,
            self.meta.resources,
        )
    }

    /// Decodes a term to an owned Rust value.
    ///
    /// # Errors
    ///
    /// A decode error if the term does not match `T`.
    pub fn decode<T: for<'de> BeamDecode<'de>>(
        &self,
        val: BifVal<'call>,
    ) -> Result<T, CoreDecodeError> {
        let scratch = TurnByteScratch::new();
        let node_ctx = TypedBifNodeCtx::from_atoms(self.meta.atoms);
        let read = self.ctx.heap.turn_read();
        let decoder = make_typed_bif_decoder(
            &read,
            self.meta.atoms,
            self.meta.resources,
            &scratch,
            &node_ctx,
        );
        decoder.decode(read.brand(val.raw(BIF_RAW)))
    }

    /// Encodes a Rust value on the caller's heap, using the VM's atom, resource,
    /// and node tables.
    ///
    /// # Errors
    ///
    /// An encode error if the value cannot be stored.
    pub fn encode<T: BeamEncode>(&mut self, value: &T) -> Result<BifVal<'call>, CoreEncodeError> {
        let local = self
            .meta
            .atoms
            .node_table()
            .and_then(NodeIdentityTable::local);
        let mut sink =
            BifCtxSink::new(self.ctx, self.meta.atoms).with_shared_cold_table(self.meta.resources);
        if let Some(nodes) = self.meta.atoms.node_table() {
            sink = sink.with_node_table(nodes);
        }
        if let Some((ref name, creation)) = local {
            sink = sink.with_local_node(name.as_str(), creation);
        }
        sink.encode_val(value)
    }

    /// Inspects a BEAM term in place.
    pub fn view(&self, val: BifVal<'call>) -> TermView<'_, 'call> {
        TermView::new(&self.ctx.heap, self.meta.atoms, val)
    }

    /// Interns a BEAM atom in the caller's VM.
    ///
    /// # Errors
    ///
    /// `BadArg` for an atom longer than 255 characters or `SystemLimit` for a full atom table.
    pub fn atom(&self, name: &str) -> Result<BifVal<'call>, BifErr> {
        if dreamvm_core_bif::term_ops::exceeds_atom_char_limit(name) {
            return Err(BifErr::BadArg);
        }
        self.meta
            .atoms
            .try_intern(name)
            .map(|index| BifVal::atom(BIF_RAW, index))
            .map_err(|_| BifErr::SystemLimit)
    }

    /// Builds a binary on the caller's heap.
    ///
    /// # Errors
    ///
    /// `SystemLimit` if the byte size exceeds the VM limit or allocation fails.
    pub fn binary(&mut self, bytes: &[u8]) -> Result<BifVal<'call>, BifErr> {
        self.ctx.try_binary(bytes)
    }

    /// Builds a tuple from a slice.
    ///
    /// # Errors
    ///
    /// `SystemLimit` if the tuple exceeds the arity limit or allocation fails.
    pub fn tuple(&mut self, elems: &[BifVal<'call>]) -> Result<BifVal<'call>, BifErr> {
        self.ctx.try_tuple(elems)
    }

    /// Builds a proper list from a slice.
    ///
    /// # Errors
    ///
    /// `SystemLimit` if the list exceeds the length limit or allocation fails.
    pub fn list(&mut self, elems: &[BifVal<'call>]) -> Result<BifVal<'call>, BifErr> {
        self.ctx.try_list(elems)
    }

    /// Builds a two-element tuple without staging a dynamically sized buffer.
    ///
    /// # Errors
    ///
    /// `SystemLimit` if the heap has no room.
    #[inline]
    pub fn tuple2(&mut self, a: BifVal<'call>, b: BifVal<'call>) -> Result<BifVal<'call>, BifErr> {
        self.ctx.try_tuple2(a, b)
    }

    /// Builds a three-element tuple without staging a dynamically sized buffer.
    ///
    /// # Errors
    ///
    /// `SystemLimit` if the heap has no room.
    #[inline]
    pub fn tuple3(
        &mut self,
        a: BifVal<'call>,
        b: BifVal<'call>,
        c: BifVal<'call>,
    ) -> Result<BifVal<'call>, BifErr> {
        self.ctx.try_tuple3(a, b, c)
    }

    /// Builds `{ok, Value}`.
    ///
    /// # Errors
    ///
    /// `SystemLimit` if the heap has no room.
    #[inline]
    pub fn ok_tuple(&mut self, value: BifVal<'call>) -> Result<BifVal<'call>, BifErr> {
        self.tuple2(BifVal::atom(BIF_RAW, dreamvm_core_word::ATOM_OK), value)
    }

    /// Builds `{error, Value}`.
    ///
    /// # Errors
    ///
    /// `SystemLimit` if the heap has no room.
    #[inline]
    pub fn error_tuple(&mut self, value: BifVal<'call>) -> Result<BifVal<'call>, BifErr> {
        self.tuple2(BifVal::atom(BIF_RAW, dreamvm_core_word::ATOM_ERROR), value)
    }

    /// Prepends a value to a list or constructs an improper list.
    ///
    /// # Errors
    ///
    /// `SystemLimit` if the heap has no room.
    #[inline]
    pub fn cons(
        &mut self,
        head: BifVal<'call>,
        tail: BifVal<'call>,
    ) -> Result<BifVal<'call>, BifErr> {
        self.ctx.try_cons(head, tail)
    }

    /// Registers a set of atom keys with the caller's VM.
    ///
    /// # Errors
    ///
    /// `BadArg` for empty or duplicate keys or a missing VM, or `SystemLimit` for capacity limits.
    pub fn pin_atom_map_schema(&mut self, keys: &[Atom]) -> Result<AtomMapSchema, BifErr> {
        self.meta.pin_atom_map_schema(self.ctx, keys)
    }

    /// Extracts the values for an exact match of the schema's keys, in declaration order.
    ///
    /// # Errors
    ///
    /// `BadMap` if the input is not a map, or `BadArg` for a foreign schema or an incorrectly sized output slice.
    pub fn extract_schema_values(
        &mut self,
        map: BifVal<'call>,
        schema: &AtomMapSchema,
        out: &mut [Option<BifVal<'call>>],
    ) -> Result<bool, BifErr> {
        self.meta
            .extract_schema_values(self.ctx, self.bad_culprit, map, schema, out)
    }

    /// Builds a map with values in schema slot order.
    ///
    /// # Errors
    ///
    /// `BadArg` for a foreign schema or the wrong number of values, or `SystemLimit` if allocation fails.
    pub fn alloc_map_with_schema(
        &mut self,
        schema: &AtomMapSchema,
        vals: &[BifVal<'call>],
    ) -> Result<BifVal<'call>, BifErr> {
        self.meta.alloc_schema_map(self.ctx, schema, vals, false)
    }

    /// Builds a map with values in schema declaration order.
    ///
    /// # Errors
    ///
    /// The same errors as [`Self::alloc_map_with_schema`].
    pub fn alloc_map_with_schema_input_order(
        &mut self,
        schema: &AtomMapSchema,
        vals: &[BifVal<'call>],
    ) -> Result<BifVal<'call>, BifErr> {
        self.meta.alloc_schema_map(self.ctx, schema, vals, true)
    }

    /// Makes a pinned map schema's keys readable in this call.
    ///
    /// # Errors
    ///
    /// `BadArg` if the schema does not belong to this VM.
    pub fn cover_schema(&mut self, schema: &AtomMapSchema) -> Result<(), BifErr> {
        self.meta.cover_schema(self.ctx, schema)
    }

    /// Borrows values from a map built with the given pinned schema.
    ///
    /// Call [`Self::cover_schema`] first if the schema's literals need to be
    /// brought into the current heap view.
    ///
    /// # Errors
    ///
    /// `BadArg` if the schema does not belong to this VM.
    pub fn match_map_descriptor(
        &self,
        map: BifVal<'call>,
        schema: &AtomMapSchema,
    ) -> Result<Option<FlatMapValues<'_, 'call>>, BifErr> {
        self.meta.match_map_descriptor(self.ctx, map, schema)
    }

    /// Charges work proportional to the number of items inspected.
    #[inline]
    pub fn charge_items(&mut self, items: usize) {
        self.ctx.charge_items(items);
    }

    /// Charges work proportional to the number of bytes processed.
    #[inline]
    pub fn charge_bytes(&mut self, bytes: usize) {
        self.ctx.charge_bytes(bytes);
    }

    /// Charges a known number of reductions for work performed.
    #[inline]
    pub fn charge_work(&mut self, reductions: u32) {
        self.ctx.charge_work(reductions);
    }

    /// The caller's remaining reduction budget.
    pub fn reductions_remaining(&self) -> u32 {
        self.ctx.reductions_remaining
    }

    /// Nanoseconds on the VM's monotonic clock.
    pub fn monotonic_ns(&self) -> i64 {
        self.ctx.monotonic_ns()
    }

    /// Nanoseconds on the VM's system clock.
    pub fn system_time_ns(&self) -> i64 {
        self.ctx.system_time_ns()
    }

    /// Nanoseconds elapsed on the VM's monotonic clock.
    pub fn elapsed_monotonic_ns(&self) -> u128 {
        self.ctx.elapsed_monotonic_ns()
    }

    /// Gets a VM extension by its Rust type, when available.
    pub fn extension<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.try_extension().ok().flatten()
    }

    /// Gets a VM extension by its Rust type.
    ///
    /// # Errors
    ///
    /// Returns [`ExtensionError`] after shutdown or from a library reloaded by `dreamvm dev`.
    pub fn try_extension<T: Any + Send + Sync>(&self) -> Result<Option<Arc<T>>, ExtensionError> {
        self.meta.try_extension()
    }

    /// Runs a short, non-blocking read of a resource under its shard read lock.
    ///
    /// **The closure must leave the resource tables alone and keep all custody
    /// alive until it returns.** Re-entry or dropping custody can deadlock
    /// under the lock. Decode an owned resource for work outside the lock or
    /// when a resource's type must be resolved across a dev reload.
    ///
    /// Returns `None` if the resource has another type, is busy or closed, or
    /// belongs to an incompatible generation.
    pub fn with_resource<T: ResourceState, R>(
        &self,
        val: BifVal<'call>,
        f: impl FnOnce(&T) -> R,
    ) -> Option<R> {
        let id = read_cold_handle_in_heap(&self.ctx.heap, val.raw(BIF_RAW))?;
        CoreResource::<T>::try_with_shared_value(self.meta.resources, id, f)
    }
}

/// A BEAM failure to raise if the callback returns it. Constructing it leaves
/// the caller's exception state untouched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BifFailure<'call> {
    /// A standard BIF error.
    Err(BifErr),
    /// The offending term in a `{badmap, Term}` reason.
    BadMap(BifVal<'call>),
    /// The missing key in a `{badkey, Key}` reason.
    BadKey(BifVal<'call>),
    /// An Erlang exception with a reason already built in this call.
    Raise {
        /// The BEAM exception class.
        class: ExceptionClass,
        /// The reason term built on the caller's heap.
        reason: BifVal<'call>,
    },
}

impl From<BifErr> for BifFailure<'_> {
    fn from(err: BifErr) -> Self {
        Self::Err(err)
    }
}

impl From<CoreDecodeError> for BifFailure<'_> {
    fn from(_: CoreDecodeError) -> Self {
        Self::Err(BifErr::BadArg)
    }
}

impl From<CoreEncodeError> for BifFailure<'_> {
    fn from(err: CoreEncodeError) -> Self {
        Self::Err(err.into_bif_err())
    }
}

/// Lowers a raw callback's return at the generated call boundary.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "invalid return type for a raw BIF",
    note = "return BifRet, Result<BifVal, BifErr>, or Result<BifVal, BifFailure>"
)]
pub trait RawBifReturn<'call> {
    fn lower(self, env: &mut CoreBifEnv<'_, 'call, '_>) -> BifRet<'call>;
}

impl<'call> RawBifReturn<'call> for BifRet<'call> {
    #[inline]
    fn lower(self, _: &mut CoreBifEnv<'_, 'call, '_>) -> BifRet<'call> {
        self
    }
}

impl<'call> RawBifReturn<'call> for Result<BifVal<'call>, BifErr> {
    #[inline]
    fn lower(self, _: &mut CoreBifEnv<'_, 'call, '_>) -> BifRet<'call> {
        match self {
            Ok(val) => BifRet::ok(val),
            Err(err) => BifRet::err(err),
        }
    }
}

impl<'call> RawBifReturn<'call> for Result<BifVal<'call>, BifFailure<'call>> {
    #[inline]
    fn lower(self, env: &mut CoreBifEnv<'_, 'call, '_>) -> BifRet<'call> {
        match self {
            Ok(val) => BifRet::ok(val),
            Err(BifFailure::Err(err)) => BifRet::err(err),
            Err(BifFailure::BadMap(val)) => {
                env.bad_culprit = val.raw(BIF_RAW);
                BifRet::err(BifErr::BadMap)
            }
            Err(BifFailure::BadKey(val)) => {
                env.bad_culprit = val.raw(BIF_RAW);
                BifRet::err(BifErr::BadKey)
            }
            Err(BifFailure::Raise { class, reason }) => {
                let class = match class {
                    ExceptionClass::Error => ExcClass::Error,
                    ExceptionClass::Exit => ExcClass::Exit,
                    ExceptionClass::Throw => ExcClass::Throw,
                };
                (env.meta.raise_term)(class, reason)
            }
        }
    }
}

/// Calls a raw BIF callback on a fresh test heap without starting a VM.
///
/// The closure can encode inputs on the heap and call the Rust function
/// directly. Its reply is decoded before the heap and call brand go away.
pub struct BifTestHarness;

impl BifTestHarness {
    /// Runs a callback and decodes its result.
    ///
    /// # Errors
    ///
    /// `SystemLimit` if allocation fails, `BadArg` for a reply of the wrong shape, or the callback's error.
    pub fn run<T: for<'de> BeamDecode<'de>>(
        f: impl for<'call> FnOnce(&mut BifEnv<'_, 'call>) -> Result<BifVal<'call>, BifErr>,
    ) -> Result<T, BifErr> {
        let atoms = AtomTable::with_bootstrap();
        let resources = SharedColdResourceTable::new();
        let mut heap = RegionOwner::with_capacity(4096, 64);
        heap.with_bif_ctx(|ctx| {
            let mut core =
                CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, fallback_ets_registry());
            core.meta.resources = &resources;
            let mut env = BifEnv::from_core(&mut core);
            let value = f(&mut env)?;
            env.decode(value).map_err(|_| BifErr::BadArg)
        })
        .ok_or(BifErr::SystemLimit)?
        .0
    }
}
