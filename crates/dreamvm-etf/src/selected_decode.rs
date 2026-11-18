//! Selected ETF semantic compilation for destination-owned term builds.

use std::fmt;

use dreamvm_term::{
    BuiltTerm, CanonicalMapBuildBudget, IdentityClassificationError, OwnedBinaryBytes,
    OwnedBitstringBytes, PreparedTermBuildPlan, RegionSetTermBuildRejection,
    SelectedTermBuildProgress, SelectedTermBuildSession, SelectedTermBuildSessionTransfer,
    SelectedTermBuildStep, TermBuilder, VmIdentityDomain, VmIdentityError,
};
use erly_etf::{Sign, Term};
use erly_symbols::Atom;

use crate::{DecodeLimits, EtfError};

/// Normalized selected `binary_to_term/2` options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct SelectedEtfDecodeOptions {
    safe: bool,
    used: bool,
}

impl SelectedEtfDecodeOptions {
    /// Seal the two OTP flags after BIF-list validation.
    #[must_use]
    pub const fn new(safe: bool, used: bool) -> Self {
        Self { safe, used }
    }

    /// Whether atom and export lookup must be non-creating.
    #[must_use]
    pub const fn safe(self) -> bool {
        self.safe
    }

    /// Whether the result recipe is wrapped as `{Term, BytesUsed}`.
    #[must_use]
    pub const fn used(self) -> bool {
        self.used
    }
}

/// Atom/export authority required by one decoded semantic item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedEtfDecodeAdmission {
    /// Look up an existing item without creating it.
    ExistingOnly,
    /// Require an already active export without staging one.
    ActiveOnly,
    /// Admit or stage an item under scheduler authority.
    Admit,
}

/// One ordered scheduler-owned effect requested by pure ETF decoding.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedEtfDecodeEffect {
    /// Look up or admit one atom occurrence in wire order.
    Atom {
        /// Canonical atom identity.
        atom: Atom,
        /// Safe lookup versus trusted admission.
        admission: SelectedEtfDecodeAdmission,
    },
    /// Check or stage one external function export.
    Export {
        /// Module atom.
        module: Atom,
        /// Function atom.
        function: Atom,
        /// Full ETF arity.
        arity: u32,
        /// Active-only safe lookup versus trusted staging.
        admission: SelectedEtfDecodeAdmission,
    },
    /// Recover a live same-VM MagicRef payload, if one remains.
    RecoverMagic {
        /// Canonical receiving-domain reference identity.
        reference: dreamvm_term::Ref,
    },
}

/// Scheduler resolution for one exact decode effect request.
#[doc(hidden)]
pub enum SelectedEtfDecodeEffectResolution {
    /// Atom or export authority accepted the request.
    Accepted,
    /// Authority rejected the request with OTP `badarg` semantics.
    Rejected,
    /// Same-VM recovery found or did not find a live payload.
    Recovered(Option<dreamvm_term::MagicPayload>),
}

/// Invalid request-resolution pairing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedEtfDecodeProtocolFailure {
    /// Atom/export resolution was supplied for recovery, or conversely.
    ResolutionKind,
}

/// Terminal selected raw-decode failure.
#[derive(Debug)]
#[doc(hidden)]
pub enum SelectedEtfDecodeFailure {
    /// Malformed input or an OTP semantic rejection.
    Badarg(EtfError),
    /// The caller-selected semantic admission envelope was exhausted.
    SystemLimit,
    /// Host session storage could not be reserved.
    Capacity,
}

/// Finite admission envelope for one decoded ETF semantic recipe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct SelectedEtfTermBuildLimits {
    maximum_terms: usize,
    maximum_scalar_bytes: usize,
}

impl SelectedEtfTermBuildLimits {
    /// Seal one explicit term-count and scalar-byte envelope.
    #[must_use]
    pub const fn new(maximum_terms: usize, maximum_scalar_bytes: usize) -> Self {
        Self {
            maximum_terms,
            maximum_scalar_bytes,
        }
    }

    /// An envelope with no caller-selected term-count or scalar-byte ceiling.
    #[must_use]
    pub const fn unlimited() -> Self {
        Self::new(usize::MAX, usize::MAX)
    }
}

/// Failure to compile one structurally validated ETF value.
#[derive(Debug)]
#[doc(hidden)]
pub enum SelectedEtfTermBuildRecipeFailure {
    /// Fallible immutable-recipe storage could not be reserved.
    Allocation,
    /// The explicit envelope, representation bound or node directory quota
    /// was exhausted.
    Capacity,
    /// A pid, port, or reference was invalid for the receiving VM.
    Identity(IdentityClassificationError),
    /// The receiving VM could not mint its normalized local-fun creator.
    LocalIdentity(VmIdentityError),
}

impl fmt::Display for SelectedEtfTermBuildRecipeFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Allocation => formatter.write_str("ETF semantic recipe allocation refused"),
            Self::Capacity => formatter.write_str("ETF semantic recipe capacity exhausted"),
            Self::Identity(error) => {
                write!(formatter, "ETF identity classification failed: {error}")
            }
            Self::LocalIdentity(error) => {
                write!(
                    formatter,
                    "ETF local-fun identity normalization failed: {error}"
                )
            }
        }
    }
}

impl std::error::Error for SelectedEtfTermBuildRecipeFailure {}

impl From<IdentityClassificationError> for SelectedEtfTermBuildRecipeFailure {
    fn from(error: IdentityClassificationError) -> Self {
        match error {
            IdentityClassificationError::NodeEntryCapacity => Self::Capacity,
            error => Self::Identity(error),
        }
    }
}

impl From<VmIdentityError> for SelectedEtfTermBuildRecipeFailure {
    fn from(error: VmIdentityError) -> Self {
        Self::LocalIdentity(error)
    }
}

/// One immutable postfix operation in the selected ETF recipe.
///
/// Borrowing these operations grants no destination or admission authority.
/// Compound operations consume their already decoded children in source order.
#[derive(Debug)]
#[doc(hidden)]
pub enum SelectedEtfTermBuildOp {
    /// Nil value in the validated recipe.
    Nil,
    /// Small value in the validated recipe.
    Small(i64),
    /// BigInt value in the validated recipe.
    BigInt(Sign, Box<[u8]>),
    /// Float value in the validated recipe.
    Float(f64),
    /// Atom value in the validated recipe.
    Atom(Atom),
    /// Binary value in the validated recipe.
    Binary(Box<[u8]>),
    /// BitBinary value in the validated recipe.
    BitBinary(Box<[u8]>, u64),
    /// Pid value in the validated recipe.
    Pid(dreamvm_term::Pid),
    /// Port value in the validated recipe.
    Port(dreamvm_term::Port),
    /// Reference value in the validated recipe.
    Reference(dreamvm_term::Ref),
    /// MagicReference value in the validated recipe.
    MagicReference(dreamvm_term::Ref, dreamvm_term::MagicPayload),
    /// Tuple value in the validated recipe.
    Tuple(usize),
    /// List value in the validated recipe.
    List(usize),
    /// Map value in the validated recipe.
    Map(usize),
    /// NativeRecord value in the validated recipe.
    NativeRecord {
        /// module value in the validated recipe.
        module: Atom,
        /// name value in the validated recipe.
        name: Atom,
        /// is exported value in the validated recipe.
        is_exported: bool,
        /// field names value in the validated recipe.
        field_names: Box<[Atom]>,
    },
    /// ExternalFun value in the validated recipe.
    ExternalFun {
        /// module value in the validated recipe.
        module: Atom,
        /// function value in the validated recipe.
        function: Atom,
        /// arity value in the validated recipe.
        arity: u32,
    },
    /// LocalFun value in the validated recipe.
    LocalFun {
        /// module value in the validated recipe.
        module: Atom,
        /// creator value in the validated recipe.
        creator: dreamvm_term::Pid,
        /// arity value in the validated recipe.
        arity: u32,
        /// index value in the validated recipe.
        index: u32,
        /// old index value in the validated recipe.
        old_index: i32,
        /// old uniq value in the validated recipe.
        old_uniq: u32,
        /// new uniq value in the validated recipe.
        new_uniq: [u8; 16],
        /// environment count value in the validated recipe.
        environment_count: usize,
    },
}

mod cursor;
pub use cursor::{
    B2tBuildFailure, B2tMeasure, b2t_build_in_young_cursor, b2t_measure_uncompressed,
};
mod wire;
use wire::ReadCursor;

use SelectedEtfTermBuildOp as BuildOp;

mod direct_tag {
    pub const RECORD: u8 = 67;
    pub const NEW_FLOAT: u8 = 70;
    pub const BIT_BINARY: u8 = 77;
    pub const COMPRESSED: u8 = 80;
    pub const ATOM_CACHE_REF: u8 = 82;
    pub const NEW_PID: u8 = 88;
    pub const NEW_PORT: u8 = 89;
    pub const NEWER_REFERENCE: u8 = 90;
    pub const SMALL_INTEGER: u8 = 97;
    pub const INTEGER: u8 = 98;
    pub const FLOAT: u8 = 99;
    pub const ATOM: u8 = 100;
    pub const REFERENCE: u8 = 101;
    pub const PORT: u8 = 102;
    pub const PID: u8 = 103;
    pub const SMALL_TUPLE: u8 = 104;
    pub const LARGE_TUPLE: u8 = 105;
    pub const NIL: u8 = 106;
    pub const STRING: u8 = 107;
    pub const LIST: u8 = 108;
    pub const BINARY: u8 = 109;
    pub const SMALL_BIG: u8 = 110;
    pub const LARGE_BIG: u8 = 111;
    pub const NEW_FUN: u8 = 112;
    pub const EXPORT: u8 = 113;
    pub const NEW_REFERENCE: u8 = 114;
    pub const SMALL_ATOM: u8 = 115;
    pub const MAP: u8 = 116;
    pub const FUN: u8 = 117;
    pub const ATOM_UTF8: u8 = 118;
    pub const SMALL_ATOM_UTF8: u8 = 119;
    pub const V4_PORT: u8 = 120;
    pub const LOCAL: u8 = 121;
    pub const ATOM_INTERNAL_REF2: u8 = 73;
    pub const ATOM_INTERNAL_REF3: u8 = 75;
}

/// Scalar allowance for one actual binary_to_term invocation.
/// Physical continuation slices never replenish this receipt.
#[doc(hidden)]
pub struct SelectedEtfDecodeBudget {
    remaining: Option<usize>,
    refill: bool,
    pending_sizing: usize,
}

impl SelectedEtfDecodeBudget {
    /// Begin with actual caller units after any unsettled entry fraction.
    #[must_use]
    pub fn new(units: usize) -> Self {
        Self {
            remaining: Some(units),
            refill: false,
            pending_sizing: 0,
        }
    }

    fn unbounded() -> Self {
        Self {
            remaining: None,
            refill: false,
            pending_sizing: 0,
        }
    }

    /// Rejoin actual fcalls. Only an explicit logical trap opens a new quota.
    pub fn rejoin(&mut self, units: usize) {
        if self.refill {
            self.remaining = Some(units);
            self.refill = false;
        } else if let Some(remaining) = &mut self.remaining {
            *remaining = (*remaining).min(units.saturating_sub(self.pending_sizing));
        }
    }

    /// Whether the caller must surrender its logical invocation.
    #[must_use]
    pub fn needs_refill(&self) -> bool {
        self.refill
    }

    /// Whether all units in the current invocation have been spent.
    #[must_use]
    pub fn is_spent(&self) -> bool {
        self.available() == 0
    }

    fn available(&self) -> usize {
        self.remaining.unwrap_or(usize::MAX)
    }

    /// Debit completed work, capped by the invocation's original allowance.
    pub fn consume(&mut self, units: usize) -> usize {
        let charged = units.min(self.available());
        if let Some(remaining) = &mut self.remaining {
            *remaining -= charged;
        }
        charged
    }

    fn bill_sizing(&mut self, charged: usize) -> usize {
        if self.remaining.is_none() {
            charged
        } else {
            self.pending_sizing += charged;
            0
        }
    }

    fn settle_sizing(&mut self) -> usize {
        std::mem::take(&mut self.pending_sizing)
    }

    /// Request the existing caller's budget-exhaustion boundary.
    pub fn request_refill(&mut self) {
        self.refill = true;
    }
}

enum DirectDecodeFrame {
    Tuple {
        remaining: usize,
        arity: usize,
    },
    List {
        remaining: usize,
        length: usize,
    },
    Map {
        remaining: usize,
        pairs: usize,
    },
    NativeRecord {
        remaining: usize,
        module: Atom,
        name: Atom,
        is_exported: bool,
        field_names: Box<[Atom]>,
    },
    Local {
        expected_hash: u32,
        body_start: usize,
        generation: usize,
    },
    NewFun {
        remaining: usize,
        environment_count: usize,
        module: Atom,
        creator: dreamvm_term::Pid,
        arity: u32,
        index: u32,
        old_index: i32,
        old_uniq: u32,
        new_uniq: [u8; 16],
    },
}

enum DirectDecodeStep {
    Complete,
    Child(DirectDecodeFrame),
}

enum DirectScalar {
    BigInt {
        sign: Sign,
        end: usize,
        digits: Vec<u8>,
    },
    Binary {
        end: usize,
        bytes: Vec<u8>,
        bit_len: Option<u64>,
    },
    String {
        end: usize,
        length: usize,
    },
}

struct DirectLocalHash {
    expected: u32,
    at: usize,
    end: usize,
    hash: crate::SelectedBlockHash,
    quantum: Option<usize>,
}

enum DirectDecodePhase {
    Read {
        depth: u32,
    },
    RecordHeader {
        depth: u32,
        count: usize,
        module: Atom,
        name: Atom,
        is_exported: bool,
        field_names: Vec<Atom>,
    },
    LocalHash(DirectLocalHash),
    Scalar(DirectScalar),
    Unwind,
    Complete,
}

enum DirectRecipeProgress {
    Pending { work_charged: usize },
    Complete { work_charged: usize },
}

enum DecodeInput {
    Copied(Box<[u8]>),
    Retained(dreamvm_term::RegionSetBinaryInput),
}

impl Default for DecodeInput {
    fn default() -> Self {
        Self::Copied(Box::new([]))
    }
}

impl core::ops::Deref for DecodeInput {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Self::Copied(bytes) => bytes,
            Self::Retained(input) => input.as_bytes(),
        }
    }
}

struct DirectRecipeDecoder {
    bytes: DecodeInput,
    input: ReadCursor,
    identity_domain: VmIdentityDomain,
    safe: bool,
    local_generation: usize,
    local_hash_pending: bool,
    limits: SelectedEtfTermBuildLimits,
    decode_limits: DecodeLimits,
    frames: Vec<(DirectDecodeFrame, u32)>,
    phase: DirectDecodePhase,
    ops: Vec<BuildOp>,
    atoms: Vec<Atom>,
    effects: std::collections::VecDeque<PendingSelectedEtfDecodeEffect>,
    semantic_work: usize,
    scalar_bytes: usize,
    wire_pending: usize,
    size_debt: usize,
    owed_size_tag: bool,
    size_tag_entered: bool,
    decode_debt: usize,
}

impl DirectRecipeDecoder {
    fn new(
        bytes: DecodeInput,
        start: usize,
        identity_domain: VmIdentityDomain,
        safe: bool,
        limits: SelectedEtfTermBuildLimits,
        decode_limits: DecodeLimits,
        maximum_payload_bytes: usize,
    ) -> Self {
        Self {
            bytes,
            input: ReadCursor::new(start, maximum_payload_bytes),
            identity_domain,
            safe,
            local_generation: 0,
            local_hash_pending: false,
            limits,
            decode_limits,
            frames: Vec::new(),
            phase: DirectDecodePhase::Read { depth: 0 },
            ops: Vec::new(),
            atoms: Vec::new(),
            effects: std::collections::VecDeque::new(),
            semantic_work: 0,
            scalar_bytes: 0,
            wire_pending: 1,
            size_debt: 0,
            owed_size_tag: false,
            size_tag_entered: false,
            decode_debt: 0,
        }
    }

    fn malformed(error: erly_etf::DecodeError) -> SelectedEtfDecodeFailure {
        SelectedEtfDecodeFailure::Badarg(EtfError::Decode(error))
    }

    fn charge_term(&mut self, count: usize) -> Result<(), SelectedEtfDecodeFailure> {
        self.semantic_work = self
            .semantic_work
            .checked_add(count)
            .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
        if self.semantic_work > self.limits.maximum_terms {
            return Err(SelectedEtfDecodeFailure::SystemLimit);
        }
        Ok(())
    }

    fn charge_scalar(&mut self, count: usize) -> Result<(), SelectedEtfDecodeFailure> {
        self.scalar_bytes = self
            .scalar_bytes
            .checked_add(count)
            .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
        if self.scalar_bytes > self.limits.maximum_scalar_bytes {
            return Err(SelectedEtfDecodeFailure::SystemLimit);
        }
        Ok(())
    }

    fn push_op(&mut self, op: BuildOp) -> Result<(), SelectedEtfDecodeFailure> {
        if self.ops.len() == self.ops.capacity() {
            let reserve = (self.bytes.len() / 8).clamp(16, 4096);
            if self.ops.try_reserve(reserve).is_err() {
                self.ops
                    .try_reserve(1)
                    .map_err(|_| SelectedEtfDecodeFailure::Capacity)?;
            }
        }
        self.ops.push(op);
        Ok(())
    }

    fn retain_atom(&mut self, atom: &Atom) -> Result<(), SelectedEtfDecodeFailure> {
        self.charge_scalar(atom.as_bytes().len())?;
        self.atoms
            .try_reserve(1)
            .map_err(|_| SelectedEtfDecodeFailure::Capacity)?;
        self.atoms.push(atom.clone());
        self.effects
            .try_reserve(1)
            .map_err(|_| SelectedEtfDecodeFailure::Capacity)?;
        self.effects.push_back(PendingSelectedEtfDecodeEffect {
            effect: SelectedEtfDecodeEffect::Atom {
                atom: atom.clone(),
                admission: if self.safe {
                    SelectedEtfDecodeAdmission::ExistingOnly
                } else {
                    SelectedEtfDecodeAdmission::Admit
                },
            },
            recipe_op: None,
        });
        Ok(())
    }

    fn read_atom_for_tag(&mut self, tag: u8) -> Result<Atom, SelectedEtfDecodeFailure> {
        let atom = self.input.read_atom_for_tag(&self.bytes, tag)?;
        self.retain_atom(&atom)?;
        Ok(atom)
    }

    fn read_atom(&mut self) -> Result<Atom, SelectedEtfDecodeFailure> {
        let tag = self.input.read_u8(&self.bytes)?;
        self.read_atom_for_tag(tag)
    }

    fn read_identity_for_tag(
        &mut self,
        tag: u8,
    ) -> Result<dreamvm_term::YoungBuildIdentity, SelectedEtfDecodeFailure> {
        let fields = self
            .input
            .read_identity_fields(&self.bytes, tag, self.local_hash_pending)?;
        let fields = fields.map_node(wire::WireAtomName::into_atom)?;
        if let Some(node) = fields.node.as_ref() {
            self.retain_atom(node)?;
        }
        fields.classify(&self.identity_domain)
    }

    fn push_reference(
        &mut self,
        reference: dreamvm_term::Ref,
    ) -> Result<(), SelectedEtfDecodeFailure> {
        let recipe_op = self.ops.len();
        self.push_op(BuildOp::Reference(reference.clone()))?;
        self.effects
            .try_reserve(1)
            .map_err(|_| SelectedEtfDecodeFailure::Capacity)?;
        self.effects.push_back(PendingSelectedEtfDecodeEffect {
            effect: SelectedEtfDecodeEffect::RecoverMagic { reference },
            recipe_op: Some(recipe_op),
        });
        Ok(())
    }

    fn read_pid_for_tag(&mut self, tag: u8) -> Result<dreamvm_term::Pid, SelectedEtfDecodeFailure> {
        match self.read_identity_for_tag(tag)? {
            dreamvm_term::YoungBuildIdentity::Pid(value) => Ok(value),
            _ => unreachable!("pid wire tag selects canonical pid fields"),
        }
    }

    fn read_port_for_tag(
        &mut self,
        tag: u8,
    ) -> Result<dreamvm_term::Port, SelectedEtfDecodeFailure> {
        match self.read_identity_for_tag(tag)? {
            dreamvm_term::YoungBuildIdentity::Port(value) => Ok(value),
            _ => unreachable!("port wire tag selects canonical port fields"),
        }
    }

    fn read_ref_for_tag(&mut self, tag: u8) -> Result<dreamvm_term::Ref, SelectedEtfDecodeFailure> {
        match self.read_identity_for_tag(tag)? {
            dreamvm_term::YoungBuildIdentity::Reference(value) => Ok(value),
            _ => unreachable!("reference wire tag selects canonical reference fields"),
        }
    }

    fn read_step(&mut self) -> Result<DirectDecodeStep, SelectedEtfDecodeFailure> {
        let tag = self.input.read_u8(&self.bytes)?;
        if tag == direct_tag::LOCAL {
            let expected_hash = self.input.read_u32(&self.bytes)?;
            let body_start = self.input.pos;
            // decoded_size retains only its most recent pending LOCAL hash.
            // A nested wrapper replaces the earlier hash without restoring it
            // when the inner value ends. Keep this O(1) across deep nesting.
            self.local_generation = self
                .local_generation
                .checked_add(1)
                .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
            self.local_hash_pending = true;
            return Ok(DirectDecodeStep::Child(DirectDecodeFrame::Local {
                expected_hash,
                body_start,
                generation: self.local_generation,
            }));
        }
        self.charge_term(1)?;
        // SMALL_BIG, LARGE_BIG, BINARY, BIT_BINARY and STRING never reach here:
        // `begin_scalar` owns them.
        match tag {
            direct_tag::SMALL_INTEGER => {
                let value = i64::from(self.input.read_u8(&self.bytes)?);
                self.push_op(BuildOp::Small(value))?;
            }
            direct_tag::INTEGER => {
                let value = i64::from(self.input.read_u32(&self.bytes)? as i32);
                self.push_op(BuildOp::Small(value))?;
            }
            direct_tag::NEW_FLOAT => {
                let value = f64::from_bits(self.input.read_u64(&self.bytes)?);
                if !value.is_finite() {
                    return Err(Self::malformed(erly_etf::DecodeError::NonFiniteFloat));
                }
                self.push_op(BuildOp::Float(value))?;
            }
            direct_tag::FLOAT => {
                let raw = self.input.read_bytes(&self.bytes, 31)?;
                let value = ReadCursor::parse_legacy_float_field(raw).map_err(Self::malformed)?;
                self.push_op(BuildOp::Float(value))?;
            }
            direct_tag::ATOM
            | direct_tag::SMALL_ATOM
            | direct_tag::ATOM_UTF8
            | direct_tag::SMALL_ATOM_UTF8
            | direct_tag::ATOM_INTERNAL_REF2
            | direct_tag::ATOM_INTERNAL_REF3 => {
                let atom = self.read_atom_for_tag(tag)?;
                self.push_op(BuildOp::Atom(atom))?;
            }
            direct_tag::ATOM_CACHE_REF => {
                let _ = self.input.read_u8(&self.bytes)?;
                return Err(Self::malformed(erly_etf::DecodeError::AtomCacheRef));
            }
            direct_tag::NIL => self.push_op(BuildOp::Nil)?,
            direct_tag::SMALL_TUPLE | direct_tag::LARGE_TUPLE => {
                let arity = if tag == direct_tag::SMALL_TUPLE {
                    usize::from(self.input.read_u8(&self.bytes)?)
                } else {
                    let arity = self.input.read_u32(&self.bytes)?;
                    if arity > (1 << 24) - 1 {
                        return Err(Self::malformed(erly_etf::DecodeError::TupleArityTooLarge {
                            declared: arity,
                            cap: (1 << 24) - 1,
                        }));
                    }
                    usize::try_from(arity).map_err(|_| SelectedEtfDecodeFailure::SystemLimit)?
                };
                if arity == 0 {
                    self.push_op(BuildOp::Tuple(0))?;
                } else {
                    return Ok(DirectDecodeStep::Child(DirectDecodeFrame::Tuple {
                        remaining: arity,
                        arity,
                    }));
                }
            }
            direct_tag::LIST => {
                let length = usize::try_from(self.input.read_u32(&self.bytes)?)
                    .map_err(|_| SelectedEtfDecodeFailure::SystemLimit)?;
                return Ok(DirectDecodeStep::Child(DirectDecodeFrame::List {
                    remaining: length
                        .checked_add(1)
                        .ok_or(SelectedEtfDecodeFailure::SystemLimit)?,
                    length,
                }));
            }
            direct_tag::MAP => {
                let pairs = usize::try_from(self.input.read_u32(&self.bytes)?)
                    .map_err(|_| SelectedEtfDecodeFailure::SystemLimit)?;
                if pairs == 0 {
                    self.push_op(BuildOp::Map(0))?;
                } else {
                    return Ok(DirectDecodeStep::Child(DirectDecodeFrame::Map {
                        remaining: pairs
                            .checked_mul(2)
                            .ok_or(SelectedEtfDecodeFailure::SystemLimit)?,
                        pairs,
                    }));
                }
            }
            direct_tag::RECORD => {
                let count = usize::try_from(self.input.read_u32(&self.bytes)?)
                    .map_err(|_| SelectedEtfDecodeFailure::SystemLimit)?;
                let is_exported = match self.input.read_u8(&self.bytes)? {
                    0 => false,
                    1 => true,
                    value => {
                        return Err(Self::malformed(erly_etf::DecodeError::InvalidRecordFlags(
                            value,
                        )));
                    }
                };
                let module = self.read_atom()?;
                let name = self.read_atom()?;
                let mut fields = Vec::new();
                fields
                    .try_reserve_exact(count)
                    .map_err(|_| SelectedEtfDecodeFailure::Capacity)?;
                for _ in 0..count {
                    fields.push(self.read_atom()?);
                }
                let field_names = fields.into_boxed_slice();
                if count == 0 {
                    self.push_op(BuildOp::NativeRecord {
                        module,
                        name,
                        is_exported,
                        field_names,
                    })?;
                } else {
                    return Ok(DirectDecodeStep::Child(DirectDecodeFrame::NativeRecord {
                        remaining: count,
                        module,
                        name,
                        is_exported,
                        field_names,
                    }));
                }
            }
            direct_tag::NEW_PID | direct_tag::PID => {
                let pid = self.read_pid_for_tag(tag)?;
                self.push_op(BuildOp::Pid(pid))?;
            }
            direct_tag::V4_PORT | direct_tag::NEW_PORT | direct_tag::PORT => {
                let port = self.read_port_for_tag(tag)?;
                self.push_op(BuildOp::Port(port))?;
            }
            direct_tag::NEWER_REFERENCE | direct_tag::NEW_REFERENCE | direct_tag::REFERENCE => {
                let reference = self.read_ref_for_tag(tag)?;
                self.push_reference(reference)?;
            }
            direct_tag::EXPORT => {
                let fields = self
                    .input
                    .read_export_fields(&self.bytes)?
                    .map_atoms(wire::WireAtomName::into_atom)?;
                self.retain_atom(&fields.module)?;
                self.retain_atom(&fields.function)?;
                let wire::WireExportFields {
                    module,
                    function,
                    arity,
                } = fields;
                self.effects
                    .try_reserve(1)
                    .map_err(|_| SelectedEtfDecodeFailure::Capacity)?;
                self.effects.push_back(PendingSelectedEtfDecodeEffect {
                    effect: SelectedEtfDecodeEffect::Export {
                        module: module.clone(),
                        function: function.clone(),
                        arity,
                        admission: if self.safe {
                            SelectedEtfDecodeAdmission::ActiveOnly
                        } else {
                            SelectedEtfDecodeAdmission::Admit
                        },
                    },
                    recipe_op: None,
                });
                self.push_op(BuildOp::ExternalFun {
                    module,
                    function,
                    arity,
                })?;
            }
            direct_tag::NEW_FUN => {
                let fields = self
                    .input
                    .read_new_fun_fields(&self.bytes, self.local_hash_pending)?
                    .map_atoms(wire::WireAtomName::into_atom)?;
                self.retain_atom(&fields.module)?;
                if let Some(node) = fields.creator.node.as_ref() {
                    self.retain_atom(node)?;
                }
                let _wire_creator = fields.creator.classify(&self.identity_domain)?;
                let module = fields.module;
                let arity = u32::from(fields.arity);
                let index = fields.index;
                let old_index = fields.old_index;
                let old_uniq = fields.old_uniq;
                let new_uniq = fields.new_uniq;
                let remaining = fields.environment;
                let creator = self.identity_domain.mint_pid(0, 0).map_err(|error| {
                    SelectedEtfDecodeFailure::Badarg(EtfError::LocalIdentity(error))
                })?;
                if remaining == 0 {
                    self.push_op(BuildOp::LocalFun {
                        module,
                        creator,
                        arity,
                        index,
                        old_index,
                        old_uniq,
                        new_uniq,
                        environment_count: 0,
                    })?;
                } else {
                    return Ok(DirectDecodeStep::Child(DirectDecodeFrame::NewFun {
                        remaining,
                        environment_count: remaining,
                        module,
                        creator,
                        arity,
                        index,
                        old_index,
                        old_uniq,
                        new_uniq,
                    }));
                }
            }
            direct_tag::FUN => {
                return Err(Self::malformed(erly_etf::DecodeError::RemovedFunExt));
            }
            direct_tag::COMPRESSED => {
                return Err(Self::malformed(erly_etf::DecodeError::CompressedNotOuter));
            }
            other => return Err(Self::malformed(erly_etf::DecodeError::UnknownTag(other))),
        }
        Ok(DirectDecodeStep::Complete)
    }

    fn begin_scalar(&mut self) -> Result<Option<DirectScalar>, SelectedEtfDecodeFailure> {
        let Some(tag) = self.bytes.get(self.input.pos).copied() else {
            return Err(Self::malformed(erly_etf::DecodeError::Truncated));
        };
        if !matches!(
            tag,
            direct_tag::SMALL_BIG
                | direct_tag::LARGE_BIG
                | direct_tag::BINARY
                | direct_tag::BIT_BINARY
                | direct_tag::STRING
        ) {
            return Ok(None);
        }
        let _ = self.input.read_u8(&self.bytes)?;
        self.charge_term(1)?;
        match tag {
            direct_tag::SMALL_BIG | direct_tag::LARGE_BIG => {
                let digit_count = if tag == direct_tag::SMALL_BIG {
                    usize::from(self.input.read_u8(&self.bytes)?)
                } else {
                    usize::try_from(self.input.read_u32(&self.bytes)?)
                        .map_err(|_| SelectedEtfDecodeFailure::SystemLimit)?
                };
                if digit_count > 65535 * 8 {
                    return Err(Self::malformed(erly_etf::DecodeError::BigIntTooLarge {
                        declared: digit_count,
                        cap: 65535 * 8,
                    }));
                }
                let sign = if self.input.read_u8(&self.bytes)? == 0 {
                    Sign::Positive
                } else {
                    Sign::Negative
                };
                self.charge_scalar(digit_count)?;
                let end = self
                    .input
                    .pos
                    .checked_add(digit_count)
                    .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
                if end > self.input.maximum_payload_bytes || end > self.bytes.len() {
                    let _ = self.input.read_bytes(&self.bytes, digit_count)?;
                    unreachable!("bounded read rejects before returning")
                }
                let mut digits = Vec::new();
                digits
                    .try_reserve_exact(digit_count)
                    .map_err(|_| SelectedEtfDecodeFailure::Capacity)?;
                Ok(Some(DirectScalar::BigInt { sign, end, digits }))
            }
            direct_tag::BINARY | direct_tag::BIT_BINARY => {
                let byte_count = usize::try_from(self.input.read_u32(&self.bytes)?)
                    .map_err(|_| SelectedEtfDecodeFailure::SystemLimit)?;
                let bit_len = if tag == direct_tag::BIT_BINARY {
                    let tail_bits = self.input.read_u8(&self.bytes)?;
                    if byte_count == 0 || !(1..=8).contains(&tail_bits) {
                        return Err(Self::malformed(erly_etf::DecodeError::InvalidBitCount(
                            tail_bits,
                        )));
                    }
                    Some(
                        u64::try_from(byte_count - 1)
                            .ok()
                            .and_then(|whole| whole.checked_mul(8))
                            .and_then(|whole| whole.checked_add(u64::from(tail_bits)))
                            .ok_or(SelectedEtfDecodeFailure::SystemLimit)?,
                    )
                } else {
                    None
                };
                self.charge_scalar(byte_count)?;
                let end = self
                    .input
                    .pos
                    .checked_add(byte_count)
                    .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
                if end > self.input.maximum_payload_bytes || end > self.bytes.len() {
                    let _ = self.input.read_bytes(&self.bytes, byte_count)?;
                    unreachable!("bounded read rejects before returning")
                }
                let mut bytes = Vec::new();
                bytes
                    .try_reserve_exact(byte_count)
                    .map_err(|_| SelectedEtfDecodeFailure::Capacity)?;
                Ok(Some(DirectScalar::Binary {
                    end,
                    bytes,
                    bit_len,
                }))
            }
            direct_tag::STRING => {
                let length = usize::from(self.input.read_u16(&self.bytes)?);
                self.charge_term(length.saturating_add(1))?;
                let end = self
                    .input
                    .pos
                    .checked_add(length)
                    .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
                if end > self.input.maximum_payload_bytes || end > self.bytes.len() {
                    let _ = self.input.read_bytes(&self.bytes, length)?;
                    unreachable!("bounded read rejects before returning")
                }
                self.ops
                    .try_reserve(length.saturating_add(2))
                    .map_err(|_| SelectedEtfDecodeFailure::Capacity)?;
                Ok(Some(DirectScalar::String { end, length }))
            }
            _ => unreachable!("large-scalar tag was matched above"),
        }
    }

    fn begin_record_header(
        &mut self,
        depth: u32,
    ) -> Result<DirectDecodePhase, SelectedEtfDecodeFailure> {
        let _ = self.input.read_u8(&self.bytes)?;
        self.charge_term(1)?;
        let count = usize::try_from(self.input.read_u32(&self.bytes)?)
            .map_err(|_| SelectedEtfDecodeFailure::SystemLimit)?;
        let is_exported = match self.input.read_u8(&self.bytes)? {
            0 => false,
            1 => true,
            value => {
                return Err(Self::malformed(erly_etf::DecodeError::InvalidRecordFlags(
                    value,
                )));
            }
        };
        let module = self.read_atom()?;
        let name = self.read_atom()?;
        let mut field_names = Vec::new();
        field_names
            .try_reserve_exact(count)
            .map_err(|_| SelectedEtfDecodeFailure::Capacity)?;
        Ok(DirectDecodePhase::RecordHeader {
            depth,
            count,
            module,
            name,
            is_exported,
            field_names,
        })
    }

    fn advance_record_header(
        &mut self,
        depth: u32,
        count: usize,
        module: Atom,
        name: Atom,
        is_exported: bool,
        mut field_names: Vec<Atom>,
    ) -> Result<DirectDecodePhase, SelectedEtfDecodeFailure> {
        if field_names.len() < count {
            field_names.push(self.read_atom()?);
            return Ok(DirectDecodePhase::RecordHeader {
                depth,
                count,
                module,
                name,
                is_exported,
                field_names,
            });
        }
        let field_names = field_names.into_boxed_slice();
        if count == 0 {
            self.push_op(BuildOp::NativeRecord {
                module,
                name,
                is_exported,
                field_names,
            })?;
            return Ok(DirectDecodePhase::Unwind);
        }
        let child_depth = depth.saturating_add(1);
        if child_depth > self.decode_limits.max_depth {
            return Err(SelectedEtfDecodeFailure::Badarg(
                EtfError::DepthLimitExceeded {
                    depth: child_depth,
                    max: self.decode_limits.max_depth,
                },
            ));
        }
        self.frames
            .try_reserve(1)
            .map_err(|_| SelectedEtfDecodeFailure::Capacity)?;
        self.frames.push((
            DirectDecodeFrame::NativeRecord {
                remaining: count,
                module,
                name,
                is_exported,
                field_names,
            },
            child_depth,
        ));
        Ok(DirectDecodePhase::Read { depth: child_depth })
    }

    fn advance_local_hash(
        &mut self,
        mut local: DirectLocalHash,
        budget: usize,
        receipt: &mut SelectedEtfDecodeBudget,
    ) -> Result<(DirectDecodePhase, usize, usize), (SelectedEtfDecodeFailure, usize)> {
        // erts_block_hash checks its quantum after a twelve-byte block. Keep
        // that logical quantum across physical slices, including its rounded
        // overshoot. decoded_size decrements the completing tag afterwards.
        let remaining = local.end - local.at;
        let quantum = *local.quantum.get_or_insert_with(|| {
            if receipt.remaining.is_none() {
                remaining
            } else {
                (receipt.available() / 12)
                    .saturating_add(1)
                    .saturating_mul(12)
                    .min(remaining)
            }
        });
        let take = remaining.min(quantum).min(budget);
        local.hash.push(&self.bytes[local.at..local.at + take]);
        local.at += take;
        local.quantum = Some(quantum - take);
        let charged = receipt.consume(take);
        if local.at < local.end {
            if quantum == take {
                local.quantum = None;
                receipt.request_refill();
                if self.wire_pending == 0 {
                    // Pinned decoded_size advances to DecodeInit rather than
                    // saving a partial final hash. That hash is never verified.
                    self.local_hash_pending = false;
                    self.owed_size_tag = false;
                    return Ok((DirectDecodePhase::Unwind, take, charged));
                }
            }
            return Ok((DirectDecodePhase::LocalHash(local), take, charged));
        }
        if local.hash.finish() != Some(local.expected) {
            return Err((
                SelectedEtfDecodeFailure::Badarg(EtfError::LocalExtHashMismatch),
                charged,
            ));
        }
        self.local_hash_pending = false;
        if receipt.available() == 0 {
            // The common post-hash decrement can cross zero. BUMP_ALL_REDS
            // settles the actual quota, without carrying overshoot forward.
            self.owed_size_tag = false;
            receipt.request_refill();
        }
        Ok((DirectDecodePhase::Unwind, take, charged))
    }

    fn advance_scalar(
        &mut self,
        mut scalar: DirectScalar,
        budget: usize,
    ) -> Result<(Option<DirectScalar>, usize), SelectedEtfDecodeFailure> {
        let remaining = match &scalar {
            DirectScalar::BigInt { end, .. }
            | DirectScalar::Binary { end, .. }
            | DirectScalar::String { end, .. } => end.saturating_sub(self.input.pos),
        };
        let take = remaining.min(budget);
        match &mut scalar {
            DirectScalar::BigInt { digits, .. } | DirectScalar::Binary { bytes: digits, .. } => {
                digits.extend_from_slice(&self.bytes[self.input.pos..self.input.pos + take]);
            }
            DirectScalar::String { .. } => {
                for index in self.input.pos..self.input.pos + take {
                    self.ops.push(BuildOp::Small(i64::from(self.bytes[index])));
                }
            }
        }
        self.input.pos += take;
        if take < remaining {
            return Ok((Some(scalar), take));
        }
        match scalar {
            DirectScalar::BigInt { sign, digits, .. } => {
                self.push_op(BuildOp::BigInt(sign, digits.into_boxed_slice()))?;
            }
            DirectScalar::Binary {
                mut bytes, bit_len, ..
            } => match bit_len {
                Some(bit_len) => {
                    if !bit_len.is_multiple_of(8) {
                        let mask = u8::MAX << (8 - bit_len % 8);
                        *bytes.last_mut().expect("a partial binary has a final byte") &= mask;
                    }
                    self.push_op(BuildOp::BitBinary(bytes.into_boxed_slice(), bit_len))?
                }
                None => self.push_op(BuildOp::Binary(bytes.into_boxed_slice()))?,
            },
            DirectScalar::String { length, .. } => {
                self.ops.push(BuildOp::Nil);
                self.ops.push(BuildOp::List(length));
            }
        }
        Ok((None, take))
    }

    fn unwind_one(&mut self) -> Result<Option<DirectDecodePhase>, SelectedEtfDecodeFailure> {
        if let Some((frame, child_depth)) = self.frames.last_mut() {
            match frame {
                DirectDecodeFrame::Tuple { remaining, .. }
                | DirectDecodeFrame::List { remaining, .. }
                | DirectDecodeFrame::Map { remaining, .. }
                | DirectDecodeFrame::NativeRecord { remaining, .. }
                | DirectDecodeFrame::NewFun { remaining, .. }
                    if *remaining > 1 =>
                {
                    *remaining -= 1;
                    return Ok(Some(DirectDecodePhase::Read {
                        depth: *child_depth,
                    }));
                }
                _ => {}
            }
        }
        let Some((frame, _child_depth)) = self.frames.pop() else {
            return Ok(Some(DirectDecodePhase::Complete));
        };
        match frame {
            DirectDecodeFrame::Tuple { arity, .. } => {
                self.push_op(BuildOp::Tuple(arity))?;
            }
            DirectDecodeFrame::List { length, .. } => {
                self.push_op(BuildOp::List(length))?;
            }
            DirectDecodeFrame::Map { pairs, .. } => {
                self.push_op(BuildOp::Map(pairs))?;
            }
            DirectDecodeFrame::NativeRecord {
                module,
                name,
                is_exported,
                field_names,
                ..
            } => {
                self.push_op(BuildOp::NativeRecord {
                    module,
                    name,
                    is_exported,
                    field_names,
                })?;
            }
            DirectDecodeFrame::Local {
                expected_hash,
                body_start,
                generation,
            } if generation == self.local_generation => {
                return Ok(Some(DirectDecodePhase::LocalHash(DirectLocalHash {
                    expected: expected_hash,
                    quantum: None,
                    at: body_start,
                    end: self.input.pos,
                    hash: crate::SelectedBlockHash::new(
                        self.identity_domain.local_ext_seed(),
                        self.input.pos - body_start,
                    ),
                })));
            }
            DirectDecodeFrame::Local { .. } => {}
            DirectDecodeFrame::NewFun {
                environment_count,
                module,
                creator,
                arity,
                index,
                old_index,
                old_uniq,
                new_uniq,
                ..
            } => {
                self.push_op(BuildOp::LocalFun {
                    module,
                    creator,
                    arity,
                    index,
                    old_index,
                    old_uniq,
                    new_uniq,
                    environment_count,
                })?;
            }
        }
        Ok(None)
    }

    fn resume(
        &mut self,
        budget: usize,
        receipt: &mut SelectedEtfDecodeBudget,
    ) -> Result<DirectRecipeProgress, (SelectedEtfDecodeFailure, usize)> {
        let mut physical = 0usize;
        let mut billed = 0usize;
        let result = (|| -> Result<(), SelectedEtfDecodeFailure> {
            while physical < budget && !receipt.needs_refill() {
                // Inline metadata precedes its final tag. Hold that final debit
                // until all postfix work and a possible LOCAL hash have finished.
                if self.size_debt != 0 {
                    let take = self
                        .size_debt
                        .min(budget - physical)
                        .min(receipt.available());
                    self.size_debt -= take;
                    let charged = receipt.consume(take);
                    billed += receipt.bill_sizing(charged);
                    physical += take;
                    if self.size_debt != 0 || receipt.available() == 0 {
                        if receipt.available() == 0 {
                            receipt.request_refill();
                        }
                        continue;
                    }
                }
                if physical == budget {
                    break;
                }
                if self.owed_size_tag && !self.size_tag_entered {
                    if receipt.available() == 0 {
                        receipt.request_refill();
                        break;
                    }
                    self.size_tag_entered = true;
                }
                let next_tag = matches!(self.phase, DirectDecodePhase::Read { .. })
                    || matches!(&self.phase, DirectDecodePhase::RecordHeader { count, field_names, .. }
                    if field_names.len() < *count);
                let complete = matches!(self.phase, DirectDecodePhase::Complete);
                if self.owed_size_tag && (next_tag || complete) {
                    let charged = receipt.consume(1);
                    billed += receipt.bill_sizing(charged);
                    self.owed_size_tag = false;
                    physical += 1;
                    if receipt.available() == 0 && !complete {
                        receipt.request_refill();
                        break;
                    }
                    if physical == budget {
                        break;
                    }
                }
                if complete {
                    billed += receipt.settle_sizing();
                    let take = self
                        .decode_debt
                        .min(budget - physical)
                        .min(receipt.available());
                    self.decode_debt -= take;
                    billed += receipt.consume(take);
                    physical += take;
                    if self.decode_debt == 0 {
                        break;
                    }
                    if receipt.available() == 0 {
                        receipt.request_refill();
                    }
                    continue;
                }
                if next_tag && receipt.available() == 0 {
                    receipt.request_refill();
                    break;
                }
                let phase = std::mem::replace(&mut self.phase, DirectDecodePhase::Complete);
                match phase {
                    DirectDecodePhase::Read { depth } => {
                        let tag = self.bytes.get(self.input.pos).copied();
                        if self.bytes.get(self.input.pos) == Some(&direct_tag::RECORD) {
                            self.phase = self.begin_record_header(depth)?;
                        } else if let Some(scalar) = self.begin_scalar()? {
                            self.phase = DirectDecodePhase::Scalar(scalar);
                        } else {
                            match self.read_step()? {
                                DirectDecodeStep::Child(frame) => {
                                    let child_depth = depth.saturating_add(1);
                                    if child_depth > self.decode_limits.max_depth {
                                        return Err(SelectedEtfDecodeFailure::Badarg(
                                            EtfError::DepthLimitExceeded {
                                                depth: child_depth,
                                                max: self.decode_limits.max_depth,
                                            },
                                        ));
                                    }
                                    self.frames
                                        .try_reserve(1)
                                        .map_err(|_| SelectedEtfDecodeFailure::Capacity)?;
                                    self.frames.push((frame, child_depth));
                                    self.phase = DirectDecodePhase::Read { depth: child_depth };
                                }
                                DirectDecodeStep::Complete => {
                                    self.phase = DirectDecodePhase::Unwind;
                                }
                            }
                        }
                        let children = match &self.phase {
                            DirectDecodePhase::Read { .. } => match self.frames.last() {
                                Some((
                                    DirectDecodeFrame::Tuple { remaining, .. }
                                    | DirectDecodeFrame::List { remaining, .. }
                                    | DirectDecodeFrame::Map { remaining, .. }
                                    | DirectDecodeFrame::NewFun { remaining, .. },
                                    _,
                                )) => *remaining,
                                Some((DirectDecodeFrame::Local { .. }, _)) => 1,
                                _ => unreachable!("read phase follows a child frame"),
                            },
                            DirectDecodePhase::RecordHeader { count, .. } => *count,
                            _ => 0,
                        };
                        self.wire_pending = self
                            .wire_pending
                            .checked_sub(1)
                            .and_then(|pending| pending.checked_add(children))
                            .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
                        let size_units = match tag {
                            Some(
                                direct_tag::PID
                                | direct_tag::NEW_PID
                                | direct_tag::PORT
                                | direct_tag::NEW_PORT
                                | direct_tag::V4_PORT
                                | direct_tag::REFERENCE
                                | direct_tag::NEW_REFERENCE
                                | direct_tag::NEWER_REFERENCE,
                            ) => 2,
                            Some(direct_tag::EXPORT) => 4,
                            Some(direct_tag::NEW_FUN) => 6,
                            Some(direct_tag::RECORD) => 3,
                            _ => 1,
                        };
                        self.size_debt = size_units - 1;
                        self.owed_size_tag = true;
                        self.size_tag_entered = false;
                        self.decode_debt = self
                            .decode_debt
                            .checked_add(usize::from(tag != Some(direct_tag::LOCAL)))
                            .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
                        physical += 1;
                    }
                    DirectDecodePhase::RecordHeader {
                        depth,
                        count,
                        module,
                        name,
                        is_exported,
                        field_names,
                    } => {
                        let reads_name = field_names.len() < count;
                        self.phase = self.advance_record_header(
                            depth,
                            count,
                            module,
                            name,
                            is_exported,
                            field_names,
                        )?;
                        if reads_name {
                            self.owed_size_tag = true;
                            self.size_tag_entered = false;
                        }
                        physical += 1;
                    }
                    DirectDecodePhase::LocalHash(hash) => {
                        match self.advance_local_hash(hash, budget - physical, receipt) {
                            Ok((phase, advanced, charged)) => {
                                self.phase = phase;
                                physical += advanced;
                                billed += receipt.bill_sizing(charged);
                            }
                            Err((error, charged)) => {
                                billed += receipt.bill_sizing(charged);
                                return Err(error);
                            }
                        }
                    }
                    DirectDecodePhase::Scalar(scalar) => {
                        let rate = match &scalar {
                            DirectScalar::BigInt { .. } => 0,
                            DirectScalar::Binary { .. } => 8,
                            DirectScalar::String { .. } => 1,
                        };
                        let previous_bytes = match &scalar {
                            DirectScalar::Binary { bytes, .. } => bytes.len(),
                            _ => 0,
                        };
                        let (pending, charged) = self.advance_scalar(scalar, budget - physical)?;
                        physical += charged;
                        let debt = if rate == 8 {
                            (previous_bytes + charged) / 8 - previous_bytes / 8
                        } else {
                            charged.checked_div(rate).unwrap_or(0)
                        };
                        self.decode_debt = self
                            .decode_debt
                            .checked_add(debt)
                            .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
                        let remains_pending = pending.is_some();
                        self.phase = match pending {
                            Some(scalar) => DirectDecodePhase::Scalar(scalar),
                            None => DirectDecodePhase::Unwind,
                        };
                        if charged == 0 && remains_pending {
                            break;
                        }
                    }
                    DirectDecodePhase::Unwind => {
                        let link_work = match self.frames.last() {
                            Some((DirectDecodeFrame::Tuple { .. }, _)) => 1,
                            Some((DirectDecodeFrame::List { remaining, .. }, _))
                                if *remaining > 2 =>
                            {
                                1
                            }
                            _ => 0,
                        };
                        self.phase = self.unwind_one()?.unwrap_or(DirectDecodePhase::Unwind);
                        physical += 1;
                        self.decode_debt = self
                            .decode_debt
                            .checked_add(link_work)
                            .ok_or(SelectedEtfDecodeFailure::SystemLimit)?;
                    }
                    DirectDecodePhase::Complete => unreachable!("completion handled above"),
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            // decoded_size's error label does not publish its local reds.
            // Earlier logical invocations and preparation remain charged.
            receipt.pending_sizing = 0;
            return Err((error, billed));
        }
        if receipt.needs_refill() {
            billed += receipt.settle_sizing();
        }
        if matches!(self.phase, DirectDecodePhase::Complete)
            && !self.owed_size_tag
            && self.size_debt == 0
            && self.decode_debt == 0
        {
            Ok(DirectRecipeProgress::Complete {
                work_charged: billed,
            })
        } else {
            Ok(DirectRecipeProgress::Pending {
                work_charged: billed,
            })
        }
    }

    fn into_parts(
        self,
    ) -> (
        SelectedEtfTermBuildRecipe,
        std::collections::VecDeque<PendingSelectedEtfDecodeEffect>,
        usize,
    ) {
        let used = self.input.pos;
        (
            SelectedEtfTermBuildRecipe {
                ops: self.ops.into_boxed_slice(),
                atoms: self.atoms.into_boxed_slice(),
                semantic_work: self.semantic_work,
                scalar_bytes: self.scalar_bytes,
            },
            self.effects,
            used,
        )
    }
}

/// Send-safe semantic recipe for one structurally validated ETF value.
///
/// The recipe contains canonical identities and scalar payloads, never an ETF
/// tree, process word, heap owner, or destination authority. Plan preparation
/// is scheduler-local and leaves this immutable recipe available on failure.
#[derive(Debug)]
#[doc(hidden)]
pub struct SelectedEtfTermBuildRecipe {
    ops: Box<[BuildOp]>,
    atoms: Box<[Atom]>,
    semantic_work: usize,
    scalar_bytes: usize,
}

/// Private rootless plan holder resumed by the selected decoder BIF.
///
/// The term crate owns every branded build handle; this holder records only
/// the next immutable recipe instruction. A rejected step retires the partial
/// term session while the recipe remains available for a complete retry.
#[doc(hidden)]
pub struct SelectedEtfPlanSession {
    term: Option<SelectedTermBuildSessionTransfer>,
    next: usize,
}

enum CompileWork<'a> {
    Visit(&'a Term),
    Tuple(usize),
    List(usize),
    Map(usize),
    NativeRecord(&'a erly_etf::NativeRecord),
    LocalFun(&'a erly_etf::NewFun, dreamvm_term::Pid),
}

fn try_push<T>(values: &mut Vec<T>, value: T) -> Result<(), SelectedEtfTermBuildRecipeFailure> {
    values
        .try_reserve(1)
        .map_err(|_| SelectedEtfTermBuildRecipeFailure::Allocation)?;
    values.push(value);
    Ok(())
}

fn clone_bytes(bytes: &[u8]) -> Result<Box<[u8]>, SelectedEtfTermBuildRecipeFailure> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(bytes.len())
        .map_err(|_| SelectedEtfTermBuildRecipeFailure::Allocation)?;
    copy.extend_from_slice(bytes);
    Ok(copy.into_boxed_slice())
}

fn charge_bytes(
    scalar_bytes: &mut usize,
    count: usize,
    maximum: usize,
) -> Result<(), SelectedEtfTermBuildRecipeFailure> {
    *scalar_bytes = scalar_bytes
        .checked_add(count)
        .ok_or(SelectedEtfTermBuildRecipeFailure::Capacity)?;
    if *scalar_bytes > maximum {
        return Err(SelectedEtfTermBuildRecipeFailure::Capacity);
    }
    Ok(())
}

fn retain_atom(
    atoms: &mut Vec<Atom>,
    scalar_bytes: &mut usize,
    maximum_scalar_bytes: usize,
    atom: &Atom,
) -> Result<(), SelectedEtfTermBuildRecipeFailure> {
    charge_bytes(scalar_bytes, atom.as_str().len(), maximum_scalar_bytes)?;
    try_push(atoms, atom.clone())
}

impl SelectedEtfTermBuildRecipe {
    /// Borrow the original structurally validated postfix operations.
    #[must_use]
    pub fn operations(&self) -> &[SelectedEtfTermBuildOp] {
        &self.ops
    }

    /// Admit the fixed `{'EXIT', Init, shutdown}` source without a wire roundtrip.
    ///
    /// The caller already holds the original qualified init identity. Its
    /// canonical provenance remains in the existing PID build instruction,
    /// including a VM-local identity whose node spelling later changes.
    /// This recipe has a fixed graph and owns no callback or native resource.
    ///
    /// # Errors
    ///
    /// Returns `Allocation` when immutable recipe storage cannot be reserved,
    /// or `Capacity` if scalar accounting cannot be represented.
    #[doc(hidden)]
    pub fn for_shutdown_exit(
        init: &dreamvm_term::Pid,
    ) -> Result<Self, SelectedEtfTermBuildRecipeFailure> {
        let exit = Atom::known("EXIT");
        let shutdown = Atom::known("shutdown");
        let node = init.node_atom();
        let mut atoms = Vec::new();
        let mut scalar_bytes = 0;
        retain_atom(&mut atoms, &mut scalar_bytes, usize::MAX, &exit)?;
        retain_atom(&mut atoms, &mut scalar_bytes, usize::MAX, &node)?;
        retain_atom(&mut atoms, &mut scalar_bytes, usize::MAX, &shutdown)?;
        let mut ops = Vec::new();
        ops.try_reserve_exact(4)
            .map_err(|_| SelectedEtfTermBuildRecipeFailure::Allocation)?;
        ops.push(BuildOp::Atom(exit));
        ops.push(BuildOp::Pid(init.clone()));
        ops.push(BuildOp::Atom(shutdown));
        ops.push(BuildOp::Tuple(3));
        Ok(Self {
            ops: ops.into_boxed_slice(),
            atoms: atoms.into_boxed_slice(),
            semantic_work: 4,
            scalar_bytes,
        })
    }

    /// Observe the source compilation work retained by this recipe.
    ///
    /// One unit represents a visited ETF value or a retained scalar byte.
    /// This excludes plan construction, whose bounded resume operations report
    /// their own work. A caller charges this observation once when retaining
    /// the compiled recipe, rather than again on a destination retry.
    ///
    /// # Errors
    ///
    /// Returns capacity refusal if the combined work cannot fit in `usize`.
    pub fn compilation_work(&self) -> Result<usize, SelectedEtfTermBuildRecipeFailure> {
        self.semantic_work
            .checked_add(self.scalar_bytes)
            .ok_or(SelectedEtfTermBuildRecipeFailure::Capacity)
    }

    /// Start one rootless decoded-graph plan attempt.
    #[must_use]
    pub fn start_plan_session(&self) -> SelectedEtfPlanSession {
        SelectedEtfPlanSession {
            term: Some(SelectedTermBuildSession::new().into_transfer()),
            next: 0,
        }
    }

    /// Apply a bounded count of postfix graph instructions to one plan attempt.
    ///
    /// The completed plan remains destination-independent. The caller keeps
    /// this immutable recipe across an allocation or destination refusal.
    ///
    /// # Errors
    ///
    /// Returns a term build rejection. The caller must discard this partial
    /// session and restart from the retained recipe.
    pub fn resume_plan_session(
        &self,
        session: &mut SelectedEtfPlanSession,
        max_ops: usize,
    ) -> Result<(Option<PreparedTermBuildPlan>, usize), RegionSetTermBuildRejection> {
        let mut term = session
            .term
            .take()
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?
            .restore();
        let result = (|| {
            let mut work = 0;
            let budget = max_ops.max(1);
            while session.next < self.ops.len() && work < budget {
                let term = &mut term;
                let step = match &self.ops[session.next] {
                    BuildOp::Nil => SelectedTermBuildStep::Nil,
                    BuildOp::Small(value) => SelectedTermBuildStep::Small(*value),
                    BuildOp::BigInt(sign, digits) => {
                        let progress = with_magnitude_limbs(digits, |limbs| {
                            term.apply_bounded(
                                SelectedTermBuildStep::IntegerMagnitude {
                                    negative: *sign == Sign::Negative,
                                    limbs,
                                },
                                budget - work,
                            )
                        })?;
                        let SelectedTermBuildProgress::Complete { work: charged } = progress else {
                            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
                        };
                        session.next += 1;
                        work += charged;
                        continue;
                    }
                    BuildOp::Float(value) => SelectedTermBuildStep::Float(*value),
                    BuildOp::Atom(atom) => SelectedTermBuildStep::Atom(atom),
                    BuildOp::Binary(bytes) => SelectedTermBuildStep::Binary(bytes),
                    BuildOp::BitBinary(bytes, bit_len) => SelectedTermBuildStep::BitBinary {
                        bytes,
                        bit_len: *bit_len,
                    },
                    BuildOp::Pid(pid) => SelectedTermBuildStep::Pid(pid),
                    BuildOp::Port(port) => SelectedTermBuildStep::Port(port),
                    BuildOp::Reference(reference) => SelectedTermBuildStep::Reference(reference),
                    BuildOp::MagicReference(reference, payload) => {
                        SelectedTermBuildStep::MagicReference { reference, payload }
                    }
                    BuildOp::Tuple(count) => SelectedTermBuildStep::Tuple(*count),
                    BuildOp::List(count) => SelectedTermBuildStep::List(*count),
                    BuildOp::Map(count) => SelectedTermBuildStep::Map {
                        pair_count: *count,
                        budget: self.map_budget(*count)?,
                    },
                    BuildOp::NativeRecord {
                        module,
                        name,
                        is_exported,
                        field_names,
                    } => SelectedTermBuildStep::NativeRecord {
                        module,
                        name,
                        is_exported: *is_exported,
                        field_names,
                    },
                    BuildOp::ExternalFun {
                        module,
                        function,
                        arity,
                    } => SelectedTermBuildStep::ExternalFun {
                        module,
                        function,
                        arity: *arity,
                    },
                    BuildOp::LocalFun {
                        module,
                        creator,
                        arity,
                        index,
                        old_index,
                        old_uniq,
                        new_uniq,
                        environment_count,
                    } => SelectedTermBuildStep::LocalFun {
                        module,
                        creator,
                        arity: *arity,
                        index: *index,
                        old_index: *old_index,
                        old_uniq: *old_uniq,
                        new_uniq: *new_uniq,
                        environment_count: *environment_count,
                    },
                };
                match term.apply_bounded(step, budget - work)? {
                    SelectedTermBuildProgress::Pending { work: charged } => {
                        work += charged;
                        break;
                    }
                    SelectedTermBuildProgress::Complete { work: charged } => {
                        session.next += 1;
                        work += charged;
                    }
                }
            }
            if session.next != self.ops.len() {
                return Ok((None, work));
            }
            if work == budget {
                return Ok((None, work));
            }
            let term = &mut term;
            let (plan, charged) = term.finish_bounded(budget - work)?;
            Ok((plan, work + charged))
        })();
        // One custody transition per scheduler slice, including typed refusal.
        // The immutable recipe remains the retry authority; an error still
        // requires discarding this partial attempt and starting a fresh one.
        if !matches!(&result, Ok((Some(_), _))) {
            session.term = Some(term.into_transfer());
        }
        result
    }

    fn map_budget(
        &self,
        count: usize,
    ) -> Result<CanonicalMapBuildBudget, RegionSetTermBuildRejection> {
        let comparisons = count
            .checked_mul(usize::BITS as usize)
            .and_then(|work| work.checked_add(count))
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        // Canonical-map preparation counts scalar bytes (including atom names)
        // in its source census. A term-count-only envelope rejects valid maps.
        let source_work = self
            .semantic_work
            .checked_add(self.scalar_bytes)
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        // This is a conservative comparison estimate, not an allocation or
        // wire width. Saturate its ceiling rather than rejecting a valid map
        // whose actual bounded comparisons need far less work.
        let semantic_work = source_work
            .saturating_mul(source_work)
            .saturating_mul(comparisons.max(1))
            .saturating_add(source_work);
        let workspace = self
            .semantic_work
            .checked_mul(256)
            .and_then(|bytes| bytes.checked_add(self.scalar_bytes))
            .ok_or(RegionSetTermBuildRejection::Capacity)?;
        Ok(CanonicalMapBuildBudget::new(
            count,
            comparisons,
            semantic_work,
            workspace,
        ))
    }
    fn wrap_used_result(mut self, used: usize) -> Result<Self, SelectedEtfTermBuildRecipeFailure> {
        let used = i64::try_from(used).map_err(|_| SelectedEtfTermBuildRecipeFailure::Capacity)?;
        let mut ops = self.ops.into_vec();
        ops.try_reserve(2)
            .map_err(|_| SelectedEtfTermBuildRecipeFailure::Allocation)?;
        ops.push(BuildOp::Small(used));
        ops.push(BuildOp::Tuple(2));
        self.semantic_work = self
            .semantic_work
            .checked_add(2)
            .ok_or(SelectedEtfTermBuildRecipeFailure::Capacity)?;
        self.ops = ops.into_boxed_slice();
        Ok(self)
    }

    /// Compile one structurally validated ETF tree without consuming it.
    ///
    /// Every visited term and retained scalar byte is charged before the
    /// recipe is published. On failure the caller still owns the exact source
    /// tree unchanged.
    ///
    /// # Errors
    ///
    /// Returns [`SelectedEtfTermBuildRecipeFailure::Allocation`] when storage
    /// reservation fails. [`SelectedEtfTermBuildRecipeFailure::Capacity`] denotes
    /// an exhausted envelope, representation bound or node directory quota. Invalid
    /// canonical identities return
    /// [`SelectedEtfTermBuildRecipeFailure::Identity`], while a local fun whose
    /// creator cannot be normalized for the receiving VM returns
    /// [`SelectedEtfTermBuildRecipeFailure::LocalIdentity`].
    pub fn from_structurally_validated(
        source: &Term,
        identity_domain: &VmIdentityDomain,
        limits: SelectedEtfTermBuildLimits,
    ) -> Result<Self, SelectedEtfTermBuildRecipeFailure> {
        let mut work = Vec::new();
        let mut ops = Vec::new();
        let mut atoms = Vec::new();
        let mut semantic_work = 0usize;
        let mut scalar_bytes = 0usize;
        try_push(&mut work, CompileWork::Visit(source))?;

        while let Some(step) = work.pop() {
            match step {
                CompileWork::Visit(term) => {
                    semantic_work = semantic_work
                        .checked_add(1)
                        .ok_or(SelectedEtfTermBuildRecipeFailure::Capacity)?;
                    if semantic_work > limits.maximum_terms {
                        return Err(SelectedEtfTermBuildRecipeFailure::Capacity);
                    }
                    match term {
                        Term::Nil => try_push(&mut ops, BuildOp::Nil)?,
                        Term::SmallInteger(value) => {
                            try_push(&mut ops, BuildOp::Small(i64::from(*value)))?
                        }
                        Term::Integer(value) => {
                            try_push(&mut ops, BuildOp::Small(i64::from(*value)))?
                        }
                        Term::BigInt(value) => {
                            charge_bytes(
                                &mut scalar_bytes,
                                value.digits.len(),
                                limits.maximum_scalar_bytes,
                            )?;
                            try_push(
                                &mut ops,
                                BuildOp::BigInt(value.sign, clone_bytes(&value.digits)?),
                            )?;
                        }
                        Term::Float(value) => try_push(&mut ops, BuildOp::Float(value.value()))?,
                        Term::Atom(atom) => {
                            retain_atom(
                                &mut atoms,
                                &mut scalar_bytes,
                                limits.maximum_scalar_bytes,
                                atom,
                            )?;
                            try_push(&mut ops, BuildOp::Atom(atom.clone()))?;
                        }
                        Term::Binary(bytes) => {
                            charge_bytes(
                                &mut scalar_bytes,
                                bytes.len(),
                                limits.maximum_scalar_bytes,
                            )?;
                            try_push(&mut ops, BuildOp::Binary(clone_bytes(bytes)?))?;
                        }
                        Term::BitBinary(value) => {
                            let bytes = value.bytes();
                            charge_bytes(
                                &mut scalar_bytes,
                                bytes.len(),
                                limits.maximum_scalar_bytes,
                            )?;
                            let bit_len = if bytes.is_empty() {
                                0
                            } else {
                                u64::try_from(bytes.len() - 1)
                                    .ok()
                                    .and_then(|whole| whole.checked_mul(8))
                                    .and_then(|whole| {
                                        whole.checked_add(u64::from(value.bits_in_last_byte()))
                                    })
                                    .ok_or(SelectedEtfTermBuildRecipeFailure::Capacity)?
                            };
                            try_push(&mut ops, BuildOp::BitBinary(clone_bytes(bytes)?, bit_len))?;
                        }
                        Term::Pid(value) => {
                            retain_atom(
                                &mut atoms,
                                &mut scalar_bytes,
                                limits.maximum_scalar_bytes,
                                value.node(),
                            )?;
                            try_push(
                                &mut ops,
                                BuildOp::Pid(identity_domain.classify_pid(value.clone(), None)?),
                            )?;
                        }
                        Term::Port(value) => {
                            retain_atom(
                                &mut atoms,
                                &mut scalar_bytes,
                                limits.maximum_scalar_bytes,
                                value.node(),
                            )?;
                            try_push(
                                &mut ops,
                                BuildOp::Port(identity_domain.classify_port(value.clone(), None)?),
                            )?;
                        }
                        Term::Reference(value) => {
                            retain_atom(
                                &mut atoms,
                                &mut scalar_bytes,
                                limits.maximum_scalar_bytes,
                                value.node(),
                            )?;
                            let reference = identity_domain.classify_ref(value.clone(), None)?;
                            let op = match identity_domain.recover_magic_reference(&reference) {
                                Some(payload) => BuildOp::MagicReference(reference, payload),
                                None => BuildOp::Reference(reference),
                            };
                            try_push(&mut ops, op)?;
                        }
                        Term::Tuple(fields) => {
                            try_push(&mut work, CompileWork::Tuple(fields.len()))?;
                            work.try_reserve(fields.len())
                                .map_err(|_| SelectedEtfTermBuildRecipeFailure::Allocation)?;
                            work.extend(fields.iter().rev().map(CompileWork::Visit));
                        }
                        Term::List { elements, tail } => {
                            try_push(&mut work, CompileWork::List(elements.len()))?;
                            try_push(&mut work, CompileWork::Visit(tail))?;
                            work.try_reserve(elements.len())
                                .map_err(|_| SelectedEtfTermBuildRecipeFailure::Allocation)?;
                            work.extend(elements.iter().rev().map(CompileWork::Visit));
                        }
                        Term::Map(pairs) => {
                            try_push(&mut work, CompileWork::Map(pairs.len()))?;
                            let children = pairs
                                .len()
                                .checked_mul(2)
                                .ok_or(SelectedEtfTermBuildRecipeFailure::Capacity)?;
                            work.try_reserve(children)
                                .map_err(|_| SelectedEtfTermBuildRecipeFailure::Allocation)?;
                            for (key, value) in pairs.iter().rev() {
                                work.push(CompileWork::Visit(value));
                                work.push(CompileWork::Visit(key));
                            }
                        }
                        Term::NativeRecord(record) => {
                            retain_atom(
                                &mut atoms,
                                &mut scalar_bytes,
                                limits.maximum_scalar_bytes,
                                &record.module,
                            )?;
                            retain_atom(
                                &mut atoms,
                                &mut scalar_bytes,
                                limits.maximum_scalar_bytes,
                                &record.name,
                            )?;
                            for (name, _) in &record.fields {
                                retain_atom(
                                    &mut atoms,
                                    &mut scalar_bytes,
                                    limits.maximum_scalar_bytes,
                                    name,
                                )?;
                            }
                            try_push(&mut work, CompileWork::NativeRecord(record))?;
                            work.try_reserve(record.fields.len())
                                .map_err(|_| SelectedEtfTermBuildRecipeFailure::Allocation)?;
                            work.extend(
                                record
                                    .fields
                                    .iter()
                                    .rev()
                                    .map(|(_, value)| CompileWork::Visit(value)),
                            );
                        }
                        Term::Export(fun) => {
                            retain_atom(
                                &mut atoms,
                                &mut scalar_bytes,
                                limits.maximum_scalar_bytes,
                                &fun.module,
                            )?;
                            retain_atom(
                                &mut atoms,
                                &mut scalar_bytes,
                                limits.maximum_scalar_bytes,
                                &fun.function,
                            )?;
                            try_push(
                                &mut ops,
                                BuildOp::ExternalFun {
                                    module: fun.module.clone(),
                                    function: fun.function.clone(),
                                    arity: u32::from(fun.arity),
                                },
                            )?;
                        }
                        Term::NewFun(fun) => {
                            retain_atom(
                                &mut atoms,
                                &mut scalar_bytes,
                                limits.maximum_scalar_bytes,
                                &fun.module,
                            )?;
                            retain_atom(
                                &mut atoms,
                                &mut scalar_bytes,
                                limits.maximum_scalar_bytes,
                                fun.pid.node(),
                            )?;
                            identity_domain.classify_pid(fun.pid.clone(), None)?;
                            let creator = identity_domain.mint_pid(0, 0)?;
                            try_push(&mut work, CompileWork::LocalFun(fun, creator))?;
                            work.try_reserve(fun.free_vars.len())
                                .map_err(|_| SelectedEtfTermBuildRecipeFailure::Allocation)?;
                            work.extend(fun.free_vars.iter().rev().map(CompileWork::Visit));
                        }
                    }
                }
                CompileWork::Tuple(count) => try_push(&mut ops, BuildOp::Tuple(count))?,
                CompileWork::List(count) => try_push(&mut ops, BuildOp::List(count))?,
                CompileWork::Map(count) => try_push(&mut ops, BuildOp::Map(count))?,
                CompileWork::NativeRecord(record) => {
                    let mut field_names = Vec::new();
                    field_names
                        .try_reserve_exact(record.fields.len())
                        .map_err(|_| SelectedEtfTermBuildRecipeFailure::Allocation)?;
                    field_names.extend(record.fields.iter().map(|(name, _)| name.clone()));
                    try_push(
                        &mut ops,
                        BuildOp::NativeRecord {
                            module: record.module.clone(),
                            name: record.name.clone(),
                            is_exported: record.is_exported,
                            field_names: field_names.into_boxed_slice(),
                        },
                    )?;
                }
                CompileWork::LocalFun(fun, creator) => try_push(
                    &mut ops,
                    BuildOp::LocalFun {
                        module: fun.module.clone(),
                        creator,
                        arity: u32::from(fun.arity),
                        index: fun.index,
                        old_index: fun.old_index,
                        old_uniq: fun.old_uniq as u32,
                        new_uniq: fun.uniq,
                        environment_count: fun.free_vars.len(),
                    },
                )?,
            }
        }

        Ok(Self {
            ops: ops.into_boxed_slice(),
            atoms: atoms.into_boxed_slice(),
            semantic_work,
            scalar_bytes,
        })
    }

    /// Visit canonical atoms in ETF decode order for prepublication admission.
    ///
    /// # Errors
    ///
    /// Returns the first error produced by `visit` and does not visit any
    /// later atom.
    pub fn try_for_each_atom<E>(
        &self,
        mut visit: impl FnMut(&Atom) -> Result<(), E>,
    ) -> Result<(), E> {
        for atom in &self.atoms {
            visit(atom)?;
        }
        Ok(())
    }

    /// Build the destination-local semantic plan without borrowing an owner.
    ///
    /// # Errors
    ///
    /// Returns a [`RegionSetTermBuildRejection`] when the destination plan
    /// cannot represent or allocate the recipe's value.
    pub fn prepare_plan(&self) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        PreparedTermBuildPlan::build(0, |builder, roots| {
            debug_assert!(roots.is_empty());
            let result = self.stage_value(builder)?;
            builder.select_result(result)
        })
    }

    /// Build one atomic mailbox payload and sequence-label pair.
    ///
    /// The sole plan result is a private two-tuple. The exact destination heap
    /// terminal unpacks its children into the reserved payload and label slots
    /// before publishing either slot. Neither recipe is consumed, so a
    /// prepublication rejection leaves the durable distribution front exact.
    ///
    /// # Errors
    ///
    /// Returns a [`RegionSetTermBuildRejection`] when the destination plan
    /// cannot represent or allocate either value or their private pair.
    pub fn prepare_mailbox_payload_and_label_plan(
        &self,
        label: &Self,
    ) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
        PreparedTermBuildPlan::build(0, |builder, roots| {
            debug_assert!(roots.is_empty());
            let payload = self.stage_value(builder)?;
            let label = label.stage_value(builder)?;
            let pair = builder.tuple(&[payload, label])?;
            builder.select_result(pair)
        })
    }

    /// Stage this original semantic recipe into an existing canonical plan.
    /// The recipe remains available on refusal and has no destination authority.
    ///
    /// # Errors
    /// Returns the original destination builder's typed allocation or shape refusal.
    #[doc(hidden)]
    pub fn stage_value<'build>(
        &self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        if self.ops.len() > 1 {
            builder.reserve_graph(self.ops.len(), self.ops.len() / 2)?;
        }
        let mut values: Vec<BuiltTerm<'build>> = Vec::new();
        values
            .try_reserve(self.semantic_work)
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for op in &self.ops {
            let value = match op {
                BuildOp::Nil => builder.nil()?,
                BuildOp::Small(value) => builder.small(*value)?,
                BuildOp::BigInt(sign, digits) => with_magnitude_limbs(digits, |limbs| {
                    builder.integer_from_magnitude(*sign == Sign::Negative, limbs)
                })?,
                BuildOp::Float(value) => builder.float(*value)?,
                BuildOp::Atom(atom) => builder.atom(atom.clone())?,
                BuildOp::Binary(bytes) => {
                    builder.binary(OwnedBinaryBytes::from_vec(clone_build_bytes(bytes)?))?
                }
                BuildOp::BitBinary(bytes, bit_len) => builder.bitstring(
                    OwnedBitstringBytes::try_from_vec(clone_build_bytes(bytes)?, *bit_len)
                        .map_err(|_| RegionSetTermBuildRejection::Capacity)?,
                )?,
                BuildOp::Pid(pid) => builder.pid(pid.clone())?,
                BuildOp::Port(port) => builder.port(port.clone())?,
                BuildOp::Reference(reference) => builder.reference(reference.clone())?,
                BuildOp::MagicReference(reference, payload) => {
                    builder.magic_reference(reference.clone(), payload.clone())?
                }
                BuildOp::Tuple(count) => {
                    let start = child_start(&values, *count)?;
                    let tuple = builder.tuple(&values[start..])?;
                    values.truncate(start);
                    tuple
                }
                BuildOp::List(count) => {
                    let mut tail = values
                        .pop()
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
                    let start = child_start(&values, *count)?;
                    for head in values.drain(start..).rev() {
                        tail = builder.cons(head, tail)?;
                    }
                    tail
                }
                BuildOp::Map(count) => {
                    let start = child_start(
                        &values,
                        count
                            .checked_mul(2)
                            .ok_or(RegionSetTermBuildRejection::Capacity)?,
                    )?;
                    let mut pairs = Vec::new();
                    pairs
                        .try_reserve_exact(*count)
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    for pair in values[start..].as_chunks::<2>().0 {
                        pairs.push((pair[0], pair[1]));
                    }
                    let map = builder.canonical_map(&pairs, self.map_budget(*count)?)?;
                    values.truncate(start);
                    map
                }
                BuildOp::NativeRecord {
                    module,
                    name,
                    is_exported,
                    field_names,
                } => {
                    let start = child_start(&values, field_names.len())?;
                    let module = builder.atom(module.clone())?;
                    let name = builder.atom(name.clone())?;
                    let mut fields = Vec::new();
                    fields
                        .try_reserve_exact(field_names.len())
                        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                    for (field_name, field_value) in
                        field_names.iter().zip(values[start..].iter().copied())
                    {
                        fields.push((builder.atom(field_name.clone())?, field_value));
                    }
                    let record = builder.native_record(module, name, *is_exported, &fields)?;
                    values.truncate(start);
                    record
                }
                BuildOp::ExternalFun {
                    module,
                    function,
                    arity,
                } => builder.external_fun(module.clone(), function.clone(), *arity)?,
                BuildOp::LocalFun {
                    module,
                    creator,
                    arity,
                    index,
                    old_index,
                    old_uniq,
                    new_uniq,
                    environment_count,
                } => {
                    let start = child_start(&values, *environment_count)?;
                    let fun = builder.local_fun(
                        module.clone(),
                        creator.clone(),
                        *arity,
                        *index,
                        *old_index,
                        *old_uniq,
                        *new_uniq,
                        &values[start..],
                    )?;
                    values.truncate(start);
                    fun
                }
            };
            if values.len() == values.capacity() {
                values
                    .try_reserve(1)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            }
            values.push(value);
        }
        if values.len() != 1 {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        Ok(values[0])
    }
}

fn child_start(
    values: &[BuiltTerm<'_>],
    count: usize,
) -> Result<usize, RegionSetTermBuildRejection> {
    values
        .len()
        .checked_sub(count)
        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)
}

fn clone_build_bytes(bytes: &[u8]) -> Result<Vec<u8>, RegionSetTermBuildRejection> {
    let mut copy = Vec::new();
    dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Binary, || {
        copy.try_reserve_exact(bytes.len())
    })
    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    copy.extend_from_slice(bytes);
    Ok(copy)
}

fn with_magnitude_limbs<R>(
    digits: &[u8],
    f: impl FnOnce(&[u64]) -> Result<R, RegionSetTermBuildRejection>,
) -> Result<R, RegionSetTermBuildRejection> {
    let mut len = digits.len();
    while len != 0 && digits[len - 1] == 0 {
        len -= 1;
    }
    let limb_count = len.div_ceil(8);
    if limb_count <= 4 {
        let mut stack_limbs = [0_u64; 4];
        for (idx, bytes) in digits[..len].chunks(8).enumerate() {
            let mut limb = [0_u8; 8];
            limb[..bytes.len()].copy_from_slice(bytes);
            stack_limbs[idx] = u64::from_le_bytes(limb);
        }
        return f(&stack_limbs[..limb_count]);
    }
    let mut limbs = Vec::new();
    limbs
        .try_reserve_exact(limb_count)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    for bytes in digits[..len].chunks(8) {
        let mut limb = [0_u8; 8];
        limb[..bytes.len()].copy_from_slice(bytes);
        limbs.push(u64::from_le_bytes(limb));
    }
    f(&limbs)
}

#[derive(Clone)]
struct PendingSelectedEtfDecodeEffect {
    effect: SelectedEtfDecodeEffect,
    recipe_op: Option<usize>,
}

enum SelectedEtfDecodeState {
    Start,
    Inflate {
        declared: usize,
        inflater: flate2::Decompress,
        inflated: Vec<u8>,
    },
    Decode {
        decoder: Box<DirectRecipeDecoder>,
        compressed_used: Option<usize>,
        require_full_width: Option<usize>,
    },
    Effects {
        recipe: SelectedEtfTermBuildRecipe,
        used: usize,
        pending: std::collections::VecDeque<PendingSelectedEtfDecodeEffect>,
    },
    Rejected,
}

/// Pure lower raw-byte decode session.
///
/// The session owns host bytes, canonical identities, and semantic recipe
/// state only. It never retains a VM term, heap owner, or destination root.
#[doc(hidden)]
pub struct SelectedEtfDecodeSession {
    raw: DecodeInput,
    options: SelectedEtfDecodeOptions,
    identity_domain: VmIdentityDomain,
    limits: SelectedEtfTermBuildLimits,
    decode_limits: DecodeLimits,
    state: SelectedEtfDecodeState,
}

/// One bounded selected raw-decode outcome.
#[doc(hidden)]
pub enum SelectedEtfDecodeProgress {
    /// More pure byte work remains.
    Pending {
        /// Exact continuation.
        session: SelectedEtfDecodeSession,
        /// Raw bytes charged in this slice.
        work_charged: usize,
    },
    /// Scheduler-owned authority must resolve one ordered effect.
    NeedEffect {
        /// Exact effect request and retained continuation.
        request: SelectedEtfDecodeEffectRequest,
        /// Raw bytes charged before the request.
        work_charged: usize,
    },
    /// One destination-ready recipe is complete.
    Ready {
        /// Recipe and exact physical consumed width.
        decoded: SelectedEtfDecodedTerm,
        /// Raw bytes charged in this slice.
        work_charged: usize,
    },
    /// Terminal failure before destination publication.
    Failed {
        /// Typed failure.
        error: SelectedEtfDecodeFailure,
        /// Raw bytes charged in this slice.
        work_charged: usize,
    },
}

/// One ordered effect request retaining the exact decode session.
#[doc(hidden)]
pub struct SelectedEtfDecodeEffectRequest {
    pending: PendingSelectedEtfDecodeEffect,
    session: SelectedEtfDecodeSession,
}

impl SelectedEtfDecodeEffectRequest {
    /// Borrow the exact effect which must be resolved.
    #[must_use]
    pub fn effect(&self) -> &SelectedEtfDecodeEffect {
        &self.pending.effect
    }

    /// Apply one matching scheduler resolution and recover the continuation.
    ///
    /// # Errors
    ///
    /// Returns [`SelectedEtfDecodeProtocolFailure::ResolutionKind`] when an
    /// atom/export resolution is paired with recovery, or conversely.
    pub fn resolve(
        mut self,
        resolution: SelectedEtfDecodeEffectResolution,
    ) -> Result<SelectedEtfDecodeSession, SelectedEtfDecodeProtocolFailure> {
        let SelectedEtfDecodeState::Effects { recipe, .. } = &mut self.session.state else {
            return Err(SelectedEtfDecodeProtocolFailure::ResolutionKind);
        };
        match (&self.pending.effect, resolution) {
            (
                SelectedEtfDecodeEffect::Atom { .. } | SelectedEtfDecodeEffect::Export { .. },
                SelectedEtfDecodeEffectResolution::Accepted,
            ) => {}
            (
                SelectedEtfDecodeEffect::Atom { .. } | SelectedEtfDecodeEffect::Export { .. },
                SelectedEtfDecodeEffectResolution::Rejected,
            ) => self.session.state = SelectedEtfDecodeState::Rejected,
            (
                SelectedEtfDecodeEffect::RecoverMagic { reference },
                SelectedEtfDecodeEffectResolution::Recovered(payload),
            ) => {
                let index = self
                    .pending
                    .recipe_op
                    .ok_or(SelectedEtfDecodeProtocolFailure::ResolutionKind)?;
                let slot = recipe
                    .ops
                    .get_mut(index)
                    .ok_or(SelectedEtfDecodeProtocolFailure::ResolutionKind)?;
                if let Some(payload) = payload {
                    *slot = BuildOp::MagicReference(reference.clone(), payload);
                }
            }
            _ => return Err(SelectedEtfDecodeProtocolFailure::ResolutionKind),
        }
        Ok(self.session)
    }
}

/// Complete destination-ready recipe and exact physical source width.
#[doc(hidden)]
pub struct SelectedEtfDecodedTerm {
    recipe: SelectedEtfTermBuildRecipe,
    consumed_width: usize,
}

impl SelectedEtfDecodedTerm {
    /// Exact versioned physical bytes consumed from the first term.
    #[must_use]
    pub fn consumed_width(&self) -> usize {
        self.consumed_width
    }

    /// Consume the terminal into its atomic result recipe and physical width.
    pub fn into_parts(self) -> (SelectedEtfTermBuildRecipe, usize) {
        (self.recipe, self.consumed_width)
    }
}

impl SelectedEtfDecodeSession {
    /// Retain one raw host buffer for selected bounded decode.
    #[must_use]
    pub fn new(
        raw: Box<[u8]>,
        options: SelectedEtfDecodeOptions,
        identity_domain: VmIdentityDomain,
        limits: SelectedEtfTermBuildLimits,
    ) -> Self {
        Self::new_bounded(
            raw,
            options,
            identity_domain,
            limits,
            DecodeLimits::default(),
        )
    }

    /// Retain one raw host buffer under explicit first-term depth and size
    /// bounds.
    #[must_use]
    pub fn new_bounded(
        raw: Box<[u8]>,
        options: SelectedEtfDecodeOptions,
        identity_domain: VmIdentityDomain,
        limits: SelectedEtfTermBuildLimits,
        decode_limits: DecodeLimits,
    ) -> Self {
        Self {
            raw: DecodeInput::Copied(raw),
            options,
            identity_domain,
            limits,
            decode_limits,
            state: SelectedEtfDecodeState::Start,
        }
    }

    /// Decode retained immutable input under the same selected limits.
    /// The input contains bytes and backing custody, without a heap borrow.
    #[must_use]
    pub fn new_retained_bounded(
        raw: dreamvm_term::RegionSetBinaryInput,
        options: SelectedEtfDecodeOptions,
        identity_domain: VmIdentityDomain,
        limits: SelectedEtfTermBuildLimits,
        decode_limits: DecodeLimits,
    ) -> Self {
        Self {
            raw: DecodeInput::Retained(raw),
            options,
            identity_domain,
            limits,
            decode_limits,
            state: SelectedEtfDecodeState::Start,
        }
    }

    /// Advance at most `byte_budget` raw preparation bytes or one effect edge.
    #[must_use]
    pub fn resume(self, byte_budget: usize) -> SelectedEtfDecodeProgress {
        self.resume_with_budget(byte_budget, &mut SelectedEtfDecodeBudget::unbounded())
    }

    /// Advance the same session under the original BEAM caller allowance.
    #[must_use]
    pub fn resume_with_budget(
        mut self,
        byte_budget: usize,
        receipt: &mut SelectedEtfDecodeBudget,
    ) -> SelectedEtfDecodeProgress {
        if byte_budget == 0 {
            return SelectedEtfDecodeProgress::Pending {
                session: self,
                work_charged: 0,
            };
        }
        let state = std::mem::replace(&mut self.state, SelectedEtfDecodeState::Rejected);
        match state {
            SelectedEtfDecodeState::Start => self.start_decode(),
            SelectedEtfDecodeState::Inflate {
                declared,
                inflater,
                inflated,
            } => self.resume_inflate(declared, inflater, inflated, byte_budget, receipt),
            SelectedEtfDecodeState::Decode {
                decoder,
                compressed_used,
                require_full_width,
            } => self.resume_direct_decode(
                decoder,
                compressed_used,
                require_full_width,
                byte_budget,
                receipt,
            ),
            state @ SelectedEtfDecodeState::Effects { .. } => {
                self.state = state;
                self.resume_effect_or_ready(0)
            }
            SelectedEtfDecodeState::Rejected => SelectedEtfDecodeProgress::Failed {
                error: SelectedEtfDecodeFailure::Badarg(EtfError::UnsupportedTermShape {
                    reason: "selected ETF authority rejected an ordered decode effect",
                }),
                work_charged: 0,
            },
        }
    }

    fn start_decode(mut self) -> SelectedEtfDecodeProgress {
        if self.raw.first() != Some(&131) {
            return SelectedEtfDecodeProgress::Failed {
                error: SelectedEtfDecodeFailure::Badarg(EtfError::Decode(
                    erly_etf::DecodeError::Truncated,
                )),
                work_charged: 0,
            };
        }
        if self.raw.get(1) == Some(&direct_tag::COMPRESSED) {
            let Some(header) = self.raw.get(2..6) else {
                return SelectedEtfDecodeProgress::Failed {
                    error: SelectedEtfDecodeFailure::Badarg(EtfError::Decode(
                        erly_etf::DecodeError::Truncated,
                    )),
                    work_charged: 0,
                };
            };
            let declared = usize::try_from(u32::from_be_bytes(
                header
                    .try_into()
                    .expect("four-byte compressed header has exact width"),
            ))
            .unwrap_or(usize::MAX);
            if declared > self.decode_limits.max_size_bytes {
                return SelectedEtfDecodeProgress::Failed {
                    error: SelectedEtfDecodeFailure::Badarg(EtfError::SizeLimitExceeded {
                        size: declared,
                        max: self.decode_limits.max_size_bytes,
                    }),
                    work_charged: 0,
                };
            }
            let mut inflated = Vec::new();
            if inflated.try_reserve_exact(declared).is_err() {
                return SelectedEtfDecodeProgress::Failed {
                    error: SelectedEtfDecodeFailure::Capacity,
                    work_charged: 0,
                };
            }
            self.state = SelectedEtfDecodeState::Inflate {
                declared,
                inflater: flate2::Decompress::new(true),
                inflated,
            };
        } else {
            let raw = std::mem::take(&mut self.raw);
            let decoder = DirectRecipeDecoder::new(
                raw,
                1,
                self.identity_domain.clone(),
                self.options.safe,
                self.limits,
                self.decode_limits,
                self.decode_limits.max_size_bytes,
            );
            self.state = SelectedEtfDecodeState::Decode {
                decoder: Box::new(decoder),
                compressed_used: None,
                require_full_width: None,
            };
        }
        SelectedEtfDecodeProgress::Pending {
            session: self,
            work_charged: 0,
        }
    }

    fn resume_inflate(
        mut self,
        declared: usize,
        mut inflater: flate2::Decompress,
        mut inflated: Vec<u8>,
        byte_budget: usize,
        receipt: &mut SelectedEtfDecodeBudget,
    ) -> SelectedEtfDecodeProgress {
        if receipt.available() == 0 {
            receipt.request_refill();
            self.state = SelectedEtfDecodeState::Inflate {
                declared,
                inflater,
                inflated,
            };
            return SelectedEtfDecodeProgress::Pending {
                session: self,
                work_charged: 0,
            };
        }
        let byte_budget = byte_budget.min(receipt.available());
        let input_at = match usize::try_from(inflater.total_in())
            .ok()
            .and_then(|consumed| consumed.checked_add(6))
        {
            Some(input_at) => input_at,
            None => {
                return SelectedEtfDecodeProgress::Failed {
                    error: SelectedEtfDecodeFailure::SystemLimit,
                    work_charged: 0,
                };
            }
        };
        let input_end = input_at.saturating_add(byte_budget).min(self.raw.len());
        let input = &self.raw[input_at..input_end];
        let output_capacity = byte_budget.min(declared.saturating_add(1) - inflated.len());
        let old_len = inflated.len();
        if inflated.try_reserve_exact(output_capacity).is_err() {
            return SelectedEtfDecodeProgress::Failed {
                error: SelectedEtfDecodeFailure::Capacity,
                work_charged: 0,
            };
        }
        inflated.resize(old_len + output_capacity, 0);
        let before_in = inflater.total_in();
        let before_out = inflater.total_out();
        let status = match inflater.decompress(
            input,
            &mut inflated[old_len..],
            flate2::FlushDecompress::None,
        ) {
            Ok(status) => status,
            Err(error) => {
                return SelectedEtfDecodeProgress::Failed {
                    error: SelectedEtfDecodeFailure::Badarg(EtfError::Decode(
                        erly_etf::DecodeError::Decompress(error.to_string()),
                    )),
                    work_charged: 0,
                };
            }
        };
        let consumed = usize::try_from(inflater.total_in() - before_in).unwrap_or(usize::MAX);
        let produced = usize::try_from(inflater.total_out() - before_out).unwrap_or(usize::MAX);
        inflated.truncate(old_len + produced.min(output_capacity));
        // B2TUncompressChunk debits produced output. Zlib framing can
        // consume an entire physical input slice without codec work.
        let work_charged = receipt.consume(produced);
        if receipt.available() == 0 {
            receipt.request_refill();
        }
        if inflated.len() > declared {
            return SelectedEtfDecodeProgress::Failed {
                error: SelectedEtfDecodeFailure::Badarg(EtfError::Decode(
                    erly_etf::DecodeError::Truncated,
                )),
                work_charged,
            };
        }
        if status == flate2::Status::StreamEnd {
            if inflated.len() != declared {
                return SelectedEtfDecodeProgress::Failed {
                    error: SelectedEtfDecodeFailure::Badarg(EtfError::Decode(
                        erly_etf::DecodeError::Truncated,
                    )),
                    work_charged,
                };
            }
            let compressed_used = match usize::try_from(inflater.total_in())
                .ok()
                .and_then(|consumed| consumed.checked_add(6))
            {
                Some(used) => used,
                None => {
                    return SelectedEtfDecodeProgress::Failed {
                        error: SelectedEtfDecodeFailure::SystemLimit,
                        work_charged,
                    };
                }
            };
            if compressed_used > self.decode_limits.max_size_bytes {
                return SelectedEtfDecodeProgress::Failed {
                    error: SelectedEtfDecodeFailure::Badarg(EtfError::SizeLimitExceeded {
                        size: compressed_used,
                        max: self.decode_limits.max_size_bytes,
                    }),
                    work_charged,
                };
            }
            let decoder = DirectRecipeDecoder::new(
                DecodeInput::Copied(inflated.into_boxed_slice()),
                0,
                self.identity_domain.clone(),
                self.options.safe,
                self.limits,
                self.decode_limits,
                declared,
            );
            self.state = SelectedEtfDecodeState::Decode {
                decoder: Box::new(decoder),
                compressed_used: Some(compressed_used),
                require_full_width: Some(declared),
            };
        } else {
            if consumed == 0 && produced == 0 && input.is_empty() {
                return SelectedEtfDecodeProgress::Failed {
                    error: SelectedEtfDecodeFailure::Badarg(EtfError::Decode(
                        erly_etf::DecodeError::Truncated,
                    )),
                    work_charged,
                };
            }
            if 6_usize.saturating_add(inflater.total_in() as usize)
                >= self.decode_limits.max_size_bytes
                && status != flate2::Status::StreamEnd
            {
                return SelectedEtfDecodeProgress::Failed {
                    error: SelectedEtfDecodeFailure::Badarg(EtfError::SizeLimitExceeded {
                        size: self.decode_limits.max_size_bytes.saturating_add(1),
                        max: self.decode_limits.max_size_bytes,
                    }),
                    work_charged,
                };
            }
            self.state = SelectedEtfDecodeState::Inflate {
                declared,
                inflater,
                inflated,
            };
        }
        SelectedEtfDecodeProgress::Pending {
            session: self,
            work_charged,
        }
    }

    fn resume_direct_decode(
        mut self,
        mut decoder: Box<DirectRecipeDecoder>,
        compressed_used: Option<usize>,
        require_full_width: Option<usize>,
        byte_budget: usize,
        receipt: &mut SelectedEtfDecodeBudget,
    ) -> SelectedEtfDecodeProgress {
        let progress = match decoder.resume(byte_budget, receipt) {
            Ok(progress) => progress,
            Err((error, work_charged)) => {
                return SelectedEtfDecodeProgress::Failed {
                    error,
                    work_charged,
                };
            }
        };
        match progress {
            DirectRecipeProgress::Pending { work_charged } => {
                self.state = SelectedEtfDecodeState::Decode {
                    decoder,
                    compressed_used,
                    require_full_width,
                };
                SelectedEtfDecodeProgress::Pending {
                    session: self,
                    work_charged,
                }
            }
            DirectRecipeProgress::Complete { work_charged } => {
                let (mut recipe, mut pending, decoded_width) = decoder.into_parts();
                if require_full_width.is_some_and(|required| required != decoded_width) {
                    return SelectedEtfDecodeProgress::Failed {
                        error: SelectedEtfDecodeFailure::Badarg(EtfError::Decode(
                            erly_etf::DecodeError::TrailingBytes(
                                require_full_width
                                    .unwrap_or(0)
                                    .saturating_sub(decoded_width),
                            ),
                        )),
                        work_charged,
                    };
                }
                let used = compressed_used.unwrap_or(decoded_width);
                if self.options.used {
                    recipe = match recipe.wrap_used_result(used) {
                        Ok(recipe) => recipe,
                        Err(_) => {
                            return SelectedEtfDecodeProgress::Failed {
                                error: SelectedEtfDecodeFailure::SystemLimit,
                                work_charged,
                            };
                        }
                    };
                }
                pending.shrink_to_fit();
                self.state = SelectedEtfDecodeState::Effects {
                    recipe,
                    used,
                    pending,
                };
                self.resume_effect_or_ready(work_charged)
            }
        }
    }

    fn resume_effect_or_ready(mut self, work_charged: usize) -> SelectedEtfDecodeProgress {
        let SelectedEtfDecodeState::Effects {
            recipe,
            used,
            pending,
        } = &mut self.state
        else {
            unreachable!("effect dispatch requires an Effects state")
        };
        if let Some(pending) = pending.pop_front() {
            return SelectedEtfDecodeProgress::NeedEffect {
                request: SelectedEtfDecodeEffectRequest {
                    pending,
                    session: self,
                },
                work_charged,
            };
        }
        let recipe = std::mem::replace(
            recipe,
            SelectedEtfTermBuildRecipe {
                ops: Box::new([]),
                atoms: Box::new([]),
                semantic_work: 0,
                scalar_bytes: 0,
            },
        );
        SelectedEtfDecodeProgress::Ready {
            decoded: SelectedEtfDecodedTerm {
                recipe,
                consumed_width: *used,
            },
            work_charged,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_etf::{Export, NewFun};
    use erly_symbols::Pid;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, Weak};

    fn limits() -> SelectedEtfTermBuildLimits {
        SelectedEtfTermBuildLimits::new(256, 16 * 1024)
    }

    fn assert_send_sync<T: Send + Sync>() {}

    struct RecoveryPayload {
        value: u8,
        saves: Arc<AtomicUsize>,
    }

    fn record_recovery_save(
        opaque: &Arc<dyn std::any::Any + Send + Sync>,
        _reference: &dreamvm_term::Ref,
    ) -> Result<(), dreamvm_term::MagicReferenceSaveError> {
        opaque
            .downcast_ref::<RecoveryPayload>()
            .expect("the recovery hook retains its exact payload")
            .saves
            .fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    struct TestRecovery {
        entry: Mutex<Option<(dreamvm_term::Ref, Weak<RecoveryPayload>)>>,
    }

    impl dreamvm_term::MagicReferenceRecovery for TestRecovery {
        fn recover_magic_reference(
            &self,
            reference: &dreamvm_term::Ref,
        ) -> Option<dreamvm_term::MagicPayload> {
            let entry = self.entry.lock().unwrap();
            let (saved, payload) = entry.as_ref()?;
            (saved == reference)
                .then(|| payload.upgrade())
                .flatten()
                .map(|payload| {
                    dreamvm_term::MagicPayload::with_save_hook(payload, record_recovery_save)
                })
        }
    }

    fn install_recipe(
        recipe: &SelectedEtfTermBuildRecipe,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<bool, dreamvm_term::RegionSetTermBuildRejection> {
        use dreamvm_term::{
            RegionSetFragmentInstallVHeapBase, RegionSetOwner, TermBuildRootMap, atom_registry,
        };

        let mut owner = RegionSetOwner::new_empty(lease).unwrap();
        let plan = recipe
            .prepare_plan()
            .unwrap()
            .prepare_same_vm_process_term_build(
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
            )
            .unwrap();
        let root = owner
            .install_prepared_term_build(
                lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )?
            .exported_root;
        Ok(owner
            .with_term_ref(lease, root, |term| {
                term.with_magic_ref(|_, payload| {
                    payload
                        .downcast_ref::<RecoveryPayload>()
                        .is_some_and(|payload| payload.value == 7)
                })
                .unwrap()
                .unwrap_or(false)
            })
            .unwrap())
    }

    #[test]
    fn compiles_full_fun_and_container_dialect_to_one_plan() {
        assert_send_sync::<SelectedEtfTermBuildRecipe>();
        let domain = VmIdentityDomain::new();
        let node = Atom::known("nonode@nohost");
        let creator = Pid::new(node, 0, 0, 0);
        let source = Term::Tuple(vec![
            Term::Export(Export {
                module: Atom::known("erlang"),
                function: Atom::known("length"),
                arity: 1,
            }),
            Term::new_fun(NewFun {
                size: 0,
                arity: 1,
                uniq: [7; 16],
                index: 2,
                module: Atom::known("fixture"),
                old_index: -3,
                old_uniq: 4,
                pid: creator,
                free_vars: vec![Term::Map(vec![(
                    Term::Atom(Atom::known("key")),
                    Term::Binary(vec![1, 2, 3]),
                )])],
            }),
        ]);
        let recipe =
            SelectedEtfTermBuildRecipe::from_structurally_validated(&source, &domain, limits())
                .unwrap();
        assert!(recipe.prepare_plan().is_ok());
        let mut session = recipe.start_plan_session();
        let mut slices = 0;
        loop {
            let (plan, work) = recipe.resume_plan_session(&mut session, 1).unwrap();
            assert_eq!(work, 1);
            slices += 1;
            if plan.is_some() {
                break;
            }
        }
        assert!(slices > 1);
        let mut names = Vec::new();
        recipe
            .try_for_each_atom(|atom| {
                names.push(atom.as_str().to_owned());
                Ok::<_, std::convert::Infallible>(())
            })
            .unwrap();
        assert_eq!(
            names,
            ["erlang", "length", "fixture", "nonode@nohost", "key"]
        );
    }

    #[test]
    fn selected_bigint_plan_normalizes_sign_and_leading_zero_bytes() {
        use dreamvm_term::{
            RegionSetFragmentInstallVHeapBase, RegionSetIntegerSignMagnitude, RegionSetOwner,
            TermBuildRootMap, atom_registry,
        };

        let domain = VmIdentityDomain::new();
        let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain);
        let (_domain_owner, lease) = runtime.claim_term_domain_owner().unwrap();
        for (sign, digits, expected) in [
            (
                Sign::Negative,
                vec![0; 8],
                RegionSetIntegerSignMagnitude::Nonnegative(0),
            ),
            (
                Sign::Positive,
                vec![1, 0, 0, 0, 0, 0, 0, 0, 0],
                RegionSetIntegerSignMagnitude::Nonnegative(1),
            ),
            (
                Sign::Negative,
                vec![0, 0, 0, 0, 0, 0, 0, 0, 1],
                RegionSetIntegerSignMagnitude::NegativeOverflow,
            ),
        ] {
            let recipe = SelectedEtfTermBuildRecipe {
                ops: Box::new([BuildOp::BigInt(sign, digits.into_boxed_slice())]),
                atoms: Box::new([]),
                semantic_work: 1,
                scalar_bytes: 0,
            };
            let plan = recipe
                .prepare_plan()
                .unwrap()
                .prepare_same_vm_process_term_build(
                    |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                )
                .unwrap();
            let mut owner = RegionSetOwner::new_empty(&lease).unwrap();
            let root = owner
                .install_prepared_term_build(
                    &lease,
                    Box::new([]),
                    RegionSetFragmentInstallVHeapBase::default(),
                    plan,
                )
                .unwrap()
                .exported_root;
            assert_eq!(
                owner
                    .with_term_ref(&lease, root, |term| term.integer_sign_magnitude())
                    .unwrap()
                    .unwrap(),
                expected,
            );
        }
    }

    #[test]
    fn large_map_comparison_estimate_does_not_reject_valid_recipe_geometry() {
        let count = 1_000_001;
        let recipe = SelectedEtfTermBuildRecipe {
            ops: Box::new([]),
            atoms: Box::new([]),
            semantic_work: count * 2 + 1,
            scalar_bytes: 0,
        };
        assert!(recipe.map_budget(count).is_ok());
        // Actual source-directory arithmetic remains a capacity bound.
        assert!(matches!(
            recipe.map_budget(usize::MAX),
            Err(RegionSetTermBuildRejection::Capacity)
        ));
    }

    #[test]
    fn selected_plan_session_yields_within_wide_child_operations() {
        let count = 40;
        let tuple = (0..count)
            .map(|value| BuildOp::Small(value as i64))
            .chain([BuildOp::Tuple(count)])
            .collect::<Vec<_>>();
        let list = (0..count)
            .map(|value| BuildOp::Small(value as i64))
            .chain([BuildOp::Nil, BuildOp::List(count)])
            .collect::<Vec<_>>();
        let map = (0..count)
            .flat_map(|value| [BuildOp::Small(value as i64), BuildOp::Small(1)])
            .chain([BuildOp::Map(count)])
            .collect::<Vec<_>>();
        let native_record = (0..count)
            .map(|value| BuildOp::Small(value as i64))
            .chain([BuildOp::NativeRecord {
                module: Atom::known("fixture"),
                name: Atom::known("record"),
                is_exported: true,
                field_names: vec![Atom::known("field"); count].into_boxed_slice(),
            }])
            .collect::<Vec<_>>();
        for ops in [tuple, list, map, native_record] {
            let recipe = SelectedEtfTermBuildRecipe {
                ops: ops.into_boxed_slice(),
                atoms: Box::new([]),
                semantic_work: 1_000,
                scalar_bytes: 0,
            };
            let mut session = recipe.start_plan_session();
            let mut paused_inside_op = false;
            let mut moved_partial = false;
            loop {
                let before = session.next;
                let (plan, work) = recipe.resume_plan_session(&mut session, 7).unwrap();
                assert!((1..=7).contains(&work));
                paused_inside_op |= plan.is_none() && session.next == before;
                if paused_inside_op && !moved_partial {
                    session = std::thread::spawn(move || session).join().unwrap();
                    moved_partial = true;
                }
                if plan.is_some() {
                    break;
                }
            }
            assert!(paused_inside_op);
            assert!(moved_partial);
            assert!(recipe.prepare_plan().is_ok());
        }
    }

    #[test]
    fn selected_plan_session_yields_within_binary_payloads() {
        let whole = vec![0x39; 16_385];
        let mut partial = vec![0x39; 16_385];
        partial[16_384] = 0xa0;
        for op in [
            BuildOp::Binary(whole.into_boxed_slice()),
            BuildOp::BitBinary(partial.into_boxed_slice(), 16_384 * 8 + 3),
        ] {
            let recipe = SelectedEtfTermBuildRecipe {
                ops: vec![op].into_boxed_slice(),
                atoms: Box::new([]),
                semantic_work: 1,
                scalar_bytes: 16_385,
            };
            let mut session = recipe.start_plan_session();
            let mut paused_inside_op = false;
            let mut moved_partial = false;
            loop {
                let before = session.next;
                let (plan, work) = recipe.resume_plan_session(&mut session, 257).unwrap();
                assert!((1..=257).contains(&work));
                paused_inside_op |= plan.is_none() && session.next == before;
                if paused_inside_op && !moved_partial {
                    session = std::thread::spawn(move || session).join().unwrap();
                    moved_partial = true;
                }
                if plan.is_some() {
                    break;
                }
            }
            assert!(paused_inside_op);
            assert!(moved_partial);
        }
    }

    #[test]
    fn selected_plan_session_yields_within_final_seal() {
        let count = 64;
        let ops = (0..count)
            .map(|value| BuildOp::Small(value as i64))
            .chain([BuildOp::Nil, BuildOp::List(count)])
            .collect::<Vec<_>>();
        let recipe = SelectedEtfTermBuildRecipe {
            ops: ops.into_boxed_slice(),
            atoms: Box::new([]),
            semantic_work: 1_000,
            scalar_bytes: 0,
        };
        let mut session = recipe.start_plan_session();
        let mut seal_yields = 0;
        loop {
            let (plan, work) = recipe.resume_plan_session(&mut session, 7).unwrap();
            assert!((1..=7).contains(&work));
            if plan.is_none() && session.next == recipe.ops.len() {
                seal_yields += 1;
                if seal_yields == 1 {
                    session = std::thread::spawn(move || session).join().unwrap();
                }
            }
            if plan.is_some() {
                break;
            }
        }
        assert!(seal_yields > 1);
        assert!(recipe.prepare_plan().is_ok());
    }

    #[test]
    fn magic_reference_recipe_retains_live_payload_across_rejected_install() {
        let domain = VmIdentityDomain::new();
        let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
        let (_domain_owner, lease) = runtime.claim_term_domain_owner().unwrap();
        let saves = Arc::new(AtomicUsize::new(0));
        let payload = Arc::new(RecoveryPayload {
            value: 7,
            saves: Arc::clone(&saves),
        });
        let reference = domain
            .mint_magic_ref(dreamvm_term::magic_ref_counter_words(9_001))
            .unwrap();
        let recovery = Arc::new(TestRecovery {
            entry: Mutex::new(Some((reference.clone(), Arc::downgrade(&payload)))),
        });
        let service: Arc<dyn dreamvm_term::MagicReferenceRecovery> = recovery.clone();
        domain.bind_magic_reference_recovery(Arc::downgrade(&service));
        let source = Term::Reference(reference.to_erly());
        let recipe =
            SelectedEtfTermBuildRecipe::from_structurally_validated(&source, &domain, limits())
                .unwrap();
        drop(payload);
        assert_eq!(saves.load(Ordering::SeqCst), 0);

        let foreign = VmIdentityDomain::new();
        let foreign_runtime = dreamvm_term::VmIdentityRuntimeOwner::new(foreign);
        let (_foreign_owner, foreign_lease) = foreign_runtime.claim_term_domain_owner().unwrap();
        assert_eq!(
            install_recipe(&recipe, &foreign_lease),
            Err(dreamvm_term::RegionSetTermBuildRejection::RefIdentity),
        );
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        assert_eq!(install_recipe(&recipe, &lease), Ok(true));
        assert_eq!(saves.load(Ordering::SeqCst), 0);
        drop(recipe);

        let ordinary =
            SelectedEtfTermBuildRecipe::from_structurally_validated(&source, &domain, limits())
                .unwrap();
        assert_eq!(install_recipe(&ordinary, &lease), Ok(false));
    }

    #[test]
    fn capacity_failure_leaves_borrowed_source_unchanged() {
        let domain = VmIdentityDomain::new();
        let source = Term::Tuple(vec![Term::SmallInteger(1), Term::SmallInteger(2)]);
        let before = source.clone();
        assert!(matches!(
            SelectedEtfTermBuildRecipe::from_structurally_validated(
                &source,
                &domain,
                SelectedEtfTermBuildLimits::new(2, 0),
            ),
            Err(SelectedEtfTermBuildRecipeFailure::Capacity)
        ));
        assert_eq!(source, before);
    }

    #[test]
    fn deep_compile_is_iterative_and_term_bounded() {
        let domain = VmIdentityDomain::new();
        let mut source = Term::Nil;
        for _ in 0..2_000 {
            source = Term::Tuple(vec![source]);
        }
        let recipe = SelectedEtfTermBuildRecipe::from_structurally_validated(
            &source,
            &domain,
            SelectedEtfTermBuildLimits::new(2_001, 0),
        )
        .unwrap();
        assert!(recipe.prepare_plan().is_ok());
    }

    #[test]
    fn payload_and_sequence_label_share_one_atomic_plan() {
        let domain = VmIdentityDomain::new();
        let payload_source = Term::Tuple(vec![
            Term::Atom(Atom::known("payload")),
            Term::List {
                elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
                tail: Box::new(Term::Nil),
            },
        ]);
        let label_source = Term::Map(vec![(
            Term::Atom(Atom::known("trace_label")),
            Term::SmallInteger(7),
        )]);
        let payload_before = payload_source.clone();
        let label_before = label_source.clone();
        let payload = SelectedEtfTermBuildRecipe::from_structurally_validated(
            &payload_source,
            &domain,
            limits(),
        )
        .unwrap();
        let label = SelectedEtfTermBuildRecipe::from_structurally_validated(
            &label_source,
            &domain,
            limits(),
        )
        .unwrap();

        assert!(
            payload
                .prepare_mailbox_payload_and_label_plan(&label)
                .is_ok()
        );
        assert_eq!(payload_source, payload_before);
        assert_eq!(label_source, label_before);
    }

    fn try_drive_decode(
        mut session: SelectedEtfDecodeSession,
        domain: &VmIdentityDomain,
    ) -> Result<SelectedEtfDecodedTerm, SelectedEtfDecodeFailure> {
        loop {
            match session.resume(2) {
                SelectedEtfDecodeProgress::Pending { session: next, .. } => session = next,
                SelectedEtfDecodeProgress::NeedEffect { request, .. } => {
                    let resolution = match request.effect() {
                        SelectedEtfDecodeEffect::RecoverMagic { reference } => {
                            SelectedEtfDecodeEffectResolution::Recovered(
                                domain.recover_magic_reference(reference),
                            )
                        }
                        SelectedEtfDecodeEffect::Atom { .. }
                        | SelectedEtfDecodeEffect::Export { .. } => {
                            SelectedEtfDecodeEffectResolution::Accepted
                        }
                    };
                    session = request.resolve(resolution).unwrap();
                }
                SelectedEtfDecodeProgress::Ready { decoded, .. } => return Ok(decoded),
                SelectedEtfDecodeProgress::Failed { error, .. } => return Err(error),
            }
        }
    }

    fn drive_decode(
        session: SelectedEtfDecodeSession,
        domain: &VmIdentityDomain,
    ) -> SelectedEtfDecodedTerm {
        try_drive_decode(session, domain)
            .unwrap_or_else(|error| panic!("selected decode failed: {error:?}"))
    }

    fn drive_decode_with_budget(
        mut session: SelectedEtfDecodeSession,
        domain: &VmIdentityDomain,
        budget: usize,
    ) -> (SelectedEtfDecodedTerm, Vec<usize>) {
        let mut charges = Vec::new();
        loop {
            match session.resume(budget) {
                SelectedEtfDecodeProgress::Pending {
                    session: next,
                    work_charged,
                } => {
                    assert!(work_charged <= budget * 7);
                    charges.push(work_charged);
                    session = next;
                }
                SelectedEtfDecodeProgress::NeedEffect {
                    request,
                    work_charged,
                } => {
                    assert!(work_charged <= budget * 7);
                    charges.push(work_charged);
                    let resolution = match request.effect() {
                        SelectedEtfDecodeEffect::RecoverMagic { reference } => {
                            SelectedEtfDecodeEffectResolution::Recovered(
                                domain.recover_magic_reference(reference),
                            )
                        }
                        SelectedEtfDecodeEffect::Atom { .. }
                        | SelectedEtfDecodeEffect::Export { .. } => {
                            SelectedEtfDecodeEffectResolution::Accepted
                        }
                    };
                    session = request.resolve(resolution).unwrap();
                }
                SelectedEtfDecodeProgress::Ready {
                    decoded,
                    work_charged,
                } => {
                    assert!(work_charged <= budget * 7);
                    charges.push(work_charged);
                    return (decoded, charges);
                }
                SelectedEtfDecodeProgress::Failed { error, .. } => {
                    panic!("selected decode failed: {error:?}")
                }
            }
        }
    }

    fn decoded_reference(bytes: &[u8], domain: &VmIdentityDomain) -> dreamvm_term::Ref {
        let decoded = drive_decode(
            SelectedEtfDecodeSession::new(
                Box::from(bytes),
                SelectedEtfDecodeOptions::new(false, false),
                domain.clone(),
                limits(),
            ),
            domain,
        );
        let (recipe, _) = decoded.into_parts();
        match &recipe.ops[..] {
            [BuildOp::Reference(reference)] => reference.clone(),
            ops => panic!("expected one reference op, got {ops:?}"),
        }
    }

    /// Bytes from `binary_to_term(<<131,101,100,0,2,110,110,0,0,0,5,0>>)` on the
    /// pinned OTP, which yields the id 5; `REFERENCE_EXT` is `Node | ID | Creation`.
    #[test]
    fn legacy_reference_ext_reads_id_before_creation() {
        let domain = VmIdentityDomain::new();
        let legacy = decoded_reference(&[131, 101, 100, 0, 2, b'n', b'n', 0, 0, 0, 5, 0], &domain);
        let modern = decoded_reference(
            &[131, 114, 0, 1, 100, 0, 2, b'n', b'n', 0, 0, 0, 0, 5],
            &domain,
        );
        assert_eq!(legacy, modern);
    }

    /// An id of 1024 or more used to trip the 18-bit check after the swapped read.
    #[test]
    fn legacy_reference_ext_accepts_ids_above_one_byte() {
        let domain = VmIdentityDomain::new();
        let legacy = decoded_reference(
            &[131, 101, 100, 0, 2, b'n', b'n', 0, 0, 0x12, 0x34, 0],
            &domain,
        );
        let modern = decoded_reference(
            &[131, 114, 0, 1, 100, 0, 2, b'n', b'n', 0, 0, 0, 0x12, 0x34],
            &domain,
        );
        assert_eq!(legacy, modern);
    }

    /// `term_to_binary` of a tuple holding every common shape: atoms, integers, a
    /// bignum, a bitstring, a map, a float, a string, a reference, a pid, an
    /// export and the empty tuple.
    const MIXED_TERM: &[u8] = &[
        131, 104, 9, 119, 2, 111, 107, 108, 0, 0, 0, 4, 97, 1, 98, 255, 255, 255, 254, 98, 0, 0, 1,
        44, 110, 13, 0, 210, 10, 63, 78, 238, 224, 115, 195, 246, 15, 233, 142, 1, 106, 77, 0, 0,
        0, 4, 3, 97, 98, 99, 160, 116, 0, 0, 0, 2, 119, 1, 97, 70, 63, 248, 0, 0, 0, 0, 0, 0, 119,
        1, 98, 107, 0, 3, 115, 116, 114, 90, 0, 3, 119, 13, 110, 111, 110, 111, 100, 101, 64, 110,
        111, 104, 111, 115, 116, 0, 0, 0, 0, 0, 0, 76, 23, 203, 144, 0, 32, 53, 91, 124, 70, 88,
        119, 13, 110, 111, 110, 111, 100, 101, 64, 110, 111, 104, 111, 115, 116, 0, 0, 0, 10, 0, 0,
        0, 0, 0, 0, 0, 0, 113, 119, 5, 108, 105, 115, 116, 115, 119, 3, 109, 97, 112, 97, 2, 70,
        66, 2, 160, 95, 32, 0, 0, 0, 104, 0,
    ];

    #[test]
    fn mixed_term_fixture_decodes_whole() {
        let domain = VmIdentityDomain::new();
        let decoded = drive_decode(
            SelectedEtfDecodeSession::new(
                Box::from(MIXED_TERM),
                SelectedEtfDecodeOptions::new(false, false),
                domain.clone(),
                limits(),
            ),
            &domain,
        );
        assert_eq!(decoded.consumed_width(), MIXED_TERM.len());
    }

    /// The work a decode reports is OTP's `dec_term` budget, which the BIF bills
    /// at 128 units a reduction: a unit per term read and unwound, one per
    /// string character, an eighth per binary byte, and nothing for the digits
    /// of a bignum (`erts/emulator/beam/external.c`).
    #[test]
    fn decode_reports_otp_units_for_scalars() {
        let domain = VmIdentityDomain::new();
        let total = |bytes: &[u8]| -> usize {
            let session = SelectedEtfDecodeSession::new(
                Box::from(bytes),
                SelectedEtfDecodeOptions::new(false, false),
                domain.clone(),
                SelectedEtfTermBuildLimits::new(1 << 20, 1 << 20),
            );
            let (_, charges) = drive_decode_with_budget(session, &domain, 1 << 20);
            charges.iter().sum()
        };
        let mut bignum = vec![131, 110, 10, 0];
        bignum.extend_from_slice(&[7; 10]);
        let mut binary = vec![131, 109, 0, 0, 0, 16];
        binary.extend_from_slice(&[9; 16]);
        let mut string = vec![131, 107, 0, 100];
        string.extend_from_slice(&[b'a'; 100]);
        // Scalar tags cost one size-pass and one decode-pass unit. Root
        // completion and version preparation add no codec work.
        let term = total(&[131, 97, 5]);
        assert_eq!(term, 2, "small integer");
        assert_eq!(total(&bignum), term, "ten digits are free");
        assert_eq!(
            total(&binary),
            term + 16 / 8,
            "sixteen bytes cost two units"
        );
        assert_eq!(total(&string), term + 100, "a unit per character");
    }

    #[test]
    fn local_hash_uses_original_logical_quota_across_physical_slices() {
        let domain = VmIdentityDomain::new();
        let mut body = vec![direct_tag::BINARY, 0, 0, 0, 20];
        body.extend_from_slice(&[7; 20]);
        let mut hash = crate::SelectedBlockHash::new(domain.local_ext_seed(), body.len());
        hash.push(&body);
        let corrupt = hash.finish().unwrap() ^ 1;
        let mut local = vec![direct_tag::LOCAL];
        local.extend_from_slice(&corrupt.to_be_bytes());
        local.extend_from_slice(&body);

        // The twenty-five-byte hash exceeds the rounded target of twenty-four
        // when twelve sizing units remain. A final wire child abandons it,
        // even while its enclosing tuple still has a postfix frame to finish.
        let cases = [
            (local.clone(), 13, true),
            (local.clone(), 25, false),
            (
                [vec![direct_tag::SMALL_TUPLE, 1], local.clone()].concat(),
                14,
                true,
            ),
            (
                [
                    vec![direct_tag::SMALL_TUPLE, 2],
                    local,
                    vec![direct_tag::NIL],
                ]
                .concat(),
                14,
                false,
            ),
        ];
        for (bytes, initial, accepted) in cases {
            let mut observations = Vec::new();
            for physical in [1, 7, 1000] {
                let mut decoder = DirectRecipeDecoder::new(
                    DecodeInput::Copied(bytes.clone().into_boxed_slice()),
                    0,
                    domain.clone(),
                    false,
                    limits(),
                    DecodeLimits::default(),
                    bytes.len(),
                );
                let mut receipt = SelectedEtfDecodeBudget::new(initial);
                let mut total = 0;
                let mut traps = 0;
                let mut complete = false;
                for _ in 0..1000 {
                    match decoder.resume(physical, &mut receipt) {
                        Ok(DirectRecipeProgress::Complete { work_charged }) => {
                            total += work_charged;
                            complete = true;
                            break;
                        }
                        Ok(DirectRecipeProgress::Pending { work_charged }) => total += work_charged,
                        Err((
                            SelectedEtfDecodeFailure::Badarg(EtfError::LocalExtHashMismatch),
                            charged,
                        )) => {
                            total += charged;
                            break;
                        }
                        Err((error, _)) => panic!("unexpected decode failure: {error:?}"),
                    }
                    if receipt.needs_refill() {
                        traps += 1;
                        receipt.rejoin(100);
                    }
                }
                assert_eq!(complete, accepted, "initial={initial}, physical={physical}");
                observations.push((total, traps));
            }
            assert!(
                observations.windows(2).all(|pair| pair[0] == pair[1]),
                "{observations:?}"
            );
        }
    }

    #[test]
    fn sizing_error_discards_only_its_unsettled_logical_invocation() {
        let mut bytes = vec![direct_tag::SMALL_TUPLE, 21];
        bytes.extend_from_slice(&[direct_tag::NIL; 20]);
        bytes.push(0);
        for physical in [1, 7, 1000] {
            let mut decoder = DirectRecipeDecoder::new(
                DecodeInput::Copied(bytes.clone().into_boxed_slice()),
                0,
                VmIdentityDomain::new(),
                false,
                limits(),
                DecodeLimits::default(),
                bytes.len(),
            );
            let mut receipt = SelectedEtfDecodeBudget::new(13);
            let mut total = 0;
            let mut failed = false;
            for _ in 0..1000 {
                match decoder.resume(physical, &mut receipt) {
                    Ok(DirectRecipeProgress::Pending { work_charged }) => total += work_charged,
                    Err((SelectedEtfDecodeFailure::Badarg(_), charged)) => {
                        total += charged;
                        failed = true;
                        break;
                    }
                    _ => panic!("malformed tuple must fail"),
                }
                if receipt.needs_refill() {
                    receipt.rejoin(100);
                }
            }
            assert!(failed);
            assert_eq!(total, 13, "physical={physical}");
        }
    }

    #[test]
    fn decode_budget_replenishes_only_after_explicit_logical_trap() {
        let mut receipt = SelectedEtfDecodeBudget::new(130);
        assert_eq!(receipt.consume(129), 129);
        receipt.rejoin(4000 * 128);
        assert_eq!(receipt.available(), 1);
        assert_eq!(receipt.consume(100), 1);
        receipt.rejoin(4000 * 128);
        assert!(receipt.is_spent());
        receipt.request_refill();
        receipt.rejoin(7 * 128);
        assert_eq!(receipt.available(), 7 * 128);
        receipt.rejoin(3 * 128 - 9);
        assert_eq!(receipt.available(), 3 * 128 - 9);
    }

    #[test]
    fn successful_decode_work_is_invariant_across_physical_slice_sizes() {
        let domain = VmIdentityDomain::new();
        let mut tuple = vec![131, 104, 84];
        for _ in 0..84 {
            tuple.extend_from_slice(&[97, 1]);
        }
        let mut map = vec![131, 116, 0, 0, 0, 31];
        for key in 0..31 {
            map.extend_from_slice(&[97, key, 97, 1]);
        }
        let mut list = vec![131, 108, 0, 0, 0, 84];
        for _ in 0..84 {
            list.extend_from_slice(&[97, 1]);
        }
        list.push(106);
        let mut binary = vec![131, 109, 0, 0, 0, 17];
        binary.extend_from_slice(&[7; 17]);
        let mut string = vec![131, 107, 0, 125];
        string.extend_from_slice(&[7; 125]);
        let node = Atom::known("nonode@nohost");
        let creator = Pid::new(node, 0, 0, 0);
        let pid = erly_etf::encode_with_prefix(&Term::Pid(creator.clone()));
        let export = erly_etf::encode_with_prefix(&Term::Export(Export {
            module: Atom::known("erlang"),
            function: Atom::known("length"),
            arity: 1,
        }));
        let fun = erly_etf::encode_with_prefix(&Term::new_fun(NewFun {
            size: 0,
            arity: 0,
            uniq: [3; 16],
            index: 1,
            module: Atom::known("fixture"),
            old_index: 1,
            old_uniq: 2,
            pid: creator,
            free_vars: vec![Term::SmallInteger(7)],
        }));
        let mut record = Term::SmallInteger(1);
        for _ in 0..64 {
            record = Term::native_record(erly_etf::NativeRecord {
                module: Atom::known("fixture"),
                name: Atom::known("chain"),
                is_exported: true,
                fields: vec![(Atom::known("field"), record)],
            });
        }
        let record = erly_etf::encode_with_prefix(&record);
        // Empty stored DEFLATE blocks consume framing without producing
        // bytes. OTP bills inflation output, independently of physical slices.
        let mut compressed = vec![131, 80, 0, 0, 0, 1, 0x78, 0x01];
        for _ in 0..30 {
            compressed.extend_from_slice(&[0, 0, 0, 255, 255]);
        }
        compressed.extend_from_slice(&[1, 1, 0, 254, 255, 106, 0, 107, 0, 107]);
        for (bytes, expected) in [
            (vec![131, 106], 2),
            (tuple, 254),
            (map, 126),
            (list, 255),
            (binary, 4),
            (string, 127),
            (pid, 3),
            (export, 5),
            (fun, 9),
            (record, 322),
            (compressed, 3),
        ] {
            for budget in [1, 7, 31, 32768] {
                let session = SelectedEtfDecodeSession::new(
                    bytes.clone().into_boxed_slice(),
                    SelectedEtfDecodeOptions::new(false, false),
                    domain.clone(),
                    SelectedEtfTermBuildLimits::unlimited(),
                );
                let (_, charges) = drive_decode_with_budget(session, &domain, budget);
                assert_eq!(
                    charges.iter().sum::<usize>(),
                    expected,
                    "codec work differs for budget={budget}, wire tag={}",
                    bytes[1]
                );
            }
        }
    }

    /// Malformed input is an error value, never a panic: every truncation and
    /// every single-byte corruption of a real buffer, under tight bounds.
    #[test]
    fn malformed_buffers_fail_without_panicking() {
        let domain = VmIdentityDomain::new();
        let decode = |bytes: &[u8], safe: bool| {
            let session = SelectedEtfDecodeSession::new_bounded(
                Box::from(bytes),
                SelectedEtfDecodeOptions::new(safe, false),
                domain.clone(),
                limits(),
                DecodeLimits {
                    max_depth: 4,
                    max_size_bytes: 512,
                },
            );
            let _ = try_drive_decode(session, &domain);
        };
        for len in 0..MIXED_TERM.len() {
            decode(&MIXED_TERM[..len], false);
        }
        for at in 1..MIXED_TERM.len() {
            for replacement in [0x00, 0x01, 0x7f, 0x80, 0xff] {
                let mut bytes = MIXED_TERM.to_vec();
                bytes[at] = replacement;
                decode(&bytes, false);
                decode(&bytes, true);
            }
        }
    }

    #[test]
    fn direct_raw_session_accepts_trailing_bytes_and_wraps_exact_used_result() {
        let domain = VmIdentityDomain::new();
        let bytes: Box<[u8]> = Box::from([
            131,
            direct_tag::SMALL_TUPLE,
            2,
            direct_tag::SMALL_ATOM_UTF8,
            2,
            b'o',
            b'k',
            direct_tag::SMALL_INTEGER,
            7,
            0xde,
            0xad,
        ]);
        let decoded = drive_decode(
            SelectedEtfDecodeSession::new(
                bytes,
                SelectedEtfDecodeOptions::new(true, true),
                domain.clone(),
                limits(),
            ),
            &domain,
        );
        assert_eq!(decoded.consumed_width(), 9);
        let (recipe, used) = decoded.into_parts();
        assert_eq!(used, 9);
        assert!(matches!(recipe.ops.last(), Some(BuildOp::Tuple(2))));
        assert!(recipe.prepare_plan().is_ok());
    }

    #[test]
    fn direct_raw_session_reports_compressed_physical_width_before_trailing_bytes() {
        use std::io::Write as _;

        let body = [
            direct_tag::SMALL_TUPLE,
            2,
            direct_tag::SMALL_INTEGER,
            1,
            direct_tag::SMALL_INTEGER,
            2,
        ];
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&body).unwrap();
        let compressed = encoder.finish().unwrap();
        let mut bytes = vec![131, direct_tag::COMPRESSED];
        bytes.extend_from_slice(&(body.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&compressed);
        let expected_used = bytes.len();
        bytes.extend_from_slice(&[0xca, 0xfe]);

        let domain = VmIdentityDomain::new();
        let decoded = drive_decode(
            SelectedEtfDecodeSession::new(
                bytes.into_boxed_slice(),
                SelectedEtfDecodeOptions::new(false, false),
                domain.clone(),
                limits(),
            ),
            &domain,
        );
        assert_eq!(decoded.consumed_width(), expected_used);
        assert!(decoded.into_parts().0.prepare_plan().is_ok());
    }

    #[test]
    fn bounded_raw_session_enforces_depth_without_counting_siblings() {
        let bytes: Box<[u8]> = Box::from([
            131,
            direct_tag::SMALL_TUPLE,
            1,
            direct_tag::SMALL_TUPLE,
            1,
            direct_tag::SMALL_INTEGER,
            7,
        ]);
        let domain = VmIdentityDomain::new();
        let decoded = drive_decode(
            SelectedEtfDecodeSession::new_bounded(
                bytes.clone(),
                SelectedEtfDecodeOptions::new(false, false),
                domain.clone(),
                limits(),
                DecodeLimits {
                    max_depth: 2,
                    max_size_bytes: bytes.len(),
                },
            ),
            &domain,
        );
        assert!(decoded.into_parts().0.prepare_plan().is_ok());

        let mut session = SelectedEtfDecodeSession::new_bounded(
            bytes,
            SelectedEtfDecodeOptions::new(false, false),
            domain,
            limits(),
            DecodeLimits {
                max_depth: 1,
                max_size_bytes: usize::MAX,
            },
        );
        loop {
            match session.resume(64) {
                SelectedEtfDecodeProgress::Pending { session: next, .. } => session = next,
                SelectedEtfDecodeProgress::Failed {
                    error:
                        SelectedEtfDecodeFailure::Badarg(EtfError::DepthLimitExceeded {
                            depth: 2,
                            max: 1,
                        }),
                    ..
                } => break,
                SelectedEtfDecodeProgress::Failed { error, .. } => {
                    panic!("unexpected selected depth failure: {error:?}")
                }
                SelectedEtfDecodeProgress::NeedEffect { .. }
                | SelectedEtfDecodeProgress::Ready { .. } => {
                    panic!("over-depth selected decode must fail")
                }
            }
        }
    }

    #[test]
    fn bounded_raw_session_sizes_first_term_without_trailing_bytes() {
        let bytes: Box<[u8]> =
            Box::from([131, direct_tag::SMALL_INTEGER, 7, 0xde, 0xad, 0xbe, 0xef]);
        let domain = VmIdentityDomain::new();
        let decoded = drive_decode(
            SelectedEtfDecodeSession::new_bounded(
                bytes,
                SelectedEtfDecodeOptions::new(false, true),
                domain.clone(),
                limits(),
                DecodeLimits {
                    max_depth: 0,
                    max_size_bytes: 3,
                },
            ),
            &domain,
        );
        assert_eq!(decoded.consumed_width(), 3);
    }

    #[test]
    fn explicit_size_limit_rejects_plain_and_declared_inflated_terms() {
        use std::io::Write as _;

        let body = [direct_tag::BINARY, 0, 0, 0, 4, 1, 2, 3, 4];
        let mut plain = vec![131];
        plain.extend_from_slice(&body);
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&body).unwrap();
        let mut compressed = vec![131, direct_tag::COMPRESSED];
        compressed.extend_from_slice(&(body.len() as u32).to_be_bytes());
        compressed.extend_from_slice(&encoder.finish().unwrap());

        for bytes in [plain, compressed] {
            let mut session = SelectedEtfDecodeSession::new_bounded(
                bytes.into_boxed_slice(),
                SelectedEtfDecodeOptions::new(false, false),
                VmIdentityDomain::new(),
                limits(),
                DecodeLimits {
                    max_depth: DecodeLimits::UNLIMITED_DEPTH,
                    max_size_bytes: 8,
                },
            );
            loop {
                match session.resume(3) {
                    SelectedEtfDecodeProgress::Pending {
                        session: next,
                        work_charged,
                    } => {
                        assert!(work_charged <= 3);
                        session = next;
                    }
                    SelectedEtfDecodeProgress::Failed {
                        error:
                            SelectedEtfDecodeFailure::Badarg(EtfError::SizeLimitExceeded {
                                size,
                                max: 8,
                            }),
                        ..
                    } => {
                        assert!(size > 8);
                        break;
                    }
                    _ => panic!("the explicit byte limit must reject the original input"),
                }
            }
        }
    }

    #[test]
    fn uncompressed_scalar_and_deep_parse_are_sliced_by_the_exact_budget() {
        const BUDGET: usize = 31;
        let mut bytes = vec![131];
        for _ in 0..64 {
            bytes.extend_from_slice(&[direct_tag::SMALL_TUPLE, 1]);
        }
        bytes.push(direct_tag::BINARY);
        bytes.extend_from_slice(&(4096_u32).to_be_bytes());
        bytes.extend(std::iter::repeat_n(0x5a, 4096));
        bytes.extend_from_slice(&[0xde, 0xad]);
        let expected_used = bytes.len() - 2;
        let domain = VmIdentityDomain::new();
        let (decoded, charges) = drive_decode_with_budget(
            SelectedEtfDecodeSession::new(
                bytes.into_boxed_slice(),
                SelectedEtfDecodeOptions::new(false, true),
                domain.clone(),
                SelectedEtfTermBuildLimits::new(128, 8192),
            ),
            &domain,
            BUDGET,
        );
        assert_eq!(decoded.consumed_width(), expected_used);
        assert!(charges.len() > 64);
        // Slice work is bounded by the budget; what a slice reports is OTP's
        // units, at most two for each unit of work (a term's size and decode).
        assert!(charges.iter().all(|charged| *charged <= 2 * BUDGET));
    }

    #[test]
    fn compressed_inflate_and_direct_scalar_copy_are_independently_sliced() {
        use std::io::Write as _;

        const BUDGET: usize = 29;
        let mut body = vec![direct_tag::BINARY];
        body.extend_from_slice(&(8192_u32).to_be_bytes());
        body.extend(std::iter::repeat_n(0xa5, 8192));
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&body).unwrap();
        let compressed = encoder.finish().unwrap();
        let mut bytes = vec![131, direct_tag::COMPRESSED];
        bytes.extend_from_slice(&(body.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&compressed);
        let expected_used = bytes.len();
        bytes.extend_from_slice(&[0xca, 0xfe]);

        let domain = VmIdentityDomain::new();
        let (decoded, charges) = drive_decode_with_budget(
            SelectedEtfDecodeSession::new(
                bytes.into_boxed_slice(),
                SelectedEtfDecodeOptions::new(false, false),
                domain.clone(),
                SelectedEtfTermBuildLimits::new(8, 16 * 1024),
            ),
            &domain,
            BUDGET,
        );
        assert_eq!(decoded.consumed_width(), expected_used);
        assert!(charges.len() > body.len() / BUDGET);
        assert!(charges.iter().all(|charged| *charged <= BUDGET));
    }

    #[test]
    fn safe_export_requests_existing_atoms_then_active_export_in_wire_order() {
        let bytes: Box<[u8]> = Box::from([
            131,
            direct_tag::EXPORT,
            direct_tag::SMALL_ATOM_UTF8,
            6,
            b'e',
            b'r',
            b'l',
            b'a',
            b'n',
            b'g',
            direct_tag::SMALL_ATOM_UTF8,
            4,
            b's',
            b'e',
            b'l',
            b'f',
            direct_tag::SMALL_INTEGER,
            0,
        ]);
        let domain = VmIdentityDomain::new();
        let mut session = SelectedEtfDecodeSession::new(
            bytes,
            SelectedEtfDecodeOptions::new(true, false),
            domain,
            limits(),
        );
        let mut observed = Vec::new();
        loop {
            match session.resume(64) {
                SelectedEtfDecodeProgress::Pending { session: next, .. } => session = next,
                SelectedEtfDecodeProgress::NeedEffect { request, .. } => {
                    observed.push(request.effect().clone());
                    session = request
                        .resolve(SelectedEtfDecodeEffectResolution::Accepted)
                        .unwrap();
                }
                SelectedEtfDecodeProgress::Ready { .. } => break,
                SelectedEtfDecodeProgress::Failed { error, .. } => {
                    panic!("selected decode failed: {error:?}")
                }
            }
        }
        assert!(matches!(
            observed.as_slice(),
            [
                SelectedEtfDecodeEffect::Atom {
                    admission: SelectedEtfDecodeAdmission::ExistingOnly,
                    ..
                },
                SelectedEtfDecodeEffect::Atom {
                    admission: SelectedEtfDecodeAdmission::ExistingOnly,
                    ..
                },
                SelectedEtfDecodeEffect::Export {
                    admission: SelectedEtfDecodeAdmission::ActiveOnly,
                    arity: 0,
                    ..
                }
            ]
        ));
    }

    #[test]
    fn legacy_float_parsing_matches_otp_sys_chars_to_double() {
        let parse = |bytes: &[u8]| -> Result<f64, erly_etf::DecodeError> {
            let mut field = [0u8; 31];
            field[..bytes.len()].copy_from_slice(bytes);
            ReadCursor::parse_legacy_float_field(&field)
        };

        // Whitespace rejected
        assert_eq!(
            parse(b"  3.14\0").unwrap_err(),
            erly_etf::DecodeError::InvalidLegacyFloat
        );
        assert_eq!(
            parse(b"3.14  \0").unwrap_err(),
            erly_etf::DecodeError::InvalidLegacyFloat
        );

        // Comma radix accepted and normalized to '.'
        assert_eq!(parse(b"3,25\0").unwrap(), 3.25);
        assert_eq!(parse(b"-3,25\0").unwrap(), -3.25);

        // Radix-less rejected
        assert_eq!(
            parse(b"3e5\0").unwrap_err(),
            erly_etf::DecodeError::InvalidLegacyFloat
        );

        // Trailing dot without digits rejected
        assert_eq!(
            parse(b"3.\0").unwrap_err(),
            erly_etf::DecodeError::InvalidLegacyFloat
        );

        // Missing NUL terminator in 31 bytes rejected
        let no_nul = [b'1'; 31];
        assert_eq!(
            ReadCursor::parse_legacy_float_field(&no_nul).unwrap_err(),
            erly_etf::DecodeError::InvalidLegacyFloat
        );

        // Exponent overflow (finite check) rejected
        assert_eq!(
            parse(b"1.0e400\0").unwrap_err(),
            erly_etf::DecodeError::InvalidLegacyFloat
        );

        // Valid standard floats accepted
        assert_eq!(parse(b"3.25\0").unwrap(), 3.25);
        assert_eq!(parse(b"+3.25\0").unwrap(), 3.25);
        assert_eq!(parse(b"-0.5\0").unwrap(), -0.5);
        assert_eq!(parse(b"1.0e-2\0").unwrap(), 0.01);
        assert_eq!(parse(b"1.0E+2\0").unwrap(), 100.0);
    }
}
