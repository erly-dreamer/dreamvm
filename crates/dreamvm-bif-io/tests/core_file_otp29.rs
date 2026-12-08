#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! Differential & integration tests for `dreamvm-bif-io`'s `core_file` against pinned OTP.

use std::os::unix::ffi::OsStrExt;
use std::process::{Command, Stdio};
use std::sync::Arc;

use dreamvm_bif_io::core_file::{CoreFileBifRegistry, CoreFileRegistry, with_core_file_registry};
use dreamvm_core_bif::yielding::{BifColdOutcome, ExcClass, take_pending_cold_outcome};
use dreamvm_core_bif::{BIF_RAW, BifCtx, BifErr, BifRet, BifVal, CoreBifEnv, RegionOwnerBifExt};
use dreamvm_core_heap::binary::{alloc_binary_raw, alloc_sub_bin_raw, read_binary};
use dreamvm_core_heap::cold_resources::read_cold_handle_in_heap;
use dreamvm_core_heap::ets::EtsRegistry;
use dreamvm_core_heap::region::{RegionOwner, TurnRead};
use dreamvm_core_word::{ATOM_FALSE, ATOM_OK, ATOM_TRUE, AtomTable, RawWord, TAG_CONS};
use dreamvm_test_toolchain::OtpInstallation;

fn run_erl_eval(otp: &OtpInstallation, expr: &str) -> String {
    let erl = otp.executable("erl").expect("erl executable");
    let out = Command::new(erl)
        .stdin(Stdio::null())
        .env("ERL_CRASH_DUMP", "/dev/null")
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
            let mut cenv = CoreBifEnv::with_defaults(ctx, RawWord::NIL, atoms, ets);
            CoreFileBifRegistry::call(slot, &mut cenv, &branded)
                .into_result()
                .unwrap()
                .raw(BIF_RAW)
        })
        .unwrap();
    res
}

fn alloc_atom_list(ctx: &mut BifCtx<'_>, atoms: &AtomTable, names: &[&str]) -> RawWord {
    let mut list = RawWord::NIL;
    for name in names.iter().rev() {
        let a = ctx.brand_raw(RawWord::atom(atoms.intern(name)));
        let t = ctx.brand_raw(list);
        list = ctx.cons(a, t).raw(BIF_RAW);
    }
    list
}

#[test]
fn core_file_full_lifecycle_and_otp29_posix_parity() {
    let otp = OtpInstallation::discover().expect("discover OTP installation");
    otp.require_pinned_version().expect("pinned OTP");

    let dir = tempfile::tempdir().unwrap();
    let otp_probe = dir.path().join("otp_probe.bin");
    let dream_a = dir.path().join("dream_a.bin");
    let dream_b = dir.path().join("dream_b.bin");

    // 1. Differential oracle in the pinned OTP `prim_file`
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
        // Native names are NUL-terminated, as `prim_file:internal_name2native/1` leaves them.
        let native = |path: &std::path::Path| [path.as_os_str().as_bytes(), &[0]].concat();
        let p_a = native(&dream_a);
        let p_b = native(&dream_b);
        let dir_b = native(dir.path());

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
            |ctx| vec![alloc_binary_raw(&mut ctx.heap, &p_a), RawWord::small(1)],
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

fn call_file_ret(
    owner: &mut RegionOwner,
    atoms: &AtomTable,
    ets: &EtsRegistry,
    self_pid: RawWord,
    (module, name, arity): (&str, &str, u8),
    build_args: impl FnOnce(&mut BifCtx<'_>) -> Vec<RawWord>,
) -> BifRet<'static> {
    let slot = CoreFileBifRegistry::resolve_by_names(module, name, arity)
        .unwrap_or_else(|| panic!("missing core_file entry {module}:{name}/{arity}"));
    let (raw_bits, _) = owner
        .with_bif_ctx(|ctx| {
            let raws = build_args(ctx);
            let branded: Vec<BifVal<'_>> = raws.into_iter().map(|r| ctx.brand_raw(r)).collect();
            let mut cenv = CoreBifEnv::with_defaults(ctx, self_pid, atoms, ets);
            let ret = CoreFileBifRegistry::call(slot, &mut cenv, &branded);
            if ret.is_cold_outcome() {
                return Err(255u8);
            }
            match ret.into_result() {
                Ok(v) => Ok(v.raw(BIF_RAW)),
                Err(e) => Err(e as u8),
            }
        })
        .unwrap();
    match raw_bits {
        Ok(w) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, w)),
        Err(255) => BifRet::cold_outcome(BIF_RAW),
        Err(code) => BifRet::err(BifErr::from_code(code)),
    }
}

#[test]
fn core_file_otp29_name2native_loader_eisdir_ipread_and_resource_reclaim() {
    let otp = OtpInstallation::discover().expect("discover OTP installation");
    otp.require_pinned_version().expect("pinned OTP");

    let dir = tempfile::tempdir().unwrap();
    let probe = dir.path().join("cal.bin");
    std::fs::write(
        &probe,
        [
            0u8, 0, 0, 5, // size = 5 (BE u32)
            0, 0, 0, 8, // ptr  = 8 (BE u32)
            b'd', b'r', b'e', b'a', b'm', // 5-byte payload at offset 8
        ],
    )
    .unwrap();

    // 1. Live the pinned OTP oracle for internal_name2native, eisdir,
    //    read_file_info {time, bogus} ordering, altname, and ipread_s32bu_p32bu.
    let otp_stdout = run_erl_eval(
        &otp,
        &format!(
            concat!(
                "N1 = prim_file:internal_name2native(\"abc\"), ",
                "NAtom = (catch prim_file:internal_name2native(foo)), ",
                "NNul = (catch prim_file:internal_name2native(<<\"a\",0,\"b\">>)), ",
                "Back = prim_file:internal_native2name(N1), ",
                "DirErr = prim_file:open(\"{d}\", [read]), ",
                "RfiMiss = prim_file:read_file_info(\"{d}/nope.bin\", [{{time, bogus}}]), ",
                "RfiExist = prim_file:read_file_info(\"{p}\", [{{time, bogus}}]), ",
                "RfAtom = prim_file:read_file(foo), ",
                "RfNul = prim_file:read_file(\"a\\0b\"), ",
                "Alt = prim_file:altname(\"{p}\"), ",
                "{{ok, Fd}} = prim_file:open(\"{p}\", [read, binary]), ",
                "IpOk = prim_file:ipread_s32bu_p32bu(Fd, 0, 100), ",
                "IpMax = prim_file:ipread_s32bu_p32bu(Fd, 0, 3), ",
                "ok = prim_file:close(Fd), ",
                "io:format(\"RESULT:~0p|~0p|~0p|~0p|~0p|~0p|~0p|~0p|~0p|~0p|~0p~n\", [",
                "N1, element(1, NAtom), element(1, NNul), Back, DirErr, ",
                "RfiMiss, RfiExist, RfAtom, RfNul, Alt, {{IpOk, IpMax}}]), halt()."
            ),
            p = probe.display(),
            d = dir.path().display()
        ),
    );
    let result_line = otp_stdout
        .lines()
        .find_map(|l| l.strip_prefix("RESULT:"))
        .expect("RESULT line from erl");
    assert_eq!(
        result_line.trim(),
        "<<97,98,99,0>>|'EXIT'|'EXIT'|[97,98,99,0]|{error,eisdir}|{error,enoent}|{error,badarg}|{error,badarg}|{error,badarg}|{error,enotsup}|{{ok,{5,8,<<\"dream\">>}},eof}"
    );

    // 2. Mirror every single case on DREAM `core_file`
    let reg = Arc::new(CoreFileRegistry::new());
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let mut owner = RegionOwner::with_capacity(8192, 512);
    let pid_owner = RawWord::local_pid(0, 1, 7);

    with_core_file_registry(Arc::clone(&reg), || {
        // internal_name2native("abc") == <<97,98,99,0>>; atom & embedded NUL raise BadArg!
        let n1 = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "internal_name2native",
            1,
            |ctx| {
                let mut l = RawWord::NIL;
                for &b in b"abc".iter().rev() {
                    let h = ctx.brand_raw(RawWord::small(i64::from(b)));
                    let t = ctx.brand_raw(l);
                    l = ctx.cons(h, t).raw(BIF_RAW);
                }
                vec![l]
            },
        );
        {
            let read = TurnRead::new([&owner.young, &owner.old, &owner.lit, &[]], &owner.bins);
            assert_eq!(
                read_binary(&read, read.brand(n1)).unwrap().as_slice(),
                &[97, 98, 99, 0]
            );
        }

        assert_eq!(
            call_file_ret(
                &mut owner,
                &atoms,
                &ets,
                pid_owner,
                ("prim_file", "internal_name2native", 1),
                |_| vec![RawWord::atom(atoms.intern("foo"))]
            )
            .into_result()
            .unwrap_err(),
            BifErr::BadArg
        );
        assert_eq!(
            call_file_ret(
                &mut owner,
                &atoms,
                &ets,
                pid_owner,
                ("prim_file", "internal_name2native", 1),
                |ctx| vec![alloc_binary_raw(&mut ctx.heap, b"a\0b")]
            )
            .into_result()
            .unwrap_err(),
            BifErr::BadArg
        );

        // internal_native2name(<<97,98,99,0>>) == [97,98,99,0]
        let back = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "internal_native2name",
            1,
            |_| vec![n1],
        );
        let mut chars = Vec::new();
        let mut cur = back;
        while cur.tag() == TAG_CONS {
            chars.push(owner.young[cur.ptr_index()].as_small().unwrap());
            cur = owner.young[cur.ptr_index() + 1];
        }
        assert_eq!(chars, vec![97, 98, 99, 0]);

        // open_nif(internal_name2native(probe), [read, binary]) roundtrips NUL-terminated binary!
        let probe_bytes = probe.as_os_str().as_bytes().to_vec();
        let native_probe = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "internal_name2native",
            1,
            |ctx| vec![alloc_binary_raw(&mut ctx.heap, &probe_bytes)],
        );
        let open_res = call_file_ret(
            &mut owner,
            &atoms,
            &ets,
            pid_owner,
            ("prim_file", "open_nif", 2),
            |ctx| {
                let modes =
                    alloc_atom_list(ctx, &atoms, &["read", "binary", "unknown_ignored_opt"]);
                vec![native_probe, modes]
            },
        )
        .into_result()
        .unwrap()
        .raw(BIF_RAW);
        let fd = owner.young[open_res.ptr_index() + 2];
        assert_eq!(reg.open_handle_count(), 1);

        // read_info_nif with integer FollowLinks = 1 (what prim_file.beam passes!)
        let info_nif = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "read_info_nif",
            2,
            |_| vec![native_probe, RawWord::small(1)],
        );
        assert_eq!(owner.young[info_nif.ptr_index() + 2], RawWord::small(13));

        // ipread_s32bu_p32bu_nif -> {ok, {5, 8, <<"dream">>}} & eof when size > max_sz
        let ip_ok = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "ipread_s32bu_p32bu_nif",
            3,
            |_| vec![fd, RawWord::small(0), RawWord::small(100)],
        );
        assert_eq!(owner.young[ip_ok.ptr_index() + 1], RawWord::atom(ATOM_OK));
        let inner = owner.young[ip_ok.ptr_index() + 2];
        assert_eq!(owner.young[inner.ptr_index() + 1], RawWord::small(5));
        assert_eq!(owner.young[inner.ptr_index() + 2], RawWord::small(8));
        let ip_eof = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "ipread_s32bu_p32bu_nif",
            3,
            |_| vec![fd, RawWord::small(0), RawWord::small(3)],
        );
        assert_eq!(ip_eof, RawWord::atom(atoms.intern("eof")));

        // Owner exit automatically closes & retires owned handles (`open_handle_count() == 0`)!
        assert_eq!(reg.on_process_exit(pid_owner), 1);
        assert_eq!(reg.open_handle_count(), 0);

        // GC retirement (`ColdResourceTable::retire_handle` + `drain_finalizers` without explicit close)
        // ALSO decrements `open_handle_count()` to 0 via `Drop for CoreFileResource`!
        let open_gc = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "open_nif",
            2,
            |ctx| {
                let modes = alloc_atom_list(ctx, &atoms, &["read", "binary"]);
                vec![native_probe, modes]
            },
        );
        let fd_gc = owner.young[open_gc.ptr_index() + 2];
        assert_eq!(reg.open_handle_count(), 1);
        let handle_id = owner
            .with_bif_ctx(|ctx| read_cold_handle_in_heap(&ctx.heap, fd_gc).unwrap())
            .unwrap()
            .0;
        assert!(reg.cold_table().retire_handle(handle_id));
        reg.cold_table().drain_finalizers();
        assert_eq!(reg.open_handle_count(), 0);

        let miss_bytes = dir.path().join("nope.bin").as_os_str().as_bytes().to_vec();
        let atom_error = RawWord::atom(atoms.intern("error"));

        // prim_file:open_nif(Dir, [read]) -> {error, eisdir}
        let mut dir_bytes = dir.path().as_os_str().as_bytes().to_vec();
        dir_bytes.push(0);
        let dir_err = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "open_nif",
            2,
            |ctx| {
                vec![
                    alloc_binary_raw(&mut ctx.heap, &dir_bytes),
                    alloc_atom_list(ctx, &atoms, &["read"]),
                ]
            },
        );
        assert_eq!(owner.young[dir_err.ptr_index() + 1], atom_error);
        assert_eq!(
            owner.young[dir_err.ptr_index() + 2],
            RawWord::atom(atoms.intern("eisdir"))
        );

        // read_file_info/2 {time, bogus}: missing -> {error, enoent}, existing -> {error, badarg}
        let rfi_miss = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "read_file_info",
            2,
            |ctx| {
                let p = alloc_binary_raw(&mut ctx.heap, &miss_bytes);
                let tup = ctx.heap.alloc_tuple2(
                    RawWord::atom(atoms.intern("time")),
                    RawWord::atom(atoms.intern("bogus")),
                );
                let opts = ctx.heap.alloc_cons(tup, RawWord::NIL);
                vec![p, opts]
            },
        );
        assert_eq!(
            owner.young[rfi_miss.ptr_index() + 2],
            RawWord::atom(atoms.intern("enoent"))
        );
        let rfi_exist = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "read_file_info",
            2,
            |ctx| {
                let p = alloc_binary_raw(&mut ctx.heap, &probe_bytes);
                let tup = ctx.heap.alloc_tuple2(
                    RawWord::atom(atoms.intern("time")),
                    RawWord::atom(atoms.intern("bogus")),
                );
                let opts = ctx.heap.alloc_cons(tup, RawWord::NIL);
                vec![p, opts]
            },
        );
        assert_eq!(
            owner.young[rfi_exist.ptr_index() + 2],
            RawWord::atom(atoms.intern("badarg"))
        );
    });
}

#[cfg(unix)]
#[test]
fn core_file_otp29_file_desc_to_ref_and_handle_access_parity() {
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::os::fd::AsRawFd;

    let otp = OtpInstallation::discover().expect("discover OTP installation");
    otp.require_pinned_version().expect("pinned OTP");

    let dir = tempfile::tempdir().unwrap();

    // 1. OTP 29.1.2 oracle: invalid descriptor adoption and 4-way handle access.
    for mode_label in ["000", "200", "400", "600"] {
        std::fs::write(dir.path().join(format!("otp_{mode_label}.bin")), b"x").unwrap();
    }
    let otp_stdout = run_erl_eval(
        &otp,
        &format!(
            concat!(
                "Neg = prim_file:file_desc_to_ref(-1, [read]), ",
                "Bad = prim_file:file_desc_to_ref(99999, [read]), ",
                "Acc = lists:map(fun({{Label, Mode}}) -> ",
                "  P = \"{}/otp_\" ++ Label ++ \".bin\", ",
                "  {{ok, Fd}} = file:open(P, [read, write, raw]), ",
                "  ok = file:change_mode(P, Mode), ",
                "  {{ok, Info}} = file:read_file_info(Fd), ",
                "  ok = file:change_mode(P, 8#600), ",
                "  ok = file:close(Fd), ",
                "  element(4, Info) ",
                "end, [{{\"000\", 8#000}}, {{\"200\", 8#200}}, {{\"400\", 8#400}}, {{\"600\", 8#600}}]), ",
                "io:format(\"~p|~p|~p~n\", [Neg, Bad, Acc]), halt()."
            ),
            dir.path().display()
        ),
    );
    assert_eq!(
        otp_stdout.trim(),
        "{error,ebadf}|{error,ebadf}|[none,write,read,read_write]"
    );

    // 2. DREAM registered BIFs: `prim_file:file_desc_to_ref_nif/1` and
    //    `prim_file:read_handle_info_nif/1` match OTP 29.1.2.
    let reg = Arc::new(CoreFileRegistry::new());
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let mut owner = RegionOwner::with_capacity(4096, 512);
    let atom_error = RawWord::atom(atoms.intern("error"));
    let atom_ebadf = RawWord::atom(atoms.intern("ebadf"));

    with_core_file_registry(Arc::clone(&reg), || {
        // Negative descriptor -> {error, ebadf}
        let neg = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "file_desc_to_ref_nif",
            1,
            |_| vec![RawWord::small(-1)],
        );
        assert_eq!(owner.young[neg.ptr_index() + 1], atom_error);
        assert_eq!(owner.young[neg.ptr_index() + 2], atom_ebadf);

        // Closed descriptor -> {error, ebadf}
        let closed_fd = {
            let tmp = tempfile::tempfile().expect("tempfile");
            tmp.as_raw_fd()
        };
        let bad = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "file_desc_to_ref_nif",
            1,
            |_| vec![RawWord::small(i64::from(closed_fd))],
        );
        assert_eq!(owner.young[bad.ptr_index() + 1], atom_error);
        assert_eq!(owner.young[bad.ptr_index() + 2], atom_ebadf);

        // Non-integer argument -> badarg
        let badarg = call_file_ret(
            &mut owner,
            &atoms,
            &ets,
            RawWord::NIL,
            ("prim_file", "file_desc_to_ref_nif", 1),
            |_| vec![RawWord::atom(ATOM_OK)],
        );
        assert_eq!(badarg.into_result().unwrap_err(), BifErr::BadArg);

        // Valid open descriptor: duplicates via F_DUPFD_CLOEXEC, reads payload,
        // closes cleanly, and leaves caller's OwnedFd open.
        let mut orig = tempfile::tempfile().expect("tempfile");
        orig.write_all(b"adopted-via-bif").expect("write");
        orig.seek(SeekFrom::Start(0)).expect("rewind");

        let ok_adopt = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "file_desc_to_ref_nif",
            1,
            |_| vec![RawWord::small(i64::from(orig.as_raw_fd()))],
        );
        assert_eq!(
            owner.young[ok_adopt.ptr_index() + 1],
            RawWord::atom(ATOM_OK)
        );
        let adopted_handle = owner.young[ok_adopt.ptr_index() + 2];

        let read_res = call_file(&mut owner, &atoms, &ets, "prim_file", "read_nif", 2, |_| {
            vec![adopted_handle, RawWord::small(64)]
        });
        assert_eq!(
            owner.young[read_res.ptr_index() + 1],
            RawWord::atom(ATOM_OK)
        );
        let bin_w = owner.young[read_res.ptr_index() + 2];
        let read = TurnRead::new([&owner.young, &owner.old, &owner.lit, &[]], &owner.bins);
        assert_eq!(
            read_binary(&read, read.brand(bin_w)).unwrap().as_slice(),
            b"adopted-via-bif"
        );

        let closed = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "close_nif",
            1,
            |_| vec![adopted_handle],
        );
        assert_eq!(closed, RawWord::atom(ATOM_OK));

        // Caller's original OwnedFd remains valid after closing the adopted handle.
        orig.seek(SeekFrom::Start(0)).expect("rewind original");
        let mut orig_text = String::new();
        orig.read_to_string(&mut orig_text)
            .expect("original fd stays valid");
        assert_eq!(orig_text, "adopted-via-bif");

        // 4-way `prim_file:read_handle_info_nif/1` access parity against OTP 29.1.2.
        for (mode, expected_atom) in [
            (0o000i64, "none"),
            (0o200, "write"),
            (0o400, "read"),
            (0o600, "read_write"),
        ] {
            let path = dir.path().join(format!("dream_{mode:o}.bin"));
            let mut native = path.as_os_str().as_bytes().to_vec();
            native.push(0);

            let open_res = call_file(
                &mut owner,
                &atoms,
                &ets,
                "prim_file",
                "open_nif",
                2,
                |ctx| {
                    let p = alloc_binary_raw(&mut ctx.heap, &native);
                    let modes = alloc_atom_list(ctx, &atoms, &["read", "write", "binary"]);
                    vec![p, modes]
                },
            );
            assert_eq!(
                owner.young[open_res.ptr_index() + 1],
                RawWord::atom(ATOM_OK)
            );
            let handle = owner.young[open_res.ptr_index() + 2];

            let chmod_res = call_file(
                &mut owner,
                &atoms,
                &ets,
                "prim_file",
                "set_permissions_nif",
                2,
                |ctx| {
                    let p = alloc_binary_raw(&mut ctx.heap, &native);
                    vec![p, RawWord::small(mode)]
                },
            );
            assert_eq!(chmod_res, RawWord::atom(ATOM_OK));

            let info_w = call_file(
                &mut owner,
                &atoms,
                &ets,
                "prim_file",
                "read_handle_info_nif",
                1,
                |_| vec![handle],
            );
            // `#file_info{}` 14-tuple: [header, 'file_info', size, type, access, ...]
            let access_w = owner.young[info_w.ptr_index() + 4];
            assert_eq!(
                access_w,
                RawWord::atom(atoms.intern(expected_atom)),
                "mode 0o{mode:o} handle access must be {expected_atom}"
            );

            let restore = call_file(
                &mut owner,
                &atoms,
                &ets,
                "prim_file",
                "set_permissions_nif",
                2,
                |ctx| {
                    let p = alloc_binary_raw(&mut ctx.heap, &native);
                    vec![p, RawWord::small(0o600)]
                },
            );
            assert_eq!(restore, RawWord::atom(ATOM_OK));

            let close_res = call_file(
                &mut owner,
                &atoms,
                &ets,
                "prim_file",
                "close_nif",
                1,
                |_| vec![handle],
            );
            assert_eq!(close_res, RawWord::atom(ATOM_OK));
        }
    });
}

/// Runs `expr` on the pinned OTP with extra emulator flags and returns stdout.
fn run_erl_flags(otp: &OtpInstallation, flags: &[&str], expr: &str) -> String {
    let erl = otp.executable("erl").expect("erl executable");
    let out = Command::new(erl)
        .stdin(Stdio::null())
        .env("ERL_CRASH_DUMP", "/dev/null")
        .args(flags)
        .args(["-noshell", "-eval", expr])
        .output()
        .expect("run erl");
    assert!(
        out.status.success(),
        "erl failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("utf8 stdout")
}

/// Renders a filename-decoding result the way `io:format("~w", [R])` does:
/// a code-point list or `{error, Atom}`.
fn render_name_result(owner: &RegionOwner, atoms: &AtomTable, w: RawWord) -> String {
    if w.tag() == TAG_CONS || w == RawWord::NIL {
        let mut cps = Vec::new();
        let mut cur = w;
        while cur.tag() == TAG_CONS {
            cps.push(owner.young[cur.ptr_index()].as_small().unwrap().to_string());
            cur = owner.young[cur.ptr_index() + 1];
        }
        return format!("[{}]", cps.join(","));
    }
    assert_eq!(
        owner.young[w.ptr_index() + 1],
        RawWord::atom(atoms.intern("error"))
    );
    let reason = owner.young[w.ptr_index() + 2];
    let name = ["warning", "ignore", "error"]
        .into_iter()
        .find(|n| reason == RawWord::atom(atoms.intern(n)))
        .expect("warning-mode atom");
    format!("{{error,{name}}}")
}

/// Decomposed names covering every shape OTP's filename composition handles:
/// base plus one, two, or three marks, Hangul jamo and singleton
/// decompositions it leaves alone, and code points beyond the BMP.
fn decomposed_names() -> Vec<Vec<u32>> {
    let mut bases: Vec<u32> = "aeiouyAEIOUYcnszCNSZ".chars().map(u32::from).collect();
    bases.extend([
        0x3B1, 0x3B5, 0x3B7, 0x3B9, 0x3BF, 0x3C5, 0x3C9, 0x391, 0x397, 0x3A9, 0x418, 0x438, 0x415,
        0x435, 0x304B, 0x30CF, 0x3046, 0x1100, 0x0F40, 0x0B47, 0x0DD9, 0x1025, 0xE9, 0xC5, 0x1F00,
    ]);
    let mut marks: Vec<u32> = (0x300..=0x36F).collect();
    marks.extend([
        0x3099, 0x309A, 0x0F71, 0x0F72, 0x0F74, 0x0F80, 0x0FB5, 0x0FB7, 0x0B3E, 0x0B56, 0x0DCA,
        0x0DCF, 0x102E, 0x1161,
    ]);
    let common = [
        0x300, 0x301, 0x302, 0x303, 0x304, 0x306, 0x307, 0x308, 0x30A, 0x313, 0x314, 0x323, 0x327,
        0x328, 0x342, 0x345, 0x3099,
    ];
    let greek = [0x3B1, 0x3B7, 0x3C9, 0x391, 0x397, 0x3A9];
    let greek_marks = [0x313, 0x314, 0x300, 0x301, 0x342, 0x345];
    let mut names = Vec::new();
    for &b in &bases {
        names.extend(marks.iter().map(|&m| vec![b, m]));
        for &m1 in &common {
            names.extend(common.iter().map(|&m2| vec![b, m1, m2]));
        }
    }
    for &b in &greek {
        for &m1 in &greek_marks {
            for &m2 in &greek_marks {
                names.extend(greek_marks.iter().map(|&m3| vec![b, m1, m2, m3]));
            }
        }
    }
    names.extend([
        vec![0x212B],
        vec![0x1100, 0x1161],
        vec![0x1D15E],
        vec![0x61, 0x1F600, 0x301],
        vec![0x65, 0x301, 0x10000, 0x301],
        vec![0x3B1, 0x313, 0x1F600],
        vec![0x2F, 0x61, 0x301, 0x2F, 0x6F, 0x308],
    ]);
    names
}

#[cfg(unix)]
#[test]
fn core_file_otp29_native_name_decoding_and_normalization_match_otp() {
    use dreamvm_bif_io::{
        FilenameWarningMode, NativeNameEncoding, set_filename_warning_mode,
        set_native_name_encoding,
    };

    let otp = OtpInstallation::discover().expect("discover OTP installation");
    otp.require_pinned_version().expect("pinned OTP");
    let dir = tempfile::tempdir().unwrap();
    let names = decomposed_names();
    let input = dir.path().join("names.txt");
    let output = dir.path().join("normalized.txt");
    let lines: Vec<String> = names
        .iter()
        .map(|n| n.iter().map(u32::to_string).collect::<Vec<_>>().join(","))
        .collect();
    std::fs::write(&input, lines.join("\n")).unwrap();

    // OTP: composition of every name, `badarg` on invalid UTF-8, the
    // translatability predicate, and the decoding `get_cwd/0` applies to its
    // native bytes (`prim_file:get_cwd/0` is `get_cwd_nif/0` followed by
    // `internal_native2name/1`; OTP itself cannot boot inside such a
    // directory, so the oracle decodes the directory's bytes directly).
    let bad_dir = dir.path().join(std::ffi::OsStr::from_bytes(b"bad\xffdir"));
    std::fs::create_dir(&bad_dir).unwrap();
    let bad_dir_bytes: Vec<String> = bad_dir
        .as_os_str()
        .as_bytes()
        .iter()
        .map(u8::to_string)
        .collect();
    let otp_out = run_erl_flags(
        &otp,
        &["+fnu"],
        &format!(
            concat!(
                "{{ok, B}} = file:read_file(\"{input}\"), ",
                "Ls = binary:split(B, <<\"\\n\">>, [global, trim_all]), ",
                "Norm = [io_lib:format(\"~w~n\", [prim_file:internal_normalize_utf8(",
                "unicode:characters_to_binary([binary_to_integer(X) ",
                "|| X <- binary:split(L, <<\",\">>, [global])]))]) || L <- Ls], ",
                "ok = file:write_file(\"{output}\", Norm), ",
                "Bad = try prim_file:internal_normalize_utf8(<<97,255>>) ",
                "catch error:badarg -> badarg end, ",
                "Cwd = prim_file:internal_native2name(<<{bad_dir}>>), ",
                "io:format(\"~w ~w ~w ~w~n\", [Bad, prim_file:is_translatable(<<97,255>>), ",
                "prim_file:is_translatable(<<\"ok\">>), Cwd]), ",
                "halt()."
            ),
            input = input.display(),
            output = output.display(),
            bad_dir = bad_dir_bytes.join(","),
        ),
    );
    assert_eq!(otp_out.trim(), "badarg false true {error,warning}");
    let otp_norm = std::fs::read_to_string(&output).unwrap();
    let otp_norm: Vec<&str> = otp_norm.lines().collect();
    assert_eq!(otp_norm.len(), names.len());

    // OTP: `internal_native2name/1` names the configured warning mode.
    let modes = [
        ("+fnu", FilenameWarningMode::Warning),
        ("+fnui", FilenameWarningMode::Ignore),
        ("+fnue", FilenameWarningMode::Error),
    ];
    let otp_native: Vec<String> = modes
        .iter()
        .map(|(flag, _)| {
            run_erl_flags(
                &otp,
                &[flag],
                "io:format(\"~w~n\", [prim_file:internal_native2name(<<97,255>>)]), halt().",
            )
            .trim()
            .to_owned()
        })
        .collect();

    // OTP: the same calls on a 65-byte binary that starts one bit into its
    // backing binary.
    let otp_shifted = run_erl_flags(
        &otp,
        &["+fnu"],
        concat!(
            "P = <<\"e\"/utf8, 16#301/utf8, (binary:copy(<<\"a\">>, 62))/binary>>, ",
            "<<_:1, Sh:65/binary, _:7>> = <<0:1, P/binary, 0:7>>, ",
            "io:format(\"~w~n~w~n~w~n\", [prim_file:internal_normalize_utf8(Sh), ",
            "prim_file:internal_native2name(Sh), prim_file:is_translatable(Sh)]), ",
            "halt()."
        ),
    );
    let otp_shifted: Vec<&str> = otp_shifted.lines().collect();
    let mut payload = "e\u{301}".as_bytes().to_vec();
    payload.extend([b'a'; 62]);
    // The payload shifted right by one bit, so it starts at bit offset 1.
    let mut backing = vec![0u8; payload.len() + 1];
    for (i, &b) in payload.iter().enumerate() {
        backing[i] |= b >> 1;
        backing[i + 1] |= b << 7;
    }
    let shifted = |ctx: &mut BifCtx<'_>| {
        let root = alloc_binary_raw(&mut ctx.heap, &backing);
        vec![alloc_sub_bin_raw(&mut ctx.heap, 0, 1, root, 0, payload.len()).unwrap()]
    };

    let reg = Arc::new(CoreFileRegistry::new());
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    // Settings live on a VM entered for this test alone, so parallel tests never
    // see each other's filename policy.
    let _vm = enter_isolated_vm();
    set_native_name_encoding(Some(NativeNameEncoding::Utf8));
    with_core_file_registry(Arc::clone(&reg), || {
        let mut mismatches = Vec::new();
        for (name, want) in names.iter().zip(&otp_norm) {
            let utf8: String = name.iter().map(|&c| char::from_u32(c).unwrap()).collect();
            let mut owner = RegionOwner::with_capacity(256, 16);
            let got = call_file(
                &mut owner,
                &atoms,
                &ets,
                "prim_file",
                "internal_normalize_utf8",
                1,
                |ctx| vec![alloc_binary_raw(&mut ctx.heap, utf8.as_bytes())],
            );
            let got = render_name_result(&owner, &atoms, got);
            if got != *want {
                mismatches.push(format!("{name:?}: dream {got}, otp {want}"));
            }
        }
        assert!(
            mismatches.is_empty(),
            "{} of {} names differ, first: {:?}",
            mismatches.len(),
            names.len(),
            mismatches.iter().take(5).collect::<Vec<_>>()
        );

        let mut owner = RegionOwner::with_capacity(256, 16);
        let pid = RawWord::local_pid(0, 1, 7);
        assert_eq!(
            call_file_ret(
                &mut owner,
                &atoms,
                &ets,
                pid,
                ("prim_file", "internal_normalize_utf8", 1),
                |ctx| vec![alloc_binary_raw(&mut ctx.heap, &[97, 255])],
            )
            .into_result()
            .unwrap_err(),
            BifErr::BadArg
        );
        for (word, want) in [(&b"a\xff"[..], ATOM_FALSE), (&b"ok"[..], ATOM_TRUE)] {
            let got = call_file(
                &mut owner,
                &atoms,
                &ets,
                "prim_file",
                "is_translatable",
                1,
                |ctx| vec![alloc_binary_raw(&mut ctx.heap, word)],
            );
            assert_eq!(got, RawWord::atom(want));
        }

        for ((_, mode), want) in modes.iter().zip(&otp_native) {
            set_filename_warning_mode(Some(*mode));
            let mut owner = RegionOwner::with_capacity(256, 16);
            let got = call_file(
                &mut owner,
                &atoms,
                &ets,
                "prim_file",
                "internal_native2name",
                1,
                |ctx| vec![alloc_binary_raw(&mut ctx.heap, b"a\xff")],
            );
            assert_eq!(render_name_result(&owner, &atoms, got), *want);
        }
        set_filename_warning_mode(None);

        let mut got = Vec::new();
        for name in ["internal_normalize_utf8", "internal_native2name"] {
            let mut owner = RegionOwner::with_capacity(1024, 16);
            let w = call_file(&mut owner, &atoms, &ets, "prim_file", name, 1, shifted);
            got.push(render_name_result(&owner, &atoms, w));
        }
        let mut owner = RegionOwner::with_capacity(1024, 16);
        let w = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "is_translatable",
            1,
            shifted,
        );
        got.push(
            if w == RawWord::atom(ATOM_TRUE) {
                "true"
            } else {
                "false"
            }
            .to_owned(),
        );
        assert_eq!(got, otp_shifted, "bit-shifted filename binary");

        // `get_cwd/0` passes the undecodable directory through the same decoder.
        let original = std::env::current_dir().unwrap();
        std::env::set_current_dir(&bad_dir).unwrap();
        let mut owner = RegionOwner::with_capacity(256, 16);
        let cwd = call_file(&mut owner, &atoms, &ets, "prim_file", "get_cwd", 0, |_| {
            Vec::new()
        });
        std::env::set_current_dir(original).unwrap();
        assert_eq!(owner.young[cwd.ptr_index() + 1], RawWord::atom(ATOM_OK));
        let inner = owner.young[cwd.ptr_index() + 2];
        assert_eq!(render_name_result(&owner, &atoms, inner), "{error,warning}");
    });
}

#[cfg(target_os = "linux")]
#[test]
fn cached_regular_file_open_read_file_and_close_run_inline_with_zero_dirty_threads() {
    use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
    use dreamvm_nif::typed_bif::register_dirty_bif_waker;

    fn dirty_thread_count() -> usize {
        let Ok(entries) = std::fs::read_dir("/proc/self/task") else {
            return 0;
        };
        entries
            .flatten()
            .filter(|entry| {
                std::fs::read_to_string(entry.path().join("comm"))
                    .is_ok_and(|comm| comm.trim().starts_with("dream-typed-dir"))
            })
            .count()
    }

    assert_eq!(
        dirty_thread_count(),
        0,
        "fresh test process must have 0 dream-typed-dir threads before file ops"
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("cached_inline.bin");
    let payload: Vec<u8> = (0..4096).map(|i| (i % 239) as u8).collect();
    std::fs::write(&path, &payload).expect("write fixture");
    // Prime OS dcache and page cache once.
    let _ = std::fs::read(&path);

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let ets = EtsRegistry::new();
    let resources = Arc::new(SharedColdResourceTable::new());
    let _guard = register_dirty_bif_waker(
        resources.table_id(),
        Arc::clone(&atoms),
        Arc::clone(&resources),
        Arc::new(|_| true),
        Arc::default(),
    );

    let pid = RawWord::pid(7, 0);
    let mut owner = RegionOwner::with_capacity(4096, 64);
    let reg = Arc::new(CoreFileRegistry::new());
    let mut native_path = path.as_os_str().as_bytes().to_vec();
    native_path.push(0);

    with_core_file_registry(reg, || {
        // 1. `prim_file:read_file_nif/1` with `can_park = false` (JIT fast probe)
        //    must finish inline directly into a RefcBin without spawning a dirty thread.
        let read_file_slot = CoreFileBifRegistry::resolve_by_names("prim_file", "read_file_nif", 1)
            .expect("read_file_nif/1");
        let (rf_res, _) = owner
            .with_bif_ctx(|ctx| {
                ctx.can_park = false;
                let path_w = alloc_binary_raw(&mut ctx.heap, &native_path);
                let args = [ctx.brand_raw(path_w)];
                let mut cenv = CoreBifEnv::with_defaults(ctx, pid, &atoms, &ets);
                cenv.meta.resources = &resources;
                let ret = CoreFileBifRegistry::call(read_file_slot, &mut cenv, &args);
                if ret.is_cold_outcome() {
                    None
                } else {
                    Some(ret.into_result().expect("ok tuple").raw(BIF_RAW))
                }
            })
            .expect("bif ctx");
        if let Some(tup) = rf_res {
            assert_eq!(owner.young[tup.ptr_index() + 1], RawWord::atom(ATOM_OK));
            let bin_w = owner.young[tup.ptr_index() + 2];
            let read = TurnRead::new(
                [&owner.young[..owner.young_top], &[], &[], &[]],
                &owner.bins,
            );
            let view = read_binary(&read, read.brand(bin_w)).expect("read_file binary");
            let bytes: &[u8] = match &view {
                dreamvm_core_heap::binary::BinView::Borrowed(s) => s,
                dreamvm_core_heap::binary::BinView::Inline { buf, len } => {
                    &buf[..usize::from(*len)]
                }
                dreamvm_core_heap::binary::BinView::Owned(v) => v.as_slice(),
            };
            assert_eq!(bytes, payload.as_slice());
            assert_eq!(
                dirty_thread_count(),
                0,
                "inline read_file_nif must spawn 0 dream-typed-dir threads"
            );
        }

        // 2. `prim_file:open_nif/2` + `prim_file:close_nif/1` for a read-only regular file
        //    with `can_park = false` must complete inline with 0 dirty threads.
        let open_slot =
            CoreFileBifRegistry::resolve_by_names("prim_file", "open_nif", 2).expect("open_nif/2");
        let close_slot = CoreFileBifRegistry::resolve_by_names("prim_file", "close_nif", 1)
            .expect("close_nif/1");
        let (open_res, _) = owner
            .with_bif_ctx(|ctx| {
                ctx.can_park = false;
                let path_w = alloc_binary_raw(&mut ctx.heap, &native_path);
                let modes_w = alloc_atom_list(ctx, &atoms, &["read", "binary"]);
                let args = [ctx.brand_raw(path_w), ctx.brand_raw(modes_w)];
                let mut cenv = CoreBifEnv::with_defaults(ctx, pid, &atoms, &ets);
                cenv.meta.resources = &resources;
                let ret = CoreFileBifRegistry::call(open_slot, &mut cenv, &args);
                if ret.is_cold_outcome() {
                    None
                } else {
                    Some(ret.into_result().expect("open ok").raw(BIF_RAW))
                }
            })
            .expect("bif ctx");
        if let Some(tup) = open_res {
            assert_eq!(owner.young[tup.ptr_index() + 1], RawWord::atom(ATOM_OK));
            let handle_w = owner.young[tup.ptr_index() + 2];
            let (close_res, _) = owner
                .with_bif_ctx(|ctx| {
                    ctx.can_park = false;
                    let args = [ctx.brand_raw(handle_w)];
                    let mut cenv = CoreBifEnv::with_defaults(ctx, pid, &atoms, &ets);
                    cenv.meta.resources = &resources;
                    let ret = CoreFileBifRegistry::call(close_slot, &mut cenv, &args);
                    if ret.is_cold_outcome() {
                        None
                    } else {
                        Some(ret.into_result().expect("close ok").raw(BIF_RAW))
                    }
                })
                .expect("bif ctx");
            assert_eq!(
                close_res,
                Some(RawWord::atom(ATOM_OK)),
                "read-only regular close_nif must run inline without parking"
            );
            assert_eq!(
                dirty_thread_count(),
                0,
                "inline read-only open_nif + close_nif must spawn 0 dream-typed-dir threads"
            );
        }
    });
}

/// A framed read whose header declares a payload past the 256 MiB read extent answers
/// `{error, enomem}` through the registered BIF, before any payload buffer is sized.
#[test]
fn ipread_s32bu_p32bu_nif_refuses_an_oversized_declared_payload() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("huge_header.bin");
    let declared = (256u32 * 1024 * 1024) + 1;
    let mut header = declared.to_be_bytes().to_vec();
    header.extend_from_slice(&8u32.to_be_bytes());
    std::fs::write(&path, header).unwrap();

    let reg = Arc::new(CoreFileRegistry::new());
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let mut owner = RegionOwner::with_capacity(8192, 512);
    let pid_owner = RawWord::local_pid(0, 1, 7);
    let mut native_path = path.as_os_str().as_bytes().to_vec();
    native_path.push(0);

    with_core_file_registry(Arc::clone(&reg), || {
        let open_res = call_file_ret(
            &mut owner,
            &atoms,
            &ets,
            pid_owner,
            ("prim_file", "open_nif", 2),
            |ctx| {
                let name = alloc_binary_raw(&mut ctx.heap, &native_path);
                let modes = alloc_atom_list(ctx, &atoms, &["read", "binary"]);
                vec![name, modes]
            },
        )
        .into_result()
        .unwrap()
        .raw(BIF_RAW);
        let fd = owner.young[open_res.ptr_index() + 2];

        let res = call_file(
            &mut owner,
            &atoms,
            &ets,
            "prim_file",
            "ipread_s32bu_p32bu_nif",
            3,
            |_| vec![fd, RawWord::small(0), RawWord::small(i64::from(i32::MAX))],
        );
        assert_eq!(
            owner.young[res.ptr_index() + 1],
            RawWord::atom(atoms.intern("error"))
        );
        assert_eq!(
            owner.young[res.ptr_index() + 2],
            RawWord::atom(atoms.intern("enomem"))
        );
    });
}

#[test]
fn fast_probe_can_park_false_without_dirty_waker_declines_cleanly_instead_of_panicking() {
    use dreamvm_core_heap::cold_resources::SharedColdResourceTable;

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("no_waker_probe.bin");
    std::fs::write(&path, b"probe-bytes").expect("write fixture");

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let ets = EtsRegistry::new();
    // Deliberately do NOT register `register_dirty_bif_waker` on `resources`
    // (simulating `SimCluster` / `SandboxedIsolate` with `PreopenDir` under JIT).
    let resources = Arc::new(SharedColdResourceTable::new());
    let pid = RawWord::pid(9, 0);
    let mut owner = RegionOwner::with_capacity(2048, 64);
    let reg = Arc::new(CoreFileRegistry::new());
    #[cfg(unix)]
    let native_path = {
        let mut v = path.as_os_str().as_bytes().to_vec();
        v.push(0);
        v
    };
    #[cfg(not(unix))]
    let native_path = path.to_string_lossy().as_bytes().to_vec();

    with_core_file_registry(reg, || {
        let open_slot =
            CoreFileBifRegistry::resolve_by_names("prim_file", "open_nif", 2).expect("open_nif/2");
        let sync_slot =
            CoreFileBifRegistry::resolve_by_names("prim_file", "sync_nif", 2).expect("sync_nif/2");
        let truncate_slot = CoreFileBifRegistry::resolve_by_names("prim_file", "truncate_nif", 1)
            .expect("truncate_nif/1");
        let pread_slot = CoreFileBifRegistry::resolve_by_names("prim_file", "pread_nif", 3)
            .expect("pread_nif/3");

        // Open read+write so `open_nif` goes through `run_dirty_job` inline (`can_park = true`)
        // and creates a `Host` handle with `write_access = true`.
        let (handle_w, _) = owner
            .with_bif_ctx(|ctx| {
                let path_w = alloc_binary_raw(&mut ctx.heap, &native_path);
                let modes_w = alloc_atom_list(ctx, &atoms, &["read", "write", "binary"]);
                let args = [ctx.brand_raw(path_w), ctx.brand_raw(modes_w)];
                let mut cenv = CoreBifEnv::with_defaults(ctx, pid, &atoms, &ets);
                cenv.meta.resources = &resources;
                let tup = CoreFileBifRegistry::call(open_slot, &mut cenv, &args)
                    .into_result()
                    .expect("open rw")
                    .raw(BIF_RAW);
                ctx.heap.young[tup.ptr_index() + 2]
            })
            .expect("open ctx");

        // With `can_park = false`, `sync_nif` and `truncate_nif` must decline cleanly
        // (`BifColdOutcome::NotHandled`) and `pread_nif` must either complete inline from
        // page cache or decline cleanly without panicking.
        owner
            .with_bif_ctx(|ctx| {
                ctx.can_park = false;
                let mut cenv = CoreBifEnv::with_defaults(ctx, pid, &atoms, &ets);
                cenv.meta.resources = &resources;
                let sync_args = [
                    cenv.ctx.brand_raw(handle_w),
                    cenv.ctx.brand_raw(RawWord::small(0)),
                ];
                let r1 = CoreFileBifRegistry::call(sync_slot, &mut cenv, &sync_args);
                assert!(r1.is_cold_outcome());
                assert!(matches!(
                    take_pending_cold_outcome().as_deref(),
                    Some(BifColdOutcome::NotHandled)
                ));

                let trunc_args = [cenv.ctx.brand_raw(handle_w)];
                let r2 = CoreFileBifRegistry::call(truncate_slot, &mut cenv, &trunc_args);
                assert!(r2.is_cold_outcome());
                assert!(matches!(
                    take_pending_cold_outcome().as_deref(),
                    Some(BifColdOutcome::NotHandled)
                ));

                let pread_args = [
                    cenv.ctx.brand_raw(handle_w),
                    cenv.ctx.brand_raw(RawWord::small(0)),
                    cenv.ctx.brand_raw(RawWord::small(5)),
                ];
                let r3 = CoreFileBifRegistry::call(pread_slot, &mut cenv, &pread_args);
                if r3.is_cold_outcome() {
                    assert!(matches!(
                        take_pending_cold_outcome().as_deref(),
                        Some(BifColdOutcome::NotHandled)
                    ));
                } else {
                    assert!(r3.into_result().is_ok());
                }
            })
            .expect("probe ctx");
    });
}

#[test]
fn set_permissions_and_set_owner_reject_out_of_width_with_badarg_before_path() {
    let otp = OtpInstallation::discover().expect("discover OTP installation");
    otp.require_pinned_version().expect("pinned OTP");

    let dir = tempfile::tempdir().unwrap();
    let probe = dir.path().join("width_probe.txt");
    std::fs::write(&probe, b"ok").unwrap();

    // Verify pinned OTP returns `{error, badarg}` (from NIF `badarg`) on width rejections.
    let otp_stdout = run_erl_eval(
        &otp,
        &format!(
            concat!(
                "F = \"{}\", ",
                "R1 = file:change_mode(F, -1), ",
                "R2 = file:change_mode(F, 16#100000000), ",
                "R3 = file:change_mode(F, 1 bsl 100), ",
                "R4 = file:change_owner(F, 16#80000000), ",
                "R5 = file:change_owner(F, -16#80000001), ",
                "R6 = file:change_owner(F, 0, 16#80000000), ",
                "R7 = prim_file:write_file_info(F, {{file_info,undefined,undefined,undefined,undefined,undefined,undefined,-1,undefined,undefined,undefined,undefined,undefined,undefined}}, []), ",
                "io:format(\"~0p|~0p|~0p|~0p|~0p|~0p|~0p~n\", [R1, R2, R3, R4, R5, R6, R7]), halt()."
            ),
            probe.display()
        ),
    );
    assert_eq!(
        otp_stdout.trim(),
        "{error,badarg}|{error,badarg}|{error,badarg}|{error,badarg}|{error,badarg}|{error,badarg}|{error,badarg}"
    );

    let reg = Arc::new(CoreFileRegistry::new());
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let mut owner = RegionOwner::with_capacity(4096, 512);
    let perm_slot = CoreFileBifRegistry::resolve_by_names("prim_file", "set_permissions_nif", 2)
        .expect("prim_file:set_permissions_nif/2 registered");
    let owner_slot = CoreFileBifRegistry::resolve_by_names("prim_file", "set_owner_nif", 3)
        .expect("prim_file:set_owner_nif/3 registered");

    with_core_file_registry(reg, || {
        let valid_path_bytes = probe.as_os_str().as_bytes().to_vec();
        owner
            .with_bif_ctx(|ctx| {
                let valid_path = alloc_binary_raw(&mut ctx.heap, &valid_path_bytes);
                let bad_path_atom = RawWord::atom(atoms.intern("not_a_path"));
                let bad_path_nul = alloc_binary_raw(&mut ctx.heap, b"\0");
                let big_u32_plus_one =
                    dreamvm_core_heap::bigint::from_u64(&mut ctx.heap, u64::from(u32::MAX) + 1);
                let huge_pos_big =
                    dreamvm_core_heap::bigint::from_i128(&mut ctx.heap, 1i128 << 100);
                let huge_neg_big =
                    dreamvm_core_heap::bigint::from_i128(&mut ctx.heap, -(1i128 << 100));
                let i32_over =
                    dreamvm_core_heap::bigint::from_i64(&mut ctx.heap, i64::from(i32::MAX) + 1);
                let i32_under =
                    dreamvm_core_heap::bigint::from_i64(&mut ctx.heap, i64::from(i32::MIN) - 1);
                let not_an_int = RawWord::atom(atoms.intern("mode"));

                let mut cenv = CoreBifEnv::with_defaults(ctx, RawWord::NIL, &atoms, &ets);

                // set_permissions_nif/2 rejects negative, > u32::MAX, bignums, and non-integers
                // with BadArg BEFORE pathname marshaling (even on NUL-byte or atom paths).
                for bad_mode in [
                    RawWord::small(-1),
                    big_u32_plus_one,
                    huge_pos_big,
                    huge_neg_big,
                    not_an_int,
                ] {
                    for path_w in [valid_path, bad_path_nul, bad_path_atom] {
                        let args = [cenv.ctx.brand_raw(path_w), cenv.ctx.brand_raw(bad_mode)];
                        assert_eq!(
                            CoreFileBifRegistry::call(perm_slot, &mut cenv, &args).into_result(),
                            Err(BifErr::BadArg),
                            "set_permissions_nif/2 must raise BadArg"
                        );
                    }
                }

                // set_owner_nif/3 rejects out-of-i32 uid/gid, bignums, and non-integers
                // with BadArg BEFORE pathname marshaling.
                let zero = RawWord::small(0);
                for (uid_w, gid_w) in [
                    (i32_over, zero),
                    (i32_under, zero),
                    (huge_pos_big, zero),
                    (huge_neg_big, zero),
                    (not_an_int, zero),
                    (zero, i32_over),
                    (zero, i32_under),
                    (zero, huge_pos_big),
                    (zero, not_an_int),
                ] {
                    for path_w in [valid_path, bad_path_nul, bad_path_atom] {
                        let args = [
                            cenv.ctx.brand_raw(path_w),
                            cenv.ctx.brand_raw(uid_w),
                            cenv.ctx.brand_raw(gid_w),
                        ];
                        assert_eq!(
                            CoreFileBifRegistry::call(owner_slot, &mut cenv, &args).into_result(),
                            Err(BifErr::BadArg),
                            "set_owner_nif/3 must raise BadArg"
                        );
                    }
                }
            })
            .expect("bif ctx");
    });
}

/// `bytes` as a whole-byte window `shift` bits (`1..8`) into a parent binary.
fn shifted_binary(ctx: &mut BifCtx<'_>, bytes: &[u8], shift: u8) -> RawWord {
    let mut parent = vec![0u8; bytes.len() + 1];
    for (i, &b) in bytes.iter().enumerate() {
        parent[i] |= b >> shift;
        parent[i + 1] = b << (8 - shift);
    }
    let parent = alloc_binary_raw(&mut ctx.heap, &parent);
    alloc_sub_bin_raw(&mut ctx.heap, 0, shift, parent, 0, bytes.len()).unwrap()
}

#[test]
fn file_paths_and_writes_accept_shifted_whole_byte_binaries_like_otp() {
    let otp = OtpInstallation::discover().expect("discover OTP installation");
    otp.require_pinned_version().expect("pinned OTP");
    let dir = tempfile::tempdir().unwrap();
    let otp_path = dir.path().join("otp.bin");
    let dream_path = dir.path().join("dream.bin");
    let oracle = run_erl_eval(
        &otp,
        &format!(
            concat!(
                "Shift = fun(B, N) -> S = byte_size(B), P = 8 - N, ",
                "<<_:N, W:S/binary, _/bits>> = <<0:N, B/binary, 0:P>>, W end, ",
                "{{ok, Fd}} = file:open(Shift(<<\"{}\">>, 3), [read, write, raw, binary]), ",
                "ok = file:write(Fd, Shift(<<\"hello \">>, 5)), ",
                "ok = file:write(Fd, [Shift(binary:copy(<<\"w\">>, 100), 7), $! | Shift(<<\"tail\">>, 1)]), ",
                "ok = file:pwrite(Fd, 0, Shift(<<\"J\">>, 1)), ",
                "io:format(\"~w\", [file:write(Fd, <<1:3>>)]), halt()."
            ),
            otp_path.display()
        ),
    );
    assert_eq!(oracle, "{error,badarg}");

    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let mut owner = RegionOwner::with_capacity(4096, 512);
    with_core_file_registry(Arc::new(CoreFileRegistry::new()), || {
        let mut call = |name, arity, build: &dyn Fn(&mut BifCtx<'_>) -> Vec<RawWord>| {
            call_file(&mut owner, &atoms, &ets, "prim_file", name, arity, build)
        };
        // `prim_file:open/2` encodes the name before it opens the file.
        let name = call("internal_name2native", 1, &|ctx| {
            vec![shifted_binary(ctx, dream_path.as_os_str().as_bytes(), 3)]
        });
        let opened = call("open_nif", 2, &|ctx| {
            let modes = alloc_atom_list(ctx, &atoms, &["read", "write", "binary"]);
            vec![name, modes]
        });
        call("write_nif", 2, &|ctx| {
            let fd = ctx.heap.young[opened.ptr_index() + 2];
            vec![fd, shifted_binary(ctx, b"hello ", 5)]
        });
        call("write_nif", 2, &|ctx| {
            let fd = ctx.heap.young[opened.ptr_index() + 2];
            let (long, tail) = (
                shifted_binary(ctx, &[b'w'; 100], 7),
                shifted_binary(ctx, b"tail", 1),
            );
            let rest = ctx.heap.alloc_cons(RawWord::small(i64::from(b'!')), tail);
            vec![fd, ctx.heap.alloc_cons(long, rest)]
        });
        call("pwrite_nif", 3, &|ctx| {
            let fd = ctx.heap.young[opened.ptr_index() + 2];
            vec![fd, RawWord::small(0), shifted_binary(ctx, b"J", 1)]
        });
        let fd = owner.young[opened.ptr_index() + 2];
        let bits = call_file_ret(
            &mut owner,
            &atoms,
            &ets,
            RawWord::NIL,
            ("prim_file", "write_nif", 2),
            |ctx| {
                let parent = alloc_binary_raw(&mut ctx.heap, &[0b0010_0000]);
                vec![
                    fd,
                    alloc_sub_bin_raw(&mut ctx.heap, 3, 0, parent, 0, 0).unwrap(),
                ]
            },
        );
        assert!(matches!(bits.into_result(), Err(BifErr::BadArg)));
    });

    let written = std::fs::read(&dream_path).unwrap();
    assert_eq!(written, std::fs::read(&otp_path).unwrap());
    let expected = [&b"Jello "[..], &[b'w'; 100], b"!tail"].concat();
    assert_eq!(written, expected);
}

/// Enters a fresh VM on this thread, so filename settings a test installs stay
/// out of every other test; the settings revert when the guard drops.
fn enter_isolated_vm() -> dreamvm_resources::vm_settings::ContextGuard {
    use dreamvm_resources::env_store::EnvStore;
    use dreamvm_resources::vm_settings::{VmContext, enter};

    enter(VmContext::new(Arc::new(EnvStore::from_pairs::<
        _,
        &str,
        &str,
    >([]))))
}

#[test]
fn is_translatable_checks_utf8_across_blocks_of_a_shifted_binary() {
    use dreamvm_resources::env_store::EnvStore;
    use dreamvm_resources::vm_settings::{NativeNameEncoding, VmContext, enter};

    // Latin-1 names accept every byte, so the result must not depend on the host locale.
    let vm = VmContext::new(Arc::new(EnvStore::from_pairs::<_, &str, &str>([])));
    vm.settings()
        .set_native_name_encoding(Some(NativeNameEncoding::Utf8));
    let _entered = enter(vm);

    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let mut owner = RegionOwner::with_capacity(4096, 512);
    // A three-byte character at each position around the 4096-byte block end.
    for start in 4093..=4096 {
        let valid = [&vec![b'a'; start][..], "\u{20ac}".as_bytes(), &[b'b'; 5000]].concat();
        let cut_short = &valid[..start + 2];
        let mut broken = valid.clone();
        broken[start + 2] = b'x';
        for (bytes, expected) in [
            (&valid[..], "true"),
            (cut_short, "false"),
            (&broken, "false"),
        ] {
            for shift in [0, 1, 3, 7] {
                let res = call_file(
                    &mut owner,
                    &atoms,
                    &ets,
                    "prim_file",
                    "is_translatable",
                    1,
                    |ctx| match shift {
                        0 => vec![alloc_binary_raw(&mut ctx.heap, bytes)],
                        _ => vec![shifted_binary(ctx, bytes, shift)],
                    },
                );
                let expected = RawWord::atom(atoms.intern(expected));
                assert_eq!(res, expected, "start {start}, shift {shift}");
            }
        }
    }
}

/// `set_cwd/1` admits a name at the path limit before it reads any of it, so an
/// oversized binary is refused without a UTF-8 scan, while an admitted name that is
/// not UTF-8 is still `{error, no_translation}`.
#[test]
fn set_cwd_applies_the_path_limit_before_the_utf8_check() {
    const MAX: usize = dreamvm_bif_io::core_file::MAX_FILE_PATH_BYTES;
    let _vm = enter_isolated_vm();
    dreamvm_bif_io::set_native_name_encoding(Some(dreamvm_bif_io::NativeNameEncoding::Utf8));
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let mut owner = RegionOwner::with_capacity(4096, 512);
    with_core_file_registry(Arc::new(CoreFileRegistry::new()), || {
        for (name, shift) in [(vec![b'a'; MAX + 1], 0), (vec![0xff; MAX + 1], 3)] {
            let ret = call_file_ret(
                &mut owner,
                &atoms,
                &ets,
                RawWord::NIL,
                ("prim_file", "set_cwd", 1),
                |ctx| match shift {
                    0 => vec![alloc_binary_raw(&mut ctx.heap, &name)],
                    _ => vec![shifted_binary(ctx, &name, shift)],
                },
            );
            assert_eq!(ret.into_result().unwrap_err(), BifErr::SystemLimit);
        }
        for name in [&b"a\xff"[..], &[0xff; 5000][..]] {
            let reply = call_file_term(
                &mut owner,
                &atoms,
                &ets,
                ("prim_file", "set_cwd", 1),
                |ctx| vec![alloc_binary_raw(&mut ctx.heap, name)],
            );
            assert_eq!(reply, "{error,no_translation}");
        }
    });
}

#[test]
fn native_names_past_the_path_limit_answer_enametoolong() {
    const MAX: usize = dreamvm_bif_io::core_file::MAX_FILE_PATH_BYTES;
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let mut owner = RegionOwner::with_capacity(4096, 512);
    let terminated = |len| [&vec![b'a'; len][..], &[0]].concat();
    with_core_file_registry(Arc::new(CoreFileRegistry::new()), || {
        // The last is refused from its length alone.
        for name in [terminated(MAX + 1), terminated(1 << 20)] {
            let res = call_file(
                &mut owner,
                &atoms,
                &ets,
                "prim_file",
                "read_info_nif",
                2,
                |ctx| vec![shifted_binary(ctx, &name, 3), RawWord::small(1)],
            );
            owner
                .with_turn_read(res, |read, root| {
                    let elem = |i| read.tuple_element_1based(root, i).map(|w| w.raw());
                    assert_eq!(elem(1), Some(RawWord::atom(atoms.intern("error"))));
                    assert_eq!(elem(2), Some(RawWord::atom(atoms.intern("enametoolong"))));
                })
                .unwrap();
        }
    });
}

/// `prim_file_nif.c` checks the other arguments of `open_nif`, `read_info_nif` and `set_time_nif`
/// before it reads the name. `prim_file` does not export these, so OTP cannot be asked directly.
#[test]
fn a_bad_argument_raises_badarg_before_an_oversized_native_name_is_refused() {
    const MAX: usize = dreamvm_bif_io::core_file::MAX_FILE_PATH_BYTES;
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let mut owner = RegionOwner::with_capacity(4096, 512);
    let name = vec![b'a'; MAX + 1];
    let bad = RawWord::atom(atoms.intern("bad"));
    let zero = RawWord::small(0);
    with_core_file_registry(Arc::new(CoreFileRegistry::new()), || {
        for (function, rest) in [
            ("read_info_nif", &[bad][..]),
            ("open_nif", &[bad]),
            ("set_time_nif", &[bad, zero, zero]),
            ("set_time_nif", &[zero, bad, zero]),
            ("set_time_nif", &[zero, zero, bad]),
        ] {
            let arity = u8::try_from(rest.len() + 1).unwrap();
            let ret = call_file_ret(
                &mut owner,
                &atoms,
                &ets,
                RawWord::NIL,
                ("prim_file", function, arity),
                |ctx| [&[shifted_binary(ctx, &name, 3)], rest].concat(),
            );
            assert!(
                matches!(ret.into_result(), Err(BifErr::BadArg)),
                "{function}"
            );
        }
    });
}

/// Renders a result term the way `io:format("~w", [Term])` does, for the shapes
/// the native file calls answer: atoms, integers, lists, tuples and binaries.
fn render_term(owner: &RegionOwner, atoms: &AtomTable, w: RawWord) -> String {
    use dreamvm_core_word::TAG_TUPLE;
    if w == RawWord::NIL {
        return "[]".to_owned();
    }
    if let Some(n) = w.as_small() {
        return n.to_string();
    }
    if let Some(atom) = w.as_atom() {
        let known = [
            "ok",
            "error",
            "no_translation",
            "einval",
            "badarg",
            "enoent",
            "enotsup",
            "eisdir",
            "file_info",
        ];
        return known
            .into_iter()
            .find(|name| atoms.intern(name) == atom)
            .unwrap_or("<unknown atom>")
            .to_owned();
    }
    if w.tag() == TAG_CONS {
        let mut items = Vec::new();
        let mut cur = w;
        while cur.tag() == TAG_CONS {
            items.push(render_term(owner, atoms, owner.young[cur.ptr_index()]));
            cur = owner.young[cur.ptr_index() + 1];
        }
        return format!("[{}]", items.join(","));
    }
    if w.tag() == TAG_TUPLE {
        let idx = w.ptr_index();
        let arity = RawWord::header_payload(owner.young[idx].0);
        let items: Vec<String> = (1..=arity)
            .map(|i| render_term(owner, atoms, owner.young[idx + i]))
            .collect();
        return format!("{{{}}}", items.join(","));
    }
    let read = TurnRead::new([&owner.young, &owner.old, &owner.lit, &[]], &owner.bins);
    let Some(bytes) = read_binary(&read, read.brand(w)) else {
        return "<opaque>".to_owned();
    };
    let bytes: Vec<String> = bytes.as_slice().iter().map(u8::to_string).collect();
    format!("<<{}>>", bytes.join(","))
}

fn call_file_term(
    owner: &mut RegionOwner,
    atoms: &AtomTable,
    ets: &EtsRegistry,
    (module, name, arity): (&str, &str, u8),
    build_args: impl FnOnce(&mut BifCtx<'_>) -> Vec<RawWord>,
) -> String {
    let w = call_file(owner, atoms, ets, module, name, arity, build_args);
    render_term(owner, atoms, w)
}

/// Native integer and name arguments follow `prim_file_nif.c`: `enif_get_int`
/// admits a C `int` and nothing else, and a name that is not a binary, or holds an
/// interior NUL, is `{error, einval}` from `efile_marshal_path` once the other
/// arguments have been admitted.
#[test]
fn native_calls_admit_c_ints_and_refuse_bad_names_with_einval() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("probe.bin");
    std::fs::write(&file, b"x").unwrap();
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let mut owner = RegionOwner::with_capacity(8192, 512);
    let not_a_name = RawWord::atom(atoms.intern("not_a_name"));
    let zero = RawWord::small(0);

    with_core_file_registry(Arc::new(CoreFileRegistry::new()), || {
        // `get_device_cwd_nif/1` decodes its drive with `enif_get_int`.
        assert_eq!(
            call_file_term(
                &mut owner,
                &atoms,
                &ets,
                ("prim_file", "get_device_cwd_nif", 1),
                |_| vec![zero]
            ),
            "{error,enotsup}"
        );
        for bad_drive in [i64::from(i32::MAX) + 1, i64::from(i32::MIN) - 1] {
            let ret = call_file_ret(
                &mut owner,
                &atoms,
                &ets,
                RawWord::NIL,
                ("prim_file", "get_device_cwd_nif", 1),
                |ctx| {
                    vec![dreamvm_core_heap::bigint::from_i64(
                        &mut ctx.heap,
                        bad_drive,
                    )]
                },
            );
            assert_eq!(
                ret.into_result().unwrap_err(),
                BifErr::BadArg,
                "{bad_drive}"
            );
        }

        // `read_info_nif/2` decodes FollowLinks with `enif_get_int`: a boolean, or an
        // integer wider than `int`, is badarg.
        for bad_follow in [RawWord::atom(ATOM_TRUE), RawWord::atom(ATOM_FALSE)] {
            let ret = call_file_ret(
                &mut owner,
                &atoms,
                &ets,
                RawWord::NIL,
                ("prim_file", "read_info_nif", 2),
                |ctx| {
                    vec![
                        alloc_binary_raw(&mut ctx.heap, file.as_os_str().as_bytes()),
                        bad_follow,
                    ]
                },
            );
            assert_eq!(ret.into_result().unwrap_err(), BifErr::BadArg);
        }
        let ret = call_file_ret(
            &mut owner,
            &atoms,
            &ets,
            RawWord::NIL,
            ("prim_file", "read_info_nif", 2),
            |ctx| {
                vec![
                    alloc_binary_raw(&mut ctx.heap, file.as_os_str().as_bytes()),
                    dreamvm_core_heap::bigint::from_i64(&mut ctx.heap, i64::from(i32::MAX) + 1),
                ]
            },
        );
        assert_eq!(ret.into_result().unwrap_err(), BifErr::BadArg);

        // A name that is not a binary, or has an interior NUL, is `{error, einval}`
        // after the integers are admitted (`set_time_nif/4`, `set_permissions_nif/2`,
        // `set_owner_nif/3`, `read_info_nif/2`).
        for interior_nul in [false, true] {
            let name = |ctx: &mut BifCtx<'_>| {
                if interior_nul {
                    alloc_binary_raw(&mut ctx.heap, b"a\0b")
                } else {
                    not_a_name
                }
            };
            for (function, rest) in [
                ("set_time_nif", &[zero, zero, zero][..]),
                ("set_permissions_nif", &[RawWord::small(0o644)]),
                ("set_owner_nif", &[zero, zero]),
                ("read_info_nif", &[RawWord::small(1)]),
            ] {
                let arity = u8::try_from(rest.len() + 1).unwrap();
                assert_eq!(
                    call_file_term(
                        &mut owner,
                        &atoms,
                        &ets,
                        ("prim_file", function, arity),
                        |ctx| { [&[name(ctx)], rest].concat() }
                    ),
                    "{error,einval}",
                    "{function} (interior NUL: {interior_nul})"
                );
            }
        }

        // A native name must end in a NUL, and a NUL-terminated one must hold no other.
        for (bytes, what) in [
            (&b"a"[..], "unterminated"),
            (b"", "empty"),
            (b"a\0b\0", "interior NUL"),
        ] {
            assert_eq!(
                call_file_term(
                    &mut owner,
                    &atoms,
                    &ets,
                    ("prim_file", "read_info_nif", 2),
                    |ctx| vec![alloc_binary_raw(&mut ctx.heap, bytes), RawWord::small(1)]
                ),
                "{error,einval}",
                "{what}"
            );
        }

        // Any run of trailing NULs ends a name, as `has_invalid_null_termination` allows.
        let doubly_terminated = call_file_term(
            &mut owner,
            &atoms,
            &ets,
            ("prim_file", "read_info_nif", 2),
            |ctx| {
                let mut name = file.as_os_str().as_bytes().to_vec();
                name.extend([0, 0]);
                vec![alloc_binary_raw(&mut ctx.heap, &name), RawWord::small(1)]
            },
        );
        assert!(
            doubly_terminated.starts_with("{file_info,"),
            "{doubly_terminated}"
        );
    });
}

/// `efile_open` adds `O_DIRECTORY` to the access the modes selected, so a
/// writable directory open fails as the host fails it instead of being opened
/// read-only; `proplist_get_value(time, Opts, local)` selects a bare `time` as
/// `true`, which `adjust_times/2` then refuses.
#[test]
fn directory_open_and_bare_time_option_match_otp() {
    let otp = OtpInstallation::discover().expect("discover OTP installation");
    otp.require_pinned_version().expect("pinned OTP");
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing");
    let otp_out = run_erl_eval(
        &otp,
        &format!(
            concat!(
                "P = \"{p}\", ",
                "io:format(\"~w|~w|~w|~w|~w|~w|~w|~w|~w~n\", [",
                "prim_file:open(P, [write, directory]), ",
                "prim_file:open(P, [append, directory]), ",
                "prim_file:open(P, [read, write, directory]), ",
                "prim_file:read_file_info(P, [time]), ",
                "prim_file:read_file_info(\"{m}\", [time]), ",
                "prim_file:read_file_info(P, [time, {{time, posix}}]), ",
                "prim_file:read_file_info(\"{m}\", [time|tail]), ",
                "element(1, prim_file:read_file_info(P, [{{time, posix}}|tail])), ",
                "try prim_file:read_file_info(P, [other|tail]) ",
                "catch error:E -> E end]), halt()."
            ),
            p = dir.path().display(),
            m = missing.display(),
        ),
    );
    assert_eq!(
        otp_out.trim(),
        concat!(
            "{error,einval}|{error,einval}|{error,einval}|{error,badarg}|{error,enoent}|",
            "{error,badarg}|{error,enoent}|ok|function_clause"
        )
    );

    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let mut owner = RegionOwner::with_capacity(8192, 512);
    let dir_bytes = dir.path().as_os_str().as_bytes().to_vec();
    let missing_bytes = missing.as_os_str().as_bytes().to_vec();
    // `open_nif/2` takes a native, NUL-terminated name.
    let native_dir = [&dir_bytes[..], &[0]].concat();
    with_core_file_registry(Arc::new(CoreFileRegistry::new()), || {
        let open = |owner: &mut RegionOwner, modes: &[&str]| {
            call_file_term(owner, &atoms, &ets, ("prim_file", "open_nif", 2), |ctx| {
                let modes = alloc_atom_list(ctx, &atoms, modes);
                vec![alloc_binary_raw(&mut ctx.heap, &native_dir), modes]
            })
        };
        assert_eq!(open(&mut owner, &["write", "directory"]), "{error,einval}");
        assert_eq!(open(&mut owner, &["append", "directory"]), "{error,einval}");
        assert_eq!(
            open(&mut owner, &["read", "write", "directory"]),
            "{error,einval}"
        );
        // The read-only directory open is unchanged.
        assert!(open(&mut owner, &["read", "directory"]).starts_with("{ok,"));

        let info = |owner: &mut RegionOwner, path: &[u8], opts: &[&str]| {
            call_file_term(
                owner,
                &atoms,
                &ets,
                ("prim_file", "read_file_info", 2),
                |ctx| {
                    let opts = opts
                        .iter()
                        .map(|opt| match *opt {
                            "posix" => {
                                let time = RawWord::atom(atoms.intern("time"));
                                let posix = RawWord::atom(atoms.intern("posix"));
                                ctx.heap.alloc_tuple2(time, posix)
                            }
                            bare => RawWord::atom(atoms.intern(bare)),
                        })
                        .collect::<Vec<_>>();
                    vec![
                        alloc_binary_raw(&mut ctx.heap, path),
                        ctx.heap.alloc_word_list(&opts),
                    ]
                },
            )
        };
        assert_eq!(info(&mut owner, &dir_bytes, &["time"]), "{error,badarg}");
        assert_eq!(
            info(&mut owner, &missing_bytes, &["time"]),
            "{error,enoent}"
        );
        assert_eq!(
            info(&mut owner, &dir_bytes, &["time", "posix"]),
            "{error,badarg}"
        );

        // The scan stops at the first `time`, so what follows it is never read.
        let info_tail = |owner: &mut RegionOwner, path: &[u8], head: &[&str]| {
            call_file_term(
                owner,
                &atoms,
                &ets,
                ("prim_file", "read_file_info", 2),
                |ctx| {
                    let items = head
                        .iter()
                        .map(|opt| match *opt {
                            "posix" => {
                                let time = RawWord::atom(atoms.intern("time"));
                                let posix = RawWord::atom(atoms.intern("posix"));
                                ctx.heap.alloc_tuple2(time, posix)
                            }
                            other => RawWord::atom(atoms.intern(other)),
                        })
                        .collect::<Vec<_>>();
                    let tail = RawWord::atom(atoms.intern("tail"));
                    let mut list = tail;
                    for item in items.iter().rev() {
                        list = ctx.heap.alloc_cons(*item, list);
                    }
                    vec![alloc_binary_raw(&mut ctx.heap, path), list]
                },
            )
        };
        assert_eq!(
            info_tail(&mut owner, &missing_bytes, &["time"]),
            "{error,enoent}"
        );
        assert!(info_tail(&mut owner, &dir_bytes, &["posix"]).starts_with("{ok,"));
        // An improper tail reached without a match is OTP's `function_clause`.
        let call = call_file_ret(
            &mut owner,
            &atoms,
            &ets,
            RawWord::NIL,
            ("prim_file", "read_file_info", 2),
            |ctx| {
                let tail = RawWord::atom(atoms.intern("tail"));
                let other = RawWord::atom(atoms.intern("other"));
                vec![
                    alloc_binary_raw(&mut ctx.heap, &dir_bytes),
                    ctx.heap.alloc_cons(other, tail),
                ]
            },
        );
        assert!(call.is_cold_outcome());
        let function_clause = RawWord::atom(atoms.intern("function_clause"));
        assert!(matches!(
            take_pending_cold_outcome().as_deref(),
            Some(BifColdOutcome::Exception {
                class: ExcClass::Error,
                reason_raw,
                is_nif_error: false,
            }) if *reason_raw == function_clause
        ));
    });
}

/// With `+fnu`, a name that is not valid UTF-8 is not translatable: `set_cwd/1`
/// refuses a binary holding one before it changes directory, and `list_dir/1`
/// follows the `+fnu{w,i,e}` warning mode while `list_dir_all/1` keeps the raw
/// name as a binary.
#[test]
fn untranslatable_names_follow_the_warning_mode_in_cwd_and_listings() {
    use dreamvm_bif_io::{
        FilenameWarningMode, NativeNameEncoding, set_filename_warning_mode,
        set_native_name_encoding,
    };

    let otp = OtpInstallation::discover().expect("discover OTP installation");
    otp.require_pinned_version().expect("pinned OTP");
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(std::ffi::OsStr::from_bytes(b"bad\xffname")),
        b"x",
    )
    .unwrap();
    let dir_bytes = dir.path().as_os_str().as_bytes().to_vec();
    let oracle = |flag: &str| {
        run_erl_flags(
            &otp,
            &[flag],
            &format!(
                concat!(
                    "P = \"{}\", ",
                    "io:format(\"~w|~w|~w~n\", [prim_file:set_cwd(<<255>>), ",
                    "prim_file:list_dir(P), prim_file:list_dir_all(P)]), halt()."
                ),
                dir.path().display()
            ),
        )
        .lines()
        // The default warning mode reports the skipped name on the logger.
        .find(|line| line.starts_with("{error,no_translation}|"))
        .expect("oracle line")
        .to_owned()
    };

    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    // Settings live on a VM entered for this test alone, so parallel tests never
    // see each other's filename policy.
    let _vm = enter_isolated_vm();
    set_native_name_encoding(Some(NativeNameEncoding::Utf8));
    for (flag, mode) in [
        ("+fnu", FilenameWarningMode::Warning),
        ("+fnui", FilenameWarningMode::Ignore),
        ("+fnue", FilenameWarningMode::Error),
    ] {
        set_filename_warning_mode(Some(mode));
        let want = oracle(flag);
        let mut owner = RegionOwner::with_capacity(8192, 512);
        let got = with_core_file_registry(Arc::new(CoreFileRegistry::new()), || {
            let mut call = |name: &str, arg: Vec<u8>| {
                call_file_term(&mut owner, &atoms, &ets, ("prim_file", name, 1), |ctx| {
                    vec![alloc_binary_raw(&mut ctx.heap, &arg)]
                })
            };
            [
                call("set_cwd", vec![255]),
                call("list_dir", dir_bytes.clone()),
                call("list_dir_all", dir_bytes.clone()),
            ]
            .join("|")
        });
        assert_eq!(got, want, "{flag}");
    }
}
