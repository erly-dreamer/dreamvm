//! Rustler's call-scoped value codec contract.
//!
//! This module deliberately implements Rustler semantics directly instead of
//! blanket-forwarding DREAM's native codec. The two APIs differ at observable
//! edges such as float coercion, narrow-integer casts, and improper lists.

use std::collections::HashMap;
use std::hash::Hash;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use num_traits::ToPrimitive;

#[cfg(feature = "big_integer")]
use crate::BigInt;
use crate::types::Truthy;
use crate::{Atom, Binary, Env, ErlOption, Error, LocalPid, NifResult, Reference, Term};
use dreamvm_nif::BigInt as TermBigInt;
use dreamvm_term::{ReprView, Term as RawTerm};

/// Encode a Rust value into a term owned by `env`.
///
/// This is Rustler 0.37's exact public signature. Encoded terms are rooted in
/// DREAM's normal-call arena and therefore cannot outlive the supplied
/// [`Env`]. Generated normal `#[nif]` glue calls this trait for return values;
/// application implementations therefore work without macro type-name
/// recognition.
///
/// A transparent application type can delegate to an existing implementation:
///
/// ```no_run
/// use rustler::{Decoder, Encoder, Env, NifResult, Term};
///
/// struct UserId(i64);
///
/// impl Encoder for UserId {
///     fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
///         self.0.encode(env)
///     }
/// }
///
/// impl<'a> Decoder<'a> for UserId {
///     fn decode(term: Term<'a>) -> NifResult<Self> {
///         Ok(Self(term.decode()?))
///     }
/// }
/// ```
pub trait Encoder {
    /// Encode `self` into the call arena named by `env`.
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a>;
}

/// Decode a call-scoped term as a Rust value.
///
/// This is Rustler 0.37's exact public signature. A decoded borrow is bounded
/// by `'a`; an owned decoder may ignore that lifetime.
pub trait Decoder<'a>: Sized + 'a {
    /// Decode `term`, returning [`Error::BadArg`] when its BEAM shape does not
    /// match the requested value.
    ///
    /// # Errors
    ///
    /// Implementations return `Err(Error::BadArg)` when `term`'s runtime
    /// shape does not match `Self` (wrong tag, wrong arity, an integer out
    /// of the target's range, and so on). This mirrors Rustler's own
    /// `Decoder::decode` contract: a failed decode is always `BadArg`, never
    /// a raised exception.
    fn decode(term: Term<'a>) -> NifResult<Self>;
}

impl Encoder for Term<'_> {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        self.in_call_env(env)
    }
}

impl<'a> Decoder<'a> for Term<'a> {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        Ok(term)
    }
}

impl<T> Encoder for &T
where
    T: Encoder,
{
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        <T as Encoder>::encode(self, env)
    }
}

impl<T> Encoder for Box<T>
where
    T: Encoder,
{
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        self.as_ref().encode(env)
    }
}

impl<'a, T> Decoder<'a> for Box<T>
where
    T: Decoder<'a>,
{
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        term.decode().map(Box::new)
    }
}

#[inline]
fn known_atom(name: &'static str) -> Atom {
    Atom::from_name(name).expect("Rustler's built-in atom names are valid")
}

impl<T: Encoder> Encoder for Option<T> {
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        match self {
            Some(value) => value.encode(env),
            None => known_atom("nil").encode(env),
        }
    }
}

impl<'a, T: Decoder<'a>> Decoder<'a> for Option<T> {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        // This precedence is observable for `Option<Atom>`: the atom `nil`
        // successfully decodes as `Some(nil)` before the absence arm runs.
        if let Ok(value) = T::decode(term) {
            return Ok(Some(value));
        }
        match Atom::decode(term) {
            Ok(atom) if atom.as_str() == "nil" => Ok(None),
            _ => Err(Error::BadArg),
        }
    }
}

impl<T: Encoder, E: Encoder> Encoder for Result<T, E> {
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        match self {
            Ok(value) => (known_atom("ok"), value).encode(env),
            Err(error) => (known_atom("error"), error).encode(env),
        }
    }
}

impl<'a, T: Decoder<'a>, E: Decoder<'a>> Decoder<'a> for Result<T, E> {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        let (tag, value): (Atom, Term<'a>) = term.decode()?;
        match tag.as_str() {
            "ok" => Ok(Ok(value.decode()?)),
            "error" => Ok(Err(value.decode()?)),
            _ => Err(Error::BadArg),
        }
    }
}

impl<'a, K, V> Decoder<'a> for HashMap<K, V>
where
    K: Decoder<'a> + Eq + Hash,
    V: Decoder<'a>,
{
    fn decode(term: Term<'a>) -> NifResult<Self> {
        let env = term.get_env();
        let size = term.map_size()?;
        let mut decoded = HashMap::with_capacity(size);
        match term.raw().view() {
            ReprView::Map(map) => {
                for (key, value) in map.iter() {
                    decoded.insert(
                        K::decode(root(env, key.clone()))?,
                        V::decode(root(env, value.clone()))?,
                    );
                }
            }
            ReprView::HamtMap(map) => {
                for (key, value) in map.iter() {
                    decoded.insert(
                        K::decode(root(env, key.clone()))?,
                        V::decode(root(env, value.clone()))?,
                    );
                }
            }
            _ => return Err(Error::BadArg),
        }
        Ok(decoded)
    }
}

impl<K, V> Encoder for HashMap<K, V>
where
    K: Encoder + Eq + Hash,
    V: Encoder,
{
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        let (keys, values): (Vec<_>, Vec<_>) = self.iter().unzip();
        Term::map_from_arrays(env, &keys, &values)
            .expect("a Rust HashMap cannot contain duplicate exact keys")
    }
}

impl<'a, T: Decoder<'a>> Decoder<'a> for RangeInclusive<T> {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        let name: Atom = term.map_get(known_atom("__struct__"))?.decode()?;
        if name.as_str() != "Elixir.Range" {
            return Err(Error::BadArg);
        }
        let first = term.map_get(known_atom("first"))?.decode()?;
        let last = term.map_get(known_atom("last"))?.decode()?;
        if let Ok(step) = term.map_get(known_atom("step"))
            && step.decode::<i64>()? != 1
        {
            return Err(Error::BadArg);
        }
        Ok(first..=last)
    }
}

impl Encoder for Path {
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        self.as_os_str().to_str().encode(env)
    }
}

impl Encoder for PathBuf {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        self.as_path().encode(env)
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl<'a> Decoder<'a> for &'a Path {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        let binary = term.decode_as_binary().map_err(|_| Error::BadArg)?;
        let string = std::str::from_utf8(binary.as_slice()).map_err(|_| Error::BadArg)?;
        Ok(Path::new(string))
    }
}

impl<'a> Decoder<'a> for PathBuf {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        term.decode::<&str>().map(PathBuf::from)
    }
}

impl Encoder for Truthy {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        self.0.encode(env)
    }
}

impl<'a> Decoder<'a> for Truthy {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        Ok(Truthy(crate::types::atom::is_truthy(term)))
    }
}

impl<T: Encoder> Encoder for ErlOption<T> {
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        match self.as_ref() {
            Some(value) => value.encode(env),
            None => known_atom("undefined").encode(env),
        }
    }
}

impl<'a, T: Decoder<'a>> Decoder<'a> for ErlOption<T> {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        if let Ok(value) = T::decode(term) {
            return Ok(ErlOption::some(value));
        }
        match Atom::decode(term) {
            Ok(atom) if atom.as_str() == "undefined" => Ok(ErlOption::none()),
            _ => Err(Error::BadArg),
        }
    }
}

#[inline]
fn root<'a>(env: Env<'a>, raw: RawTerm) -> Term<'a> {
    assert_eq!(
        env.term_backend,
        crate::CallTermBackend::Legacy,
        "selected Rustler calls must not root owning RawTerm values"
    );
    Term::from_raw(env, raw)
}

#[inline]
fn root_selected<'a>(env: Env<'a>, term: crate::SelectedCallTerm) -> Term<'a> {
    assert_eq!(
        env.term_backend,
        crate::CallTermBackend::Selected,
        "legacy Rustler calls must not root selected call terms"
    );
    Term::from_selected(env, std::sync::Arc::new(term))
}

macro_rules! impl_base_integer {
    ($ty:ty, $to:ident) => {
        impl Encoder for $ty {
            #[inline]
            fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
                match env.term_backend {
                    crate::CallTermBackend::Legacy => {
                        root(env, RawTerm::bigint(TermBigInt::from(*self)))
                    }
                    crate::CallTermBackend::Selected => root_selected(
                        env,
                        crate::SelectedCallTerm::Integer(TermBigInt::from(*self)),
                    ),
                }
            }
        }

        impl<'a> Decoder<'a> for $ty {
            #[inline]
            fn decode(term: Term<'a>) -> NifResult<Self> {
                if let Some(selected) = term.selected() {
                    return match selected.as_ref() {
                        crate::SelectedCallTerm::Integer(value) => value.$to().ok_or(Error::BadArg),
                        crate::SelectedCallTerm::Bounded { document, node } => match document
                            .kind(*node)
                        {
                            Some(dreamvm_bif_traits::NifLoadTermNodeKind::Small(value)) => {
                                <$ty>::try_from(*value).map_err(|_| Error::BadArg)
                            }
                            Some(dreamvm_bif_traits::NifLoadTermNodeKind::BigInt {
                                sign,
                                limbs,
                            }) => {
                                let mut value = TermBigInt::from(0_u8);
                                let limbs = document.limbs(*limbs).ok_or(Error::BadArg)?;
                                for limb in limbs.iter().rev() {
                                    value = (value << 64) + TermBigInt::from(*limb);
                                }
                                if matches!(sign, dreamvm_bif_traits::NifLoadBigIntSign::Negative) {
                                    value = -value;
                                }
                                value.$to().ok_or(Error::BadArg)
                            }
                            _ => Err(Error::BadArg),
                        },
                        _ => Err(Error::BadArg),
                    };
                }
                match term.raw().view() {
                    ReprView::Int(value) => <$ty>::try_from(value).map_err(|_| Error::BadArg),
                    ReprView::BigInt(value) => value.$to().ok_or(Error::BadArg),
                    _ => Err(Error::BadArg),
                }
            }
        }
    };
}

impl_base_integer!(i32, to_i32);
impl_base_integer!(u32, to_u32);
impl_base_integer!(i64, to_i64);
impl_base_integer!(u64, to_u64);
impl_base_integer!(i128, to_i128);
impl_base_integer!(u128, to_u128);

macro_rules! impl_cast_integer {
    ($ty:ty, $wide:ty) => {
        impl Encoder for $ty {
            #[inline]
            fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
                (*self as $wide).encode(env)
            }
        }

        impl<'a> Decoder<'a> for $ty {
            #[inline]
            fn decode(term: Term<'a>) -> NifResult<Self> {
                <$wide>::decode(term).map(|value| value as $ty)
            }
        }
    };
}

// Rustler asks the C API for the wider type and then casts. These intentionally
// wrap values that fit the C width but not the narrower Rust target.
impl_cast_integer!(i8, i32);
impl_cast_integer!(u8, u32);
impl_cast_integer!(i16, i32);
impl_cast_integer!(u16, u32);
impl_cast_integer!(isize, i64);
impl_cast_integer!(usize, u64);

impl Encoder for f64 {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        if self.is_finite() {
            match env.term_backend {
                crate::CallTermBackend::Legacy => root(env, RawTerm::float(*self)),
                crate::CallTermBackend::Selected => {
                    root_selected(env, crate::SelectedCallTerm::Float(self.to_bits()))
                }
            }
        } else {
            env.make_badarg_term()
        }
    }
}

impl<'a> Decoder<'a> for f64 {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        if let Some(selected) = term.selected() {
            return match selected.as_ref() {
                crate::SelectedCallTerm::Float(bits) => Ok(f64::from_bits(*bits)),
                crate::SelectedCallTerm::Bounded { document, node } => match document.kind(*node) {
                    Some(dreamvm_bif_traits::NifLoadTermNodeKind::Float(bits)) => {
                        Ok(f64::from_bits(*bits))
                    }
                    _ => selected
                        .integer_value()
                        .and_then(|value| value.to_i64())
                        .map(|value| value as f64)
                        .ok_or(Error::BadArg),
                },
                _ => selected
                    .integer_value()
                    .and_then(|value| value.to_i64())
                    .map(|value| value as f64)
                    .ok_or(Error::BadArg),
            };
        }
        match term.raw().view() {
            ReprView::Float(value) => Ok(value),
            ReprView::Int(value) => Ok(value as f64),
            ReprView::BigInt(value) => value
                .to_i64()
                .map(|value| value as f64)
                .ok_or(Error::BadArg),
            _ => Err(Error::BadArg),
        }
    }
}

impl Encoder for f32 {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        f64::from(*self).encode(env)
    }
}

impl<'a> Decoder<'a> for f32 {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        let value = f64::decode(term)? as f32;
        if value.is_finite() {
            Ok(value)
        } else {
            Err(Error::BadArg)
        }
    }
}

impl Encoder for bool {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        let atom = erly_symbols::Atom::known(if *self { "true" } else { "false" });
        match env.term_backend {
            crate::CallTermBackend::Legacy => root(env, RawTerm::atom(atom)),
            crate::CallTermBackend::Selected => {
                root_selected(env, crate::SelectedCallTerm::Atom(atom))
            }
        }
    }
}

impl<'a> Decoder<'a> for bool {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        if let Some(selected) = term.selected() {
            return match selected.atom().map(erly_symbols::Atom::as_str) {
                Some("true") => Ok(true),
                Some("false") => Ok(false),
                _ => Err(Error::BadArg),
            };
        }
        match term.raw().view() {
            ReprView::Atom(atom) if atom.atom().as_str() == "true" => Ok(true),
            ReprView::Atom(atom) if atom.atom().as_str() == "false" => Ok(false),
            _ => Err(Error::BadArg),
        }
    }
}

impl Encoder for str {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        match env.term_backend {
            crate::CallTermBackend::Legacy => root(env, RawTerm::binary(self.as_bytes().to_vec())),
            crate::CallTermBackend::Selected => root_selected(
                env,
                crate::SelectedCallTerm::Binary(std::sync::Arc::from(self.as_bytes())),
            ),
        }
    }
}

impl Encoder for &str {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        (*self).encode(env)
    }
}

impl Encoder for String {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        self.as_str().encode(env)
    }
}

impl<'a> Decoder<'a> for &'a str {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        let bytes = if let Some(selected) = term.selected() {
            selected.binary_bytes().ok_or(Error::BadArg)?
        } else {
            term.raw().as_binary().ok_or(Error::BadArg)?
        };
        std::str::from_utf8(bytes).map_err(|_| Error::BadArg)
    }
}

impl<'a> Decoder<'a> for String {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        <&str>::decode(term).map(ToOwned::to_owned)
    }
}

impl<T> Encoder for Vec<T>
where
    T: Encoder,
{
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        self.as_slice().encode(env)
    }
}

impl<T> Encoder for [T]
where
    T: Encoder,
{
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        if matches!(env.term_backend, crate::CallTermBackend::Selected) {
            let heads = self
                .iter()
                .map(|value| {
                    std::sync::Arc::clone(
                        value
                            .encode(env)
                            .selected()
                            .expect("a selected encoder must return a selected document"),
                    )
                })
                .collect();
            return root_selected(
                env,
                crate::SelectedCallTerm::flat_list(
                    heads,
                    std::sync::Arc::new(crate::SelectedCallTerm::Nil),
                ),
            );
        }
        let mut list = RawTerm::nil();
        for value in self.iter().rev() {
            list = RawTerm::cons(value.encode(env).raw().clone(), list);
        }
        root(env, list)
    }
}

impl<T> Encoder for &[T]
where
    T: Encoder,
{
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        (*self).encode(env)
    }
}

impl<'a, T> Decoder<'a> for Vec<T>
where
    T: Decoder<'a>,
{
    fn decode(term: Term<'a>) -> NifResult<Self> {
        if term.selected().is_some() {
            let iter: crate::ListIterator<'a> = term.decode()?;
            return iter.map(T::decode).collect();
        }
        let env = term.get_env();
        let mut cursor = term.raw();
        if !matches!(cursor.view(), ReprView::Nil | ReprView::Cons(_, _)) {
            return Err(Error::BadArg);
        }

        let mut values = Vec::new();
        loop {
            match cursor.view() {
                ReprView::Nil => return Ok(values),
                ReprView::Cons(head, tail) => {
                    values.push(T::decode(root(env, head.clone()))?);
                    cursor = tail;
                }
                _ => panic!("list iterator found improper list"),
            }
        }
    }
}

impl Encoder for () {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        match env.term_backend {
            crate::CallTermBackend::Legacy => root(env, RawTerm::tuple(Vec::new())),
            crate::CallTermBackend::Selected => {
                root_selected(env, crate::SelectedCallTerm::Tuple(Vec::new()))
            }
        }
    }
}

impl<'a> Decoder<'a> for () {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        if let Some(selected) = term.selected() {
            return (selected.tuple_arity() == Some(0))
                .then_some(())
                .ok_or(Error::BadArg);
        }
        match term.raw().as_tuple() {
            Some([]) => Ok(()),
            _ => Err(Error::BadArg),
        }
    }
}

macro_rules! impl_tuple {
    ($len:literal; $($ty:ident $index:tt),+) => {
        impl<$($ty: Encoder),+> Encoder for ($($ty,)+) {
            fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
                match env.term_backend {
                    crate::CallTermBackend::Legacy => root(
                        env,
                        RawTerm::tuple(vec![$(self.$index.encode(env).raw().clone()),+]),
                    ),
                    crate::CallTermBackend::Selected => {
                        let fields = vec![$(
                            std::sync::Arc::clone(
                                self.$index
                                    .encode(env)
                                    .selected()
                                    .expect("selected tuple field must use the selected call backend"),
                            ),
                        )+];
                        root_selected(env, crate::SelectedCallTerm::Tuple(fields))
                    }
                }
            }
        }

        impl<'a, $($ty: Decoder<'a>),+> Decoder<'a> for ($($ty,)+) {
            fn decode(term: Term<'a>) -> NifResult<Self> {
                if let Some(selected) = term.selected() {
                    if selected.tuple_arity() != Some($len) {
                        return Err(Error::BadArg);
                    }
                    let env = term.get_env();
                    return Ok(($($ty::decode(Term::from_selected(
                        env,
                        selected.tuple_field($index).ok_or(Error::BadArg)?,
                    ))?,)+));
                }
                let values = term.raw().as_tuple().ok_or(Error::BadArg)?;
                if values.len() != $len {
                    return Err(Error::BadArg);
                }
                let env = term.get_env();
                Ok(($($ty::decode(root(env, values[$index].clone()))?,)+))
            }
        }
    };
}

impl_tuple!(1; A 0);
impl_tuple!(2; A 0, B 1);
impl_tuple!(3; A 0, B 1, C 2);
impl_tuple!(4; A 0, B 1, C 2, D 3);
impl_tuple!(5; A 0, B 1, C 2, D 3, E 4);
impl_tuple!(6; A 0, B 1, C 2, D 3, E 4, F 5);
impl_tuple!(7; A 0, B 1, C 2, D 3, E 4, F 5, G 6);

impl Encoder for Atom {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        match env.term_backend {
            crate::CallTermBackend::Legacy => {
                let admitted = env
                    .intern_atom(self.as_str())
                    .expect("Rustler Atom encoding exceeded this DREAM VM's atom capacity");
                root(env, admitted)
            }
            crate::CallTermBackend::Selected => {
                let admitted = env
                    .intern_atom_identity(&self.0)
                    .expect("Rustler Atom encoding exceeded this DREAM VM's atom capacity");
                root_selected(env, crate::SelectedCallTerm::Atom(admitted))
            }
        }
    }
}

impl<'a> Decoder<'a> for Atom {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        if let Some(selected) = term.selected() {
            return selected.atom().cloned().map(Atom).ok_or(Error::BadArg);
        }
        match term.raw().view() {
            ReprView::Atom(atom) => Ok(Atom(atom.atom().clone())),
            _ => Err(Error::BadArg),
        }
    }
}

impl Encoder for Binary<'_> {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        self.to_term(env)
    }
}

impl<'a> Decoder<'a> for Binary<'a> {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        Binary::from_term(term)
    }
}

impl Encoder for LocalPid {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        assert!(
            self.belongs_to(&env.local_pid_domain()),
            "cannot encode a LocalPid in a different DREAM VM"
        );
        match env.term_backend {
            crate::CallTermBackend::Legacy => root(env, RawTerm::pid(self.0.clone())),
            crate::CallTermBackend::Selected => {
                root_selected(env, crate::SelectedCallTerm::Pid(self.0.clone()))
            }
        }
    }
}

impl<'a> Decoder<'a> for LocalPid {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        if let Some(selected) = term.selected() {
            return term
                .get_env()
                .canonical_local_pid(selected.pid().ok_or(Error::BadArg)?)
                .map(|pid| LocalPid::bound(pid, term.get_env().local_pid_domain()))
                .ok_or(Error::BadArg);
        }
        match term.raw().view() {
            ReprView::Pid(pid) => term
                .get_env()
                .canonical_local_pid(pid)
                .map(|pid| LocalPid::bound(pid, term.get_env().local_pid_domain()))
                .ok_or(Error::BadArg),
            _ => Err(Error::BadArg),
        }
    }
}

impl Encoder for Reference<'_> {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        self.0.encode(env)
    }
}

impl<'a> Decoder<'a> for Reference<'a> {
    #[inline]
    fn decode(term: Term<'a>) -> NifResult<Self> {
        term.try_into()
    }
}

#[cfg(feature = "big_integer")]
impl Encoder for BigInt {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        match env.term_backend {
            crate::CallTermBackend::Legacy => root(env, RawTerm::bigint(self.clone())),
            crate::CallTermBackend::Selected => root_selected(
                env,
                crate::SelectedCallTerm::Integer(TermBigInt::from(self.clone())),
            ),
        }
    }
}

#[cfg(feature = "big_integer")]
impl<'a> Decoder<'a> for BigInt {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        if let Some(selected) = term.selected() {
            return selected.integer_value().ok_or(Error::BadArg);
        }
        match term.raw().view() {
            ReprView::Int(value) => Ok(BigInt::from(value)),
            ReprView::BigInt(value) => Ok(value.clone()),
            _ => Err(Error::BadArg),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::any::Any;
    use std::marker::PhantomData;
    use std::panic::{self, AssertUnwindSafe};

    use super::*;
    use crate::MapIterator;

    struct TestTimeslice;

    impl crate::TimesliceCapability for TestTimeslice {
        fn consume_timeslice(&self, _percent: i32) -> bool {
            false
        }
    }

    fn with_env<R>(body: impl for<'a> FnOnce(Env<'a>) -> R) -> R {
        crate::call_arena::with_call_scope_and::<_, crate::CallTerm, _>(
            &TestTimeslice,
            |capability, scope, _| {
                body(Env {
                    timeslice: capability,
                    registration: None,
                    reference: None,
                    vm: None,
                    process: None,
                    send: None,
                    resource_binary_domain: None,
                    scope: Some(scope),
                    term_backend: crate::CallTermBackend::Legacy,
                    process_caller: false,
                    call_id: PhantomData,
                })
            },
        )
        .body
    }

    struct TestProcess {
        identity_domain: dreamvm_term::VmIdentityDomain,
        domain: dreamvm_bif_traits::LocalPidDomain,
    }

    static TEST_PROCESS: std::sync::LazyLock<TestProcess> = std::sync::LazyLock::new(|| {
        let identity_domain = dreamvm_term::VmIdentityDomain::new();
        TestProcess {
            domain: dreamvm_bif_traits::LocalPidDomain::from_vm_domain(identity_domain.clone()),
            identity_domain,
        }
    });

    impl crate::ReferenceCapability for TestProcess {
        fn make_ref(&self) -> dreamvm_term::Ref {
            static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
            let counter = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let words = dreamvm_term::ref_counter_words(counter);
            self.identity_domain
                .mint_ref(words)
                .expect("test reference")
        }
    }

    impl crate::ProcessCapability for TestProcess {
        fn pid(&self) -> dreamvm_term::Pid {
            panic!("the codec test process does not expose a caller pid")
        }

        fn local_pid_domain(&self) -> dreamvm_bif_traits::LocalPidDomain {
            self.domain.clone()
        }

        fn whereis(&self, name: &erly_symbols::Atom) -> Option<dreamvm_term::Pid> {
            let id = match name.as_str() {
                "registered" => 70,
                "dead_registered" => 71,
                _ => return None,
            };
            self.identity_domain.mint_pid(id, 0).ok()
        }

        fn intern_atom(&self, name: &str) -> Result<RawTerm, ()> {
            erly_symbols::Atom::from_utf8(name.as_bytes())
                .map(RawTerm::atom)
                .map_err(|_| ())
        }

        fn intern_atom_latin1(&self, _bytes: &[u8]) -> Result<erly_symbols::Atom, ()> {
            panic!("the codec test process does not expose atom interning")
        }

        fn existing_atom_latin1(&self, _bytes: &[u8]) -> Option<erly_symbols::Atom> {
            panic!("the codec test process does not expose atom lookup")
        }

        fn canonical_local_pid(&self, pid: &dreamvm_term::Pid) -> Option<dreamvm_term::Pid> {
            self.domain.contains(pid).then(|| pid.clone())
        }

        fn is_process_alive(&self, pid: &dreamvm_term::Pid) -> bool {
            pid.id() != 71
        }
    }

    impl crate::SendCapability for TestProcess {
        fn local_pid_domain(&self) -> dreamvm_bif_traits::LocalPidDomain {
            self.domain.clone()
        }

        fn nif_send(&self, target: &dreamvm_term::Pid, _msg: RawTerm) -> bool {
            target.id() != 71
        }
    }

    fn with_process_env<R>(body: impl for<'a> FnOnce(Env<'a>) -> R) -> R {
        crate::call_arena::with_call_scope_and::<_, crate::CallTerm, _>(
            &TestTimeslice,
            |capability, scope, _| {
                body(Env {
                    timeslice: capability,
                    registration: None,
                    reference: None,
                    vm: None,
                    process: Some(&*TEST_PROCESS),
                    send: Some(&*TEST_PROCESS),
                    resource_binary_domain: None,
                    scope: Some(scope),
                    term_backend: crate::CallTermBackend::Legacy,
                    process_caller: true,
                    call_id: PhantomData,
                })
            },
        )
        .body
    }

    fn panic_message(payload: &(dyn Any + Send)) -> Option<&str> {
        payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
    }

    trait NifResultTestExt<T> {
        fn expect_ok(self) -> T;
    }

    impl<T> NifResultTestExt<T> for NifResult<T> {
        fn expect_ok(self) -> T {
            match self {
                Ok(value) => value,
                Err(_) => panic!("expected successful Rustler codec result"),
            }
        }
    }

    #[test]
    fn encoder_is_dyn_compatible_but_the_sized_box_impl_is_separate() {
        fn accepts_dyn(_value: &dyn Encoder) {}
        fn assert_encoder<T: Encoder>() {}

        assert_encoder::<Box<i64>>();
        let dynamic: Box<dyn Encoder> = Box::new(7_i64);
        accepts_dyn(dynamic.as_ref());
    }

    #[test]
    fn upstream_trait_signatures_are_object_safe() {
        fn encode_dynamic<'a>(value: &dyn Encoder, env: Env<'a>) -> Term<'a> {
            value.encode(env)
        }

        let _ = encode_dynamic;
    }

    #[test]
    fn application_code_can_define_a_transparent_codec() {
        #[derive(Debug, PartialEq, Eq)]
        struct UserId(i64);

        impl Encoder for UserId {
            fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
                self.0.encode(env)
            }
        }

        impl<'a> Decoder<'a> for UserId {
            fn decode(term: Term<'a>) -> NifResult<Self> {
                Ok(Self(term.decode()?))
            }
        }

        with_env(|env| {
            let value = UserId(42);
            assert_eq!(value.encode(env).decode::<UserId>().expect_ok(), value);
        });
    }

    #[test]
    fn dynamic_encoder_and_sized_box_encode_through_the_call_env() {
        with_env(|env| {
            let dynamic: Box<dyn Encoder> = Box::new(41_i64);
            assert_eq!(dynamic.as_ref().encode(env).decode::<i64>().expect_ok(), 41);

            let concrete = Box::new(42_i64);
            assert_eq!(concrete.encode(env).decode::<i64>().expect_ok(), 42);
        });
    }

    #[test]
    fn integer_codecs_keep_rustlers_wide_then_cast_edges() {
        with_env(|env| {
            assert_eq!(root(env, RawTerm::int(256)).decode::<i8>().expect_ok(), 0);
            assert_eq!(root(env, RawTerm::int(256)).decode::<u8>().expect_ok(), 0);
            assert!(matches!(
                root(env, RawTerm::bigint(TermBigInt::from(i64::MAX) + 1)).decode::<i32>(),
                Err(Error::BadArg)
            ));
            assert_eq!(
                u128::MAX.encode(env).decode::<u128>().expect_ok(),
                u128::MAX
            );
            assert_eq!(
                i128::MIN.encode(env).decode::<i128>().expect_ok(),
                i128::MIN
            );
        });
    }

    #[test]
    fn float_codecs_match_rustlers_integer_fallback_and_f32_finite_guard() {
        with_env(|env| {
            assert_eq!(
                root(env, RawTerm::int(42)).decode::<f64>().expect_ok(),
                42.0
            );
            assert!(matches!(
                root(env, RawTerm::bigint(TermBigInt::from(i64::MAX) + 1)).decode::<f64>(),
                Err(Error::BadArg)
            ));
            assert!(matches!(
                root(env, RawTerm::float(f64::MAX)).decode::<f32>(),
                Err(Error::BadArg)
            ));
            assert!(matches!(
                root(env, RawTerm::float(f64::INFINITY)).decode::<f32>(),
                Err(Error::BadArg)
            ));
        });
    }

    #[test]
    fn bool_and_string_codecs_accept_only_their_rustler_shapes() {
        with_env(|env| {
            assert!(true.encode(env).decode::<bool>().expect_ok());
            assert!(!false.encode(env).decode::<bool>().expect_ok());
        });

        with_process_env(|env| {
            assert!(matches!(
                Atom::from_name("truthy")
                    .unwrap()
                    .encode(env)
                    .decode::<bool>(),
                Err(Error::BadArg)
            ));

            let text = String::from("beam ↔ rust");
            assert_eq!(text.encode(env).decode::<String>().expect_ok(), text);
            assert!(matches!(
                root(env, RawTerm::binary(vec![0xff])).decode::<String>(),
                Err(Error::BadArg)
            ));
        });
    }

    #[test]
    fn list_and_tuple_codecs_round_trip_and_reject_wrong_shapes() {
        with_process_env(|env| {
            let values = vec![1_i64, 2, 3];
            assert_eq!(values.encode(env).decode::<Vec<i64>>().expect_ok(), values);
            assert_eq!(
                (1_i64, true, "ok")
                    .encode(env)
                    .decode::<(i64, bool, &str)>()
                    .expect_ok(),
                (1_i64, true, "ok")
            );
            assert_eq!(().encode(env).decode::<()>().expect_ok(), ());
            assert!(matches!(
                (1_i64, 2_i64).encode(env).decode::<(i64,)>(),
                Err(Error::BadArg)
            ));
            assert!(matches!(
                root(env, RawTerm::int(1)).decode::<Vec<i64>>(),
                Err(Error::BadArg)
            ));
        });
    }

    #[test]
    fn improper_list_decode_keeps_rustlers_panic_boundary_contract() {
        with_env(|env| {
            let improper = root(env, RawTerm::cons(RawTerm::int(1), RawTerm::int(2)));
            let panic = panic::catch_unwind(AssertUnwindSafe(|| {
                let _ = improper.decode::<Vec<i64>>();
            }))
            .expect_err("an improper Rustler list must panic");
            assert_eq!(
                panic_message(panic.as_ref()),
                Some("list iterator found improper list")
            );
        });
    }

    #[test]
    fn rustler_wrapper_codecs_round_trip() {
        with_process_env(|env| {
            let atom = Atom::from_name("ready").unwrap();
            assert_eq!(atom.encode(env).decode::<Atom>().expect_ok(), atom);

            let binary =
                Binary::from_term(root(env, RawTerm::binary(b"hello".to_vec()))).expect_ok();
            assert_eq!(
                binary
                    .encode(env)
                    .decode::<Binary<'_>>()
                    .expect_ok()
                    .as_slice(),
                b"hello"
            );

            let node = erly_symbols::Atom::from_utf8(b"dream@localhost").unwrap();
            let pid = LocalPid::bound(
                TEST_PROCESS
                    .identity_domain
                    .mint_pid(7, 8)
                    .expect("local codec pid"),
                env.local_pid_domain(),
            );
            assert_eq!(pid.encode(env).decode::<LocalPid>().expect_ok(), pid);

            let reference_term = root(
                env,
                RawTerm::reference(dreamvm_term::Ref::external(
                    erly_symbols::Ref::new(node, 9, &[1, 2, 3]).unwrap(),
                )),
            );
            let reference = Reference::try_from(reference_term).expect_ok();
            assert!(reference.encode(env).decode::<Reference<'_>>().expect_ok() == reference);

            let made = env.make_ref();
            let copied = made;
            let in_env = copied.in_env(env);
            assert_eq!(Term::from(in_env), *made);
            assert!(made.is_ref());
            assert_ne!(Term::from(made), Term::from(env.make_ref()));
        });
    }

    #[test]
    fn whereis_pid_matches_rustlers_direct_and_registered_name_edges() {
        with_process_env(|env| {
            let node = erly_symbols::Atom::known("dream@localhost");
            let domain = env.local_pid_domain();
            let live = LocalPid::bound(
                TEST_PROCESS
                    .identity_domain
                    .mint_pid(70, 0)
                    .expect("live local pid"),
                domain.clone(),
            );
            let dead = LocalPid::bound(
                TEST_PROCESS
                    .identity_domain
                    .mint_pid(71, 0)
                    .expect("dead local pid"),
                domain.clone(),
            );

            assert_eq!(env.whereis_pid(live.clone()), Some(live));
            assert_eq!(env.whereis_pid(dead.clone()), Some(dead));
            assert_eq!(
                env.whereis_pid(Atom::from_name("registered").unwrap()),
                Some(LocalPid::bound(
                    TEST_PROCESS
                        .identity_domain
                        .mint_pid(70, 0)
                        .expect("registered local pid"),
                    domain,
                ))
            );
            assert_eq!(
                env.whereis_pid(Atom::from_name("dead_registered").unwrap()),
                None
            );
            assert_eq!(
                env.whereis_pid(Atom::from_name("unregistered").unwrap()),
                None
            );
            assert_eq!(env.whereis_pid(42_i64), None);

            let port = root(
                env,
                RawTerm::port(dreamvm_term::Port::external(erly_symbols::Port::new(
                    node.clone(),
                    9,
                    0,
                ))),
            );
            assert_eq!(env.whereis_pid(port), None);

            let remote = root(
                env,
                RawTerm::pid(dreamvm_term::Pid::external(erly_symbols::Pid::new(
                    erly_symbols::Atom::known("remote@invalid"),
                    0,
                    0,
                    0,
                ))),
            );
            assert!(panic::catch_unwind(AssertUnwindSafe(|| env.whereis_pid(remote))).is_err());
        });
    }

    #[test]
    fn normal_env_send_reports_delivery_and_rejects_foreign_local_pids() {
        fn assert_send_error_traits<T: Clone + Copy + std::fmt::Debug>() {}
        assert_send_error_traits::<crate::env::SendError>();

        with_process_env(|env| {
            let live = LocalPid::bound(
                TEST_PROCESS
                    .identity_domain
                    .mint_pid(70, 0)
                    .expect("live local pid"),
                env.local_pid_domain(),
            );
            let dead = LocalPid::bound(
                TEST_PROCESS
                    .identity_domain
                    .mint_pid(71, 0)
                    .expect("dead local pid"),
                env.local_pid_domain(),
            );
            assert!(
                env.send(&live, (Atom::from_name("hello").unwrap(), 42_i64))
                    .is_ok()
            );
            assert!(env.send(&dead, 42_i64).is_err());

            let foreign = LocalPid::bound(
                dreamvm_term::VmIdentityDomain::new()
                    .mint_pid(70, 0)
                    .expect("foreign local pid"),
                dreamvm_bif_traits::LocalPidDomain::new(),
            );
            assert_ne!(foreign, live);
            assert!(!env.is_process_alive(foreign.clone()));
            assert!(env.send(&foreign, 42_i64).is_err());
            let panic = panic::catch_unwind(AssertUnwindSafe(|| foreign.encode(env)));
            assert!(panic.is_err(), "foreign LocalPid encoding must fail loudly");
        });
    }

    #[cfg(feature = "big_integer")]
    #[test]
    fn feature_gated_bigint_codec_round_trips() {
        with_env(|env| {
            let big = BigInt::from(u128::MAX);
            assert_eq!(big.encode(env).decode::<BigInt>().expect_ok(), big);
        });
    }

    #[test]
    fn term_encoder_rebrands_only_inside_the_same_call_scope() {
        with_env(|env| {
            let term = 42_i64.encode(env);
            assert_eq!(term.encode(env).decode::<i64>().expect_ok(), 42);
            let decoded = term.decode::<Term<'_>>().expect_ok();
            assert_eq!(decoded.raw(), term.raw());
        });
    }

    #[test]
    fn option_result_truthy_and_erl_option_match_rustler_precedence() {
        with_process_env(|env| {
            let nil = known_atom("nil").encode(env);
            assert!(nil.decode::<Option<i64>>().expect_ok().is_none());
            assert_eq!(
                nil.decode::<Option<Atom>>()
                    .expect_ok()
                    .expect("Atom decodes before the nil arm")
                    .as_str(),
                "nil"
            );

            let ok: Result<i64, String> = Ok(7);
            let error: Result<i64, String> = Err("broken".to_owned());
            assert_eq!(
                ok.encode(env).decode::<Result<i64, String>>().expect_ok(),
                ok
            );
            assert_eq!(
                error
                    .encode(env)
                    .decode::<Result<i64, String>>()
                    .expect_ok(),
                error
            );
            assert!(matches!(
                (known_atom("other"), 1_i64)
                    .encode(env)
                    .decode::<Result<i64, i64>>(),
                Err(Error::BadArg)
            ));

            assert!(!nil.decode::<Truthy>().expect_ok().0);
            assert!(!false.encode(env).decode::<Truthy>().expect_ok().0);
            assert!(0_i64.encode(env).decode::<Truthy>().expect_ok().0);
            assert!(
                !nil.decode::<Truthy>()
                    .expect_ok()
                    .encode(env)
                    .decode::<bool>()
                    .expect_ok()
            );

            let undefined = known_atom("undefined").encode(env);
            assert!(undefined.decode::<ErlOption<i64>>().expect_ok().is_none());
            let decoded_undefined = undefined.decode::<ErlOption<Atom>>().expect_ok();
            assert_eq!(
                AsRef::<Option<Atom>>::as_ref(&decoded_undefined)
                    .as_ref()
                    .expect("Atom decodes before the undefined arm")
                    .as_str(),
                "undefined"
            );
            assert_eq!(
                ErlOption::some(9_i64)
                    .encode(env)
                    .decode::<i64>()
                    .expect_ok(),
                9
            );
        });
    }

    #[test]
    fn map_codecs_and_helpers_preserve_values_and_reject_exact_duplicates() {
        with_env(|env| {
            let source = HashMap::from([(1_i64, "one".to_owned()), (2, "two".to_owned())]);
            let term = source.encode(env);
            assert_eq!(term.decode::<HashMap<i64, String>>().expect_ok(), source);
            assert_eq!(term.map_size().expect_ok(), 2);
            assert_eq!(
                term.map_get(1_i64)
                    .expect_ok()
                    .decode::<String>()
                    .expect_ok(),
                "one"
            );

            let changed = term.map_put(3_i64, "three").expect_ok();
            assert_eq!(changed.map_size().expect_ok(), 3);
            let changed = changed.map_update(2_i64, "TWO").expect_ok();
            assert_eq!(
                changed
                    .map_get(2_i64)
                    .expect_ok()
                    .decode::<String>()
                    .expect_ok(),
                "TWO"
            );
            assert!(matches!(
                changed.map_update(99_i64, "missing"),
                Err(Error::BadArg)
            ));
            let changed = changed.map_remove(1_i64).expect_ok();
            assert_eq!(changed.map_size().expect_ok(), 2);
            assert!(matches!(changed.map_get(1_i64), Err(Error::BadArg)));
            assert_eq!(changed.map_remove(99_i64).expect_ok().raw(), changed.raw());

            assert_eq!(Term::map_new(env).map_size().expect_ok(), 0);
            assert_eq!(crate::types::map::map_new(env).map_size().expect_ok(), 0);
            let arrays = Term::map_from_arrays(env, &[1_i64, 2], &[10_i64, 20]).expect_ok();
            assert_eq!(
                arrays
                    .map_get(2_i64)
                    .expect_ok()
                    .decode::<i64>()
                    .expect_ok(),
                20
            );
            let pairs = Term::map_from_pairs(env, &[(1_i64, 10_i64), (2, 20)]).expect_ok();
            assert_eq!(pairs.raw(), arrays.raw());

            let keys = [1_i64.encode(env), 2_i64.encode(env)];
            let values = [10_i64.encode(env), 20_i64.encode(env)];
            let term_arrays = Term::map_from_term_arrays(env, &keys, &values).expect_ok();
            assert_eq!(term_arrays.raw(), arrays.raw());

            assert!(matches!(
                Term::map_from_arrays(env, &[1_i64, 1], &[10_i64, 20]),
                Err(Error::BadArg)
            ));
            assert!(matches!(
                Term::map_from_pairs(env, &[(1_i64, 10_i64), (1, 20)]),
                Err(Error::BadArg)
            ));
            let duplicate_terms = [1_i64.encode(env), 1_i64.encode(env)];
            assert!(matches!(
                Term::map_from_term_arrays(env, &duplicate_terms, &values),
                Err(Error::BadArg)
            ));
            assert!(matches!(
                Term::map_from_arrays(env, &[1_i64], &[10_i64, 20]),
                Err(Error::BadArg)
            ));
        });
    }

    #[test]
    fn map_iterator_preserves_double_ended_cursor_laws_for_both_map_reprs() {
        with_env(|env| {
            assert!(MapIterator::new(1_i64.encode(env)).is_none());
            assert!(matches!(
                <MapIterator<'_> as Decoder<'_>>::decode(1_i64.encode(env)),
                Err(Error::BadArg)
            ));

            for size in 0_i64..=5 {
                let map = Term::map_from_pairs(
                    env,
                    &(0..size).map(|key| (key, key * 10)).collect::<Vec<_>>(),
                )
                .expect_ok();
                let forward = MapIterator::new(map)
                    .unwrap()
                    .map(|(key, value)| {
                        (
                            key.decode::<i64>().expect_ok(),
                            value.decode::<i64>().expect_ok(),
                        )
                    })
                    .collect::<Vec<_>>();
                let reverse = crate::types::map::MapIterator::new(map)
                    .unwrap()
                    .rev()
                    .map(|(key, value)| {
                        (
                            key.decode::<i64>().expect_ok(),
                            value.decode::<i64>().expect_ok(),
                        )
                    })
                    .collect::<Vec<_>>();
                assert_eq!(reverse, forward.iter().rev().copied().collect::<Vec<_>>());

                let steps = usize::try_from(size).unwrap() + 2;
                for schedule in 0..(1_usize << steps) {
                    let mut expected = std::collections::VecDeque::from(forward.clone());
                    let mut iterator = MapIterator::new(map).unwrap();
                    for step in 0..steps {
                        let from_back = schedule & (1 << step) != 0;
                        let actual = if from_back {
                            iterator.next_back()
                        } else {
                            iterator.next()
                        }
                        .map(|(key, value)| {
                            (
                                key.decode::<i64>().expect_ok(),
                                value.decode::<i64>().expect_ok(),
                            )
                        });
                        let wanted = if from_back {
                            expected.pop_back()
                        } else {
                            expected.pop_front()
                        };
                        assert_eq!(actual, wanted, "size={size}, schedule={schedule:b}");
                    }
                    assert!(iterator.next().is_none());
                    assert!(iterator.next_back().is_none());
                }
            }

            for size in [32_i64, 33] {
                let map = Term::map_from_pairs(
                    env,
                    &(0..size).map(|key| (key, key * 10)).collect::<Vec<_>>(),
                )
                .expect_ok();
                let expected_size = usize::try_from(size).unwrap();
                assert_eq!(MapIterator::new(map).unwrap().count(), expected_size);
                assert_eq!(MapIterator::new(map).unwrap().rev().count(), expected_size);
                assert_eq!(matches!(map.raw().view(), ReprView::HamtMap(_)), size == 33);
            }
        });
    }

    #[test]
    fn range_and_path_codecs_keep_rustlers_asymmetric_edges() {
        with_process_env(|env| {
            let keys = [
                known_atom("__struct__").encode(env),
                known_atom("first").encode(env),
                known_atom("last").encode(env),
                known_atom("step").encode(env),
            ];
            let values = [
                known_atom("Elixir.Range").encode(env),
                2_i64.encode(env),
                5_i64.encode(env),
                1_i64.encode(env),
            ];
            let range = Term::map_from_term_arrays(env, &keys, &values).expect_ok();
            assert_eq!(range.decode::<RangeInclusive<i64>>().expect_ok(), 2..=5);

            let descending_values = [
                known_atom("Elixir.Range").encode(env),
                5_i64.encode(env),
                2_i64.encode(env),
                (-1_i64).encode(env),
            ];
            let descending = Term::map_from_term_arrays(env, &keys, &descending_values).expect_ok();
            assert!(matches!(
                descending.decode::<RangeInclusive<i64>>(),
                Err(Error::BadArg)
            ));

            let binary_tail_iolist = root(
                env,
                RawTerm::cons(
                    RawTerm::binary(b"tmp".to_vec()),
                    RawTerm::binary(b"/file".to_vec()),
                ),
            );
            assert_eq!(
                binary_tail_iolist.decode::<&Path>().expect_ok().to_str(),
                Some("tmp/file")
            );
            assert!(matches!(
                binary_tail_iolist.decode::<PathBuf>(),
                Err(Error::BadArg)
            ));
            assert_eq!(
                PathBuf::from("tmp/file")
                    .encode(env)
                    .decode::<PathBuf>()
                    .expect_ok(),
                PathBuf::from("tmp/file")
            );

            #[cfg(unix)]
            {
                use std::ffi::OsString;
                use std::os::unix::ffi::OsStringExt;

                let non_utf8 = PathBuf::from(OsString::from_vec(vec![0xff]));
                assert_eq!(
                    non_utf8.encode(env).decode::<Atom>().expect_ok().as_str(),
                    "nil"
                );
            }
        });
    }

    #[test]
    fn list_tuple_binary_and_dynamic_helpers_stay_inside_the_call_arena() {
        with_env(|env| {
            let list = vec![1_i64, 2, 3].encode(env);
            assert_eq!(list.list_length().expect_ok(), 3);
            let (head, tail) = list.list_get_cell().expect_ok();
            assert_eq!(head.decode::<i64>().expect_ok(), 1);
            assert_eq!(tail.decode::<Vec<i64>>().expect_ok(), vec![2, 3]);
            assert_eq!(
                list.list_reverse()
                    .expect_ok()
                    .decode::<Vec<i64>>()
                    .expect_ok(),
                vec![3, 2, 1]
            );
            assert_eq!(
                list.list_prepend(0_i64).decode::<Vec<i64>>().expect_ok(),
                vec![0, 1, 2, 3]
            );
            assert!(Term::list_new_empty(env).is_empty_list());
            assert_eq!(
                list.into_list_iterator()
                    .expect_ok()
                    .map(|term| term.decode::<i64>().expect_ok())
                    .collect::<Vec<_>>(),
                vec![1, 2, 3]
            );

            let improper = root(env, RawTerm::cons(RawTerm::int(1), RawTerm::int(2)));
            assert!(improper.is_list());
            assert!(matches!(improper.list_length(), Err(Error::BadArg)));
            let mut iterator = improper.into_list_iterator().expect_ok();
            assert_eq!(iterator.next().unwrap().decode::<i64>().expect_ok(), 1);
            let panic = panic::catch_unwind(AssertUnwindSafe(|| iterator.next()))
                .expect_err("an improper ListIterator tail must panic");
            assert_eq!(
                panic_message(panic.as_ref()),
                Some("list iterator found improper list")
            );

            let tuple = (1_i64, "two").encode(env);
            let parts = crate::types::tuple::get_tuple(tuple).expect_ok();
            assert_eq!(parts[0].decode::<i64>().expect_ok(), 1);
            assert_eq!(parts[1].decode::<String>().expect_ok(), "two");
            assert_eq!(
                crate::types::tuple::make_tuple(env, &parts).raw(),
                tuple.raw()
            );

            let iolist = root(
                env,
                RawTerm::cons(
                    RawTerm::binary(b"ab".to_vec()),
                    RawTerm::cons(RawTerm::int(99), RawTerm::binary(b"de".to_vec())),
                ),
            );
            let flattened = Binary::from_iolist(iolist).expect_ok();
            assert_eq!(flattened.as_slice(), b"abcde");
            let flattened_term = RawTerm::binary(b"abcde".to_vec());
            assert_eq!(flattened.to_term(env).raw(), &flattened_term);
            assert_eq!(Term::from(flattened).raw(), &flattened_term);
            assert_eq!(iolist.decode_as_binary().expect_ok().as_slice(), b"abcde");
            assert_eq!(
                iolist.decode_as_binary().expect_ok().to_term(env).raw(),
                &flattened_term
            );
            assert!(matches!(iolist.into_binary(), Err(Error::BadArg)));
            let owned = flattened.to_owned().unwrap();
            assert!(owned == flattened);
            let released = owned.release(env);
            assert!(released.to_term(env).into_binary().expect_ok() == released);
            let collected: crate::OwnedBinary = [1_u8, 2, 3].into_iter().collect();
            assert_eq!(collected.as_slice(), &[1, 2, 3]);

            assert_eq!(tuple.get_type(), crate::TermType::Tuple);
            assert!(tuple.is_tuple());
            assert!(list.is_list());
            assert!(1_i64.encode(env).is_integer());
            assert!(1.0_f64.encode(env).is_float());
            let partial_bits = root(
                env,
                RawTerm::bitstring(std::sync::Arc::from([0x80_u8]), 0, 1),
            );
            assert_eq!(partial_bits.get_type(), crate::TermType::Binary);
            assert!(!partial_bits.is_binary());
        });
    }

    #[test]
    // `Term` is an immutable handle into an append-only call arena. Clippy
    // sees the arena's `OnceLock` roots through `Env`, but no key-visible state
    // can change after a root is published.
    #[allow(clippy::mutable_key_type)]
    fn term_order_and_hash_keep_rusts_eq_contract_for_mixed_numbers() {
        with_env(|env| {
            let integer = 1_i64.encode(env);
            let float = 1.0_f64.encode(env);
            assert_ne!(integer, float);
            assert_ne!(integer.cmp(&float), std::cmp::Ordering::Equal);

            let mut values = HashMap::new();
            values.insert(integer, "integer");
            values.insert(float, "float");
            assert_eq!(values.len(), 2);
        });
    }
}
