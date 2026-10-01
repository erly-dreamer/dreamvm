//! Compile proof that test helpers name their public return types through the
//! test facade alone.

use dreamvm_test::{Atom, LiveVm, Node, OwnedTerm, Pid, TestVmError, Vm};

/// Return live VM handles using types exported by the test facade alone.
pub fn live_handles(vm: &LiveVm) -> (&Node, Atom, Pid) {
    (vm.node(), vm.sink(), vm.sink_pid())
}

/// Decode an atom through the test facade and retain its public error type.
pub fn decode_atom(vm: &Vm, term: &OwnedTerm) -> Result<Atom, TestVmError> {
    vm.decode(term)
}
