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
}

#[test]
fn limited_display_caps_the_final_text() {
    // Each Latin-1 character prints as one byte and reads back as a
    // three-byte replacement character: the cap holds on the final text.
    let latin1 = OwnedTerm::encode(&vec![233_i64; 1024]).expect("encodes");
    let text = latin1.display_limited(1024);
    assert!(text.len() <= 1024 + 3, "{} bytes", text.len());
    assert!(text.ends_with("..."));
    assert_eq!(
        OwnedTerm::encode(&(Atom::known("badmatch"), 3_i64))
            .expect("encodes")
            .display_limited(64),
        "{badmatch,3}"
    );
}
