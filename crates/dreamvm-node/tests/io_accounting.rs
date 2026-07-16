//! Distribution nodes retain the VM accounting handle supplied at composition.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_node::DreamNode;

#[test]
fn node_retains_the_supplied_vm_io_accounting_handle() {
    let accounting = Arc::new(dreamvm_resources::io_accounting::IoAccounting::new());
    let node = DreamNode::start(
        erly_symbols::NodeName::parse("io_owner@localhost").unwrap(),
        "cookie",
        Arc::new(AtomTable::default()),
    )
    .expect("valid node")
    .with_io_accounting(Arc::clone(&accounting));

    assert!(Arc::ptr_eq(&accounting, &node.io_accounting()));
}
