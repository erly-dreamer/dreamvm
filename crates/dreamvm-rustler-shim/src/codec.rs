//! Rustler's call-scoped value codec contract.
//!
//! This module deliberately implements Rustler semantics directly instead of
//! blanket-forwarding DREAM's native codec. The two APIs differ at observable
//! edges such as float coercion, narrow-integer casts, and improper lists.

use num_traits::ToPrimitive;

use crate::{Atom, BigInt, Binary, Env, Error, LocalPid, NifResult, Reference, Term};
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
fn root<'a>(env: Env<'a>, raw: RawTerm) -> Term<'a> {
    Term::from_raw(env, raw)
}

macro_rules! impl_base_integer {
    ($ty:ty, $to:ident) => {
        impl Encoder for $ty {
            #[inline]
            fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
                root(env, RawTerm::bigint(BigInt::from(*self)))
            }
        }

        impl<'a> Decoder<'a> for $ty {
            #[inline]
            fn decode(term: Term<'a>) -> NifResult<Self> {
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
        root(env, RawTerm::float(*self))
    }
}

impl<'a> Decoder<'a> for f64 {
    fn decode(term: Term<'a>) -> NifResult<Self> {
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
        let name = if *self { "true" } else { "false" };
        root(env, RawTerm::atom(erly_symbols::Atom::known(name)))
    }
}

impl<'a> Decoder<'a> for bool {
    fn decode(term: Term<'a>) -> NifResult<Self> {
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
        root(env, RawTerm::binary(self.as_bytes().to_vec()))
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
        let bytes = term.raw().as_binary().ok_or(Error::BadArg)?;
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
        root(env, RawTerm::tuple(Vec::new()))
    }
}

impl<'a> Decoder<'a> for () {
    fn decode(term: Term<'a>) -> NifResult<Self> {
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
                root(env, RawTerm::tuple(vec![$(self.$index.encode(env).raw().clone()),+]))
            }
        }

        impl<'a, $($ty: Decoder<'a>),+> Decoder<'a> for ($($ty,)+) {
            fn decode(term: Term<'a>) -> NifResult<Self> {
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
        root(env, RawTerm::atom(self.0.clone()))
    }
}

impl<'a> Decoder<'a> for Atom {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        match term.raw().view() {
            ReprView::Atom(atom) => Ok(Atom(atom.atom().clone())),
            _ => Err(Error::BadArg),
        }
    }
}

impl Encoder for Binary<'_> {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        root(env, RawTerm::binary(self.as_slice().to_vec()))
    }
}

impl<'a> Decoder<'a> for Binary<'a> {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        term.raw().as_binary().map(Binary).ok_or(Error::BadArg)
    }
}

impl Encoder for LocalPid {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        root(env, RawTerm::pid(dreamvm_term::Pid::new(self.0.clone())))
    }
}

impl<'a> Decoder<'a> for LocalPid {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        match term.raw().view() {
            ReprView::Pid(pid) => Ok(LocalPid(pid.inner().clone())),
            _ => Err(Error::BadArg),
        }
    }
}

impl Encoder for Reference {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        root(
            env,
            RawTerm::reference(dreamvm_term::Ref::new(self.0.clone())),
        )
    }
}

impl<'a> Decoder<'a> for Reference {
    fn decode(term: Term<'a>) -> NifResult<Self> {
        match term.raw().view() {
            ReprView::Ref(reference) => Ok(Reference(reference.inner().clone())),
            _ => Err(Error::BadArg),
        }
    }
}

impl Encoder for BigInt {
    #[inline]
    fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
        root(env, RawTerm::bigint(self.clone()))
    }
}

impl<'a> Decoder<'a> for BigInt {
    fn decode(term: Term<'a>) -> NifResult<Self> {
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

    struct TestTimeslice;

    impl crate::TimesliceCapability for TestTimeslice {
        fn consume_timeslice(&self, _percent: i32) -> bool {
            false
        }
    }

    fn with_env<R>(body: impl for<'a> FnOnce(Env<'a>) -> R) -> R {
        crate::call_arena::with_call_scope_and::<_, RawTerm, _>(
            &TestTimeslice,
            |capability, scope, _| {
                body(Env {
                    timeslice: capability,
                    scope: Some(scope),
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
                root(env, RawTerm::bigint(BigInt::from(i64::MAX) + 1)).decode::<i32>(),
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
                root(env, RawTerm::bigint(BigInt::from(i64::MAX) + 1)).decode::<f64>(),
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
        with_env(|env| {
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
    fn rustler_wrapper_and_bigint_codecs_round_trip() {
        with_env(|env| {
            let atom = Atom::from_name("ready").unwrap();
            assert_eq!(atom.encode(env).decode::<Atom>().expect_ok(), atom);

            let binary = Binary(b"hello");
            assert_eq!(
                binary
                    .encode(env)
                    .decode::<Binary<'_>>()
                    .expect_ok()
                    .as_slice(),
                b"hello"
            );

            let node = erly_symbols::Atom::from_utf8(b"dream@localhost").unwrap();
            let pid = LocalPid(erly_symbols::Pid::new(node.clone(), 7, 8, 9));
            assert_eq!(pid.encode(env).decode::<LocalPid>().expect_ok(), pid);

            let reference = Reference(erly_symbols::Ref::new(node, 9, &[1, 2, 3]).unwrap());
            assert_eq!(
                reference.encode(env).decode::<Reference>().expect_ok(),
                reference
            );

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
}
