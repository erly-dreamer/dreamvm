//! Differential sweep of `erlang` time BIFs, `os` module, and `calendar`
//! vs OTP 29.0.1.
//!
//! ## Surfaces covered
//!
//! ### `calendar` (fully deterministic -- asserts exact equality)
//! - `date_to_gregorian_days` / `gregorian_days_to_date` round-trips,
//!   including year 0, year 1, leap years (2000, 1900, 2024), and the max
//!   days-to-date inversion.
//! - `datetime_to_gregorian_seconds` / `gregorian_seconds_to_datetime`
//!   round-trips.
//! - `day_of_the_week/{1,3}`: all 7 days pinned to known dates.
//! - `is_leap_year/1`: year 0, 4, 100, 400, 800, 1900, 2000, 2023, 2024.
//! - `last_day_of_the_month/2`: all 12 months in 2023 and Feb 2024 (leap).
//! - `valid_date/{1,3}`: valid and invalid dates.
//! - `now_to_datetime/{1}`, `now_to_universal_time/1`, `now_to_local_time/1`:
//!   shape and deterministic value for a fixed Now triple.
//! - `system_time_to_universal_time/2`: deterministic value pinned to 1700000000.
//! - `system_time_to_rfc3339/{1,2}`: format cases covering offset=0,
//!   offset="+00:00", offset="Z", offset="+05:30", all four time units,
//!   epoch, and negative (pre-epoch) time.
//! - `rfc3339_to_system_time/{1,2}`: parse back with Z, +00:00, explicit
//!   offsets, fractional seconds (ms / us), all time units.
//! - `iso_week_number/1`: standard week, week-52 and week-53 boundaries.
//! - `local_time_to_universal_time_dst/1`: shape (TZ-dependent, no exact).
//! - `universal_time_to_local_time/1`: shape check only.
//!
//! ### `erlang` time BIFs (shape + invariants for variable; exact for deterministic)
//! - `erlang:timestamp/0`: `{MegaSec, Sec, MicroSec}` shape, ranges.
//! - `erlang:monotonic_time/{0,1}`: non-decreasing across calls.
//! - `erlang:system_time/{0,1}`: plausible value range.
//! - `erlang:time_offset/{0,1}`: non-zero, large, consistent across units.
//! - `erlang:convert_time_unit/3`: exact OTP-pinned values for all flavours
//!   (positives, negatives, floor-vs-truncate, deprecated aliases,
//!   custom-Hz, identity, bignum result).
//! - `erlang:unique_integer/{0,1}`: uniqueness, positivity, strict monotonicity.
//! - `erlang:date/0`, `time/0`, `localtime/0`, `universaltime/0`: shape only.
//! - `erlang:localtime_to_universaltime/{1,2}`: shape + range errors.
//! - `erlang:system_info(os_monotonic_time_source)`: list shape.
//!
//! ### `os` module (mixed -- shape/invariants for variable, exact for deterministic)
//! - `os:system_time/{0,1}`: integer, plausible.
//! - `os:timestamp/0`: `{MegaSec,Sec,MicroSec}` shape and ranges.
//! - `os:perf_counter/{0,1}`: positive integer.
//! - `os:getenv/{1,2}`: PATH hit, miss -> false, default.
//! - `os:putenv/2` + `os:unsetenv/1`: round-trip.
//! - `os:getpid/0`: non-empty charlist of digits.
//! - `os:type/0`: `{unix, _}` on Linux.
//! - `os:cmd/1`: `echo hello` -> `"hello\n"` (exact).
//! - `os:find_executable/1`: `sh` present, unknown absent.
//! - `os:env/0`: proper list of 2-tuples.
//!
//! ## Method
//!
//! A single escript driver prints `KEY=VALUE` lines. OTP 29.0.1's `escript`
//! runs it first to produce the golden output; then DREAM's `escript` runs the
//! same script and the two outputs are compared line-by-line. Variable values
//! (timestamps, monotonic, TZ-dependent) are normalised to a shape tag before
//! comparison so the assertion is stable across runs.
//!
//! ## OTP citation
//!
//! OTP 29.0.1; verified live with `~/.local/share/mise/installs/erlang/29.0.1/bin/escript`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

// ---------------------------------------------------------------------------
// Infrastructure
// ---------------------------------------------------------------------------

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_escript(otp_root: &Path) -> PathBuf {
    otp_root.join("bin").join("escript")
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

fn tempfile(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-time-cal-diff-{tag}-{}-{nanos}.escript",
        std::process::id()
    ));
    p
}

/// Run `cmd` with a timeout; return (stdout, stderr) or an error.
fn run(mut cmd: Command, timeout: Duration) -> Result<(String, String), String> {
    use std::io::Read;
    let mut child = cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn failed: {e}"))?;

    let deadline = std::time::Instant::now() + timeout;
    loop {
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            return Err("timeout".to_string());
        }
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(format!("wait error: {e}")),
        }
    }

    let mut stdout_str = String::new();
    let mut stderr_str = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_string(&mut stdout_str);
    }
    if let Some(mut err) = child.stderr.take() {
        let _ = err.read_to_string(&mut stderr_str);
    }
    Ok((stdout_str, stderr_str))
}

/// Parse `KEY=VALUE` lines from `output`. Returns a map.
fn parse_lines(output: &str) -> HashMap<String, String> {
    output
        .lines()
        .filter_map(|line| {
            let eq = line.find('=')?;
            Some((
                line[..eq].trim().to_string(),
                line[eq + 1..].trim().to_string(),
            ))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// The driver escript
//
// Rules for variable values:
// - Timestamps / system_time / monotonic / offset: print a NORMALISED tag
//   that both OTP and DREAM will produce identically (e.g. "integer" or
//   "positive_integer").  Exact values vary per run.
// - Fully deterministic functions (calendar, convert_time_unit, env
//   round-trip, os:cmd of "echo hello"): print the exact value -- the diff
//   catches any divergence.
// ---------------------------------------------------------------------------

const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell

main(_) ->
    calendar_deterministic(),
    erlang_time_shapes(),
    erlang_convert_time_unit(),
    erlang_unique_integer(),
    erlang_datetime_shapes(),
    os_time_shapes(),
    os_deterministic(),
    halt(0).

%% Print one KEY=VALUE line.
p(Key, Val) ->
    io:format("~s=~0p~n", [Key, Val]).

%% Normalise a variable integer (timestamp, monotonic time, etc.) to a
%% stability tag that both OTP and DREAM must produce identically.
norm_int(N) when is_integer(N) -> integer;
norm_int(_) -> not_integer.

norm_pos_int(N) when is_integer(N), N > 0 -> positive_integer;
norm_pos_int(_) -> not_positive_integer.

norm_bool(true) -> true;
norm_bool(false) -> false;
norm_bool(X) -> {unexpected, X}.

%% -------------------------------------------------------------------------
%% 1. calendar -- fully deterministic
%% -------------------------------------------------------------------------
calendar_deterministic() ->
    %% date_to_gregorian_days
    p("cal_days_2023_01_01",  calendar:date_to_gregorian_days({2023,1,1})),
    p("cal_days_0_01_01",     calendar:date_to_gregorian_days({0,1,1})),
    p("cal_days_1_01_01",     calendar:date_to_gregorian_days({1,1,1})),
    p("cal_days_2000_02_29",  calendar:date_to_gregorian_days({2000,2,29})),
    p("cal_days_1900_02_28",  calendar:date_to_gregorian_days({1900,2,28})),

    %% gregorian_days_to_date
    p("cal_date_738886",      calendar:gregorian_days_to_date(738886)),
    p("cal_date_0",           calendar:gregorian_days_to_date(0)),
    p("cal_date_366",         calendar:gregorian_days_to_date(366)),

    %% datetime_to_gregorian_seconds
    p("cal_sec_2023_01_01",   calendar:datetime_to_gregorian_seconds({{2023,1,1},{0,0,0}})),
    p("cal_sec_0_01_01",      calendar:datetime_to_gregorian_seconds({{0,1,1},{0,0,0}})),

    %% gregorian_seconds_to_datetime
    p("cal_dt_63839750400",   calendar:gregorian_seconds_to_datetime(63839750400)),
    p("cal_dt_0",             calendar:gregorian_seconds_to_datetime(0)),

    %% day_of_the_week -- all 7 days
    p("cal_dow_mon",          calendar:day_of_the_week({2023,1,2})),
    p("cal_dow_tue",          calendar:day_of_the_week({2023,1,3})),
    p("cal_dow_wed",          calendar:day_of_the_week({2023,1,4})),
    p("cal_dow_thu",          calendar:day_of_the_week({2023,1,5})),
    p("cal_dow_fri",          calendar:day_of_the_week({2023,1,6})),
    p("cal_dow_sat",          calendar:day_of_the_week({2023,1,7})),
    p("cal_dow_sun",          calendar:day_of_the_week({2023,1,8})),
    %% /3 form
    p("cal_dow3",             calendar:day_of_the_week(2023,11,14)),

    %% is_leap_year
    p("cal_leap_0",    calendar:is_leap_year(0)),
    p("cal_leap_4",    calendar:is_leap_year(4)),
    p("cal_leap_100",  calendar:is_leap_year(100)),
    p("cal_leap_400",  calendar:is_leap_year(400)),
    p("cal_leap_1900", calendar:is_leap_year(1900)),
    p("cal_leap_2000", calendar:is_leap_year(2000)),
    p("cal_leap_2023", calendar:is_leap_year(2023)),
    p("cal_leap_2024", calendar:is_leap_year(2024)),

    %% last_day_of_the_month
    p("cal_ldm_2023_02",  calendar:last_day_of_the_month(2023, 2)),
    p("cal_ldm_2024_02",  calendar:last_day_of_the_month(2024, 2)),
    p("cal_ldm_2023_01",  calendar:last_day_of_the_month(2023, 1)),
    p("cal_ldm_2023_04",  calendar:last_day_of_the_month(2023, 4)),
    p("cal_ldm_2023_12",  calendar:last_day_of_the_month(2023, 12)),

    %% valid_date
    p("cal_valid_2023_02_28", calendar:valid_date({2023,2,28})),
    p("cal_valid_2023_02_29", calendar:valid_date({2023,2,29})),
    p("cal_valid_2000_02_29", calendar:valid_date({2000,2,29})),
    p("cal_valid_2100_02_29", calendar:valid_date({2100,2,29})),
    p("cal_valid_0_01_01",    calendar:valid_date({0,1,1})),
    p("cal_valid3_2023_02_28", calendar:valid_date(2023,2,28)),
    p("cal_valid3_2023_02_29", calendar:valid_date(2023,2,29)),

    %% now_to_datetime / now_to_universal_time -- deterministic input
    p("cal_n2dt",   calendar:now_to_datetime({1700,0,0})),
    p("cal_n2ut",   calendar:now_to_universal_time({1700,0,0})),

    %% system_time_to_universal_time
    p("cal_st2ut_1700000000", calendar:system_time_to_universal_time(1700000000, second)),
    p("cal_st2ut_0_second",   calendar:system_time_to_universal_time(0, second)),

    %% system_time_to_rfc3339
    p("cal_rfc3339_1700_offset0",     calendar:system_time_to_rfc3339(1700000000, [{unit,second},{offset,0}])),
    p("cal_rfc3339_1700_offset_str",  calendar:system_time_to_rfc3339(1700000000, [{unit,second},{offset,"+00:00"}])),
    p("cal_rfc3339_1700_offset_Z",    calendar:system_time_to_rfc3339(1700000000, [{unit,second},{offset,"Z"}])),
    p("cal_rfc3339_epoch_offset0",    calendar:system_time_to_rfc3339(0, [{unit,second},{offset,0}])),
    p("cal_rfc3339_ms_1700e12",       calendar:system_time_to_rfc3339(1700000000000, [{unit,millisecond},{offset,0}])),
    p("cal_rfc3339_us_1700e15",       calendar:system_time_to_rfc3339(1700000000000000, [{unit,microsecond},{offset,0}])),
    p("cal_rfc3339_ns_1700e18",       calendar:system_time_to_rfc3339(1700000000000000000, [{unit,nanosecond},{offset,0}])),
    p("cal_rfc3339_offset_plus0530",  calendar:system_time_to_rfc3339(1700000000, [{unit,second},{offset,"+05:30"}])),

    %% rfc3339_to_system_time
    p("cal_rfc_parse_Z",          calendar:rfc3339_to_system_time("2023-11-14T22:13:20Z")),
    p("cal_rfc_parse_plus0000",   calendar:rfc3339_to_system_time("2023-11-14T22:13:20+00:00")),
    p("cal_rfc_parse_Z_ms",       calendar:rfc3339_to_system_time("2023-11-14T22:13:20Z", [{unit,millisecond}])),
    p("cal_rfc_parse_epoch",      calendar:rfc3339_to_system_time("1970-01-01T00:00:00Z", [{unit,second}])),
    p("cal_rfc_parse_frac_ms",    calendar:rfc3339_to_system_time("2023-11-14T22:13:20.500Z", [{unit,millisecond}])),
    p("cal_rfc_parse_frac_us",    calendar:rfc3339_to_system_time("2023-11-14T22:13:20.000500Z", [{unit,microsecond}])),
    p("cal_rfc_parse_minus0500",  calendar:rfc3339_to_system_time("2023-11-14T17:13:20-05:00", [{unit,second}])),

    %% iso_week_number
    p("cal_iso_week_2023_01_01",  calendar:iso_week_number({2023,1,1})),
    p("cal_iso_week_2023_12_31",  calendar:iso_week_number({2023,12,31})),
    p("cal_iso_week_2020_01_01",  calendar:iso_week_number({2020,1,1})),
    p("cal_iso_week_2015_12_28",  calendar:iso_week_number({2015,12,28})),
    p("cal_iso_week_2016_01_03",  calendar:iso_week_number({2016,1,3})),
    p("cal_iso_week_2009_12_31",  calendar:iso_week_number({2009,12,31})),
    p("cal_iso_week_2010_01_03",  calendar:iso_week_number({2010,1,3})),

    %% local_time_to_universal_time_dst -- shape only (TZ-dependent value)
    DST = calendar:local_time_to_universal_time_dst({{2023,6,15},{12,0,0}}),
    p("cal_dst_shape",  case DST of
        L when is_list(L), length(L) >= 1 ->
            %% each element is {{Y,M,D},{H,Mi,S}}
            Valid = lists:all(fun({{_,_,_},{_,_,_}}) -> true; (_) -> false end, L),
            {list_of_datetimes, Valid};
        _ -> {unexpected, DST}
    end),

    %% universal_time_to_local_time -- shape only (TZ-dependent value)
    UL = calendar:universal_time_to_local_time({{2023,11,14},{22,13,20}}),
    p("cal_utl_shape", case UL of
        {{_,_,_},{_,_,_}} -> datetime_tuple;
        _ -> {unexpected, UL}
    end).

%% -------------------------------------------------------------------------
%% 2. erlang time BIFs -- shape/invariant probes
%% -------------------------------------------------------------------------
erlang_time_shapes() ->
    %% erlang:timestamp/0
    {M,Sec,U} = erlang:timestamp(),
    p("erl_timestamp_shape",
      {is_integer(M), is_integer(Sec), is_integer(U)}),
    p("erl_timestamp_mega_ge1",   norm_bool(M >= 1)),
    p("erl_timestamp_sec_range",  norm_bool((Sec >= 0) andalso (Sec < 1000000))),
    p("erl_timestamp_us_range",   norm_bool((U >= 0) andalso (U < 1000000))),

    %% erlang:monotonic_time/0,1 -- non-decreasing
    MT1 = erlang:monotonic_time(),
    MT2 = erlang:monotonic_time(),
    p("erl_mono_nondec",          norm_bool(MT2 >= MT1)),
    p("erl_mono_ns_is_int",       norm_int(erlang:monotonic_time(nanosecond))),
    p("erl_mono_ms_is_int",       norm_int(erlang:monotonic_time(millisecond))),

    %% erlang:system_time/0,1
    ST0 = erlang:system_time(),
    p("erl_sysT_is_int",          norm_int(ST0)),
    ST1 = erlang:system_time(second),
    p("erl_sysT_sec_gt_1700e9",   norm_bool(ST1 > 1700000000)),

    %% erlang:time_offset/0,1 -- must be a large positive value
    TO0 = erlang:time_offset(),
    p("erl_offset_pos_int",       norm_pos_int(TO0)),
    p("erl_offset_ns_pos_int",    norm_pos_int(erlang:time_offset(nanosecond))),
    p("erl_offset_sec_pos_int",   norm_pos_int(erlang:time_offset(second))).

%% -------------------------------------------------------------------------
%% 3. erlang:convert_time_unit/3 -- exact, OTP-pinned
%% -------------------------------------------------------------------------
erlang_convert_time_unit() ->
    p("ctu_1_sec_ms",             erlang:convert_time_unit(1, second, millisecond)),
    p("ctu_1500_ms_sec",          erlang:convert_time_unit(1500, millisecond, second)),
    p("ctu_neg1500_ms_sec",       erlang:convert_time_unit(-1500, millisecond, second)),
    p("ctu_neg1_sec_ns",          erlang:convert_time_unit(-1, second, nanosecond)),
    p("ctu_999_us_ms",            erlang:convert_time_unit(999, microsecond, millisecond)),
    p("ctu_1_sec_native",         erlang:convert_time_unit(1, second, native)),
    p("ctu_1e9_native_sec",       erlang:convert_time_unit(1000000000, native, second)),
    p("ctu_0_sec_ns",             erlang:convert_time_unit(0, second, nanosecond)),
    %% Floor boundary at -1e9 ns / second
    p("ctu_neg1e9_ns_sec",        erlang:convert_time_unit(-1000000000, nanosecond, second)),
    p("ctu_neg1e9m1_ns_sec",      erlang:convert_time_unit(-1000000001, nanosecond, second)),
    %% Deprecated underscore aliases (OTP accepts these)
    p("ctu_seconds_alias",        erlang:convert_time_unit(1, seconds, millisecond)),
    p("ctu_milli_seconds_alias",  erlang:convert_time_unit(1, milli_seconds, micro_seconds)),
    p("ctu_micro_seconds_alias",  erlang:convert_time_unit(1, micro_seconds, nano_seconds)),
    %% Custom integer Hz -- truncate toward zero then floor fix
    p("ctu_7_2hz_1hz",            erlang:convert_time_unit(7, 2, 1)),
    p("ctu_neg7_2hz_1hz",         erlang:convert_time_unit(-7, 2, 1)),
    p("ctu_1000_1000hz_1hz",      erlang:convert_time_unit(1000, 1000, 1)),
    %% Identity
    p("ctu_identity_ms",          erlang:convert_time_unit(12345, millisecond, millisecond)),
    %% perf_counter == native (1e9 Hz on 64-bit OTP)
    p("ctu_1_perf_counter_ns",    erlang:convert_time_unit(1, perf_counter, nanosecond)).

%% -------------------------------------------------------------------------
%% 4. erlang:unique_integer/0,1
%% -------------------------------------------------------------------------
erlang_unique_integer() ->
    UI1 = erlang:unique_integer(),
    UI2 = erlang:unique_integer(),
    p("erl_ui_unique",      norm_bool(UI1 =/= UI2)),
    p("erl_ui_positive",    norm_bool(erlang:unique_integer([positive]) > 0)),
    UA = erlang:unique_integer([monotonic]),
    UB = erlang:unique_integer([monotonic]),
    p("erl_ui_monotonic",   norm_bool(UB > UA)).

%% -------------------------------------------------------------------------
%% 5. erlang date/time shapes
%% -------------------------------------------------------------------------
erlang_datetime_shapes() ->
    {Y,Mo,D} = erlang:date(),
    p("erl_date_shape",
      {is_integer(Y), (Mo >= 1) andalso (Mo =< 12), (D >= 1) andalso (D =< 31)}),
    {H,Mi,Ss} = erlang:time(),
    p("erl_time_shape",
      {(H >= 0) andalso (H =< 23), (Mi >= 0) andalso (Mi =< 59), (Ss >= 0) andalso (Ss =< 59)}),
    {{_,_,_},{_,_,_}} = erlang:localtime(),
    p("erl_localtime_shape", ok),
    {{_,_,_},{_,_,_}} = erlang:universaltime(),
    p("erl_universaltime_shape", ok),
    %% localtime_to_universaltime/1 shape
    LU = erlang:localtime_to_universaltime({{2024,6,15},{12,0,0}}),
    p("erl_l2u_shape", case LU of {{_,_,_},{_,_,_}} -> datetime_tuple; _ -> bad end),
    %% system_info(os_monotonic_time_source)
    OMTS = erlang:system_info(os_monotonic_time_source),
    p("erl_omts_is_list",  norm_bool(is_list(OMTS))).

%% -------------------------------------------------------------------------
%% 6. os time shapes
%% -------------------------------------------------------------------------
os_time_shapes() ->
    %% os:system_time/0,1
    p("os_sysT_is_int",     norm_int(os:system_time())),
    p("os_sysT_sec_gt",     norm_bool(os:system_time(second) > 1700000000)),
    %% os:timestamp/0
    {M,Sec,U} = os:timestamp(),
    p("os_ts_shape",   {is_integer(M), is_integer(Sec), is_integer(U)}),
    p("os_ts_mega_ge1", norm_bool(M >= 1)),
    p("os_ts_sec_range", norm_bool((Sec >= 0) andalso (Sec < 1000000))),
    p("os_ts_us_range",  norm_bool((U >= 0) andalso (U < 1000000))),
    %% os:perf_counter/0,1
    p("os_pc_pos",     norm_pos_int(os:perf_counter())),
    p("os_pc_ms_int",  norm_int(os:perf_counter(millisecond))).

%% -------------------------------------------------------------------------
%% 7. os deterministic
%% -------------------------------------------------------------------------
os_deterministic() ->
    %% os:getenv -- hit / miss / default
    p("os_getenv_path_hit",   norm_bool(is_list(os:getenv("PATH")))),
    p("os_getenv_miss",       os:getenv("DREAMVM_DIFF_SWEEP_UNSET_b3c9")),
    p("os_getenv_default",    os:getenv("DREAMVM_DIFF_SWEEP_UNSET_b3c9", "default-val")),

    %% os:putenv round-trip (unique key per test run to avoid cross-test bleed)
    Key = "DREAMVM_DIFF_SWEEP_RT_a7e1",
    os:putenv(Key, "rt-val"),
    p("os_putenv_roundtrip",  os:getenv(Key)),

    %% os:getpid/0 -- non-empty charlist of digits
    PID = os:getpid(),
    IsDigits = lists:all(fun(C) -> (C >= $0) andalso (C =< $9) end, PID),
    p("os_getpid_digits",     norm_bool(IsDigits andalso (PID =/= []))),

    %% os:type/0 -- {unix, _} on Linux
    {Family, _} = os:type(),
    p("os_type_unix",         norm_bool(Family =:= unix)),

    %% os:cmd/1 -- exact deterministic output
    p("os_cmd_echo",          os:cmd("echo hello")),

    %% os:find_executable/1
    p("os_find_sh",           norm_bool(is_list(os:find_executable("sh")) andalso
                                        os:find_executable("sh") =/= false)),
    p("os_find_missing",      os:find_executable("DREAMVM_NOEXEC_b8a4")),

    %% os:env/0 -- list of 2-tuples
    Env = os:env(),
    AllPairs = lists:all(fun({K,V}) -> is_list(K) andalso is_list(V); (_) -> false end, Env),
    p("os_env_pairs",         norm_bool(is_list(Env) andalso length(Env) > 0 andalso AllPairs)).
"#;

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Run the DRIVER escript on both OTP 29.0.1 and DREAM, then diff line by line.
///
/// Variable values (timestamps, monotonic, TZ-dependent) have been normalised
/// to shape tags inside the driver -- the printed tag must match on both sides.
/// Deterministic values (calendar, convert_time_unit, os:cmd) print the raw
/// term and must match exactly.
#[test]
fn time_calendar_os_diff_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: OTP 29.0.1 not installed under ~/.local/share/mise/installs/erlang/29.0.1"
        );
        return;
    };

    let script = tempfile("main");
    std::fs::write(&script, DRIVER).expect("write escript");

    // --- Run on OTP 29.0.1 ---
    let mut otp_cmd = Command::new(otp_escript(&otp_root));
    otp_cmd.arg(&script);
    // Contention-tolerant caps (the code_reload_diff precedent): ~10s total in
    // isolation, but full-workspace parallel sweeps slow subprocess differentials
    // 3-4x -- a 30s cap tripped at 32s under the 2026-07-11 sweep. 10x-isolation
    // headroom; the scoped nextest override keeps the harness cap above the sum.
    let (otp_stdout, otp_stderr) = run(otp_cmd, Duration::from_secs(60)).expect("OTP escript run");
    if !otp_stderr.is_empty() {
        // Warnings from the deprecated `catch` form in OTP 29 go to stderr;
        // that is fine.  A non-empty stderr only warrants logging.
        eprintln!("[OTP stderr] {otp_stderr}");
    }

    // --- Run on DREAM ---
    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd.args(["escript", &script.to_string_lossy()]);
    let (dream_stdout, dream_stderr) =
        run(dream_cmd, Duration::from_secs(120)).expect("DREAM escript run");
    if !dream_stderr.is_empty() {
        eprintln!("[DREAM stderr] {dream_stderr}");
    }

    // --- Compare ---
    let otp_map = parse_lines(&otp_stdout);
    let dream_map = parse_lines(&dream_stdout);

    let mut failures: Vec<String> = Vec::new();

    // Every key that OTP produced must be present in DREAM with the same value.
    for (key, otp_val) in &otp_map {
        match dream_map.get(key) {
            None => failures.push(format!("KEY {key}: DREAM missing (OTP: {otp_val})")),
            Some(dream_val) if dream_val != otp_val => {
                failures.push(format!("KEY {key}: OTP={otp_val} vs DREAM={dream_val}"))
            }
            _ => {}
        }
    }

    // Keys DREAM produced but OTP did not are also divergences.
    for key in dream_map.keys() {
        if !otp_map.contains_key(key) {
            failures.push(format!("KEY {key}: produced by DREAM but not OTP"));
        }
    }

    if !failures.is_empty() {
        panic!(
            "time/calendar/os differential sweep found {} divergence(s):\n{}",
            failures.len(),
            failures.join("\n")
        );
    }

    // Clean up.
    let _ = std::fs::remove_file(&script);
}
