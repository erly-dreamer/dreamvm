#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use dreamvm_core_code::CodeServer;
use dreamvm_core_exec::programs::build_elixir_struct_loop_module;
use dreamvm_core_exec::runtime::{RealDriver, SchedulerRuntime};
use dreamvm_core_heap::ets_full::{EtsTable, EtsTableType};
use dreamvm_core_heap::{AllocCategory, Binary, Code, Ets, Processes};
use dreamvm_core_word::RawWord;

#[test]
fn all_four_origin_alloc_subsystems_account_exact_bytes_and_return_to_zero() {
    assert_eq!(Processes::live_bytes(), 0);
    assert_eq!(Binary::live_bytes(), 0);
    assert_eq!(Ets::live_bytes(), 0);
    assert_eq!(Code::live_bytes(), 0);

    let (proc_peak, bin_peak, ets_peak, code_peak) = {
        let mut code_server = CodeServer::new();
        // Unwrap Arc from builder or register directly: `build_elixir_struct_loop_module` already allocates in `Code`!
        let arc_mod = build_elixir_struct_loop_module();
        let _ = &mut code_server;
        assert!(Code::live_bytes() > 0);

        let ets = EtsTable::new(EtsTableType::Set, 1).unwrap();
        assert!(Ets::live_bytes() > 0);

        let mut rt = SchedulerRuntime::new(RealDriver::new());
        let pid = rt.spawn_beam(arc_mod, RawWord::small(200), 48, 96);
        assert!(Processes::live_bytes() > 0);

        {
            let actor = rt.actors.get_mut(pid).unwrap();
            let bin = actor.exec.heap.try_alloc_refc_bin(&[0x55; 1024]).unwrap();
            let row = actor
                .exec
                .heap
                .try_alloc_tuple(&[RawWord::atom(1), RawWord::small(777), bin])
                .unwrap();
            ets.insert(&mut actor.exec.heap, row).unwrap();
        }
        assert_eq!(Binary::live_bytes(), 1024);

        rt.run_until_quiescent(50, 10_000);

        (
            Processes::live_bytes(),
            Binary::live_bytes(),
            Ets::live_bytes(),
            Code::live_bytes(),
        )
    };

    assert!(proc_peak > 0);
    assert_eq!(bin_peak, 1024);
    assert!(ets_peak > 0);
    assert!(code_peak > 0);

    // Every single subsystem returns to exact 0 live bytes on drop!
    assert_eq!(Processes::live_bytes(), 0);
    assert_eq!(Binary::live_bytes(), 0);
    assert_eq!(Ets::live_bytes(), 0);
    assert_eq!(Code::live_bytes(), 0);
}
