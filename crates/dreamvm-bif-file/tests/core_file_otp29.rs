#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! Differential & integration tests for `dreamvm-bif-file::core_file` against pinned OTP 29.0.5.

use std::os::unix::ffi::OsStrExt;
use std::process::{Command, Stdio};
use std::sync::Arc;

use dreamvm_bif_file::core_file::{CoreFileBifRegistry, CoreFileRegistry, with_core_file_registry};
use dreamvm_core_bif::{BifCtx, BifVal, CoreBifEnv, RegionOwnerBifExt};
use dreamvm_core_heap::binary::{alloc_binary_raw, read_binary};
use dreamvm_core_heap::ets::EtsRegistry;
use dreamvm_core_heap::region::{RegionOwner, TurnRead};
use dreamvm_core_word::{ATOM_OK, ATOM_TRUE, AtomTable, RawWord};
use dreamvm_test_toolchain::OtpInstallation;

fn run_erl_eval(otp: &OtpInstallation, expr: &str) -> String {
    let erl = otp.executable("erl").expect("erl executable");
    let out = Command::new(erl)
        .stdin(Stdio::null())
        .args(["-noshell", "-eval", expr])
        .output()
        .expect("run erl");
    assert!(
        out.status.success(),
        "erl failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("utf8 stdout")
}

fn call_file(
    owner: &mut RegionOwner,
    atoms: &AtomTable,
    ets: &EtsRegistry,
    module: &str,
    name: &str,
    arity: u8,
    build_args: impl FnOnce(&mut BifCtx<'_>) -> Vec<RawWord>,
) -> RawWord {
    let slot = CoreFileBifRegistry::resolve_by_names(module, name, arity)
        .unwrap_or_else(|| panic!("missing core_file entry {module}:{name}/{arity}"));
    let (res, _) = owner
        .with_bif_ctx(|ctx| {
            let raws = build_args(ctx);
            let branded: Vec<BifVal<'_>> = raws.into_iter().map(|r| ctx.brand_raw(r)).collect();
            let mut cenv = CoreBifEnv {
                ctx,
                self_pid: RawWord::NIL,
                atoms,
                ets,
                bad_culprit: RawWord::NIL,
            };
            CoreFileBifRegistry::call(slot, &mut cenv, &branded)
                .into_result()
                .unwrap()
                .raw()
        })
        .unwrap();
    res
}

fn alloc_atom_list(ctx: &mut BifCtx<'_>, atoms: &AtomTable, names: &[&str]) -> RawWord {
    let mut list = RawWord::NIL;
    for name in names.iter().rev() {
        let a = ctx.brand_raw(RawWord::atom(atoms.intern(name)));
        let t = ctx.brand_raw(list);
        list = ctx.cons(a, t).raw();
    }
    list
}

#[test]
fn core_file_full_lifecycle_and_otp29_posix_parity() {
    let otp = OtpInstallation::discover().expect("discover OTP installation");
    otp.require_pinned_version().expect("pinned OTP 29.0.5");

    let dir = tempfile::tempdir().unwrap();
    let otp_probe = dir.path().join("otp_probe.bin");
    let dream_a = dir.path().join("dream_a.bin");
    let dream_b = dir.path().join("dream_b.bin");

    // 1. Differential oracle in OTP 29.0.5 `prim_file`
    let otp_stdout = run_erl_eval(
        &otp,
        &format!(
            concat!(
                "P = <<\"{}\">>, ",
                "{{ok, Fd}} = prim_file:open(P, [read, write, binary]), ",
                "ok = prim_file:write(Fd, <<\"hello-otp29-payload\">>), ",
                "{{ok, <<\"otp29\">>}} = prim_file:pread(Fd, 6, 5), ",
                "ok = prim_file:close(Fd), ",
                "{{ok, Info}} = prim_file:read_file_info(P), ",
                "Sz = element(2, Info), Ty = element(3, Info), ",
                "Missing = prim_file:delete(<<\"{}/missing.bin\">>), ",
                "io:format(\"~p|~p|~p~n\", [Sz, Ty, Missing]), halt()."
            ),
            otp_probe.display(),
            dir.path().display()
        ),
    );
    assert_eq!(otp_stdout.trim(), "19|regular|{error,enoent}");

    // 2. Identical lifecycle & POSIX error atom on DREAM `core_file`
    let reg = Arc::new(CoreFileRegistry::new());
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let mut owner = RegionOwner::with_capacity(4096, 512);

    with_core_file_registry(Arc::clone(&reg), || {
        let p_a = dream_a.as_os_str().as_bytes().to_vec();
        let p_b = dream_b.as_os_str().as_bytes().to_vec();
        let dir_b = dir.path().as_os_str().as_bytes().to_vec();

        let open_w = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "open_nif",
            2,
            |ctx| {
                let pb = alloc_binary_raw(&mut ctx.heap, &p_a);
                let modes = alloc_atom_list(ctx, &atoms, &["read", "write", "binary"]);
                vec![pb, modes]
            },
        );
        assert_eq!(owner.young[open_w.ptr_index() + 1], RawWord::atom(ATOM_OK));
        let fd = owner.young[open_w.ptr_index() + 2];

        let wr_w = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "write_nif",
            2,
            |ctx| vec![fd, alloc_binary_raw(&mut ctx.heap, b"hello-otp29-payload")],
        );
        assert_eq!(wr_w, RawWord::atom(ATOM_OK));

        let pr_w = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "pread_nif",
            3,
            |_| vec![fd, RawWord::small(6), RawWord::small(5)],
        );
        let pr_bin = owner.young[pr_w.ptr_index() + 2];
        let read = TurnRead::new([&owner.young, &owner.old, &owner.lit, &[]], &owner.bins);
        assert_eq!(
            read_binary(&read, read.brand(pr_bin)).unwrap().as_slice(),
            b"otp29"
        );

        let cl_w = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "close_nif",
            1,
            |_| vec![fd],
        );
        assert_eq!(cl_w, RawWord::atom(ATOM_OK));

        let info_w = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "read_info_nif",
            2,
            |ctx| {
                vec![
                    alloc_binary_raw(&mut ctx.heap, &p_a),
                    RawWord::atom(ATOM_TRUE),
                ]
            },
        );
        let idx = info_w.ptr_index();
        assert_eq!(owner.young[idx + 2], RawWord::small(19));
        assert_eq!(owner.young[idx + 3], RawWord::atom(atoms.intern("regular")));

        // list_dir_nif contains dream_a.bin and otp_probe.bin
        let ld_w = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "list_dir_nif",
            1,
            |ctx| vec![alloc_binary_raw(&mut ctx.heap, &dir_b)],
        );
        assert_eq!(owner.young[ld_w.ptr_index() + 1], RawWord::atom(ATOM_OK));

        // rename + del_file + enoent parity
        let ren_w = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "rename_nif",
            2,
            |ctx| {
                vec![
                    alloc_binary_raw(&mut ctx.heap, &p_a),
                    alloc_binary_raw(&mut ctx.heap, &p_b),
                ]
            },
        );
        assert_eq!(ren_w, RawWord::atom(ATOM_OK));

        let del_w = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "del_file_nif",
            1,
            |ctx| vec![alloc_binary_raw(&mut ctx.heap, &p_b)],
        );
        assert_eq!(del_w, RawWord::atom(ATOM_OK));

        let miss_w = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "del_file_nif",
            1,
            |ctx| vec![alloc_binary_raw(&mut ctx.heap, &p_b)],
        );
        assert_eq!(
            owner.young[miss_w.ptr_index() + 1],
            RawWord::atom(atoms.intern("error"))
        );
        assert_eq!(
            owner.young[miss_w.ptr_index() + 2],
            RawWord::atom(atoms.intern("enoent"))
        );
    });
}
