//! Remove repeated VM setup from synchronous DREAM tests.
//!
//! `#[dreamvm_test::test]` is an attribute re-exported by the `dreamvm-test`
//! crate. Each annotated test receives a fresh, minimal `dreamvm_test::Vm` and
//! runs as an ordinary `#[test]`, so a suite of self-contained fixture tests
//! does not repeat the same construction in every body.
//!
//! # Quick start
//!
//! ```ignore
//! use dreamvm_test::{Term, Vm};
//!
//! #[dreamvm_test::test]
//! fn my_test(vm: &mut Vm) {
//!     vm.load_beam(BYTES).unwrap();
//!     assert_eq!(vm.call("m", "f", &[]).unwrap(), Term::from(42i64));
//! }
//! ```
//!
//! # Background
//!
//! A proc-macro attribute cannot share types with the crate it targets, so the
//! generated code refers to `dreamvm_test` by absolute path and resolves in the
//! consumer. The expansion wraps the original body in a call to
//! `dreamvm_test::Vm::boot_test`, which constructs the VM with `Vm::new()`:
//!
//! ```ignore
//! #[test]
//! fn my_test() {
//!     ::dreamvm_test::Vm::boot_test(|vm| {
//!         vm.load_beam(BYTES).unwrap();
//!         assert_eq!(vm.call("m", "f", &[]).unwrap(), Term::from(42i64));
//!     })
//! }
//! ```
//!
//! The resulting VM is minimal: it has no OTP or Elixir code path. The
//! attribute takes no arguments, and the annotated function must be synchronous
//! and take exactly one simple `&mut Vm` binding (`&mut Vm` or a qualified path
//! such as `&mut dreamvm_test::Vm`). Invalid signatures produce a spanned error
//! rather than a silent rewrite.
//!
//! # Main entry points
//!
//! - [`test`]: the `#[dreamvm_test::test]` attribute.
//!
//! # Related crates
//!
//! - `dreamvm-test`: re-exports this attribute as `dreamvm_test::test` and
//!   provides the `Vm`, `Term`, and fixture infrastructure the generated test
//!   drives.
//!
//! # Limitations
//!
//! This is a compile-time proc-macro crate: it owns syntax parsing, signature
//! validation, and expansion. VM behavior, fixtures, OTP discovery, and test
//! error reporting belong to `dreamvm-test`. Use a normal `#[test]` when a test
//! needs a different VM constructor, an async body, or arguments the attribute
//! does not carry.

use proc_macro::TokenStream;
use quote::quote;
use syn::{FnArg, ItemFn, Pat, Type, parse_macro_input, spanned::Spanned};

/// Give a synchronous test function a fresh, minimal `&mut dreamvm_test::Vm`.
///
/// The generated test calls `dreamvm_test::Vm::new()`. It does not discover an
/// OTP or Elixir installation. The annotated function must take exactly one
/// simple VM binding and the attribute takes no arguments.
///
/// See the crate-level example for the generated shape.
#[proc_macro_attribute]
pub fn test(attr: TokenStream, item: TokenStream) -> TokenStream {
    if !attr.is_empty() {
        let msg = "#[dreamvm_test::test] takes no arguments";
        let span = proc_macro2::TokenStream::from(attr).span();
        return syn::Error::new(span, msg).to_compile_error().into();
    }

    let func = parse_macro_input!(item as ItemFn);
    expand(func)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn expand(func: ItemFn) -> Result<proc_macro2::TokenStream, syn::Error> {
    let sig = &func.sig;

    // The expanded body runs on the standard test thread; async test fns need a
    // runtime the facade does not own, so reject them with a clear message.
    if sig.asyncness.is_some() {
        return Err(syn::Error::new(
            sig.fn_token.span(),
            "#[dreamvm_test::test] does not support `async fn`; the test VM \
             owns its own runtime and drives calls synchronously",
        ));
    }

    if sig.constness.is_some()
        || sig.unsafety.is_some()
        || sig.abi.is_some()
        || sig.variadic.is_some()
        || !sig.generics.params.is_empty()
        || sig.generics.where_clause.is_some()
    {
        return Err(syn::Error::new(
            sig.fn_token.span(),
            "#[dreamvm_test::test] requires an ordinary, non-generic Rust function",
        ));
    }

    // Exactly one parameter, the VM binding. The return type, body, attributes,
    // and visibility are preserved verbatim.
    let vm_pat = match sig.inputs.len() {
        1 => match &sig.inputs[0] {
            FnArg::Typed(pat) => {
                validate_vm_type(&pat.ty)?;
                match &*pat.pat {
                    Pat::Ident(_) | Pat::Wild(_) => (*pat.pat).clone(),
                    other => {
                        return Err(syn::Error::new(
                            other.span(),
                            "#[dreamvm_test::test] wants a simple binding, e.g. \
                             `fn t(vm: &mut Vm)`",
                        ));
                    }
                }
            }
            FnArg::Receiver(recv) => {
                return Err(syn::Error::new(
                    recv.span(),
                    "#[dreamvm_test::test] cannot be used on a method",
                ));
            }
        },
        _ => {
            return Err(syn::Error::new(
                sig.paren_token.span.join(),
                "#[dreamvm_test::test] wants exactly one parameter: the VM, \
                 e.g. `fn t(vm: &mut Vm)`",
            ));
        }
    };

    let attrs = &func.attrs;
    let vis = &func.vis;
    let ident = &sig.ident;
    let output = &sig.output;
    let block = &func.block;

    Ok(quote! {
        #[test]
        #(#attrs)*
        #vis fn #ident() #output {
            ::dreamvm_test::Vm::boot_test(|#vm_pat| #block)
        }
    })
}

fn validate_vm_type(ty: &Type) -> Result<(), syn::Error> {
    let Type::Reference(reference) = ty else {
        return Err(vm_type_error(ty));
    };
    if reference.mutability.is_none() {
        return Err(vm_type_error(ty));
    }
    let Type::Path(path) = &*reference.elem else {
        return Err(vm_type_error(ty));
    };
    let Some(last) = path.path.segments.last() else {
        return Err(vm_type_error(ty));
    };
    if last.ident != "Vm" || !last.arguments.is_empty() {
        return Err(vm_type_error(ty));
    }
    Ok(())
}

fn vm_type_error(ty: &Type) -> syn::Error {
    syn::Error::new(
        ty.span(),
        "#[dreamvm_test::test] expects one `&mut Vm` parameter",
    )
}

#[cfg(test)]
mod tests {
    use super::expand;
    use syn::{ItemFn, parse_quote};

    #[test]
    fn accepts_qualified_mutable_vm_path() {
        let item: ItemFn = parse_quote! {
            fn works(vm: &mut dreamvm_test::Vm) {
                let _ = vm;
            }
        };
        assert!(expand(item).is_ok());
    }

    #[test]
    fn rejects_a_parameter_that_only_happens_to_be_replaced_by_the_expansion() {
        let item: ItemFn = parse_quote! {
            fn wrong(value: usize) {
                let _ = value;
            }
        };
        let error = expand(item).expect_err("a non-VM parameter must be rejected");
        assert_eq!(
            error.to_string(),
            "#[dreamvm_test::test] expects one `&mut Vm` parameter"
        );
    }

    #[test]
    fn rejects_an_immutable_vm_reference() {
        let item: ItemFn = parse_quote! {
            fn wrong(vm: &Vm) {
                let _ = vm;
            }
        };
        assert!(expand(item).is_err());
    }

    #[test]
    fn rejects_signature_modifiers_the_expansion_cannot_preserve() {
        let item: ItemFn = parse_quote! {
            unsafe fn wrong<T>(vm: &mut Vm) where T: Clone {
                let _ = vm;
            }
        };
        let error = expand(item).expect_err("unsupported modifiers must be rejected");
        assert_eq!(
            error.to_string(),
            "#[dreamvm_test::test] requires an ordinary, non-generic Rust function"
        );
    }
}
