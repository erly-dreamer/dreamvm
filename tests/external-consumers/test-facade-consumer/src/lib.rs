//! Compile proof that test helpers name their public return types through the
//! test facade alone.

use dreamvm_test::{Atom, LiveVm, Node, Pid, Term, TestVmError, Vm};

pub fn live_handles(vm: &LiveVm) -> (&Node, Atom, Pid) {
    (vm.node(), vm.sink(), vm.sink_pid())
}

pub fn decode_atom(vm: &Vm, term: &Term) -> Result<Atom, TestVmError> {
    vm.decode(term)
}
