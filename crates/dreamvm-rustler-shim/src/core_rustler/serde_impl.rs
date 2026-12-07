//! Zero-AST Rustler `0.37.4` `serde` serializer and deserializer operating
//! directly over [`super::Env`] and [`super::Term`].

use core::fmt::{Display, Formatter};
use std::iter;

use dreamvm_core_word::RawWord;
use serde::{
    de::{
        self, Deserialize, DeserializeSeed, Deserializer as _, EnumAccess, MapAccess, SeqAccess,
        VariantAccess, Visitor,
    },
    forward_to_deserialize_any,
    ser::{self, Serialize},
};

use super::{
    Atom, Binary, Decoder, Encoder, Env, Error as NifError, ListIterator, MapIterator, NifResult,
    Term, TermType,
};

/// Pre-interned standard atoms used by [`Serializer`] and [`Deserializer`].
pub mod atoms {
    use super::{Atom, Encoder, Env, Error, Term};

    super::super::atoms! {
        /// Elixir `:nil` absence / unit atom.
        nil,
        /// `Result::Ok` `:ok` tag.
        ok,
        /// `Result::Err` `:error` tag.
        error,
        /// Boolean `:true` atom.
        true_ = "true",
        /// Boolean `:false` atom.
        false_ = "false",
        /// Conventional `:undefined` atom.
        undefined,
        /// Non-finite `:nan` marker.
        nan,
        /// Non-finite `:inf` marker.
        inf,
        /// Non-finite `:neg_inf` marker.
        neg_inf,
        /// Elixir struct marker key `:__struct__`.
        __struct__,
    }

    /// Resolve `string` as an existing atom in `env`, falling back to a UTF-8 binary term.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidStringable`] if `string` exceeds 255 bytes or cannot be probed.
    #[inline]
    pub fn str_to_term<'a>(env: &Env<'a>, string: &str) -> Result<Term<'a>, Error> {
        let bytes = string.as_bytes();
        if bytes.len() > 255 {
            return Err(Error::InvalidStringable);
        }
        if bytes.is_ascii() {
            return match env.0.bridge.existing_atom(string) {
                Some(id) => Ok(Term {
                    env: *env,
                    raw: dreamvm_core_word::RawWord::atom(id),
                }),
                None => Ok(string.encode(*env)),
            };
        }
        match Atom::try_from_bytes(*env, bytes) {
            Ok(Some(atom)) => Ok(atom.encode(*env)),
            Ok(None) => Ok(string.encode(*env)),
            Err(_) => Err(Error::InvalidStringable),
        }
    }

    /// Extract the UTF-8 string of an atom term.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidStringable`] if `term` is not an atom, or [`Error::InvalidAtom`]
    /// if atom resolution fails.
    pub fn term_to_string(term: &Term<'_>) -> Result<String, Error> {
        if term.is_atom() {
            term.atom_to_string().or(Err(Error::InvalidAtom))
        } else {
            Err(Error::InvalidStringable)
        }
    }
}

/// Rustler `0.37.4` high-level Serde conversion failure.
#[derive(Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum CoreSerdeError {
    DeserializationError(String),
    TypeHintsRequired,
    InvalidAtom,
    InvalidBoolean,
    InvalidNumber,
    InvalidStringable,
    InvalidList,
    InvalidTuple,
    InvalidSequenceElement,
    ExpectedAtom,
    ExpectedBoolean,
    ExpectedBinary,
    ExpectedNumber,
    ExpectedChar,
    ExpectedStringable,
    ExpectedNil,
    ExpectedList,
    ExpectedTuple,
    ExpectedEnum,
    ExpectedMap,
    ExpectedStruct,
    ExpectedStructName,
    ExpectedStructValue,
    ExpectedUnitVariant,
    ExpectedNewtypeStruct,
    ExpectedNewtypeVariant,
    ExpectedTupleVariant,
    ExpectedStructVariant,

    SerializationError(String),
    InvalidVariantName,
    InvalidStructName,
    InvalidBinary,
    InvalidMap,
    InvalidStruct,
    InvalidStructKey,

    NonFiniteFloat,
    /// The VM refused to admit a string or byte string, which is over its
    /// binary ceiling; the call fails as `system_limit`.
    BinaryRefused,
}
pub use self::CoreSerdeError as Error;

impl Display for Error {
    fn fmt(&self, f: &mut Formatter<'_>) -> core::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl From<Error> for NifError {
    fn from(err: Error) -> Self {
        Self::RaiseTerm(Box::new(err.to_string()))
    }
}

impl std::error::Error for Error {}

impl ser::Error for Error {
    fn custom<T: Display>(msg: T) -> Self {
        Self::SerializationError(msg.to_string())
    }
}

impl de::Error for Error {
    fn custom<T: Display>(msg: T) -> Self {
        Self::DeserializationError(msg.to_string())
    }
}

/// Transparent wrapper implementing [`Encoder`] and [`Decoder`] via `serde`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct CoreSerdeTerm<T>(
    /// Wrapped Rust value converted via `serde`.
    pub T,
);
pub use self::CoreSerdeTerm as SerdeTerm;

impl<T: Serialize> Encoder for SerdeTerm<T> {
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        match to_term(env, &self.0) {
            Ok(term) => term,
            // The refusal is already recorded; the call fails as `system_limit`.
            Err(Error::BinaryRefused) => Term {
                env,
                raw: RawWord::NON_VALUE,
            },
            Err(err) => panic!("SerdeTerm serialization succeeded: {err:?}"),
        }
    }
}

/// Decoding panics on a term that does not deserialize into `T`, as Rustler's
/// `SerdeTerm` does; call [`from_term`] to get the error as a value.
impl<'a, T: Deserialize<'a> + 'a> Decoder<'a> for SerdeTerm<T> {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        match from_term(term) {
            Ok(decoded) => Ok(SerdeTerm(decoded)),
            Err(_) => panic!("invalid conversion"),
        }
    }
}

// ============================================================================
// Internal Term Parsing Utilities (`0` `panic_bounds_check`)
// ============================================================================

#[inline]
fn str_to_term_or_bin<'a>(env: &Env<'a>, string: &str) -> Result<Term<'a>, Error> {
    atoms::str_to_term(env, string).or_else(|_| {
        env.try_bytes_term(string.as_bytes())
            .map_err(|_| Error::BinaryRefused)
    })
}

#[inline]
fn term_to_str(term: &Term<'_>) -> Result<String, Error> {
    atoms::term_to_string(term)
        .or_else(|_| term.decode())
        .or(Err(Error::ExpectedStringable))
}

#[inline]
fn is_nil(term: &Term<'_>) -> bool {
    atoms::nil() == *term
}

#[inline]
fn parse_bool(term: &Term<'_>) -> Result<bool, Error> {
    if atoms::true_() == *term {
        Ok(true)
    } else if atoms::false_() == *term {
        Ok(false)
    } else {
        Err(Error::ExpectedBoolean)
    }
}

#[inline]
fn parse_binary<'a>(term: Term<'a>) -> Result<&'a [u8], Error> {
    if !term.is_binary() {
        return Err(Error::ExpectedBinary);
    }
    let bin = Binary::from_term(term).or(Err(Error::ExpectedBinary))?;
    Ok(bin.as_slice())
}

#[inline]
fn parse_str<'a>(term: Term<'a>) -> Result<&'a str, Error> {
    let bytes = parse_binary(term)?;
    core::str::from_utf8(bytes).or(Err(Error::ExpectedStringable))
}

#[inline(always)]
fn parse_number<'a, T: Decoder<'a>>(term: &Term<'a>) -> Result<T, Error> {
    if !term.is_number() {
        return Err(Error::InvalidNumber);
    }
    T::decode(*term).or(Err(Error::ExpectedNumber))
}

#[inline]
fn validate_tuple_len(term: Term<'_>, expected_len: Option<usize>) -> Result<usize, Error> {
    if !term.is_tuple() {
        return Err(Error::ExpectedTuple);
    }
    let arity = term
        .env
        .0
        .bridge
        .tuple_arity(term.raw)
        .or(Err(Error::ExpectedTuple))?;
    if let Some(len) = expected_len
        && arity != len
    {
        return Err(Error::InvalidTuple);
    }
    Ok(arity)
}

#[inline]
fn tuple_elem(term: Term<'_>, idx0: usize) -> Result<Term<'_>, Error> {
    let raw = term
        .env
        .0
        .bridge
        .tuple_element_raw(term.raw, idx0)
        .or(Err(Error::InvalidTuple))?;
    Ok(Term { env: term.env, raw })
}

#[inline]
fn term_matches_str_or_bin(term: Term<'_>, expected: &str) -> Result<bool, Error> {
    let bytes = expected.as_bytes();
    if bytes.len() <= 255 && bytes.is_ascii() {
        if let Some(id) = term.env.0.bridge.existing_atom(expected) {
            return Ok(term.raw == RawWord::atom(id));
        }
        return Ok(parse_binary(term).is_ok_and(|b| b == bytes));
    }
    if bytes.len() > 255 {
        return Err(Error::ExpectedStructName);
    }
    let expected_term =
        atoms::str_to_term(&term.get_env(), expected).or(Err(Error::ExpectedStructName))?;
    Ok(term == expected_term)
}

fn validate_struct<'a>(
    term: &Term<'a>,
    expected_name: Option<&str>,
) -> Result<(Term<'a>, RawWord), Error> {
    if !term.is_map() {
        return Err(Error::ExpectedMap);
    }
    let env = term.get_env();
    let struct_key_raw = env
        .0
        .bridge
        .existing_atom("__struct__")
        .map(RawWord::atom)
        .ok_or(Error::ExpectedStruct)?;
    let struct_name_raw = env
        .0
        .bridge
        .map_get_raw(term.raw, struct_key_raw)
        .or(Err(Error::ExpectedStruct))?;
    let struct_name_term = Term {
        env,
        raw: struct_name_raw,
    };
    if let Some(name) = expected_name
        && !term_matches_str_or_bin(struct_name_term, name).or(Err(Error::InvalidStructName))?
    {
        return Err(Error::ExpectedStruct);
    }
    Ok((struct_name_term, struct_key_raw))
}

// ============================================================================
// Direct Zero-AST `Serializer<'a>`
// ============================================================================

/// Serialize `value` directly into `env` without intermediate AST allocation.
///
/// # Errors
///
/// Returns [`Error::NonFiniteFloat`] for non-finite floats or an `Invalid*` /
/// `SerializationError` variant when target term construction fails.
#[inline]
pub fn to_term<T: Serialize>(env: Env<'_>, value: T) -> Result<Term<'_>, Error> {
    value.serialize(Serializer::from(env))
}

/// Direct call-scoped `serde::Serializer` over [`Env`].
#[derive(Clone, Copy)]
pub struct CoreSerializer<'a> {
    env: Env<'a>,
    non_finite_float_as_atom: bool,
}
pub use self::CoreSerializer as Serializer;

impl<'a> Serializer<'a> {
    /// Configure whether NaN / infinity serialize as `:nan` / `:inf` / `:neg_inf` atoms.
    #[must_use]
    pub const fn with_non_finite_float_as_atom(mut self, enabled: bool) -> Self {
        self.non_finite_float_as_atom = enabled;
        self
    }
}

impl<'a> From<Env<'a>> for Serializer<'a> {
    #[inline(always)]
    fn from(env: Env<'a>) -> Self {
        Self {
            env,
            non_finite_float_as_atom: false,
        }
    }
}

impl<'a> ser::Serializer for Serializer<'a> {
    type Ok = Term<'a>;
    type Error = Error;

    type SerializeSeq = SequenceSerializer<'a>;
    type SerializeTuple = SequenceSerializer<'a>;
    type SerializeTupleStruct = SequenceSerializer<'a>;
    type SerializeTupleVariant = SequenceSerializer<'a>;
    type SerializeMap = MapSerializer<'a>;
    type SerializeStruct = MapSerializer<'a>;
    type SerializeStructVariant = MapSerializer<'a>;

    #[inline]
    fn serialize_bool(self, v: bool) -> Result<Self::Ok, Self::Error> {
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_none(self) -> Result<Self::Ok, Self::Error> {
        Ok(atoms::nil().encode(self.env))
    }

    #[inline]
    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<Self::Ok, Self::Error> {
        value.serialize(self)
    }

    #[inline]
    fn serialize_i8(self, v: i8) -> Result<Self::Ok, Self::Error> {
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_i16(self, v: i16) -> Result<Self::Ok, Self::Error> {
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_i32(self, v: i32) -> Result<Self::Ok, Self::Error> {
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_i64(self, v: i64) -> Result<Self::Ok, Self::Error> {
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_i128(self, v: i128) -> Result<Self::Ok, Self::Error> {
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_u8(self, v: u8) -> Result<Self::Ok, Self::Error> {
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_u16(self, v: u16) -> Result<Self::Ok, Self::Error> {
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_u32(self, v: u32) -> Result<Self::Ok, Self::Error> {
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_u64(self, v: u64) -> Result<Self::Ok, Self::Error> {
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_u128(self, v: u128) -> Result<Self::Ok, Self::Error> {
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_f32(self, v: f32) -> Result<Self::Ok, Self::Error> {
        // Rustler encodes f32 directly, so a non-finite value becomes the
        // `enif_make_double` badarg term instead of a serializer error.
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_f64(self, v: f64) -> Result<Self::Ok, Self::Error> {
        if !v.is_finite() {
            if self.non_finite_float_as_atom {
                let a = if v.is_nan() {
                    atoms::nan()
                } else if v.is_sign_positive() {
                    atoms::inf()
                } else {
                    atoms::neg_inf()
                };
                return Ok(a.encode(self.env));
            }
            return Err(Error::NonFiniteFloat);
        }
        Ok(v.encode(self.env))
    }

    #[inline]
    fn serialize_char(self, v: char) -> Result<Self::Ok, Self::Error> {
        let raw = self
            .env
            .0
            .bridge
            .encode_list_raw(&[RawWord::small(i64::from(v as u32))]);
        Ok(Term { env: self.env, raw })
    }

    #[inline]
    fn serialize_str(self, v: &str) -> Result<Self::Ok, Self::Error> {
        self.serialize_bytes(v.as_bytes())
    }

    #[inline]
    fn serialize_bytes(self, v: &[u8]) -> Result<Self::Ok, Self::Error> {
        // A binary the VM refuses to admit is an error, not a placeholder term.
        self.env.try_bytes_term(v).map_err(|_| Error::BinaryRefused)
    }

    #[inline]
    fn serialize_unit(self) -> Result<Self::Ok, Self::Error> {
        Ok(atoms::nil().encode(self.env))
    }

    #[inline]
    fn serialize_unit_struct(self, _name: &'static str) -> Result<Self::Ok, Self::Error> {
        self.serialize_unit()
    }

    #[inline]
    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
    ) -> Result<Self::Ok, Self::Error> {
        atoms::str_to_term(&self.env, variant).or(Err(Error::InvalidVariantName))
    }

    #[inline]
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        name: &'static str,
        value: &T,
    ) -> Result<Self::Ok, Self::Error> {
        let tag = atoms::str_to_term(&self.env, name).or(Err(Error::InvalidVariantName))?;
        let val = value.serialize(self)?;
        let raw = self.env.0.bridge.tuple2_raw(tag.raw, val.raw);
        Ok(Term { env: self.env, raw })
    }

    #[inline]
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<Self::Ok, Self::Error> {
        match (name, variant) {
            ("Result", "Ok") => {
                let val = value.serialize(self)?;
                Ok(self.env.ok_tuple(val))
            }
            ("Result", "Err") => {
                let val = value.serialize(self)?;
                Ok(self.env.error_tuple(val))
            }
            _ => self.serialize_newtype_struct(variant, value),
        }
    }

    #[inline]
    fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq, Self::Error> {
        Ok(SequenceSerializer::new(self, len, None))
    }

    #[inline]
    fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple, Self::Error> {
        Ok(SequenceSerializer::new(self, Some(len), None))
    }

    #[inline]
    fn serialize_tuple_struct(
        self,
        name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleStruct, Self::Error> {
        let tag = atoms::str_to_term(&self.env, name).or(Err(Error::InvalidVariantName))?;
        Ok(SequenceSerializer::new(self, Some(len + 1), Some(tag)))
    }

    #[inline]
    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleVariant, Self::Error> {
        self.serialize_tuple_struct(variant, len)
    }

    #[inline]
    fn serialize_map(self, len: Option<usize>) -> Result<Self::SerializeMap, Self::Error> {
        Ok(MapSerializer::new(self, len, None))
    }

    #[inline]
    fn serialize_struct(
        self,
        name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStruct, Self::Error> {
        let struct_name = str_to_term_or_bin(&self.env, name).or(Err(Error::InvalidStructName))?;
        Ok(MapSerializer::new(self, Some(len), Some(struct_name)))
    }

    #[inline]
    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStructVariant, Self::Error> {
        self.serialize_struct(variant, len)
    }
}

const INLINE_SEQ_CAP: usize = 16;
const INLINE_MAP_CAP: usize = 8;

// Intentionally stack-inline for sequences/tuples up to `INLINE_SEQ_CAP` (16) elements
// and maps/structs up to `INLINE_MAP_CAP` (8) entries so common values serialize with
// zero temporary heap `Vec`s while keeping per-frame stack usage compact.
#[allow(clippy::large_enum_variant)]
enum RawWordBuf<const N: usize> {
    Inline { buf: [RawWord; N], len: usize },
    Heap(Vec<RawWord>),
}

impl<const N: usize> RawWordBuf<N> {
    #[inline]
    fn with_capacity(cap: usize) -> Self {
        if cap <= N {
            Self::Inline {
                buf: [RawWord::NIL; N],
                len: 0,
            }
        } else {
            Self::Heap(Vec::with_capacity(cap))
        }
    }

    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Inline { len, .. } => *len,
            Self::Heap(v) => v.len(),
        }
    }

    #[inline]
    fn push(&mut self, word: RawWord) {
        match self {
            Self::Inline { buf, len } if *len < N => {
                buf[*len] = word;
                *len += 1;
            }
            Self::Inline { buf, len } => {
                let mut v = Vec::with_capacity(N * 2);
                v.extend_from_slice(&buf[..*len]);
                v.push(word);
                *self = Self::Heap(v);
            }
            Self::Heap(v) => v.push(word),
        }
    }

    #[inline]
    fn as_slice(&self) -> &[RawWord] {
        match self {
            Self::Inline { buf, len } => &buf[..*len],
            Self::Heap(v) => v.as_slice(),
        }
    }

    #[inline]
    fn as_mut_slice(&mut self) -> &mut [RawWord] {
        match self {
            Self::Inline { buf, len } => &mut buf[..*len],
            Self::Heap(v) => v.as_mut_slice(),
        }
    }
}

/// Sequence / Tuple / Record serializer state backed by a stack-inline buffer (`<= 16` items).
pub struct CoreSequenceSerializer<'a> {
    ser: Serializer<'a>,
    items: RawWordBuf<INLINE_SEQ_CAP>,
}
pub use self::CoreSequenceSerializer as SequenceSerializer;

impl<'a> SequenceSerializer<'a> {
    #[inline]
    fn new(ser: Serializer<'a>, len: Option<usize>, tag: Option<Term<'a>>) -> Self {
        let mut items = RawWordBuf::with_capacity(len.unwrap_or(0));
        if let Some(t) = tag {
            items.push(t.raw);
        }
        Self { ser, items }
    }
}

impl<'a> ser::SerializeSeq for SequenceSerializer<'a> {
    type Ok = Term<'a>;
    type Error = Error;

    #[inline]
    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
        self.items.push(value.serialize(self.ser)?.raw);
        Ok(())
    }

    #[inline]
    fn end(self) -> Result<Term<'a>, Error> {
        let slice = self.items.as_slice();
        let raw = if slice.is_empty() {
            RawWord::nil()
        } else {
            self.ser.env.0.bridge.encode_list_raw(slice)
        };
        Ok(Term {
            env: self.ser.env,
            raw,
        })
    }
}

impl<'a> ser::SerializeTuple for SequenceSerializer<'a> {
    type Ok = Term<'a>;
    type Error = Error;

    #[inline]
    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
        self.items.push(value.serialize(self.ser)?.raw);
        Ok(())
    }

    #[inline]
    fn end(self) -> Result<Term<'a>, Error> {
        let raw = self.ser.env.0.bridge.make_tuple_raw(self.items.as_slice());
        Ok(Term {
            env: self.ser.env,
            raw,
        })
    }
}

impl<'a> ser::SerializeTupleStruct for SequenceSerializer<'a> {
    type Ok = Term<'a>;
    type Error = Error;

    #[inline]
    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
        ser::SerializeTuple::serialize_element(self, value)
    }

    #[inline]
    fn end(self) -> Result<Term<'a>, Error> {
        ser::SerializeTuple::end(self)
    }
}

impl<'a> ser::SerializeTupleVariant for SequenceSerializer<'a> {
    type Ok = Term<'a>;
    type Error = Error;

    #[inline]
    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
        ser::SerializeTuple::serialize_element(self, value)
    }

    #[inline]
    fn end(self) -> Result<Term<'a>, Error> {
        ser::SerializeTuple::end(self)
    }
}

#[inline]
fn visit_atom_str<'de, V: Visitor<'de>>(term: Term<'_>, visitor: V) -> Result<V::Value, Error> {
    let id = term.raw.as_atom().ok_or(Error::InvalidAtom)?;
    let name = term.env.0.atoms.resolve(id).ok_or(Error::InvalidAtom)?;
    visitor.visit_string(name)
}

fn build_map_bulk<'a>(
    env: Env<'a>,
    keys: &RawWordBuf<INLINE_MAP_CAP>,
    vals: &RawWordBuf<INLINE_MAP_CAP>,
    err: Error,
) -> Result<Term<'a>, Error> {
    let ks = keys.as_slice();
    if ks.is_empty() {
        return Ok(Term::map_new(env));
    }
    // As with `enif_make_map_from_arrays`, duplicate keys refuse the whole map.
    let raw = env
        .0
        .bridge
        .map_from_arrays_raw(ks, vals.as_slice())
        .or(Err(err))?;
    Ok(Term { env, raw })
}

/// Map / Elixir Struct serializer state backed by stack-inline buffers (`<= 8` entries).
pub struct CoreMapSerializer<'a> {
    ser: Serializer<'a>,
    /// The `__struct__` key and the struct name a struct adds after its fields.
    struct_marker: Option<(RawWord, RawWord)>,
    keys: RawWordBuf<INLINE_MAP_CAP>,
    vals: RawWordBuf<INLINE_MAP_CAP>,
}
pub use self::CoreMapSerializer as MapSerializer;

impl<'a> MapSerializer<'a> {
    #[inline]
    fn new(ser: Serializer<'a>, len: Option<usize>, struct_name: Option<Term<'a>>) -> Self {
        let cap = len.unwrap_or(0) + usize::from(struct_name.is_some());
        // Interned up front so a field spelled `__struct__` encodes to the
        // same atom key, as it does in any VM that has Elixir loaded.
        let struct_marker = struct_name.map(|name| {
            let key = ser
                .env
                .0
                .bridge
                .intern_atom("__struct__")
                .map(RawWord::atom)
                .unwrap_or_else(|_| atoms::__struct__().to_term(ser.env).raw);
            (key, name.raw)
        });
        Self {
            ser,
            struct_marker,
            keys: RawWordBuf::with_capacity(cap),
            vals: RawWordBuf::with_capacity(cap),
        }
    }

    fn finish_map(self) -> Result<Term<'a>, Error> {
        build_map_bulk(self.ser.env, &self.keys, &self.vals, Error::InvalidMap)
    }

    /// Adds the `__struct__` marker after the fields, as Rustler's `map_put`
    /// does: it replaces one field with the same key. Two such fields stay
    /// duplicate keys, which refuse the map.
    fn finish_struct(mut self) -> Result<Term<'a>, Error> {
        let (marker, name) = self.struct_marker.ok_or(Error::ExpectedStructName)?;
        if self.keys.len() != self.vals.len() {
            return Err(Error::InvalidStruct);
        }
        match self.keys.as_slice().iter().position(|&k| k == marker) {
            Some(pos) => self.vals.as_mut_slice()[pos] = name,
            None => {
                self.keys.push(marker);
                self.vals.push(name);
            }
        }
        build_map_bulk(self.ser.env, &self.keys, &self.vals, Error::InvalidStruct)
    }
}

impl<'a> ser::SerializeMap for MapSerializer<'a> {
    type Ok = Term<'a>;
    type Error = Error;

    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), Error> {
        if self.keys.len() != self.vals.len() {
            return Err(Error::InvalidMap);
        }
        self.keys.push(key.serialize(self.ser)?.raw);
        Ok(())
    }

    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Error> {
        if self.keys.len() != self.vals.len() + 1 {
            return Err(Error::InvalidMap);
        }
        self.vals.push(value.serialize(self.ser)?.raw);
        Ok(())
    }

    fn end(self) -> Result<Term<'a>, Error> {
        self.finish_map()
    }
}

impl<'a> ser::SerializeStruct for MapSerializer<'a> {
    type Ok = Term<'a>;
    type Error = Error;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Error> {
        // A field whose value failed leaves its key unpaired, and the struct
        // cannot complete.
        if self.keys.len() != self.vals.len() {
            return Err(Error::InvalidStruct);
        }
        let key_term = atoms::str_to_term(&self.ser.env, key).or(Err(Error::InvalidStructKey))?;
        self.keys.push(key_term.raw);
        self.vals.push(value.serialize(self.ser)?.raw);
        Ok(())
    }

    fn end(self) -> Result<Term<'a>, Error> {
        self.finish_struct()
    }
}

impl<'a> ser::SerializeStructVariant for MapSerializer<'a> {
    type Ok = Term<'a>;
    type Error = Error;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Error> {
        ser::SerializeStruct::serialize_field(self, key, value)
    }

    fn end(self) -> Result<Term<'a>, Error> {
        ser::SerializeStruct::end(self)
    }
}

// ============================================================================
// Direct Zero-AST `Deserializer<'a>` (`visit_borrowed_str` / `visit_borrowed_bytes`)
// ============================================================================

/// Deserialize `term` into `T` directly from BEAM heap words without AST staging.
///
/// # Errors
///
/// Returns [`Error`] on shape mismatch or value range failure.
#[inline]
pub fn from_term<'de, 'a: 'de, T: Deserialize<'de>>(term: Term<'a>) -> Result<T, Error> {
    T::deserialize(Deserializer::from(term))
}

/// Direct call-scoped `serde::Deserializer` over [`Term`].
#[derive(Clone, Copy)]
pub struct CoreDeserializer<'a> {
    term: Term<'a>,
}
pub use self::CoreDeserializer as Deserializer;

impl<'a> From<Term<'a>> for Deserializer<'a> {
    #[inline(always)]
    fn from(term: Term<'a>) -> Self {
        Self { term }
    }
}

impl<'de, 'a: 'de> de::Deserializer<'de> for Deserializer<'a> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.term.get_type() {
            TermType::Atom => {
                if is_nil(&self.term) {
                    visitor.visit_unit()
                } else if let Ok(b) = parse_bool(&self.term) {
                    visitor.visit_bool(b)
                } else {
                    visit_atom_str(self.term, visitor)
                }
            }
            TermType::Integer => {
                if let Ok(n) = parse_number::<u64>(&self.term) {
                    return visitor.visit_u64(n);
                }
                if let Ok(n) = parse_number::<i64>(&self.term) {
                    return visitor.visit_i64(n);
                }
                if let Ok(n) = parse_number::<u128>(&self.term) {
                    return visitor.visit_u128(n);
                }
                if let Ok(n) = parse_number::<i128>(&self.term) {
                    return visitor.visit_i128(n);
                }
                Err(Error::ExpectedNumber)
            }
            TermType::Float => visitor.visit_f64(parse_number::<f64>(&self.term)?),
            TermType::Binary => self.deserialize_str(visitor),
            TermType::List => self.deserialize_seq(visitor),
            TermType::Map => {
                let iter = MapIterator::new(self.term).ok_or(Error::ExpectedMap)?;
                let de = match validate_struct(&self.term, None) {
                    Ok((_, struct_key_raw)) => MapDeserializer::new(iter, Some(struct_key_raw)),
                    Err(_) => MapDeserializer::new(iter, None),
                };
                visitor.visit_map(de)
            }
            TermType::Tuple => {
                let len = validate_tuple_len(self.term, None)?;
                visitor.visit_seq(TupleSeqDeserializer::new(self.term, 0, len))
            }
            _ => Err(Error::TypeHintsRequired),
        }
    }

    #[inline]
    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        if is_nil(&self.term) {
            visitor.visit_unit()
        } else {
            Err(Error::ExpectedNil)
        }
    }

    #[inline]
    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_bool(parse_bool(&self.term)?)
    }

    #[inline]
    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        if is_nil(&self.term) {
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        }
    }

    #[inline]
    fn deserialize_i8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_i8(parse_number(&self.term)?)
    }

    #[inline]
    fn deserialize_i16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_i16(parse_number(&self.term)?)
    }

    #[inline]
    fn deserialize_i32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_i32(parse_number(&self.term)?)
    }

    #[inline]
    fn deserialize_i64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_i64(parse_number(&self.term)?)
    }

    #[inline]
    fn deserialize_i128<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_i128(parse_number(&self.term)?)
    }

    #[inline]
    fn deserialize_u8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_u8(parse_number(&self.term)?)
    }

    #[inline]
    fn deserialize_u16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_u16(parse_number(&self.term)?)
    }

    #[inline(always)]
    fn deserialize_u32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_u32(parse_number(&self.term)?)
    }

    #[inline(always)]
    fn deserialize_u64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_u64(parse_number(&self.term)?)
    }

    #[inline]
    fn deserialize_u128<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_u128(parse_number(&self.term)?)
    }

    #[inline]
    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_f32(parse_number(&self.term)?)
    }

    #[inline]
    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_f64(parse_number(&self.term)?)
    }

    fn deserialize_char<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        if self.term.list_length().or(Err(Error::ExpectedChar))? != 1 {
            return Err(Error::ExpectedChar);
        }
        let (head, _) = self.term.list_get_cell().or(Err(Error::ExpectedChar))?;
        let cp = u32::decode(head).or(Err(Error::ExpectedChar))?;
        let ch = char::from_u32(cp).ok_or(Error::ExpectedChar)?;
        visitor.visit_char(ch)
    }

    #[inline]
    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_borrowed_str(parse_str(self.term)?)
    }

    #[inline]
    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.deserialize_str(visitor)
    }

    #[inline]
    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_borrowed_bytes(parse_binary(self.term)?)
    }

    #[inline]
    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        self.deserialize_bytes(visitor)
    }

    #[inline]
    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.deserialize_unit(visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        validate_tuple_len(self.term, Some(2))?;
        let tag = tuple_elem(self.term, 0)?;
        let inner = tuple_elem(self.term, 1)?;
        if !term_matches_str_or_bin(tag, name)? {
            return Err(Error::InvalidStructName);
        }
        visitor.visit_newtype_struct(Deserializer::from(inner))
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        // As Rustler's, the list iterator panics at an improper tail, so the
        // caller sees `nif_panicked` rather than a Serde error.
        let iter = ListIterator::new(self.term).ok_or(Error::ExpectedList)?;
        visitor.visit_seq(SequenceDeserializer::new(iter))
    }

    fn deserialize_tuple<V: Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value, Error> {
        let arity = validate_tuple_len(self.term, Some(len))?;
        visitor.visit_seq(TupleSeqDeserializer::new(self.term, 0, arity))
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Error> {
        let tagged_len = len.checked_add(1).ok_or(Error::InvalidTuple)?;
        let total = validate_tuple_len(self.term, Some(tagged_len))?;
        let tag = tuple_elem(self.term, 0)?;
        if !term_matches_str_or_bin(tag, name)? {
            return Err(Error::InvalidStructName);
        }
        visitor.visit_seq(TupleSeqDeserializer::new(self.term, 1, total))
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        let iter = MapIterator::new(self.term).ok_or(Error::ExpectedMap)?;
        // As Rustler's plain map decoding, an Elixir struct's `__struct__` key is
        // the struct's name, not one of its entries.
        let marker = self
            .term
            .get_env()
            .0
            .bridge
            .existing_atom("__struct__")
            .map(RawWord::atom);
        let entries = iter.filter(move |(key, _)| Some(key.raw) != marker);
        visitor.visit_map(MapDeserializer::new(entries, None))
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        let (_, struct_key_raw) = validate_struct(&self.term, Some(name))?;
        let iter = MapIterator::new(self.term).ok_or(Error::ExpectedStruct)?;
        visitor.visit_map(MapDeserializer::new(iter, Some(struct_key_raw)))
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        let variant = match self.term.get_type() {
            TermType::Atom | TermType::Binary => Some((EnumKind::Unit, self.term)),
            TermType::Tuple => {
                let len = validate_tuple_len(self.term, None)?;
                match len {
                    2 => Some((EnumKind::Newtype, tuple_elem(self.term, 0)?)),
                    n if n >= 3 => Some((EnumKind::Tuple, tuple_elem(self.term, 0)?)),
                    _ => None,
                }
            }
            TermType::Map => {
                let (struct_name, _) = validate_struct(&self.term, None)?;
                Some((EnumKind::Struct, struct_name))
            }
            _ => None,
        };

        let (kind, tag_term) = variant.ok_or(Error::ExpectedEnum)?;
        let enum_de = EnumDeserializer::new(kind, tag_term, variants, self.term)?;
        visitor.visit_enum(enum_de)
    }

    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        // As Rustler's, an atom reaches the binary-only string decoder and is
        // refused with `ExpectedBinary`.
        match self.term.get_type() {
            TermType::Atom | TermType::Binary => self.deserialize_str(visitor),
            TermType::Integer => self.deserialize_i64(visitor),
            _ => Err(Error::ExpectedAtom),
        }
    }

    #[inline]
    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_unit()
    }
}

struct CoreSequenceDeserializer<'a, I: Iterator<Item = Term<'a>>> {
    iter: iter::Fuse<I>,
}
use self::CoreSequenceDeserializer as SequenceDeserializer;

impl<'a, I: Iterator<Item = Term<'a>>> SequenceDeserializer<'a, I> {
    fn new(iter: I) -> Self {
        Self { iter: iter.fuse() }
    }
}

impl<'de, 'a: 'de, I: Iterator<Item = Term<'a>>> SeqAccess<'de> for SequenceDeserializer<'a, I> {
    type Error = Error;

    fn next_element_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<Option<V::Value>, Error> {
        self.iter
            .next()
            .map(|t| seed.deserialize(Deserializer::from(t)))
            .transpose()
    }
}

struct TupleSeqDeserializer<'a> {
    env: Env<'a>,
    tuple_raw: RawWord,
    index: usize,
    len: usize,
}

impl<'a> TupleSeqDeserializer<'a> {
    #[inline(always)]
    fn new(term: Term<'a>, start: usize, len: usize) -> Self {
        Self {
            env: term.env,
            tuple_raw: term.raw,
            index: start,
            len,
        }
    }
}

impl<'de, 'a: 'de> SeqAccess<'de> for TupleSeqDeserializer<'a> {
    type Error = Error;

    #[inline]
    fn next_element_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<Option<V::Value>, Error> {
        if self.index >= self.len {
            return Ok(None);
        }
        let raw = self
            .env
            .0
            .bridge
            .tuple_element_raw(self.tuple_raw, self.index)
            .or(Err(Error::InvalidTuple))?;
        self.index += 1;
        seed.deserialize(Deserializer::from(Term { env: self.env, raw }))
            .map(Some)
    }

    #[inline]
    fn size_hint(&self) -> Option<usize> {
        Some(self.len.saturating_sub(self.index))
    }
}

struct CoreMapDeserializer<'a, I: Iterator<Item = (Term<'a>, Term<'a>)>> {
    struct_key_raw: Option<RawWord>,
    iter: iter::Fuse<I>,
    current_val: Option<Term<'a>>,
}
use self::CoreMapDeserializer as MapDeserializer;

impl<'a, I: Iterator<Item = (Term<'a>, Term<'a>)>> MapDeserializer<'a, I> {
    #[inline]
    fn new(iter: I, struct_key_raw: Option<RawWord>) -> Self {
        Self {
            struct_key_raw,
            iter: iter.fuse(),
            current_val: None,
        }
    }
}

impl<'de, 'a: 'de, I: Iterator<Item = (Term<'a>, Term<'a>)>> MapAccess<'de>
    for MapDeserializer<'a, I>
{
    type Error = Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Error> {
        if self.current_val.is_some() {
            return Err(Error::InvalidMap);
        }
        let next_pair = loop {
            let Some((k, v)) = self.iter.next() else {
                return Ok(None);
            };
            if self.struct_key_raw == Some(k.raw) {
                continue;
            }
            break (k, v);
        };
        let (key, val) = next_pair;
        self.current_val = Some(val);
        if self.struct_key_raw.is_some() {
            seed.deserialize(StructFieldKeyDeserializer(key)).map(Some)
        } else {
            seed.deserialize(Deserializer::from(key)).map(Some)
        }
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Error> {
        let val = self.current_val.take().ok_or(Error::ExpectedStructValue)?;
        seed.deserialize(Deserializer::from(val))
    }
}

enum EnumKind {
    Unit,
    Newtype,
    Tuple,
    Struct,
}

struct CoreEnumDeserializer<'a> {
    kind: EnumKind,
    variant_term: Term<'a>,
    variant_name: &'static str,
    full_term: Term<'a>,
}
use self::CoreEnumDeserializer as EnumDeserializer;

struct VariantMatchVisitor(&'static [&'static str]);

impl Visitor<'_> for VariantMatchVisitor {
    type Value = &'static str;

    fn expecting(&self, f: &mut Formatter<'_>) -> core::fmt::Result {
        f.write_str("enum variant identifier")
    }

    #[inline]
    fn visit_str<E: de::Error>(self, v: &str) -> Result<&'static str, E> {
        self.0
            .iter()
            .copied()
            .find(|&cand| cand == v)
            .ok_or_else(|| E::custom("unknown variant"))
    }
}

impl<'a> EnumDeserializer<'a> {
    fn new(
        kind: EnumKind,
        variant_term: Term<'a>,
        variants: &'static [&'static str],
        full_term: Term<'a>,
    ) -> Result<Self, Error> {
        let variant_name = VariantNameDeserializer(variant_term)
            .deserialize_str(VariantMatchVisitor(variants))
            .or(Err(Error::InvalidVariantName))?;
        Ok(Self {
            kind,
            variant_term,
            variant_name,
            full_term,
        })
    }
}

impl<'de, 'a: 'de> EnumAccess<'de> for EnumDeserializer<'a> {
    type Error = Error;
    type Variant = Self;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), Error> {
        let val = seed.deserialize(VariantNameDeserializer(self.variant_term))?;
        Ok((val, self))
    }
}

impl<'de, 'a: 'de> VariantAccess<'de> for EnumDeserializer<'a> {
    type Error = Error;

    fn unit_variant(self) -> Result<(), Error> {
        match self.kind {
            EnumKind::Unit => Ok(()),
            _ => Err(Error::ExpectedUnitVariant),
        }
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value, Error> {
        match self.kind {
            EnumKind::Newtype => {
                validate_tuple_len(self.full_term, Some(2))?;
                let inner = tuple_elem(self.full_term, 1)?;
                seed.deserialize(Deserializer::from(inner))
            }
            _ => Err(Error::ExpectedNewtypeVariant),
        }
    }

    fn tuple_variant<V: Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value, Error> {
        match self.kind {
            EnumKind::Tuple => {
                let tagged_len = len.checked_add(1).ok_or(Error::InvalidTuple)?;
                let total = validate_tuple_len(self.full_term, Some(tagged_len))?;
                visitor.visit_seq(TupleSeqDeserializer::new(self.full_term, 1, total))
            }
            _ => Err(Error::ExpectedTupleVariant),
        }
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        match self.kind {
            EnumKind::Struct => {
                let (_, struct_key_raw) =
                    validate_struct(&self.full_term, Some(self.variant_name))?;
                let iter = MapIterator::new(self.full_term).ok_or(Error::ExpectedStruct)?;
                visitor.visit_map(MapDeserializer::new(iter, Some(struct_key_raw)))
            }
            _ => Err(Error::ExpectedStructVariant),
        }
    }
}

/// Deserializes struct and struct-variant field keys verbatim (without `:ok` / `:error`
/// enum-variant remapping).
struct StructFieldKeyDeserializer<'a>(Term<'a>);

impl<'de, 'a: 'de> de::Deserializer<'de> for StructFieldKeyDeserializer<'a> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.0.get_type() {
            TermType::Atom => visit_atom_str(self.0, visitor),
            TermType::Binary | TermType::Integer | TermType::Float => {
                visitor.visit_string(term_to_str(&self.0)?)
            }
            _ => Err(Error::ExpectedStringable),
        }
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple
        tuple_struct map struct enum identifier ignored_any
    }
}

struct CoreVariantNameDeserializer<'a>(Term<'a>);
use self::CoreVariantNameDeserializer as VariantNameDeserializer;

impl<'de, 'a: 'de> de::Deserializer<'de> for VariantNameDeserializer<'a> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.0.get_type() {
            TermType::Atom => {
                let id = self.0.raw.as_atom().ok_or(Error::InvalidVariantName)?;
                let name = self
                    .0
                    .env
                    .0
                    .atoms
                    .resolve(id)
                    .ok_or(Error::InvalidVariantName)?;
                let mapped = match name.as_str() {
                    "ok" => "Ok".to_owned(),
                    "error" => "Err".to_owned(),
                    _ => name,
                };
                visitor.visit_string(mapped)
            }
            TermType::Binary | TermType::Integer | TermType::Float => {
                visitor.visit_string(term_to_str(&self.0)?)
            }
            _ => Err(Error::ExpectedStringable),
        }
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple
        tuple_struct map struct enum identifier ignored_any
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core_rustler::runtime::{CoreResourceDomain, run_core_nif};
    use dreamvm_core_bif::RegionOwnerBifExt as _;
    use dreamvm_core_heap::RegionOwner;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct InlineTupleStruct(i64, String, bool);

    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct NewtypeWrap(u64);

    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct WideTupleStruct(
        u32,
        u32,
        u32,
        u32,
        u32,
        u32,
        u32,
        u32,
        u32,
        u32,
        u32,
        u32,
        u32,
        u32,
        u32,
        u32,
        u32,
        u32,
    );

    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct WideNamedStruct {
        f01: i64,
        f02: i64,
        f03: i64,
        f04: i64,
        f05: i64,
        f06: i64,
        f07: i64,
        f08: i64,
        f09: i64,
        f10: i64,
        f11: i64,
        f12: i64,
        f13: i64,
        f14: i64,
        f15: i64,
        f16: i64,
        f17: i64,
        f18: i64,
        f19: i64,
        f20: i64,
    }

    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct VeryWideStruct {
        a01: i32,
        a02: i32,
        a03: i32,
        a04: i32,
        a05: i32,
        a06: i32,
        a07: i32,
        a08: i32,
        a09: i32,
        a10: i32,
        a11: i32,
        a12: i32,
        a13: i32,
        a14: i32,
        a15: i32,
        a16: i32,
        a17: i32,
        a18: i32,
        a19: i32,
        a20: i32,
        a21: i32,
        a22: i32,
        a23: i32,
        a24: i32,
        a25: i32,
        a26: i32,
        a27: i32,
        a28: i32,
        a29: i32,
        a30: i32,
        a31: i32,
        a32: i32,
        a33: i32,
        a34: i32,
    }

    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    enum MixedEnum {
        Unit,
        Newtype(i64),
        Tuple(i64, String, bool),
        WideTuple(
            u32,
            u32,
            u32,
            u32,
            u32,
            u32,
            u32,
            u32,
            u32,
            u32,
            u32,
            u32,
            u32,
            u32,
            u32,
            u32,
            u32,
        ),
        Struct {
            x: i64,
            label: String,
        },
    }

    #[test]
    fn stack_inline_and_spilled_serde_roundtrips() {
        let domain = CoreResourceDomain::with_bootstrap_atoms();
        for atom_name in [
            "InlineTupleStruct",
            "NewtypeWrap",
            "WideTupleStruct",
            "WideNamedStruct",
            "VeryWideStruct",
            "Unit",
            "Newtype",
            "Tuple",
            "WideTuple",
            "Struct",
            "x",
            "label",
        ] {
            let _ = domain.atoms.intern(atom_name);
        }

        let mut owner = RegionOwner::with_capacity(8192, 256);
        owner
            .with_bif_ctx(|ctx| {
                let ret = run_core_nif(ctx, &domain, None, &[], |env, _| {
                    let ts = InlineTupleStruct(-7, "inline".to_owned(), true);
                    let term = to_term(env, &ts).expect("inline tuple struct");
                    assert_eq!(from_term::<InlineTupleStruct>(term).unwrap(), ts);

                    let nt = NewtypeWrap(999_123);
                    let term = to_term(env, &nt).expect("newtype struct");
                    assert_eq!(from_term::<NewtypeWrap>(term).unwrap(), nt);

                    // > 16-element tuple struct (spills RawWordBuf<16> -> Heap).
                    let wide_ts = WideTupleStruct(
                        1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18,
                    );
                    let term = to_term(env, &wide_ts).expect("wide tuple struct");
                    assert_eq!(from_term::<WideTupleStruct>(term).unwrap(), wide_ts);

                    // > 16-field named struct (within inline 32 map buffer).
                    let wide_named = WideNamedStruct {
                        f01: 1,
                        f02: 2,
                        f03: 3,
                        f04: 4,
                        f05: 5,
                        f06: 6,
                        f07: 7,
                        f08: 8,
                        f09: 9,
                        f10: 10,
                        f11: 11,
                        f12: 12,
                        f13: 13,
                        f14: 14,
                        f15: 15,
                        f16: 16,
                        f17: 17,
                        f18: 18,
                        f19: 19,
                        f20: 20,
                    };
                    let term = to_term(env, &wide_named).expect("20-field struct");
                    assert_eq!(from_term::<WideNamedStruct>(term).unwrap(), wide_named);

                    // > 32-field struct (spills RawWordBuf<32> -> Heap and HAMT).
                    let very_wide = VeryWideStruct {
                        a01: 1,
                        a02: 2,
                        a03: 3,
                        a04: 4,
                        a05: 5,
                        a06: 6,
                        a07: 7,
                        a08: 8,
                        a09: 9,
                        a10: 10,
                        a11: 11,
                        a12: 12,
                        a13: 13,
                        a14: 14,
                        a15: 15,
                        a16: 16,
                        a17: 17,
                        a18: 18,
                        a19: 19,
                        a20: 20,
                        a21: 21,
                        a22: 22,
                        a23: 23,
                        a24: 24,
                        a25: 25,
                        a26: 26,
                        a27: 27,
                        a28: 28,
                        a29: 29,
                        a30: 30,
                        a31: 31,
                        a32: 32,
                        a33: 33,
                        a34: 34,
                    };
                    let term = to_term(env, &very_wide).expect("34-field struct");
                    assert_eq!(from_term::<VeryWideStruct>(term).unwrap(), very_wide);

                    // Every enum variant shape that round-trips, including a > 16-element
                    // tuple variant. An empty tuple variant does not decode; see
                    // `empty_tuple_variant_encodes_but_does_not_decode_like_rustler`.
                    let variants = [
                        MixedEnum::Unit,
                        MixedEnum::Newtype(-42),
                        MixedEnum::Tuple(5, "abc".to_owned(), false),
                        MixedEnum::WideTuple(
                            1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17,
                        ),
                        MixedEnum::Struct {
                            x: 77,
                            label: "ok".to_owned(),
                        },
                    ];
                    for variant in variants {
                        let term = to_term(env, &variant).expect("enum variant");
                        assert_eq!(from_term::<MixedEnum>(term).unwrap(), variant);
                    }

                    // Plain tuples and sequences both inline (<= 16) and spilled (> 16).
                    let tup = (1_i64, "two".to_owned(), true, 4_u32);
                    let term = to_term(env, &tup).expect("4-tuple");
                    assert_eq!(from_term::<(i64, String, bool, u32)>(term).unwrap(), tup);

                    let short_seq: Vec<i64> = (0..8).collect();
                    let term = to_term(env, &short_seq).expect("short seq");
                    assert_eq!(from_term::<Vec<i64>>(term).unwrap(), short_seq);

                    let long_seq: Vec<i64> = (0..24).collect();
                    let term = to_term(env, &long_seq).expect("long seq");
                    assert_eq!(from_term::<Vec<i64>>(term).unwrap(), long_seq);

                    Ok(0_i64.encode(env))
                });
                assert!(!ret.is_err());
            })
            .expect("bif context");
    }

    #[test]
    fn serde_atom_and_variant_visitors_can_intern_dynamic_atoms_without_deadlock() {
        use std::sync::Arc;

        struct InterningStrSeed {
            atoms: Arc<dreamvm_core_word::AtomTable>,
            tag: &'static str,
        }

        impl<'de> de::DeserializeSeed<'de> for InterningStrSeed {
            type Value = String;

            fn deserialize<D: de::Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                struct InterningVisitor {
                    atoms: Arc<dreamvm_core_word::AtomTable>,
                    tag: &'static str,
                }
                impl<'de> Visitor<'de> for InterningVisitor {
                    type Value = String;

                    fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                        f.write_str("atom text")
                    }

                    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                        // Requesting a write lock on the same `AtomTable` deadlocks if
                        // the deserializer kept the table read-locked across the visitor.
                        let fresh = format!("serde_visitor_intern_{}_{v}", self.tag);
                        let id = self.atoms.intern(&fresh);
                        assert!(id > 0);
                        Ok(v.to_owned())
                    }
                }
                deserializer.deserialize_any(InterningVisitor {
                    atoms: self.atoms,
                    tag: self.tag,
                })
            }
        }

        struct InterningMapSeed {
            atoms: Arc<dreamvm_core_word::AtomTable>,
        }

        impl<'de> de::DeserializeSeed<'de> for InterningMapSeed {
            type Value = Vec<(String, i64)>;

            fn deserialize<D: de::Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                struct MapKeyVisitor {
                    atoms: Arc<dreamvm_core_word::AtomTable>,
                }
                impl<'de> Visitor<'de> for MapKeyVisitor {
                    type Value = Vec<(String, i64)>;

                    fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                        f.write_str("map with atom keys")
                    }

                    fn visit_map<A: de::MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<Self::Value, A::Error> {
                        let mut out = Vec::new();
                        while let Some(k) = map.next_key_seed(InterningStrSeed {
                            atoms: Arc::clone(&self.atoms),
                            tag: "map_key",
                        })? {
                            let v: i64 = map.next_value()?;
                            out.push((k, v));
                        }
                        Ok(out)
                    }
                }
                deserializer.deserialize_struct(
                    "ProbeStruct",
                    &["alpha"],
                    MapKeyVisitor { atoms: self.atoms },
                )
            }
        }

        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let domain = CoreResourceDomain::with_bootstrap_atoms();
            // Ensure the table has a dynamic suffix so `with_read_slice` would hold the rwlock.
            let _ = domain.atoms.intern("seed_dynamic_suffix_atom");
            let mut owner = RegionOwner::with_capacity(2048, 64);
            owner
                .with_bif_ctx(|ctx| {
                    let ret = run_core_nif(ctx, &domain, None, &[], |env, _| {
                        // 1. Ordinary atom text (`visit_atom_str`).
                        let atom_term = crate::Atom::from_str(env, "dyn_plain_atom")?.encode(env);
                        let got = de::DeserializeSeed::deserialize(
                            InterningStrSeed {
                                atoms: Arc::clone(&domain.atoms),
                                tag: "plain",
                            },
                            Deserializer::from(atom_term),
                        )?;
                        assert_eq!(got, "dyn_plain_atom");

                        // 2. Enum variant name (`VariantNameDeserializer`).
                        let variant_term =
                            crate::Atom::from_str(env, "dyn_variant_atom")?.encode(env);
                        let got_var = de::DeserializeSeed::deserialize(
                            InterningStrSeed {
                                atoms: Arc::clone(&domain.atoms),
                                tag: "variant",
                            },
                            VariantNameDeserializer(variant_term),
                        )?;
                        assert_eq!(got_var, "dyn_variant_atom");

                        // 3. Struct map key (`deserialize_struct` -> `MapDeserializer` -> `VariantNameDeserializer`).
                        let struct_key = crate::Atom::from_str(env, "__struct__")?.encode(env);
                        let struct_name = crate::Atom::from_str(env, "ProbeStruct")?.encode(env);
                        let key = crate::Atom::from_str(env, "alpha")?.encode(env);
                        let map_term = Term::map_from_arrays(
                            env,
                            &[struct_key, key],
                            &[struct_name, 99_i64.encode(env)],
                        )?;
                        let pairs = de::DeserializeSeed::deserialize(
                            InterningMapSeed {
                                atoms: Arc::clone(&domain.atoms),
                            },
                            Deserializer::from(map_term),
                        )?;
                        assert_eq!(pairs, vec![("alpha".to_owned(), 99)]);

                        Ok(0_i64.encode(env))
                    });
                    assert!(!ret.is_err());
                })
                .expect("bif context");
            let _ = tx.send(());
        });
        rx.recv_timeout(std::time::Duration::from_secs(2))
            .expect("Serde atom visitors must not deadlock on AtomTable write lock");
    }

    /// Runs `body` in a NIF `Env` and fails the test if the call does not complete.
    fn with_serde_env(body: impl for<'a> FnOnce(Env<'a>)) {
        let domain = CoreResourceDomain::with_bootstrap_atoms();
        let mut owner = RegionOwner::with_capacity(4096, 128);
        owner
            .with_bif_ctx(|ctx| {
                let ret = run_core_nif(ctx, &domain, None, &[], |env, _| {
                    body(env);
                    Ok(0_i64.encode(env))
                });
                assert!(!ret.is_err(), "serde test body raised or panicked");
            })
            .expect("bif context");
    }

    struct FailingValue;

    impl Serialize for FailingValue {
        fn serialize<S: ser::Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
            Err(ser::Error::custom("value refused"))
        }
    }

    /// Accepts text only through `visit_string`, the event Rustler sends for
    /// atoms and variant names.
    struct OwnedStringOnly;

    impl Visitor<'_> for OwnedStringOnly {
        type Value = String;

        fn expecting(&self, f: &mut Formatter<'_>) -> core::fmt::Result {
            f.write_str("an owned string")
        }

        fn visit_str<E: de::Error>(self, _: &str) -> Result<String, E> {
            Err(E::custom("text arrived through a borrowed-text event"))
        }

        fn visit_string<E: de::Error>(self, v: String) -> Result<String, E> {
            Ok(v)
        }
    }

    #[test]
    fn atoms_and_variant_names_arrive_as_owned_strings_like_rustler() {
        with_serde_env(|env| {
            let atom = crate::Atom::from_str(env, "plain_atom")
                .unwrap()
                .encode(env);
            let got = Deserializer::from(atom).deserialize_any(OwnedStringOnly);
            assert_eq!(got.unwrap(), "plain_atom");

            let ok = atoms::ok().encode(env);
            let got = VariantNameDeserializer(ok).deserialize_any(OwnedStringOnly);
            assert_eq!(got.unwrap(), "Ok");

            let bin = "BinaryVariant".encode(env);
            let got = VariantNameDeserializer(bin).deserialize_any(OwnedStringOnly);
            assert_eq!(got.unwrap(), "BinaryVariant");
        });
    }

    #[test]
    fn identifier_requests_accept_binaries_but_not_atoms_like_rustler() {
        with_serde_env(|env| {
            let names = VariantMatchVisitor(&["plain_name"]);
            let bin = "plain_name".encode(env);
            assert_eq!(
                Deserializer::from(bin).deserialize_identifier(names),
                Ok("plain_name")
            );

            // Rustler reads an identifier through its string decoder, which
            // accepts binaries only.
            let atom = crate::Atom::from_str(env, "plain_name")
                .unwrap()
                .encode(env);
            let got = Deserializer::from(atom)
                .deserialize_identifier(VariantMatchVisitor(&["plain_name"]));
            assert_eq!(got, Err(Error::ExpectedBinary));
        });
    }

    #[test]
    fn tag_slot_length_overflow_is_a_tuple_error() {
        struct NoElements;

        impl Visitor<'_> for NoElements {
            type Value = ();

            fn expecting(&self, f: &mut Formatter<'_>) -> core::fmt::Result {
                f.write_str("a sequence")
            }
        }

        with_serde_env(|env| {
            let tag = crate::Atom::from_str(env, "Tagged").unwrap().encode(env);
            let raw = env
                .0
                .bridge
                .make_tuple_raw(&[tag.raw, RawWord::small(1), RawWord::small(2)]);
            let term = Term { env, raw };

            let got =
                Deserializer::from(term).deserialize_tuple_struct("Tagged", usize::MAX, NoElements);
            assert_eq!(got, Err(Error::InvalidTuple));

            let variant = EnumDeserializer::new(EnumKind::Tuple, tag, &["Tagged"], term).unwrap();
            let got = VariantAccess::tuple_variant(variant, usize::MAX, NoElements);
            assert_eq!(got, Err(Error::InvalidTuple));
        });
    }

    #[test]
    fn variants_without_existing_atoms_round_trip_as_binary_tags() {
        #[derive(Debug, PartialEq, Serialize, Deserialize)]
        enum BinaryTagged {
            Lonely,
            Paired(i64, i64),
            Recorded { bin_tag_field: i64 },
        }

        with_serde_env(|env| {
            let unit = to_term(env, BinaryTagged::Lonely).unwrap();
            assert!(unit.is_binary(), "absent atom falls back to a binary tag");
            assert_eq!(
                from_term::<BinaryTagged>(unit).unwrap(),
                BinaryTagged::Lonely
            );

            let tuple = to_term(env, BinaryTagged::Paired(1, 2)).unwrap();
            assert!(tuple_elem(tuple, 0).unwrap().is_binary());
            assert_eq!(
                from_term::<BinaryTagged>(tuple).unwrap(),
                BinaryTagged::Paired(1, 2)
            );

            let record = BinaryTagged::Recorded { bin_tag_field: 3 };
            let term = to_term(env, &record).unwrap();
            assert!(term.map_get(atoms::__struct__()).unwrap().is_binary());
            assert_eq!(from_term::<BinaryTagged>(term).unwrap(), record);
        });
    }

    #[test]
    fn empty_tuple_variant_encodes_but_does_not_decode_like_rustler() {
        #[derive(Debug, Serialize, Deserialize)]
        enum WithEmpty {
            Empty(),
        }

        with_serde_env(|env| {
            let term = to_term(env, WithEmpty::Empty()).unwrap();
            assert_eq!(validate_tuple_len(term, None), Ok(1));
            // Rustler classifies a one-element tuple as no enum shape at all.
            assert_eq!(
                from_term::<WithEmpty>(term).err(),
                Some(Error::ExpectedEnum)
            );
        });
    }

    #[test]
    fn map_serializer_rejects_duplicate_encoded_keys_like_rustler() {
        struct DuplicateKeys;

        impl Serialize for DuplicateKeys {
            fn serialize<S: ser::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                use ser::SerializeMap as _;
                let mut map = s.serialize_map(Some(2))?;
                map.serialize_entry(&1_i64, &"first")?;
                map.serialize_entry(&1_i64, &"second")?;
                map.end()
            }
        }

        with_serde_env(|env| {
            // `enif_make_map_from_arrays` refuses duplicate keys, so Rustler
            // reports `InvalidMap` rather than keeping either value.
            assert_eq!(to_term(env, DuplicateKeys).err(), Some(Error::InvalidMap));
        });
    }

    #[test]
    fn a_plain_map_decoded_from_a_struct_leaves_out_the_struct_marker() {
        #[derive(Serialize)]
        #[serde(rename = "Elixir.PlainMapProbe")]
        struct PlainMapProbe {
            a: i64,
            b: i64,
        }

        with_serde_env(|env| {
            let term = to_term(env, PlainMapProbe { a: 1, b: 2 }).expect("struct encodes");
            assert_eq!(term.map_size().unwrap(), 3);
            // Rustler skips `__struct__` while collecting a map, so only the
            // fields remain, and a value type that cannot hold the name is fine.
            let entries: std::collections::BTreeMap<String, i64> =
                from_term(term).expect("a plain map decodes");
            assert_eq!(
                entries,
                [("a".to_owned(), 1), ("b".to_owned(), 2)]
                    .into_iter()
                    .collect()
            );
        });
    }

    #[test]
    fn struct_field_named_like_the_marker_keeps_the_struct_name() {
        #[derive(Serialize)]
        #[serde(rename = "Elixir.MarkerProbe")]
        struct MarkerProbe {
            #[serde(rename = "__struct__")]
            module: &'static str,
            x: i64,
        }

        with_serde_env(|env| {
            let term = to_term(
                env,
                MarkerProbe {
                    module: "Elixir.Other",
                    x: 3,
                },
            )
            .expect("struct encodes");
            // Rustler adds the marker after the fields, so it wins over a field
            // that encodes to the same key.
            let name = term.map_get(atoms::__struct__()).expect("marker present");
            assert_eq!(name.decode::<String>().unwrap(), "Elixir.MarkerProbe");
            assert_eq!(term.map_size().unwrap(), 2);
        });
    }

    #[test]
    fn struct_with_a_failed_field_does_not_complete() {
        struct ContinuesAfterFailure {
            next_field_refused: core::cell::Cell<bool>,
        }

        impl Serialize for ContinuesAfterFailure {
            fn serialize<S: ser::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                use ser::SerializeStruct as _;
                let mut st = s.serialize_struct("ContinuesAfterFailure", 2)?;
                let _ = st.serialize_field("dropped", &FailingValue);
                let next = st.serialize_field("kept", &2_i64);
                self.next_field_refused.set(next.is_err());
                st.end()
            }
        }

        struct EndsAfterFailure;

        impl Serialize for EndsAfterFailure {
            fn serialize<S: ser::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                use ser::SerializeStruct as _;
                let mut st = s.serialize_struct("EndsAfterFailure", 1)?;
                let _ = st.serialize_field("dropped", &FailingValue);
                st.end()
            }
        }

        with_serde_env(|env| {
            // Rustler leaves the failed field's key pending, so the struct
            // never completes; the shim reports that instead of panicking.
            let continues = ContinuesAfterFailure {
                next_field_refused: core::cell::Cell::new(false),
            };
            assert_eq!(to_term(env, &continues).err(), Some(Error::InvalidStruct));
            assert!(continues.next_field_refused.get());
            assert_eq!(
                to_term(env, EndsAfterFailure).err(),
                Some(Error::InvalidStruct)
            );
        });
    }

    #[test]
    fn two_fields_named_like_the_marker_are_duplicate_keys() {
        struct TwoMarkers;

        impl Serialize for TwoMarkers {
            fn serialize<S: ser::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                use ser::SerializeStruct as _;
                let mut st = s.serialize_struct("Elixir.TwoMarkers", 2)?;
                st.serialize_field("__struct__", "Elixir.A")?;
                st.serialize_field("__struct__", "Elixir.B")?;
                st.end()
            }
        }

        with_serde_env(|env| {
            assert_eq!(to_term(env, TwoMarkers).err(), Some(Error::InvalidStruct));
        });
    }

    #[test]
    fn map_with_a_key_but_no_value_does_not_complete() {
        struct KeyOnly;

        impl Serialize for KeyOnly {
            fn serialize<S: ser::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                use ser::SerializeMap as _;
                let mut map = s.serialize_map(Some(1))?;
                map.serialize_key(&1_i64)?;
                map.end()
            }
        }

        with_serde_env(|env| {
            assert_eq!(to_term(env, KeyOnly).err(), Some(Error::InvalidMap));
        });
    }

    #[test]
    fn struct_and_struct_variant_fields_named_ok_and_error_roundtrip_without_remapping() {
        #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
        struct Reply {
            ok: bool,
            error: String,
        }

        #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
        enum Envelope {
            Reply { ok: bool, error: String },
        }

        #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
        enum UnitChoice {
            Alpha,
            Beta,
        }

        with_serde_env(|env| {
            let reply = Reply {
                ok: true,
                error: "none".to_owned(),
            };
            let term = to_term(env, &reply).expect("serialize Reply");
            let decoded: Reply = from_term(term).expect("deserialize Reply");
            assert_eq!(decoded, reply);

            let env_val = Envelope::Reply {
                ok: false,
                error: "failed".to_owned(),
            };
            let env_term = to_term(env, &env_val).expect("serialize Envelope::Reply");
            let env_decoded: Envelope = from_term(env_term).expect("deserialize Envelope::Reply");
            assert_eq!(env_decoded, env_val);

            // Enum variants `:ok` / `:error` still map to `Result::Ok` / `Result::Err`.
            let ok_term = to_term(env, Result::<i64, String>::Ok(7)).expect("serialize Ok");
            assert_eq!(from_term::<Result<i64, String>>(ok_term), Ok(Ok(7)));
            let err_term =
                to_term(env, Result::<i64, String>::Err("boom".to_owned())).expect("serialize Err");
            assert_eq!(
                from_term::<Result<i64, String>>(err_term),
                Ok(Err("boom".to_owned()))
            );

            // Integer and float terms return ExpectedEnum, not InvalidVariantName.
            let int_term = to_term(env, 42_i64).expect("serialize int");
            assert_eq!(from_term::<UnitChoice>(int_term), Err(Error::ExpectedEnum));
            let float_term = to_term(env, 3.5_f64).expect("serialize float");
            assert_eq!(
                from_term::<UnitChoice>(float_term),
                Err(Error::ExpectedEnum)
            );
        });

        assert!(
            core::mem::size_of::<MapSerializer<'_>>() <= 256,
            "MapSerializer stack frame should use RawWordBuf<8> (actual {} B)",
            core::mem::size_of::<MapSerializer<'_>>()
        );
    }

    #[test]
    fn serde_term_decode_panics_on_an_invalid_conversion_like_rustler() {
        with_serde_env(|env| {
            let not_a_string = 7_i64.encode(env);
            let panic = std::panic::catch_unwind(core::panic::AssertUnwindSafe(|| {
                SerdeTerm::<String>::decode(not_a_string)
            }))
            .expect_err("a term that is not a `String` must panic, not return an error");
            assert_eq!(panic.downcast_ref::<&str>(), Some(&"invalid conversion"));

            // `from_term` keeps the error as a value.
            assert!(from_term::<String>(not_a_string).is_err());
        });
    }

    /// A unit struct whose serde name is one byte past the atom limit.
    struct LongNamed;

    fn long_name() -> &'static str {
        static NAME: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
        NAME.get_or_init(|| Box::leak("N".repeat(256).into_boxed_str()))
    }

    impl Serialize for LongNamed {
        fn serialize<S: ser::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            ser::SerializeStruct::end(s.serialize_struct(long_name(), 0)?)
        }
    }

    impl<'de> Deserialize<'de> for LongNamed {
        fn deserialize<D: de::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct Visit;
            impl<'de> de::Visitor<'de> for Visit {
                type Value = LongNamed;

                fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                    f.write_str("a long-named struct")
                }

                fn visit_map<A: de::MapAccess<'de>>(
                    self,
                    mut map: A,
                ) -> Result<LongNamed, A::Error> {
                    while map.next_key::<de::IgnoredAny>()?.is_some() {
                        map.next_value::<de::IgnoredAny>()?;
                    }
                    Ok(LongNamed)
                }
            }
            d.deserialize_struct(long_name(), &[], Visit)
        }
    }

    #[test]
    fn a_struct_name_past_the_atom_limit_is_refused_when_read_like_rustler() {
        with_serde_env(|env| {
            // Rustler writes such a name as a binary but cannot compare against it.
            let term = to_term(env, LongNamed).expect("the long name is written as a binary");
            let marker = crate::Atom::from_str(env, "__struct__")
                .expect("the marker atom")
                .encode(env);
            let name = term.map_get(marker).expect("the struct marker is a key");
            assert!(name.is_binary(), "the name is a binary, not an atom");
            assert_eq!(name.decode::<String>().ok().as_deref(), Some(long_name()));
            assert!(matches!(
                from_term::<LongNamed>(term),
                Err(Error::InvalidStructName)
            ));
        });
    }
    /// Serializes through `serialize_bytes`.
    struct RawBytes(Vec<u8>);

    impl Serialize for RawBytes {
        fn serialize<S: ser::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            s.serialize_bytes(&self.0)
        }
    }

    #[test]
    fn a_string_or_byte_string_over_the_binary_ceiling_is_an_error_not_a_placeholder() {
        use dreamvm_core_bif::BifErr;
        use dreamvm_core_bif::nif_rustler_bridge::MAX_NIF_BINARY_BYTES;
        let domain = CoreResourceDomain::with_bootstrap_atoms();
        let mut owner = RegionOwner::with_capacity(4096, 128);
        let (outcome, _) = owner
            .with_bif_ctx(|ctx| {
                run_core_nif(ctx, &domain, None, &[], |env, _| {
                    let too_big = "a".repeat(MAX_NIF_BINARY_BYTES + 1);
                    assert!(matches!(to_term(env, &too_big), Err(Error::BinaryRefused)));
                    assert!(matches!(
                        to_term(env, RawBytes(vec![0; MAX_NIF_BINARY_BYTES + 1])),
                        Err(Error::BinaryRefused)
                    ));
                    Ok(0_i64.encode(env))
                })
                .into_result()
                .map(|_| ())
            })
            .expect("bif context");
        // The refusal is recorded against the call, whatever the NIF returns.
        assert_eq!(outcome, Err(BifErr::SystemLimit));
    }
}
