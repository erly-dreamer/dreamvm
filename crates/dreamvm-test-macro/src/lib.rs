//! `dreamvm-test-macro` -- the `#[dreamvm_test::test]` attribute.
//!
//! **Experimental (E3b tier).** The one macro of the `dreamvm-test` facade
//! (v0.8 B5): a `tokio::test`-feel attribute that hands the test body a fresh
//! headless VM. It expands
//!
//! ```ignore
//! #[dreamvm_test::test]
//! fn my_test(vm: &mut Vm) {
//!     vm.load_beam(BYTES).unwrap();
//!     assert_eq!(vm.call("m", "f", &[]).unwrap(), Term::from(42i64));
//! }
//! ```
//!
//! into a plain `#[test]` wrapping [`Vm::boot_test`](../dreamvm_test/struct.Vm.html#method.boot_test):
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
//! killing the per-test `let mut vm = Vm::headless();` boilerplate. Low-risk,
//! proven shape (07-assembly.md); re-exported as `dreamvm_test::test`, so a
//! consumer never names this crate directly.
//!
//! The test body takes the VM by `&mut Vm` (loading a `.beam` needs `&mut`),
//! which is the one reconciliation with the design doc's `fn t(vm: &Vm)`
//! sketch -- the facade's honest signature wins pre-1.0.

use proc_macro::TokenStream;
use quote::quote;
use syn::{FnArg, ItemFn, Pat, parse_macro_input, spanned::Spanned};

/// The `#[dreamvm_test::test]` attribute. See the crate docs.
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
            "#[dreamvm_test::test] does not support `async fn`; the headless VM \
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
