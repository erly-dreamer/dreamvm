//! Persistent clock monitors through the original selected BEAM signal path.
//! The pinned oracle uses the Unix timeout launcher to bound its child.

#![cfg(unix)]

use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler};
use erly_etf::Term;

fn install(
    scheduler: &mut Scheduler,
    bytes: &[u8],
) -> Arc<dreamvm_code_server::ActivatedExecutionModule> {
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse pinned BEAM");
    let module = dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
        .expect("lower real clock-monitor fixture");
    scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate original module")
}

#[test]
fn single_finalization_preserves_two_tagged_clock_monitors() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP installation");
    let scratch =
        std::env::temp_dir().join(format!("dream-time-offset-monitor-{}", std::process::id()));
    std::fs::create_dir_all(&scratch).expect("create fixture scratch");
    let bytes = dreamvm_test_fixtures::fixture_bytes("time_offset_monitor_oracle");
    std::fs::write(scratch.join("time_offset_monitor_oracle.beam"), bytes)
        .expect("copy exact committed oracle bytes");
    let oracle = Command::new("timeout")
        .arg("10s")
        .arg(otp.executable("erl").expect("pinned erl"))
        .args(["+C", "single_time_warp", "-noshell", "-pa"])
        .arg(&scratch)
        .args([
            "-eval",
            "io:format(\"~p\", [time_offset_monitor_oracle:run()]), halt().",
        ])
        .output()
        .expect("execute pinned clock oracle");
    assert!(
        oracle.status.success(),
        "{}",
        String::from_utf8_lossy(&oracle.stderr)
    );
    assert_eq!(oracle.stdout, b"ok");

    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
        std::iter::empty::<(String, String)>(),
    ));
    let clock = Arc::new(
        dreamvm_timer::VmClock::new(dreamvm_timer::TimeWarpMode::Single)
            .expect("qualified single-mode clock"),
    );
    let mut scheduler = Scheduler::with_environment_clock_and_native_code_service(
        AtomTable::default(),
        bifs,
        environment,
        None,
        clock,
    );
    for wrapper in ["otp/erlang", "otp/erts_internal"] {
        install(
            &mut scheduler,
            dreamvm_test_fixtures::fixture_bytes(wrapper),
        );
    }
    let module = install(&mut scheduler, bytes);
    let run = scheduler.atom_table().intern("run").expect("run atom");
    let entry = scheduler
        .prepare_selected_direct_entry(run, &[])
        .expect("original entry");
    let pid = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
    for _ in 0..2000 {
        match scheduler.run_one() {
            RunResult::Exited(owner, _, value) if owner == pid => {
                let result = dreamvm_etf::owned_to_etf(value).expect("export original result");
                assert!(matches!(&result, Term::Atom(atom) if atom.as_str() == "ok"));
                std::fs::remove_dir_all(&scratch).expect("remove scratch");
                return;
            }
            RunResult::Exception(owner, error) if owner == pid => {
                panic!("clock fixture raised {error:?}")
            }
            RunResult::Drained => scheduler.park_for_io_public(10),
            _ => {}
        }
    }
    panic!("clock monitor fixture did not complete in 2000 slots");
}
