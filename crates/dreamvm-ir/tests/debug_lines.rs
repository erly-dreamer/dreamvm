//! Stack-frame file resolution and line-debugger marker retention.

use dreamvm_ir::{DreamModule, Instruction, lower};
use dreamvm_loader::Operand as DisasmOperand;
use erly_beam_disasm::Instruction as DisasmInstruction;
use erly_symbols::Atom;
use support::{instr, opcode};

mod support;
use support::lowering::{lower_fixture, make_bif_table, one_function_module};

// ---------------------------------------------------------------------------
// Stack-frame file resolution -- OTP's `{file, _}` slot naming
//
// OTP names a frame's `{file, _}` slot two different ways
// (`beam_file.c::beamfile_read_line` + `utils.c::erts_build_mfa_item`):
//
//   * The module's own source (`LineFile::Source`, wire fname index 0) is
//     ALWAYS the implicit `<module>.erl` -- the `CInf` `source` path is never
//     consulted -- so `lists` (built from `/buildroot/.../lists.erl`) reports
//     `{file, "lists.erl"}`.
//   * A NAMED file (`LineFile::Named`, an `-include`d header or an escript /
//     absolute-path build's primary entry) is rendered VERBATIM, directory
//     component intact.
//
// The lowering distinguishes them by membership in `line_table.files` (the
// verbatim named set). These two tests pin both arms; a regression to the old
// unconditional-basename behaviour reds the named-verbatim case.
// ---------------------------------------------------------------------------

/// Build a one-function module whose single covered instruction has source
/// location `(file, line)`, with `named_files` as the `Line` chunk's named-file
/// list. The body is `label / func_info / label / line / return`.
fn one_line_module(
    module_name: &str,
    func_name: &str,
    file: &str,
    line: u32,
    named_files: Vec<String>,
) -> dreamvm_loader::ModuleRepr {
    use erly_beam_disasm::SourceLocation;
    use erly_beam_format::LineTable;
    use std::str::FromStr;

    let line_instr = DisasmInstruction {
        op: opcode("line", 153, 1),
        args: vec![DisasmOperand::U(1)],
        location: Some(SourceLocation {
            file: file.into(),
            line,
        }),
    };

    let mut module = one_function_module(
        module_name,
        func_name,
        0,
        2,
        vec![
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(1)]),
            instr(
                opcode("func_info", 2, 3),
                vec![
                    DisasmOperand::Atom(Some(Atom::from_str(module_name).unwrap())),
                    DisasmOperand::Atom(Some(Atom::from_str(func_name).unwrap())),
                    DisasmOperand::U(0),
                ],
            ),
            instr(opcode("label", 1, 1), vec![DisasmOperand::U(2)]),
            line_instr,
            instr(opcode("return", 19, 0), vec![]),
        ],
    );
    // Only `files` is consulted by the frame-file resolver; the other fields
    // are inert here.
    module.line_table = Some(LineTable {
        version: 0,
        flags: 0,
        num_instr: 1,
        files: named_files,
        entries: vec![],
    });
    module
}

/// Resolve the `{file, _}` the lowered module reports for its sole `line`
/// marker. Panics if no location was recorded.
fn frame_file(dm: &DreamModule) -> String {
    // The `line` marker is lowered to an `Instruction::Line`; its location is
    // the most-recent-at-or-before any later IP. Walk to the first `Line`
    // instruction's IP and read the resolved file there.
    let line_ip = dm
        .instructions
        .iter()
        .position(|ir| matches!(ir, Instruction::Line { .. }))
        .expect("a Line instruction must be present");
    dm.location_at_ip(line_ip)
        .expect("the Line marker must resolve to a location")
        .file
}

/// A `LineFile::Named` fname literal carrying an absolute path is kept VERBATIM,
/// directory component intact -- matching OTP's `erts_build_mfa_item`, which
/// emits `fname_ptr[file]` unchanged. This is the case the old unconditional
/// basename-stripping got wrong (an escript at `/tmp/foo.escript`, or an
/// absolute-path `-include`, reported the bare basename and diverged).
#[test]
fn named_line_file_is_kept_verbatim_with_directory() {
    let module = one_line_module(
        "m",
        "f",
        "/tmp/inc/foo.hrl",
        3,
        vec!["/tmp/inc/foo.hrl".to_string()],
    );
    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    assert_eq!(
        frame_file(&dm),
        "/tmp/inc/foo.hrl",
        "a named-file fname literal must be emitted verbatim (OTP keeps the \
         full path); a basename-stripping regression would yield \"foo.hrl\""
    );
}

/// The module's own source (`LineFile::Source`) -- the resolved file is the
/// `CInf` `source`, which is NOT in `line_table.files` -- collapses to the
/// implicit `<module>.erl`, even when the `CInf` source was a full build path.
/// Mirrors OTP, where a module built from `/buildroot/.../lists.erl` still
/// reports `{file, "lists.erl"}`.
#[test]
fn source_line_file_collapses_to_module_dot_erl() {
    // The resolved file is a full build path (a `LineFile::Source` entry, so it
    // is NOT among the named files), exactly as the `CInf` source would supply.
    let module = one_line_module(
        "lists",
        "nth_1",
        "/buildroot/otp/lib/stdlib/src/lists.erl",
        322,
        vec![],
    );
    let dm = lower(&module, &make_bif_table()).expect("lower must succeed");
    assert_eq!(
        frame_file(&dm),
        "lists.erl",
        "the module's own source must collapse to <module>.erl regardless of \
         the CInf source path (OTP never names the frame with the build path)"
    );
}

// ---------------------------------------------------------------------------
// Line-debugger marker retention (executable_line / debug_line)
// ---------------------------------------------------------------------------

/// Collect the module's breakpoint sites as OTP's `erl_debugger:breakpoints/1`
/// shape: `(function name, arity) -> sorted, de-duplicated lines`.
fn breakpoint_map(module: &DreamModule) -> std::collections::BTreeMap<(String, u32), Vec<u32>> {
    let mut out: std::collections::BTreeMap<(String, u32), Vec<u32>> = module
        .functions
        .iter()
        .map(|f| {
            (
                (module.atom(f.name).unwrap().as_str().to_owned(), f.arity),
                Vec::new(),
            )
        })
        .collect();
    for (function, line) in module.breakpoint_lines.entries() {
        let f = &module.functions[function as usize];
        out.entry((module.atom(f.name).unwrap().as_str().to_owned(), f.arity))
            .or_default()
            .push(line);
    }
    for lines in out.values_mut() {
        lines.sort_unstable();
        lines.dedup();
    }
    out
}

#[test]
fn debug_line_markers_build_the_breakpoint_line_table() {
    // `erlc +beam_debug_info` output. Differential oracle, OTP 29.0.5 with
    // `erl +D`:
    //
    //   erl_debugger:breakpoints(debug_line_target) ->
    //     {ok, #{{classify,1} => #{5 => false, 7 => false,
    //                              9 => false, 11 => false},
    //            {fib,1}      => #{21 => false, 22 => false, 23 => false},
    //            {module_info,0} => #{}, {module_info,1} => #{},
    //            {run,0}      => #{26 => false, 27 => false},
    //            {sum_list,1} => #{14 => false},
    //            {sum_list,2} => #{17 => false, 19 => false}}}
    //
    // The function-head lines (4, 13, 16, 21, 25) carry `entry`-kind
    // `debug_line` markers, which OTP deletes at load and DREAM does not record
    // -- 21 appears only because `fib(0)` shares its line with fib/1's head and
    // also carries a `line`-kind marker.
    let module = lower_fixture("debug_line_compiled");
    let expected: std::collections::BTreeMap<(String, u32), Vec<u32>> = [
        (("classify".to_owned(), 1), vec![5, 7, 9, 11]),
        (("fib".to_owned(), 1), vec![21, 22, 23]),
        (("module_info".to_owned(), 0), vec![]),
        (("module_info".to_owned(), 1), vec![]),
        (("run".to_owned(), 0), vec![26, 27]),
        (("sum_list".to_owned(), 1), vec![14]),
        (("sum_list".to_owned(), 2), vec![17, 19]),
    ]
    .into_iter()
    .collect();
    assert_eq!(breakpoint_map(&module), expected);
}

#[test]
fn executable_line_markers_are_locations_but_not_breakpoint_sites() {
    // `cover:compile_beam/1` output. OTP's loader records an `executable_line`
    // in the module's line table (jit/asm_load.c `op_executable_line_II`) but
    // never as a line-breakpoint site, so
    // `erl_debugger:breakpoint(cover_target, 5, true)` answers
    // `{error, {unsupported, 5}}` -- "the line exists, but no breakpoint can go
    // there" -- where the same call on the plain-`erlc` build answers
    // `{error, {badkey, 5}}`.
    let cover = lower_fixture("cover_compiled");
    assert!(
        cover.breakpoint_lines.is_empty(),
        "cover instrumentation contributes no breakpoint sites"
    );
    for line in [5, 7, 9, 11, 14, 17, 19, 22] {
        assert!(
            cover.line_map.contains_line(line),
            "cover_target line {line} must be in the location table"
        );
    }
    // Every function is still present, with an empty breakpoint set.
    assert!(breakpoint_map(&cover).values().all(Vec::is_empty));
}

#[test]
fn a_module_without_debug_info_has_no_breakpoint_sites() {
    // The uninstrumented build of the same source: `classify/1`'s body lines
    // never reach the location table at all (no `line` marker is emitted for a
    // clause that cannot raise), which is why OTP answers `{badkey, 5}` rather
    // than `{unsupported, 5}`.
    let plain = lower_fixture("factorial");
    assert!(plain.breakpoint_lines.is_empty());
}
