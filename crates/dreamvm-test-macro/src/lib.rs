//! A test attribute that supplies a fresh, minimal `dreamvm_test::Vm`.
//!
//! Most tests can construct `dreamvm_test::Vm` directly. Use this attribute
//! when several self-contained fixture tests would otherwise repeat the same
//! setup:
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
//! It expands to a plain `#[test]` that calls
//! [`Vm::boot_test`](../dreamvm_test/struct.Vm.html#method.boot_test):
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
//! The generated VM uses `Vm::new()`: it has no OTP or Elixir code path. The
//! function must be synchronous, take exactly one simple `&mut Vm` binding, and
//! pass no arguments to the attribute. Use a normal `#[test]` when another VM
//! constructor is required.

use proc_macro::TokenStream;
use quote::quote;
use syn::{FnArg, ItemFn, Pat, parse_macro_input, spanned::Spanned};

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

    // Exactly one parameter, the VM binding. Everything else (return type,
    // generics-free body, attributes) is preserved verbatim.
    let vm_pat = match sig.inputs.len() {
        1 => match &sig.inputs[0] {
            FnArg::Typed(pat) => match &*pat.pat {
                Pat::Ident(_) | Pat::Wild(_) => (*pat.pat).clone(),
                other => {
                    return Err(syn::Error::new(
                        other.span(),
                        "#[dreamvm_test::test] wants a simple binding, e.g. \
                         `fn t(vm: &mut Vm)`",
                    ));
                }
            },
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
