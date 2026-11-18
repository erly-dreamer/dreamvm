#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use dreamvm_core_code::{CodeModule, CodeServer, Insn, JumpTableDesc};
use dreamvm_core_heap::{AllocCategory, Code};
use dreamvm_core_word::RawWord;
use std::sync::Arc;

#[test]
fn code_origin_alloc_category_accounts_modules_and_returns_to_zero_on_drop() {
    assert_eq!(Code::live_bytes(), 0);

    {
        let mut server = CodeServer::new();
        let jt = JumpTableDesc::dense_int(0, &[1, 2, 3, 4], 99);
        let module = CodeModule::with_tables(
            1,
            &[Insn::select_val_jump(0, 0), Insn::ret(0)],
            Arc::from([RawWord::nil()]),
            &[RawWord::small(123)],
            vec![jt],
            &[0, 1],
            4,
        );
        let _loaded = server.load_with_on_load::<()>(module, |_| Ok(())).unwrap();
        assert!(Code::live_bytes() > 0);
    }

    assert_eq!(Code::live_bytes(), 0);
}
