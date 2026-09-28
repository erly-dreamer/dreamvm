#![cfg(not(feature = "term-heap-kernel-migration"))]

//! Metadata replies for immutable archive-backed virtual paths.

use dreamvm_bif_file::{VirtualFileInfo, VirtualFileType, virtual_read_file_info};
use dreamvm_term::Term;
use erly_symbols::Atom;

fn atom(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("static atom"))
}

fn tuple(items: impl IntoIterator<Item = Term>) -> Term {
    Term::tuple(items.into_iter().collect())
}

fn list(items: impl IntoIterator<Item = Term>) -> Term {
    items
        .into_iter()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, head| Term::cons(head, tail))
}

fn info(size: u64, file_type: VirtualFileType, mode: u32) -> VirtualFileInfo {
    VirtualFileInfo {
        size,
        file_type,
        mode,
    }
}

#[test]
fn regular_file_reports_only_archive_backed_metadata() {
    let opts = list([tuple([atom("time"), atom("universal")])]);
    let reply = virtual_read_file_info(
        Some(info(23, VirtualFileType::Regular, 0o100644)),
        Some(&opts),
    )
    .unwrap();

    let expected_info = tuple([
        atom("file_info"),
        Term::from(23i64),
        atom("regular"),
        atom("read"),
        atom("undefined"),
        atom("undefined"),
        atom("undefined"),
        Term::from(0o100644i64),
        Term::from(1i64),
        Term::from(0i64),
        Term::from(0i64),
        Term::from(0i64),
        Term::from(0i64),
        Term::from(0i64),
    ]);
    assert_eq!(reply, tuple([atom("ok"), expected_info]));
}

#[test]
fn directory_and_missing_results_preserve_stat_semantics() {
    let directory =
        virtual_read_file_info(Some(info(0, VirtualFileType::Directory, 0o040755)), None).unwrap();
    let dreamvm_term::ReprView::Tuple(reply) = directory.view() else {
        panic!("expected ok tuple")
    };
    let dreamvm_term::ReprView::Tuple(file_info) = reply[1].view() else {
        panic!("expected file_info tuple")
    };
    assert_eq!(file_info[2], atom("directory"));
    assert_eq!(file_info[7], Term::from(0o040755i64));

    assert_eq!(
        virtual_read_file_info(None, None).unwrap(),
        tuple([atom("error"), atom("enoent")])
    );

    let unknown_time = list([tuple([atom("time"), atom("tomorrow")])]);
    assert_eq!(
        virtual_read_file_info(None, Some(&unknown_time)).unwrap(),
        tuple([atom("error"), atom("enoent")]),
        "a missing path wins over an unknown time value"
    );
    assert_eq!(
        virtual_read_file_info(
            Some(info(0, VirtualFileType::Directory, 0o040755)),
            Some(&unknown_time)
        )
        .unwrap(),
        tuple([atom("error"), atom("badarg")])
    );
}
