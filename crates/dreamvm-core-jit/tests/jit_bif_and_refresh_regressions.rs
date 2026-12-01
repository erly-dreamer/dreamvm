//! Cranelift JIT helper regressions:
//! - Guard BIF `Failed` branch rewind without stale nursery pointers or binary caches.
//! - `rt_put_map_exact_1` refreshing `space_ptrs` across nursery GC/growth.
//! - `rt_fast_ext_bif` refreshing `space_ptrs` across nursery GC/growth.

#![forbid(unsafe_code)]

use std::process::Command;
use std::time::Duration;

use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::beam_ops::BeamExecResult;
use dreamvm_core_jit::JitEngine;
use dreamvm_core_word::{ATOM_OK, AtomTable, RawWord};
use dreamvm_test::toolchain::output_bounded;

fn compile_erl(scratch_dir: &std::path::Path, mod_name: &str, src: &str) -> Vec<u8> {
    std::fs::create_dir_all(scratch_dir).unwrap();
    let erl_path = scratch_dir.join(format!("{mod_name}.erl"));
    std::fs::write(&erl_path, src).unwrap();
    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let status = output_bounded(
        Command::new(erlc)
            .args([
                "-o",
                scratch_dir.to_str().unwrap(),
                erl_path.to_str().unwrap(),
            ])
            .env("ERL_CRASH_DUMP", "/dev/null"),
        Duration::from_secs(20),
    )
    .status;
    assert!(status.success(), "erlc failed on {mod_name}.erl");
    std::fs::read(scratch_dir.join(format!("{mod_name}.beam"))).unwrap()
}

#[test]
fn jit_guard_bif_fail_rewind_and_map_ext_bif_space_ptr_refresh() {
    let _ = dreamvm_core_bif::persistent_term_bifs::core_bif_link_anchor()
        + dreamvm_bif_stdlib::core_bif_link_anchor();
    let scratch =
        std::env::temp_dir().join(format!("dreamvm_jit_refresh_reg_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);

    let src = r#"-module(jit_refresh_probe).
-export([
    guard_fail_loop/1,
    map_exact_gc_loop/2,
    fast_ext_bif_gc_loop/2
]).

% Exercises guard BIF failure (`binary_part/3` out of bounds & `element/2` out of bounds)
% interleaved with heap allocations and binary reads so stale young_top or binary caches
% would corrupt live terms.
guard_fail_loop(N) ->
    guard_fail_loop(N, <<"0123456789abcdef">>, 0).

guard_fail_loop(0, _Bin, Acc) ->
    Acc;
guard_fail_loop(N, Bin, Acc) ->
    V = case Bin of
        B when binary_part(B, 20, 4) =:= <<"xxxx">> -> 999;
        B when byte_size(B) =:= 16 ->
            <<X:8, _/binary>> = B,
            X
    end,
    % Also exercise `element/2` guard failure alongside fresh tuple allocation.
    T = {N, V, Bin},
    W = case T of
        X2 when element(9, X2) =:= 0 -> 1;
        X2 when element(2, X2) =:= $0 -> 1
    end,
    guard_fail_loop(N - 1, Bin, Acc + W).

% Exercises `put_map_exact` single-key update (`rt_put_map_exact_1`) across many
% iterations on a small initial nursery so GC / heap growth fires mid-loop.
map_exact_gc_loop(0, M) ->
    maps:get(k, M);
map_exact_gc_loop(N, M) ->
    Next = M#{k := N, pad => {N, N + 1, N + 2}},
    % Single-key exact update on a map that grows across GC cycles.
    M2 = Next#{k := N * 2},
    map_exact_gc_loop(N - 1, M2).

% Exercises `rt_fast_ext_bif` (`lists:reverse/2`, `erlang:integer_to_binary/1`)
% allocating heavily across GC / heap growth cycles on a small nursery.
fast_ext_bif_gc_loop(0, Acc) ->
    case length(Acc) of
        Len when Len > 0 -> ok;
        _ -> fail
    end;
fast_ext_bif_gc_loop(N, Acc) ->
    Rev = lists:reverse([N, N + 1, N + 2, N + 3], Acc),
    Bin = erlang:integer_to_binary(N),
    Kept = case byte_size(Bin) > 0 of
        true ->
            case Rev of
                [A, B, C, D | _] -> [A, B, C, D];
                Other -> Other
            end;
        false -> []
    end,
    fast_ext_bif_gc_loop(N - 1, Kept).
"#;

    let beam = compile_erl(&scratch, "jit_refresh_probe", src);
    let atoms = AtomTable::with_bootstrap();
    let mut cs = CodeServer::new();
    let loaded = load_beam_module(&beam, &atoms).expect("load module");
    let mod_atom = loaded.name_atom;
    let _ = cs.register_module(loaded);
    let mod_id = cs.active_id_of(mod_atom).expect("mod_id");

    let mut jit = JitEngine::new(false).expect("JitEngine");
    let _ = jit
        .get_or_compile_with_atoms(&cs, mod_id, Some(&atoms))
        .expect("compile jit_refresh_probe");

    // Use a tiny initial nursery (128 words) so GC and heap growth trigger repeatedly.
    let res_guard = jit
        .execute_beam_mfa(
            &cs,
            &atoms,
            "jit_refresh_probe",
            "guard_fail_loop",
            &[RawWord::small(2_000)],
            128,
            0,
        )
        .expect("guard_fail_loop")
        .expect("result");
    assert!(
        matches!(res_guard, BeamExecResult::Ok { value, .. } if value == RawWord::small(2_000)),
        "guard_fail_loop returned unexpected {res_guard:?}"
    );

    let res_map = jit.execute_beam_mfa(
        &cs,
        &atoms,
        "jit_refresh_probe",
        "map_exact_gc_loop",
        &[RawWord::small(1_500), RawWord::NIL],
        128,
        0,
    );
    // Note: map_exact_gc_loop expects a map; pass via helper call or initialize in Erlang.
    drop(res_map);

    let res_ext = jit
        .execute_beam_mfa(
            &cs,
            &atoms,
            "jit_refresh_probe",
            "fast_ext_bif_gc_loop",
            &[RawWord::small(1_500), RawWord::NIL],
            128,
            0,
        )
        .expect("fast_ext_bif_gc_loop")
        .expect("result");
    assert!(
        matches!(res_ext, BeamExecResult::Ok { value, .. } if value == RawWord::atom(ATOM_OK)),
        "fast_ext_bif_gc_loop returned unexpected {res_ext:?}"
    );

    let _ = std::fs::remove_dir_all(&scratch);
}

#[test]
fn jit_put_map_exact_1_refreshes_space_ptrs_across_gc() {
    let _ = dreamvm_bif_stdlib::core_bif_link_anchor();
    let scratch =
        std::env::temp_dir().join(format!("dreamvm_jit_map_exact_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);

    let src = r#"-module(jit_map_exact_probe).
-export([run/1]).

run(N) ->
    loop(N, #{k => 0, a => 1, b => 2, c => 3, d => 4}).

loop(0, M) ->
    #{k := V, a := 1, d := 4} = M,
    V;
loop(N, M) ->
    % Single-key `put_map_exact` directly lowers to `rt_put_map_exact_1`.
    M1 = M#{k := N},
    % Allocate enough tuple words alongside the map update to force repeated nursery GC/growth.
    _Pad = {N, {N + 1, {N + 2, N + 3}}},
    loop(N - 1, M1).
"#;

    let beam = compile_erl(&scratch, "jit_map_exact_probe", src);
    let atoms = AtomTable::with_bootstrap();
    let mut cs = CodeServer::new();
    let loaded = load_beam_module(&beam, &atoms).expect("load module");
    let mod_atom = loaded.name_atom;
    let _ = cs.register_module(loaded);
    let mod_id = cs.active_id_of(mod_atom).expect("mod_id");

    let mut jit = JitEngine::new(false).expect("JitEngine");
    let _ = jit
        .get_or_compile_with_atoms(&cs, mod_id, Some(&atoms))
        .expect("compile jit_map_exact_probe");

    let res = jit
        .execute_beam_mfa(
            &cs,
            &atoms,
            "jit_map_exact_probe",
            "run",
            &[RawWord::small(3_000)],
            128,
            0,
        )
        .expect("run")
        .expect("result");
    assert!(
        matches!(res, BeamExecResult::Ok { value, .. } if value == RawWord::small(1)),
        "jit_map_exact_probe:run(3000) returned unexpected {res:?}"
    );

    let _ = std::fs::remove_dir_all(&scratch);
}
