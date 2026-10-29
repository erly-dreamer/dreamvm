//! Process-owned max-heap limits under retained data and allocation churn.
//!
//! These real-BEAM controls reconstruct the concrete cases recorded in the
//! parity register. They retain the existing max-heap differential's child
//! deadlines and engine bounds, and keep mailbox-accounting controls separate.

mod support;

use std::process::Command;
use std::time::Duration;

const WALL: Duration = Duration::from_secs(30);
const MODULE: &str = "max_heap_size_policy_probe";

fn compact(output: &str) -> String {
    output
        .chars()
        .filter(|character| !character.is_ascii_whitespace())
        .collect()
}

fn compare_entry(entry: &str, expected: &str) {
    compare_entry_with_schedulers(entry, expected, 1);
}

fn compare_entry_with_schedulers(entry: &str, expected: &str, schedulers: usize) {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let directory = support::tempdir("max-heap-policy");
    let fixture = directory.join(format!("{MODULE}.beam"));
    std::fs::write(&fixture, dreamvm_test_fixtures::fixture_bytes(MODULE))
        .expect("stage only the committed max-heap policy fixture");

    let prerequisite = if matches!(
        entry,
        "heap_reservation_edges"
            | "message_fit_send_first_boundaries"
            | "message_fit_strict_boundaries"
            | "introspection_reply_limit"
            | "message_fit_boundaries"
            | "cold_message_edges"
            | "cold_message_edges_raw"
            | "float_message_edges_raw"
            | "identity_message_edges_raw"
    ) {
        // CP_SIZE and S_REDZONE vary with the OTP build. These boundaries pin
        // the selected native-stack JIT without frame pointers, not all builds.
        "true = string:find(erlang:system_info(system_version), \"[jit:ns]\") =/= nomatch, "
    } else {
        ""
    };
    let mut reference = Command::new(otp.executable("erl").expect("pinned erl"));
    let scheduler_arg = format!("{schedulers}:{schedulers}");
    reference
        .args([
            "+S",
            &scheduler_arg,
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-pz",
        ])
        .arg(&directory)
        .args([
            "-eval",
            &format!("{prerequisite}io:format(\"~0p~n\", [{MODULE}:{entry}()]), halt(0)."),
        ]);
    let oracle = support::run_bounded(reference, WALL);
    assert!(
        !oracle.timed_out && oracle.status.success(),
        "C BEAM {entry} failed: {:?}, timed out: {}\nstdout:\n{}\nstderr:\n{}",
        oracle.status,
        oracle.timed_out,
        oracle.stdout,
        oracle.stderr
    );
    assert_eq!(
        compact(&oracle.stdout),
        expected,
        "pinned max-heap {entry} oracle changed\nstderr:\n{}",
        oracle.stderr
    );

    let mut command = Command::new(support::dream_bin());
    if schedulers == 1 {
        command
            .arg("run")
            .arg(&fixture)
            .arg(format!("{MODULE}:{entry}/0"));
    } else {
        // The run subcommand owns one private scheduler. Exercise configured
        // worker counts through the ordinary multi-scheduler entry point.
        command
            .args(["erl", "+S", &scheduler_arg, "-noshell", "-pz"])
            .arg(&directory)
            .args([
                "-eval",
                &format!(
                    "{schedulers} = erlang:system_info(schedulers), \
                     io:format(\"~0p~n\", [{MODULE}:{entry}()]), halt(0)."
                ),
            ]);
    }
    command
        .env("DREAM_OTP_ROOT", otp.root())
        .env("DREAM_SCHEDULERS", schedulers.to_string())
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    let dream = support::run_bounded(command, WALL);
    assert!(
        !dream.timed_out && dream.status.success(),
        "DREAM {entry} failed: {:?}, timed out: {}\nstdout:\n{}\nstderr:\n{}",
        dream.status,
        dream.timed_out,
        dream.stdout,
        dream.stderr
    );
    assert_eq!(
        compact(&dream.stdout),
        compact(&oracle.stdout),
        "max-heap {entry} differs\nDREAM stderr:\n{}\nC BEAM stderr:\n{}",
        dream.stderr,
        oracle.stderr
    );
}

#[test]
fn parked_process_owned_live_data_matches_otp() {
    compare_entry(
        "live",
        "[{1000,{true,alive}},{3000,{true,killed}},{4000,{true,killed}},\
         {6000,{true,killed}},{8000,{true,killed}}]",
    );
}

#[test]
fn discarded_allocation_churn_matches_otp() {
    compare_entry(
        "churn",
        "[{1,normal},{10,normal},{100,normal},{1000,normal}]",
    );
}

#[test]
fn sequence_boxing_boundaries_match_otp() {
    compare_entry(
        "sequence_boundaries",
        "[{otp_edge,1,normal},{otp_edge,10,killed},{otp_edge,100,killed},\
         {resident_edge,1,normal},{resident_edge,10,killed},\
         {resident_edge,100,killed},{boxed,1,normal},{boxed,10,killed},\
         {boxed,100,killed}]",
    );
}

#[test]
fn rebuilt_integer_boxing_identity_matches_otp() {
    compare_entry(
        "integer_identity",
        "[{576460752303423487,true,true,true},\
         {576460752303423488,true,true,false},\
         {1152921504606846975,true,true,false},\
         {1152921504606846976,true,true,false},\
         {1208925819614629174706176,true,true,false}]",
    );
}

#[test]
fn shared_map_binary_shell_retains_original_age_and_identity() {
    compare_entry(
        "shared_map_binary_age",
        "{{128,0},{0,128},{0,128},{0,128},{true,true,1024,40,41}}",
    );
}

#[test]
fn copied_map_binary_shells_retain_distinct_source_identities() {
    compare_entry(
        "copied_map_aliases",
        "{{true,true,true,true,true},{false,false,false,true,true}}",
    );
}

#[test]
fn persistent_map_lookup_retains_global_identity_without_binary_charge() {
    compare_entry(
        "persistent_map_binary_origin",
        "{{true,true,true,1024,41},{0,0}}",
    );
}

#[test]
fn remote_max_heap_kill_refuses_before_collection_completion() {
    compare_entry(
        "remote_kill_phase",
        "{true,killed,true,[gc_major_start,gc_max_heap_size]}",
    );
}

#[test]
fn persistent_snapshot_copies_keys_and_borrows_values() {
    compare_entry(
        "persistent_snapshot_binary_origin",
        "{{false,false,false,false,true,true},true,1024,1024,41,41}",
    );
}

#[test]
fn persistent_value_retains_identity_and_survives_binding_retirement() {
    compare_entry(
        "persistent_retained_value_origin",
        "[{replace,{{true,true},{true,true},true,true,1024,41}},\
         {erase,{{true,true},{true,true},true,true,1024,41}}]",
    );
}

#[test]
fn running_max_heap_kill_refuses_before_collection_completion() {
    compare_entry(
        "running_kill_phase",
        "{killed,true,[gc_major_start,gc_max_heap_size]}",
    );
}

#[test]
fn running_minor_max_heap_kill_preserves_the_first_refused_phase() {
    compare_entry(
        "running_minor_kill_phase",
        "{killed,true,[gc_minor_start,gc_max_heap_size]}",
    );
}

#[test]
fn running_minor_old_space_fallback_matches_otp() {
    compare_entry(
        "running_minor_fallback_phase",
        "{killed,true,[gc_minor_start,gc_minor_end,gc_major_start,gc_max_heap_size]}",
    );
}

#[test]
fn bytecode_heap_reservation_edges_match_otp() {
    compare_entry(
        "heap_reservation_edges",
        "[{111,[]},{112,[]},{113,[]},\
         {114,[gc_minor_start,gc_minor_end,gc_major_start,gc_major_end]},\
         {115,[gc_minor_start,gc_minor_end,gc_major_start,gc_major_end]},\
         {116,[gc_minor_start,gc_minor_end,gc_major_start,gc_major_end]}]",
    );
}

#[test]
fn send_first_message_fit_boundaries_match_otp() {
    compare_entry(
        "message_fit_send_first_boundaries",
        "[{92,{3,40,0}},{93,{3,40,0}},{94,{3,0,40}},{95,{3,0,40}}]",
    );
}

#[test]
fn prior_introspection_does_not_change_message_fit() {
    compare_entry(
        "message_fit_boundaries",
        "[{92,{3,40,0}},{93,{3,40,0}},{94,{3,0,40}},{95,{3,0,40}}]",
    );
}

#[test]
fn equal_free_space_keeps_the_message_fragmented() {
    compare_entry(
        "message_fit_strict_boundaries",
        "[{91,{3,43,0}},{92,{3,0,43}},{93,{3,0,43}}]",
    );
}

#[test]
fn remote_introspection_reply_does_not_pressure_the_target_heap() {
    compare_entry("introspection_reply_limit", "complete");
}

#[test]
fn ordinary_cold_message_edges_match_otp() {
    compare_entry(
        "cold_message_edges",
        "[{108,true,false,9,false},{109,true,false,9,true},{110,true,false,9,true}]",
    );
}

#[test]
fn generated_port_down_copies_cold_reason_edges() {
    compare_entry("cold_port_monitor_reason", "{true,false,9}");
}

#[test]
fn ordinary_cold_message_numeric_rows_match_otp() {
    compare_entry(
        "cold_message_edges_raw",
        "[{108,true,false,9,false,[{old_heap_block_size,0},{heap_block_size,233},{mbuf_size,0},{recent_size,0},{stack_size,4},{old_heap_size,0},{heap_size,225},{bin_vheap_size,0},{bin_vheap_block_size,46422},{bin_old_vheap_size,0},{bin_old_vheap_block_size,46422}]},{109,true,false,9,true,[{old_heap_block_size,0},{heap_block_size,233},{mbuf_size,9},{recent_size,0},{stack_size,4},{old_heap_size,0},{heap_size,218},{bin_vheap_size,0},{bin_vheap_block_size,46422},{bin_old_vheap_size,0},{bin_old_vheap_block_size,46422}]},{110,true,false,9,true,[{old_heap_block_size,0},{heap_block_size,233},{mbuf_size,9},{recent_size,0},{stack_size,4},{old_heap_size,0},{heap_size,220},{bin_vheap_size,0},{bin_vheap_block_size,46422},{bin_old_vheap_size,0},{bin_old_vheap_block_size,46422}]}]",
    );
}

#[test]
fn ordinary_float_message_numeric_rows_match_otp() {
    compare_entry(
        "float_message_edges_raw",
        "[{108,true,false,7,false,[{old_heap_block_size,0},{heap_block_size,233},{mbuf_size,0},{recent_size,0},{stack_size,4},{old_heap_size,0},{heap_size,223},{bin_vheap_size,0},{bin_vheap_block_size,46422},{bin_old_vheap_size,0},{bin_old_vheap_block_size,46422}]},{109,true,false,7,false,[{old_heap_block_size,0},{heap_block_size,233},{mbuf_size,0},{recent_size,0},{stack_size,4},{old_heap_size,0},{heap_size,225},{bin_vheap_size,0},{bin_vheap_block_size,46422},{bin_old_vheap_size,0},{bin_old_vheap_block_size,46422}]},{110,true,false,7,true,[{old_heap_block_size,0},{heap_block_size,233},{mbuf_size,7},{recent_size,0},{stack_size,4},{old_heap_size,0},{heap_size,220},{bin_vheap_size,0},{bin_vheap_block_size,46422},{bin_old_vheap_size,0},{bin_old_vheap_block_size,46422}]}]",
    );
}

#[test]
fn generated_port_down_copies_float_reason_edges() {
    compare_entry("float_port_monitor_reason", "{true,false,7}");
}

#[test]
fn ordinary_identity_message_numeric_rows_match_otp() {
    // Complete pinned rows, including the zero-word internal identity cases.
    // Keep copied words separate from the three original heap/mbuf placements.
    let cases = [
        ("local_pid", 110, true, 3, [223, 225, 224], [0, 0, 3]),
        ("local_port", 110, true, 3, [223, 225, 224], [0, 0, 3]),
        ("reference", 108, false, 9, [225, 218, 220], [0, 9, 9]),
        ("external_pid", 107, false, 11, [225, 216, 218], [0, 11, 11]),
        (
            "external_port",
            107,
            false,
            11,
            [225, 216, 218],
            [0, 11, 11],
        ),
        (
            "external_reference",
            106,
            false,
            13,
            [225, 214, 216],
            [0, 13, 13],
        ),
        (
            "mixed_reference_float",
            103,
            false,
            19,
            [225, 208, 210],
            [0, 19, 19],
        ),
    ];
    let rows = cases.map(|(kind, first, same, copied, heaps, fragments)| {
        let rows = (0..3).map(|index| {
            let count = first + index;
            let heap = heaps[index];
            let fragment = fragments[index];
            let off_heap = fragment != 0;
            format!(
                "{{{count},true,{same},{copied},{off_heap},[{{old_heap_block_size,0}},{{heap_block_size,233}},{{mbuf_size,{fragment}}},{{recent_size,0}},{{stack_size,4}},{{old_heap_size,0}},{{heap_size,{heap}}},{{bin_vheap_size,0}},{{bin_vheap_block_size,46422}},{{bin_old_vheap_size,0}},{{bin_old_vheap_block_size,46422}}]}}"
            )
        }).collect::<Vec<_>>().join(",");
        format!("{{{kind},[{rows}]}}")
    }).join(",");
    compare_entry("identity_message_edges_raw", &format!("[{rows}]"));
}

#[test]
fn internal_identity_roundtrips_remain_immediate() {
    compare_entry(
        "identity_immediate_roundtrips",
        "[{pid,{true,true,0}},{port,{true,true,0}}]",
    );
}

#[test]
fn independently_produced_internal_identities_remain_immediate() {
    compare_entry("identity_independent_immediates", "{true,true}");
}

#[test]
fn persistent_writes_copy_global_inputs_and_preserve_equal_put_identity() {
    compare_entry(
        "persistent_mutation_origins",
        "{{false,false,true},{false,false,false,false,true},{true,true},true}",
    );
}

#[test]
fn persistent_binding_release_copies_retained_values_before_later_gc_charge() {
    compare_entry(
        "persistent_literal_release",
        "[{replace,{{0,0},{0,0},{0,0},{128,0},{true,true,true,1024}}},\
         {erase,{{0,0},{0,0},{0,0},{128,0},{true,true,true,1024}}}]",
    );
}

#[test]
fn persistent_write_copies_literal_edges_and_preserves_runtime_aliases() {
    compare_entry(
        "persistent_literal_copy_origins",
        "{{true,false},{true,true},{true,false,false},true,true}",
    );
}

#[test]
fn persistent_qualified_lookup_and_snapshot_keep_value_identity() {
    compare_entry(
        "persistent_qualified_binary_origins",
        "{{true,true,true},{false,false,false,false,true,true},{128,0},true,1024}",
    );
}

#[test]
fn persistent_map_heads_keep_original_identity_and_copy_across_bindings() {
    compare_entry(
        "persistent_map_head_origins",
        "{{true,true,true,true,false,false,true,true,true},\
         {false,false,false,false,false,true,true,true}}",
    );
}

#[test]
fn persistent_release_keeps_sharing_across_resident_map_versions() {
    compare_entry(
        "persistent_map_version_release",
        "{{true,false,false,true,true,true},\
         {{true,false,false,true,true,true},true,true,true}}",
    );
}

#[test]
fn shared_map_versions_and_unread_literal_obey_gc_and_heap_limits() {
    compare_entry(
        "shared_map_unread_accounting",
        concat!(
            "[{flat,on_heap,survive,{0,0},true,{0,0},true,{200000,0},true,{true,true,true,true,true,1600000,4}},",
            "{flat,on_heap,kill,{0,0},true,{0,0},true,{200000,0},true,killed},",
            "{flat,off_heap,survive,{0,0},true,{0,0},true,{200000,0},true,{false,true,false,true,true,1600000,4}},",
            "{flat,off_heap,kill,{0,0},true,{0,0},true,{200000,0},true,killed},",
            "{hamt,on_heap,survive,{0,0},true,{0,0},true,{200000,0},true,{true,true,true,true,true,1600000,41}},",
            "{hamt,on_heap,kill,{0,0},true,{0,0},true,{200000,0},true,killed},",
            "{hamt,off_heap,survive,{0,0},true,{0,0},true,{200000,0},true,{false,true,false,true,true,1600000,41}},",
            "{hamt,off_heap,kill,{0,0},true,{0,0},true,{200000,0},true,killed}]",
        ),
    );
}

#[test]
fn persistent_release_preserves_each_unread_message_copy_purpose() {
    compare_entry(
        "persistent_unread_release",
        concat!(
            "[{on_heap,11,304,[{old_heap_block_size,0},{heap_block_size,10958},{mbuf_size,0},",
            "{recent_size,0},{stack_size,10},{old_heap_size,0},{heap_size,21},{bin_vheap_size,0},",
            "{bin_vheap_block_size,46422},{bin_old_vheap_size,0},{bin_old_vheap_block_size,46422}],",
            "[{old_heap_block_size,38},{heap_block_size,10958},{mbuf_size,0},{recent_size,18},",
            "{stack_size,10},{old_heap_size,11},{heap_size,18},{bin_vheap_size,0},",
            "{bin_vheap_block_size,46422},{bin_old_vheap_size,0},{bin_old_vheap_block_size,46422}],",
            "[gc_major_start,gc_major_end],true,{true,true,true,true,true,true,true},",
            "[{old_heap_block_size,38},{heap_block_size,10958},{mbuf_size,0},{recent_size,18},",
            "{stack_size,10},{old_heap_size,11},{heap_size,32},{bin_vheap_size,0},",
            "{bin_vheap_block_size,46422},{bin_old_vheap_size,0},{bin_old_vheap_block_size,46422}],",
            "[{old_heap_block_size,38},{heap_block_size,10958},{mbuf_size,0},{recent_size,0},",
            "{stack_size,10},{old_heap_size,29},{heap_size,3},{bin_vheap_size,0},{bin_vheap_block_size,",
            "46422},{bin_old_vheap_size,0},{bin_old_vheap_block_size,46422}],[{old_heap_block_size,0},",
            "{heap_block_size,10958},{mbuf_size,0},{recent_size,29},{stack_size,10},{old_heap_size,0},",
            "{heap_size,32},{bin_vheap_size,128},{bin_vheap_block_size,46422},{bin_old_vheap_size,0},",
            "{bin_old_vheap_block_size,46422}]},{off_heap,11,352,[{old_heap_block_size,0},",
            "{heap_block_size,10958},{mbuf_size,0},{recent_size,0},{stack_size,10},{old_heap_size,0},",
            "{heap_size,3},{bin_vheap_size,0},{bin_vheap_block_size,46422},{bin_old_vheap_size,0},",
            "{bin_old_vheap_block_size,46422}],[{old_heap_block_size,0},{heap_block_size,10958},",
            "{mbuf_size,0},{recent_size,0},{stack_size,10},{old_heap_size,0},{heap_size,3},",
            "{bin_vheap_size,0},{bin_vheap_block_size,46422},{bin_old_vheap_size,0},",
            "{bin_old_vheap_block_size,46422}],[],true,{false,false,false,true,true,true,true},",
            "[{old_heap_block_size,0},{heap_block_size,10958},{mbuf_size,62},{recent_size,0},",
            "{stack_size,10},{old_heap_size,0},{heap_size,17},{bin_vheap_size,512},",
            "{bin_vheap_block_size,46422},{bin_old_vheap_size,0},{bin_old_vheap_block_size,46422}],",
            "[{old_heap_block_size,0},{heap_block_size,10958},{mbuf_size,0},{recent_size,62},",
            "{stack_size,10},{old_heap_size,0},{heap_size,65},{bin_vheap_size,512},",
            "{bin_vheap_block_size,46422},{bin_old_vheap_size,0},{bin_old_vheap_block_size,46422}],",
            "[{old_heap_block_size,0},{heap_block_size,10958},{mbuf_size,0},{recent_size,62},",
            "{stack_size,10},{old_heap_size,0},{heap_size,65},{bin_vheap_size,512},",
            "{bin_vheap_block_size,46422},{bin_old_vheap_size,0},{bin_old_vheap_block_size,46422}]}]",
        ),
    );
}

#[test]
fn persistent_release_copies_bare_unread_roots_without_major() {
    compare_entry(
        "persistent_unread_bare_release",
        concat!(
            "[{on_heap,176,[{old_heap_block_size,0},{heap_block_size,10958},{mbuf_size,0},{recent_size,0",
            "},{stack_size,6},{old_heap_size,0},{heap_size,3},{bin_vheap_size,0},{bin_vheap_block_size,4",
            "6422},{bin_old_vheap_size,0},{bin_old_vheap_block_size,46422}],[{old_heap_block_size,0},{he",
            "ap_block_size,10958},{mbuf_size,22},{recent_size,0},{stack_size,6},{old_heap_size,0},{heap_",
            "size,3},{bin_vheap_size,0},{bin_vheap_block_size,46422},{bin_old_vheap_size,0},{bin_old_vhe",
            "ap_block_size,46422}],[],{false,false}},{off_heap,176,[{old_heap_block_size,0},{heap_block_",
            "size,10958},{mbuf_size,0},{recent_size,0},{stack_size,6},{old_heap_size,0},{heap_size,3},{b",
            "in_vheap_size,0},{bin_vheap_block_size,46422},{bin_old_vheap_size,0},{bin_old_vheap_block_s",
            "ize,46422}],[{old_heap_block_size,0},{heap_block_size,10958},{mbuf_size,0},{recent_size,0},",
            "{stack_size,6},{old_heap_size,0},{heap_size,3},{bin_vheap_size,0},{bin_vheap_block_size,464",
            "22},{bin_old_vheap_size,0},{bin_old_vheap_block_size,46422}],[],{false,false}}]",
        ),
    );
}

#[test]
fn persistent_release_copies_nested_unread_binary_occurrences() {
    compare_entry(
        "persistent_unread_nested_release",
        concat!(
            "[{on_heap,22,304,[{old_heap_block_size,0},{heap_block_size,10958},{mbuf_size,0},{recent_siz",
            "e,0},{stack_size,11},{old_heap_size,0},{heap_size,21},{bin_vheap_size,0},{bin_vheap_block_s",
            "ize,46422},{bin_old_vheap_size,0},{bin_old_vheap_block_size,46422}],[{old_heap_block_size,3",
            "8},{heap_block_size,10958},{mbuf_size,0},{recent_size,18},{stack_size,11},{old_heap_size,14",
            "},{heap_size,18},{bin_vheap_size,0},{bin_vheap_block_size,46422},{bin_old_vheap_size,0},{bi",
            "n_old_vheap_block_size,46422}],[gc_major_start,gc_major_end],true,{true,true,true,true,true",
            ",true,true,true},[{old_heap_block_size,38},{heap_block_size,10958},{mbuf_size,0},{recent_si",
            "ze,18},{stack_size,11},{old_heap_size,14},{heap_size,33},{bin_vheap_size,0},{bin_vheap_bloc",
            "k_size,46422},{bin_old_vheap_size,0},{bin_old_vheap_block_size,46422}],[{old_heap_block_siz",
            "e,38},{heap_block_size,10958},{mbuf_size,0},{recent_size,0},{stack_size,11},{old_heap_size,",
            "32},{heap_size,3},{bin_vheap_size,0},{bin_vheap_block_size,46422},{bin_old_vheap_size,0},{b",
            "in_old_vheap_block_size,46422}],[{old_heap_block_size,0},{heap_block_size,10958},{mbuf_size",
            ",0},{recent_size,32},{stack_size,11},{old_heap_size,0},{heap_size,35},{bin_vheap_size,128},",
            "{bin_vheap_block_size,46422},{bin_old_vheap_size,0},{bin_old_vheap_block_size,46422}]},{off",
            "_heap,22,704,[{old_heap_block_size,0},{heap_block_size,10958},{mbuf_size,0},{recent_size,0}",
            ",{stack_size,11},{old_heap_size,0},{heap_size,3},{bin_vheap_size,0},{bin_vheap_block_size,4",
            "6422},{bin_old_vheap_size,0},{bin_old_vheap_block_size,46422}],[{old_heap_block_size,0},{he",
            "ap_block_size,10958},{mbuf_size,0},{recent_size,0},{stack_size,11},{old_heap_size,0},{heap_",
            "size,3},{bin_vheap_size,0},{bin_vheap_block_size,46422},{bin_old_vheap_size,0},{bin_old_vhe",
            "ap_block_size,46422}],[],true,{false,false,false,false,true,true,true,true},[{old_heap_bloc",
            "k_size,0},{heap_block_size,10958},{mbuf_size,106},{recent_size,0},{stack_size,11},{old_heap",
            "_size,0},{heap_size,18},{bin_vheap_size,1024},{bin_vheap_block_size,46422},{bin_old_vheap_s",
            "ize,0},{bin_old_vheap_block_size,46422}],[{old_heap_block_size,0},{heap_block_size,10958},{",
            "mbuf_size,0},{recent_size,106},{stack_size,11},{old_heap_size,0},{heap_size,109},{bin_vheap",
            "_size,1024},{bin_vheap_block_size,46422},{bin_old_vheap_size,0},{bin_old_vheap_block_size,4",
            "6422}],[{old_heap_block_size,0},{heap_block_size,10958},{mbuf_size,0},{recent_size,106},{st",
            "ack_size,11},{old_heap_size,0},{heap_size,109},{bin_vheap_size,1024},{bin_vheap_block_size,",
            "46422},{bin_old_vheap_size,0},{bin_old_vheap_block_size,46422}]}]",
        ),
    );
}

#[test]
fn magic_backing_counts_toward_shared_heap_limit() {
    compare_entry(
        "magic_backing_limits",
        concat!(
            "[{atomics,100,false,completed},{atomics,100,true,completed},",
            "{atomics,200000,false,completed},{atomics,200000,true,killed},",
            "{counters,100,false,completed},{counters,100,true,completed},",
            "{counters,200000,false,completed},{counters,200000,true,killed},",
            "{write_concurrency,100,false,completed},{write_concurrency,100,true,completed},",
            "{write_concurrency,200000,false,completed},{write_concurrency,200000,true,killed}]",
        ),
    );
}

#[test]
fn recovered_magic_backing_counts_toward_shared_heap_limit() {
    compare_entry("magic_recovery_limits", "[{false,completed},{true,killed}]");
}

#[test]
fn shared_map_siblings_keep_magic_backing_across_literal_release() {
    compare_entry(
        "shared_map_magic_accounting",
        concat!(
            "[{flat,on_heap,false,{0,0},true,{200133,0},true,{{200133,0},true,{true,true,true,true,true,true,1024,0}}},",
            "{flat,on_heap,true,{0,0},true,{200133,0},true,killed},",
            "{flat,off_heap,false,{0,0},true,{200133,0},true,{{200133,0},true,{true,true,false,true,true,true,1024,0}}},",
            "{flat,off_heap,true,{0,0},true,{200133,0},true,killed},",
            "{hamt,on_heap,false,{0,0},true,{0,0},true,{{200133,0},true,{true,true,true,true,true,true,1024,0}}},",
            "{hamt,on_heap,true,{0,0},true,{0,0},true,{{200133,0},true,killed}},",
            "{hamt,off_heap,false,{0,0},true,{0,0},true,{{200133,0},true,{true,true,false,true,true,true,1024,0}}},",
            "{hamt,off_heap,true,{0,0},true,{0,0},true,{{200133,0},true,killed}}]",
        ),
    );
}

#[test]
fn unread_magic_carrier_settles_only_when_collected() {
    compare_entry(
        "magic_unread_carrier",
        "[{on_heap,{{200005,0},{200005,0},{200005,0},0}},\
         {off_heap,{{0,0},{0,0},{200005,0},0}}]",
    );
}

#[test]
fn magic_birth_and_recovery_charge_without_collection() {
    compare_entry(
        "magic_birth_and_recovery_credit",
        concat!(
            "[{atomics,{0,0},{200005,0},0},{counters,{0,0},{200005,0},0},",
            "{write_concurrency,{0,0},{400004,0},0},{recovery,{0,0},{200005,0},0}]",
        ),
    );
}

#[test]
fn magic_birth_and_recovery_use_configured_scheduler_count() {
    compare_entry_with_schedulers(
        "magic_birth_and_recovery_credit",
        concat!(
            "[{atomics,{0,0},{200005,0},0},{counters,{0,0},{200005,0},0},",
            "{write_concurrency,{0,0},{800004,0},0},{recovery,{0,0},{200005,0},0}]",
        ),
        3,
    );
}
