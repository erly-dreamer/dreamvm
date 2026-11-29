//! `OwnedTerm` displays in Erlang term syntax, as `erlang:display/1` prints.

use dreamvm_nif::core_codec::{BeamEncode, OwnedTerm};
use erly_symbols::Atom;

fn shown<T: BeamEncode>(value: &T) -> String {
    OwnedTerm::encode(value).expect("encodes").to_string()
}

#[test]
fn terms_display_in_erlang_syntax() {
    assert_eq!(shown(&Atom::known("undef")), "undef");
    assert_eq!(shown(&-42_i64), "-42");
    assert_eq!(shown(&(Atom::known("badmatch"), 3_i64)), "{badmatch,3}");
    assert_eq!(
        shown(&vec![
            (Atom::known("ok"), 1_i64),
            (Atom::known("error"), 2_i64)
        ]),
        "[{ok,1},{error,2}]"
    );
    assert_eq!(shown(&Atom::known("Quoted Atom")), "'Quoted Atom'");
    // `erlang:display/1` writes a printable Latin-1 list as its raw bytes.
    assert_eq!(shown(&vec![233_i64, 104]), "\"\u{e9}h\"");
}
