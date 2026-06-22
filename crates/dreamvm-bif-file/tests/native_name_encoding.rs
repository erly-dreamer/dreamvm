//! End-to-end tests of `file:native_name_encoding/0` honouring the
//! boot-installed `+fnl`/`+fnu`/`+fna` filename-encoding override.
//!
//! The BIF is exercised through `BIF_REGISTRY` (the real registered surface),
//! and the override is driven through the public `set_native_name_encoding`
//! API the daemon boot path calls. The override is a process-global, so the
//! whole precedence lifecycle runs inside a single serial test to keep the
//! ordering deterministic without a mutex.

use dreamvm_bif_file::{BIF_REGISTRY, BifEntry, NativeNameEncoding, set_native_name_encoding};
use dreamvm_error::BifReturn;
use dreamvm_term::ReprView;

fn lookup(module: &str, function: &str, arity: u32) -> &'static BifEntry {
    BIF_REGISTRY
        .iter()
        .find(|e| e.module == module && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("BIF {module}:{function}/{arity} not registered"))
}

/// Drive `file:native_name_encoding/0` through the registry and return the
/// reported atom name as a `String`.
fn native_name_encoding() -> String {
    let bif = lookup("file", "native_name_encoding", 0);
    let reply = match (bif.func)(&[]).expect("native_name_encoding/0 must not raise") {
        BifReturn::Term(t) => t,
        _ => panic!("native_name_encoding/0 must return a Term"),
    };
    match reply.view() {
        ReprView::Atom(a) => a.atom().as_str().to_owned(),
        other => panic!("expected an atom, got {other:?}"),
    }
}

#[test]
fn native_name_encoding_honours_the_boot_override() {
    // (a) No flag (override unset) -> utf8 on a UTF-8 / unset Linux locale.
    // This is the default that preserves DREAM's pre-flag behaviour.
    set_native_name_encoding(None);
    assert_eq!(
        native_name_encoding(),
        "utf8",
        "no +fn* flag must report utf8 on Linux (unchanged default)"
    );

    // (b) +fnl -> latin1.
    set_native_name_encoding(Some(NativeNameEncoding::Latin1));
    assert_eq!(native_name_encoding(), "latin1", "+fnl must report latin1");

    // (c) +fnu -> utf8.
    set_native_name_encoding(Some(NativeNameEncoding::Utf8));
    assert_eq!(native_name_encoding(), "utf8", "+fnu must report utf8");

    // (d) +fna (Linux auto) resolves to utf8; the daemon resolves Auto to a
    // concrete value before installing it, so the override carries Utf8 here.
    set_native_name_encoding(Some(NativeNameEncoding::Utf8));
    assert_eq!(
        native_name_encoding(),
        "utf8",
        "+fna on a UTF-8 Linux locale must report utf8"
    );

    // (e) Precedence: a latin1 override beats the utf8 default; clearing it
    // restores the default. Proves the override wins over auto-detect.
    set_native_name_encoding(Some(NativeNameEncoding::Latin1));
    assert_eq!(native_name_encoding(), "latin1");
    set_native_name_encoding(None);
    assert_eq!(
        native_name_encoding(),
        "utf8",
        "clearing the override restores the auto-detect default"
    );
}
