//! Spike-grade re-declaration of the MINIMAL trait/type set that DREAM's
//! v0.8 interop derives target. Shapes copied from
//! docs/rust-interop/{02,04,06}. Bodies are correctness-of-shape, not
//! performance: a tiny real term model (`Val`) backs the codec so the
//! derives round-trip for real instead of merely compiling.
//!
//! NOTE: this crate is the "protocol/runtime prelude" a real consumer would
//! get from `dreamvm-term` + `dreamvm-interop`. Here it is inlined so the
//! spike is self-contained.

pub use dreamvm_derive::{beam_module, Decode, DecodeRef, Encode};

// ---------------------------------------------------------------------------
// A minimal REAL term model. In DREAM this is the packed `Term(u64)` word;
// here it is a plain enum so the spike can actually build and inspect terms.
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Int(i64),
    /// An interned atom. In DREAM atoms are never minted from decoded input
    /// (02, "Identity and safety rules"); here we just carry the text.
    Atom(String),
    /// Erlang binary. Elixir strings are binaries, so `String`/`&str` map here.
    Bin(Vec<u8>),
    Tuple(Vec<Val>),
    /// Proper list. Improper lists are rejected by the `Vec<T>` decoders.
    List(Vec<Val>),
    /// Map with arbitrary keys; the derives only ever emit atom keys.
    Map(Vec<(Val, Val)>),
    Nil,
}

// ---------------------------------------------------------------------------
// Views and owners (02, "The view and ownership model").
// ---------------------------------------------------------------------------

/// THE borrowed view. Read-only, Copy, word-sized. `'a` == the lifetime of
/// its backing. There is no public bare `Term` word in the interop API.
#[derive(Clone, Copy)]
pub struct TermRef<'a> {
    val: &'a Val,
}

impl<'a> TermRef<'a> {
    pub fn new(val: &'a Val) -> Self {
        TermRef { val }
    }
    pub fn raw(self) -> &'a Val {
        self.val
    }

    pub fn as_int(self) -> Result<i64, ConvError> {
        match self.val {
            Val::Int(i) => Ok(*i),
            other => Err(ConvError::type_mismatch("integer", other)),
        }
    }
    pub fn as_atom_str(self) -> Result<&'a str, ConvError> {
        match self.val {
            Val::Atom(s) => Ok(s.as_str()),
            other => Err(ConvError::type_mismatch("atom", other)),
        }
    }
    pub fn as_bytes(self) -> Result<&'a [u8], ConvError> {
        match self.val {
            Val::Bin(b) => Ok(b.as_slice()),
            other => Err(ConvError::type_mismatch("binary", other)),
        }
    }
    /// Borrowed map view: `get(key)` looks up an atom-keyed field.
    pub fn as_map(self) -> Result<MapView<'a>, ConvError> {
        match self.val {
            Val::Map(entries) => Ok(MapView { entries }),
            other => Err(ConvError::type_mismatch("map", other)),
        }
    }
    /// Borrowed tuple view.
    pub fn as_tuple(self) -> Result<TupleView<'a>, ConvError> {
        match self.val {
            Val::Tuple(elems) => Ok(TupleView { elems }),
            other => Err(ConvError::type_mismatch("tuple", other)),
        }
    }
    /// Proper-list elements, or a REJECT for improper lists (02, codec rules).
    pub fn list_elems(self) -> Result<&'a [Val], ConvError> {
        match self.val {
            Val::List(v) => Ok(v.as_slice()),
            Val::Nil => Ok(&[]),
            other => Err(ConvError::type_mismatch("list", other)),
        }
    }
    pub fn is_nil(self) -> bool {
        matches!(self.val, Val::Nil)
    }
}

pub struct MapView<'a> {
    entries: &'a [(Val, Val)],
}
impl<'a> MapView<'a> {
    /// Look up an atom-keyed field. Missing key is a decode error.
    pub fn get(&self, key: &str) -> Result<TermRef<'a>, ConvError> {
        for (k, v) in self.entries {
            if matches!(k, Val::Atom(a) if a == key) {
                return Ok(TermRef::new(v));
            }
        }
        Err(ConvError::missing_field(key))
    }
    /// Optional lookup: `None` when absent (for `Option<T>` fields).
    pub fn get_opt(&self, key: &str) -> Option<TermRef<'a>> {
        self.entries
            .iter()
            .find(|(k, _)| matches!(k, Val::Atom(a) if a == key))
            .map(|(_, v)| TermRef::new(v))
    }
}

pub struct TupleView<'a> {
    elems: &'a [Val],
}
impl<'a> TupleView<'a> {
    pub fn len(&self) -> usize {
        self.elems.len()
    }
    pub fn is_empty(&self) -> bool {
        self.elems.is_empty()
    }
    pub fn elem(&self, i: usize) -> Result<TermRef<'a>, ConvError> {
        self.elems
            .get(i)
            .map(TermRef::new)
            .ok_or_else(|| ConvError::new(format!("tuple index {i} out of range")))
    }
    /// The tag atom at position 0 of a tagged tuple.
    pub fn tag(&self) -> Result<&'a str, ConvError> {
        self.elem(0)?.as_atom_str()
    }
}

/// Owning, heap-independent, `Send`. The only shape that may cross threads or
/// live across a suspend. Also the untyped payload of `Delivery::Foreign`.
#[derive(Clone, Debug, PartialEq)]
pub struct OwnedTerm {
    val: Val,
}
impl OwnedTerm {
    pub fn new(val: Val) -> Self {
        OwnedTerm { val }
    }
    pub fn as_ref(&self) -> TermRef<'_> {
        TermRef::new(&self.val)
    }
    pub fn into_val(self) -> Val {
        self.val
    }
}

/// The untyped delivery payload alias (04). `Raw` == an owned, untyped term.
pub type Raw = OwnedTerm;

// ---------------------------------------------------------------------------
// Errors (02 / 06).
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct ConvError {
    pub msg: String,
}
impl ConvError {
    pub fn new(msg: impl Into<String>) -> Self {
        ConvError { msg: msg.into() }
    }
    pub fn type_mismatch(want: &str, got: &Val) -> Self {
        ConvError::new(format!("expected {want}, got {got:?}"))
    }
    pub fn missing_field(key: &str) -> Self {
        ConvError::new(format!("missing map field `{key}`"))
    }
    pub fn no_variant(kind: &str) -> Self {
        ConvError::new(format!("no {kind} variant matched"))
    }
}
impl std::fmt::Display for ConvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.msg)
    }
}
impl std::error::Error for ConvError {}

// ---------------------------------------------------------------------------
// The decode/encode traits (02, "The decode/encode traits").
// ---------------------------------------------------------------------------

/// Owned output -- tier-portable.
pub trait Decode: Sized {
    fn decode(t: TermRef<'_>) -> Result<Self, ConvError>;
}

/// Borrowed output -- zero-copy, honestly tier-bound. A struct's `DecodeRef`
/// derive calls `decode_ref` on each field; a field type that only implements
/// `Decode` therefore fails to satisfy this bound. The custom diagnostic makes
/// that failure legible to a newcomer without reading the design docs.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be decoded by borrowing (no `DecodeRef` impl)",
    label = "this field type only produces owned values",
    note = "`#[derive(DecodeRef)]` needs every field to borrow from the source term.",
    note = "Fix: give this field an owned type (e.g. `String`/`Vec<u8>`) and use \
            `#[derive(Decode)]`, or implement/derive `DecodeRef` for `{Self}`."
)]
pub trait DecodeRef<'a>: Sized {
    fn decode_ref(t: TermRef<'a>) -> Result<Self, ConvError>;
}

/// Ambient-arena construction. `TermBuilder` is the opaque public sink; the
/// internal term word never appears in a public signature.
pub trait Encode {
    fn encode(&self, b: &mut TermBuilder);
}

/// Opaque construction sink. Spike-grade: it collects exactly one `Val`.
#[derive(Default)]
pub struct TermBuilder {
    out: Option<Val>,
}
impl TermBuilder {
    pub fn new() -> Self {
        TermBuilder { out: None }
    }
    pub fn int(&mut self, v: i64) {
        self.out = Some(Val::Int(v));
    }
    pub fn atom(&mut self, name: &str) {
        self.out = Some(Val::Atom(name.to_string()));
    }
    pub fn bytes(&mut self, v: &[u8]) {
        self.out = Some(Val::Bin(v.to_vec()));
    }
    pub fn nil(&mut self) {
        self.out = Some(Val::Nil);
    }
    pub fn list(&mut self, elems: Vec<Val>) {
        self.out = Some(Val::List(elems));
    }
    /// atom-keyed map (struct -> map default).
    pub fn map(&mut self, entries: Vec<(String, Val)>) {
        self.out = Some(Val::Map(
            entries
                .into_iter()
                .map(|(k, v)| (Val::Atom(k), v))
                .collect(),
        ));
    }
    /// tagged tuple (`#[term(tuple, tag=..)]`, enum data variants).
    pub fn tuple(&mut self, elems: Vec<Val>) {
        self.out = Some(Val::Tuple(elems));
    }
    pub fn finish(mut self) -> OwnedTerm {
        OwnedTerm::new(self.out.take().unwrap_or(Val::Nil))
    }
    /// Encode a sub-value to a `Val`. The derives use this per field so the
    /// copy at a borrowed-bytes boundary stays visible (02, "Encode-side
    /// honesty").
    pub fn encode_to_val<T: Encode + ?Sized>(v: &T) -> Val {
        let mut b = TermBuilder::new();
        v.encode(&mut b);
        b.out.unwrap_or(Val::Nil)
    }
}

// ---------------------------------------------------------------------------
// Scalar / container impls. `String`/`Vec<u8>` are owned (Decode+DecodeRef);
// `&'a str`/`&'a [u8]` borrow (DecodeRef only). `OnlyOwned` is Decode-only on
// purpose: it is the "cannot borrow" field used by the DecodeRef error test.
// ---------------------------------------------------------------------------

macro_rules! int_codec {
    ($($t:ty),*) => {$(
        impl Encode for $t {
            fn encode(&self, b: &mut TermBuilder) { b.int(*self as i64); }
        }
        impl Decode for $t {
            fn decode(t: TermRef<'_>) -> Result<Self, ConvError> { Ok(t.as_int()? as $t) }
        }
        impl<'a> DecodeRef<'a> for $t {
            fn decode_ref(t: TermRef<'a>) -> Result<Self, ConvError> { Ok(t.as_int()? as $t) }
        }
    )*};
}
int_codec!(i64, i32, u32, u16);

impl Encode for String {
    fn encode(&self, b: &mut TermBuilder) {
        b.bytes(self.as_bytes());
    }
}
impl Decode for String {
    fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
        Ok(String::from_utf8_lossy(t.as_bytes()?).into_owned())
    }
}
impl<'a> DecodeRef<'a> for String {
    fn decode_ref(t: TermRef<'a>) -> Result<Self, ConvError> {
        Ok(String::from_utf8_lossy(t.as_bytes()?).into_owned())
    }
}

impl Encode for &str {
    fn encode(&self, b: &mut TermBuilder) {
        b.bytes(self.as_bytes());
    }
}
impl<'a> DecodeRef<'a> for &'a str {
    fn decode_ref(t: TermRef<'a>) -> Result<Self, ConvError> {
        std::str::from_utf8(t.as_bytes()?).map_err(|_| ConvError::new("invalid utf-8 in binary"))
    }
}

impl Encode for Vec<u8> {
    fn encode(&self, b: &mut TermBuilder) {
        b.bytes(self);
    }
}
impl Decode for Vec<u8> {
    fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
        Ok(t.as_bytes()?.to_vec())
    }
}
impl<'a> DecodeRef<'a> for &'a [u8] {
    fn decode_ref(t: TermRef<'a>) -> Result<Self, ConvError> {
        t.as_bytes()
    }
}

impl<T: Encode> Encode for Vec<T> {
    fn encode(&self, b: &mut TermBuilder) {
        b.list(self.iter().map(TermBuilder::encode_to_val).collect());
    }
}
impl<T: Decode> Decode for Vec<T> {
    fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
        t.list_elems()?
            .iter()
            .map(|v| T::decode(TermRef::new(v)))
            .collect()
    }
}

impl<T: Encode> Encode for Option<T> {
    fn encode(&self, b: &mut TermBuilder) {
        match self {
            Some(v) => v.encode(b),
            None => b.atom("nil"), // none-atom convention (02)
        }
    }
}
impl<T: Decode> Decode for Option<T> {
    fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
        if matches!(t.raw(), Val::Atom(a) if a == "nil") {
            Ok(None)
        } else {
            Ok(Some(T::decode(t)?))
        }
    }
}

/// Decode-only owned type: the canonical "cannot borrow" field.
#[derive(Debug, PartialEq)]
pub struct OnlyOwned(pub String);
impl Decode for OnlyOwned {
    fn decode(t: TermRef<'_>) -> Result<Self, ConvError> {
        Ok(OnlyOwned(String::decode(t)?))
    }
}

// ---------------------------------------------------------------------------
// Messaging surface (04): Delivery owns the open world; the user protocol
// enum never carries a Foreign variant.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pid(pub u64);

/// Typed reply capability (04, "The reply capability is data"). Named
/// `ReplyTo`, not `From`, to avoid shadowing `core::convert::From`.
pub struct ReplyTo {
    _pid: Pid,
}
impl ReplyTo {
    pub fn reply(&self, _env: &Env, _value: impl Encode) -> Result<(), ConvError> {
        Ok(()) // spike stub
    }
}

/// `Delivery<T>` unwraps the OTP envelopes exactly once. `Foreign` carries
/// anything that decoded as none of your protocol -- the mandatory open-world
/// arm. Match-exhaustiveness on THIS enum is what makes the arm mandatory; the
/// derive enforces nothing.
pub enum Delivery<T> {
    Call { msg: T, from: ReplyTo },
    Cast(T),
    Info(T),
    Down(u64, Pid, OwnedTerm),
    Exit(Pid, OwnedTerm),
    Foreign(Raw),
}

pub struct Env;
pub struct Fiber;

impl Fiber {
    /// Typing happens once, at receive. We decode the classified envelope
    /// payload into the user's protocol `T`; a decode MISS is mapped to
    /// `Delivery::Foreign` -- the open world is an arm, not an `Err`. Note the
    /// bound is plain `Decode`: no sealed `ReceiveProtocol` trait is required
    /// for the Foreign contract to hold (see the spike report's adjudication).
    pub fn recv<T: Decode>(&self, envelope: &Envelope) -> Delivery<T> {
        let payload = TermRef::new(&envelope.payload);
        match &envelope.kind {
            EnvKind::Call { from } => match T::decode(payload) {
                Ok(msg) => Delivery::Call {
                    msg,
                    from: ReplyTo { _pid: *from },
                },
                Err(_) => Delivery::Foreign(OwnedTerm::new(envelope.payload.clone())),
            },
            EnvKind::Cast => match T::decode(payload) {
                Ok(msg) => Delivery::Cast(msg),
                Err(_) => Delivery::Foreign(OwnedTerm::new(envelope.payload.clone())),
            },
            EnvKind::Info => match T::decode(payload) {
                Ok(msg) => Delivery::Info(msg),
                Err(_) => Delivery::Foreign(OwnedTerm::new(envelope.payload.clone())),
            },
        }
    }
}

/// Test-only envelope so the spike can drive `recv` without a scheduler.
pub struct Envelope {
    pub kind: EnvKind,
    pub payload: Val,
}
pub enum EnvKind {
    Call { from: Pid },
    Cast,
    Info,
}

// ---------------------------------------------------------------------------
// Imports surface (06).
// ---------------------------------------------------------------------------

/// Empty business error for imports whose Rust signature returns a bare `T`
/// (the eval hop itself is still fallible, so the return is always a Result).
#[derive(Debug)]
pub enum NoError {}

#[derive(Debug)]
pub enum EvalError {
    /// `{undef, [{M,F,A}]}` -- stale import called anyway (06, runtime failure).
    Undef { mfa: (String, String, u32) },
    /// Callee died; helper reported the exit reason.
    CalleeExit(OwnedTerm),
    /// Inline apply suspended -- the inline fault contract (06, R6).
    InlineApplySuspended { mfa: (String, String, u32) },
}

/// The composite error (06, "The composite error is load-bearing").
#[derive(Debug)]
pub enum ImportError<E> {
    Business(E),
    Eval(EvalError),
}
impl<E> From<EvalError> for ImportError<E> {
    fn from(e: EvalError) -> Self {
        ImportError::Eval(e)
    }
}

/// One static per import, emitted by `#[beam_module]`. A real impl would
/// register these via `inventory`/`linkme` for the boot-time validation pass
/// (06, "Validation: boot + reload"); the spike just materializes the record.
#[derive(Debug)]
pub struct BeamImportRegistration {
    pub module: &'static str,
    pub function: &'static str,
    pub arity: u32,
    pub inline: bool,
}

impl Env {
    /// Spike stub for the eval/apply hop. Real impl spawns + applies + reaps
    /// (06, "The two primitives"); here it just proves the generated env-first
    /// fn body type-checks and threads `ImportError<E>`.
    pub fn invoke_import<T, E>(
        &self,
        _reg: &'static BeamImportRegistration,
        _args: &[Val],
    ) -> Result<T, ImportError<E>> {
        Err(ImportError::Eval(EvalError::Undef {
            mfa: ("?".into(), "?".into(), 0),
        }))
    }
}
