//! Differential sweep of `erlang` time BIFs, `os` module, and `calendar`
//! vs the pinned OTP.
//!
//! ## Surfaces covered
//!
//! ### `calendar` (fully deterministic -- asserts exact equality)
//! - `date_to_gregorian_days` on fixed dates in years 0, 1, 1900, 2000
//!   (Feb 29) and 2023, and `gregorian_days_to_date` on fixed day counts,
//!   each compared as an independent forward or inverse vector.
//! - `datetime_to_gregorian_seconds` / `gregorian_seconds_to_datetime` on
//!   fixed forward and inverse inputs.
//! - `day_of_the_week/{1,3}`: all 7 days pinned to known dates.
//! - `is_leap_year/1`: year 0, 4, 100, 400, 1900, 2000, 2023, 2024.
//! - `last_day_of_the_month/2`: January, February, April and December 2023,
//!   and February 2024 (leap).
//! - `valid_date/{1,3}`: valid and invalid dates.
//! - `now_to_datetime/{1}`, `now_to_universal_time/1`, `now_to_local_time/1`:
//!   shape and deterministic value for a fixed Now triple.
//! - `system_time_to_universal_time/2`: deterministic value pinned to 1700000000.
//! - `system_time_to_rfc3339/2`: offset=0, offset="+00:00", offset="Z" and
//!   offset="+05:30"; second, millisecond, microsecond and nanosecond units;
//!   the epoch and a fixed post-epoch time.
//! - `rfc3339_to_system_time/{1,2}`: Z, +00:00 and -05:00 offsets,
//!   fractional seconds, and the default, second, millisecond and
//!   microsecond units.
//! - `iso_week_number/1`: standard week, week-52 and week-53 boundaries.
//! - `local_time_to_universal_time_dst/1`: shape (TZ-dependent, no exact).
//! - `universal_time_to_local_time/1`: shape check only.
//!
//! ### `erlang` time BIFs (shape + invariants for variable; exact for deterministic)
//! - `erlang:now/0`: triple shape, field ranges, and strict increase.
//! - `erlang:timestamp/0`: `{MegaSec, Sec, MicroSec}` shape, ranges.
//! - `erlang:monotonic_time/{0,1}`: non-decreasing, large integer unit, badarg.
//! - `erlang:system_time/{0,1}`: plausible range, large integer unit, badarg.
//! - `erlang:time_offset/{0,1}`: integer value whose sign is
//!   environment-dependent, unit scaling, large unit, badarg.
//! - `erlang:convert_time_unit/3`: exact OTP-pinned values for all flavours
//!   (positives, negatives, floor-vs-truncate, deprecated aliases,
//!   custom-Hz, identity, bignum result); the runtime-calibrated `native`
//!   and `perf_counter` rows check each conversion against floor arithmetic
//!   over that runtime's own `erts_internal:time_unit/0` /
//!   `perf_counter_unit/0` calibration.
//! - `erlang:unique_integer/{0,1}`: uniqueness, positivity, strict monotonicity.
//! - `erlang:date/0`, `time/0`, `localtime/0`, `universaltime/0`: shape only.
//! - `erlang:universaltime_to_posixtime/1`: epoch, known UTC second, bad month.
//! - `erlang:localtime_to_universaltime/{1,2}`: shape + range errors.
//! - `erlang:system_info(os_monotonic_time_source)`: list shape.
//!
//! ### `os` module (mixed -- shape/invariants for variable, exact for deterministic)
//! - `os:system_time/{0,1}`: integer, plausible, large unit, badarg.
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
//! ### `os:cmd/{1,2}` argument acceptance (exact -- value or `{Class,Reason}`)
//! `os_command()` is `atom() | io_lib:chars()`, and `io_lib:chars()` is a
//! *deep* list, so flattening is contractual: `os:cmd(["tmux ", "-V"])` is the
//! shape `shell_test_lib:tmux/1` builds. Covered: deep and arbitrarily nested
//! lists, `[]` segments, atoms, a non-ASCII codepoint; the rejections
//! (binaries at top level and nested, improper tails, negative and
//! out-of-range codepoints, floats, tuples, non-list non-atom arguments);
//! trailing-zero trimming versus an interior zero; and the `orelse`
//! short-circuit in OTP's `validate2/1` that leaves the tail of a list
//! unvalidated once a nested segment ends in zeros.
//!
//! ## Method
//!
//! A single escript driver prints `KEY=VALUE` lines. OTP 29.0.5's `escript`
//! runs it first to produce the golden output; then DREAM's `escript` runs the
//! same script and the two outputs are compared line-by-line. Variable values
//! (timestamps, monotonic, TZ-dependent) are normalised to a shape tag before
//! comparison so the assertion is stable across runs.
//!
//! ## OTP citation
//!
//! The workspace-pinned OTP release is the live oracle.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, tempdir};

use std::collections::HashMap;
use std::process::Command;
use std::time::Duration;

// ---------------------------------------------------------------------------
// Infrastructure
// ---------------------------------------------------------------------------

/// Run `cmd` with a timeout; return (stdout, stderr) or an error.
fn run(mut cmd: Command, timeout: Duration) -> Result<(String, String), String> {
    use std::io::Read;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn failed: {e}"))?;
    #[cfg(unix)]
    let group = rustix::process::Pid::from_raw(child.id() as i32)
        .expect("spawned child has a positive pid");
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let stdout = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).map(|_| bytes)
    });
    let stderr = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).map(|_| bytes)
    });
    let deadline = std::time::Instant::now() + timeout;
    let failure = loop {
        if std::time::Instant::now() >= deadline {
            break Some(format!("timeout after {timeout:?}"));
        }
        match child.try_wait() {
            Ok(Some(_)) => break None,
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => break Some(format!("wait error: {e}")),
        }
    };
    // Descendants must close inherited pipes before the reader joins, even
    // when the original launcher has already exited.
    #[cfg(unix)]
    let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
    if failure.is_some() {
        let _ = child.kill();
    }
    let _ = child.wait();
    let stdout = stdout
        .join()
        .map_err(|_| "stdout reader panicked")?
        .map_err(|e| format!("stdout read failed: {e}"))?;
    let stderr = stderr
        .join()
        .map_err(|_| "stderr reader panicked")?
        .map_err(|e| format!("stderr read failed: {e}"))?;
    let stdout = String::from_utf8_lossy(&stdout).into_owned();
    let stderr = String::from_utf8_lossy(&stderr).into_owned();
    match failure {
        Some(error) => Err(format!("{error}\nstdout:\n{stdout}\nstderr:\n{stderr}")),
        None => Ok((stdout, stderr)),
    }
}

/// Parse `KEY=VALUE` lines from `output`. Returns a map.
///
/// A key must be a non-empty run of `[A-Za-z0-9_]`, which is what the driver's
/// `p/2` and `pw/2` emit. Anything else on stdout belongs to the engine, not
/// to the probe: OTP's error logger writes `=ERROR REPORT==== <date> ===` for
/// the port that rejects an out-of-range codepoint, and that line contains an
/// `=` without being a verdict. The group leader serialises io requests, so
/// such a report can appear between the probe's lines but never inside one.
fn parse_lines(output: &str) -> HashMap<String, String> {
    output
        .lines()
        .filter_map(|line| {
            let eq = line.find('=')?;
            let key = line[..eq].trim();
            if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                return None;
            }
            Some((key.to_string(), line[eq + 1..].trim().to_string()))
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
    os_cmd_argument_shapes(),
    halt(0).

%% Print one KEY=VALUE line.
p(Key, Val) ->
    io:format("~s=~0p~n", [Key, Val]).

%% Print one KEY=VALUE line with `~w`, which never applies the printable-list
%% heuristic. `os:cmd` returns charlists, and whether `~p` renders one as a
%% quoted string depends on the device's encoding -- printing the raw integers
%% keeps the comparison about `os:cmd` rather than about `io:format`.
pw(Key, Val) ->
    io:format("~s=~w~n", [Key, Val]).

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
    BigHz = 1000000000000000000000000000000,
    %% erlang:now/0 must advance strictly between successive calls.
    {NM,NS,NU} = erlang:now(),
    {NM2,NS2,NU2} = erlang:now(),
    p("erl_now_shape",
      {is_integer(NM), is_integer(NS), is_integer(NU)}),
    p("erl_now_mega_ge1", norm_bool(NM >= 1)),
    p("erl_now_sec_range", norm_bool((NS >= 0) andalso (NS < 1000000))),
    p("erl_now_us_range", norm_bool((NU >= 0) andalso (NU < 1000000))),
    p("erl_now_strict", norm_bool({NM2,NS2,NU2} > {NM,NS,NU})),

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
    p("erl_mono_big_hz",          norm_int(erlang:monotonic_time(BigHz))),
    BigBefore = erlang:monotonic_time(),
    BigScaled = erlang:monotonic_time(BigHz),
    BigAfter = erlang:monotonic_time(),
    p("erl_mono_big_hz_between", norm_bool(
        erlang:convert_time_unit(BigBefore, native, BigHz) =< BigScaled andalso
        BigScaled =< erlang:convert_time_unit(BigAfter, native, BigHz))),
    p("erl_mono_bad_unit",        try erlang:monotonic_time(0) catch error:badarg -> badarg end),

    %% erlang:system_time/0,1
    ST0 = erlang:system_time(),
    p("erl_sysT_is_int",          norm_int(ST0)),
    %% Assumes a host clock set after 2023-11-14 (1700000000 s), as on any
    %% real host; both runtimes read the same clock.
    ST1 = erlang:system_time(second),
    p("erl_sysT_sec_gt_1700e9",   norm_bool(ST1 > 1700000000)),
    p("erl_sysT_big_hz",          norm_int(erlang:system_time(BigHz))),
    p("erl_sysT_bad_unit",        try erlang:system_time(unknown_unit) catch error:badarg -> badarg end),

    %% erlang:time_offset/0,1: an integer whose sign depends on the host's
    %% time-correction state, which is the same for both runtimes here.
    TO0 = erlang:time_offset(),
    p("erl_offset_int",           norm_int(TO0)),
    p("erl_offset_ns_int",        norm_int(erlang:time_offset(nanosecond))),
    p("erl_offset_sec_int",       norm_int(erlang:time_offset(second))),
    p("erl_offset_big_hz",        norm_int(erlang:time_offset(BigHz))),
    p("erl_offset_bad_unit",      try erlang:time_offset(-1) catch error:badarg -> badarg end).

%% -------------------------------------------------------------------------
%% 3. erlang:convert_time_unit/3 -- exact, OTP-pinned
%% -------------------------------------------------------------------------
erlang_convert_time_unit() ->
    p("ctu_1_sec_ms",             erlang:convert_time_unit(1, second, millisecond)),
    p("ctu_1500_ms_sec",          erlang:convert_time_unit(1500, millisecond, second)),
    p("ctu_neg1500_ms_sec",       erlang:convert_time_unit(-1500, millisecond, second)),
    p("ctu_neg1_sec_ns",          erlang:convert_time_unit(-1, second, nanosecond)),
    p("ctu_999_us_ms",            erlang:convert_time_unit(999, microsecond, millisecond)),
    %% `native` and `perf_counter` are calibrated per runtime: OTP pins that
    %% they are positive and constant within a run. Each cross-unit row
    %% therefore checks the conversion against floor arithmetic over this
    %% runtime's own `erts_internal` calibration (Hz_second = 1, Hz_ns = 1e9)
    %% instead of a shape tag or a hard-coded value.
    NativeHz = erts_internal:time_unit(),
    PerfHz = erts_internal:perf_counter_unit(),
    p("ctu_identity_native",      erlang:convert_time_unit(12345, native, native)),
    p("ctu_1_sec_native",         norm_bool(erlang:convert_time_unit(1, second, native) =:= NativeHz)),
    p("ctu_1e9_native_sec",       norm_bool(erlang:convert_time_unit(1000000000, native, second) =:= (1000000000 div NativeHz))),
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
    %% Bignum input and result: fixed units, so the exact value is comparable.
    p("ctu_bignum_ns_sec",        erlang:convert_time_unit(123456789012345678901234567890, nanosecond, second)),
    %% Identity
    p("ctu_identity_ms",          erlang:convert_time_unit(12345, millisecond, millisecond)),
    %% perf_counter is calibrated per runtime like native
    p("ctu_identity_perf_counter", erlang:convert_time_unit(12345, perf_counter, perf_counter)),
    p("ctu_1_perf_counter_ns",    norm_bool(erlang:convert_time_unit(1, perf_counter, nanosecond) =:= (1000000000 div PerfHz))).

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
    p("erl_posix_epoch", erlang:posixtime_to_universaltime(0)),
    p("erl_posix_negative", erlang:posixtime_to_universaltime(-1)),
    p("erl_posix_known", erlang:posixtime_to_universaltime(1700000000)),
    p("erl_posix_badarg", try erlang:posixtime_to_universaltime(no) catch error:badarg -> badarg end),
    p("erl_univ_to_posix", {
        erlang:universaltime_to_posixtime({{1970,1,1},{0,0,0}}),
        erlang:universaltime_to_posixtime({{2023,11,14},{22,13,20}}),
        try erlang:universaltime_to_posixtime({{2020,13,1},{0,0,0}})
        catch error:badarg -> badarg end
    }),
    p("erl_u2l_below_floor", try erlang:universaltime_to_localtime({{1901,12,31},{23,59,59}}) catch error:badarg -> badarg end),
    p("erl_u2l_floor_shape", case erlang:universaltime_to_localtime({{1902,1,1},{0,0,0}}) of
        {{_,_,_},{_,_,_}} -> datetime_tuple; _ -> bad end),
    %% system_info(os_monotonic_time_source)
    OMTS = erlang:system_info(os_monotonic_time_source),
    p("erl_omts_is_list",  norm_bool(is_list(OMTS))).

%% -------------------------------------------------------------------------
%% 6. os time shapes
%% -------------------------------------------------------------------------
os_time_shapes() ->
    BigHz = 1000000000000000000000000000000,
    %% os:system_time/0,1
    p("os_sysT_is_int",     norm_int(os:system_time())),
    %% Same post-2023 host clock assumption as `erl_sysT_sec_gt_1700e9`.
    p("os_sysT_sec_gt",     norm_bool(os:system_time(second) > 1700000000)),
    p("os_sysT_big_hz",     norm_int(os:system_time(BigHz))),
    p("os_sysT_bad_unit",   try os:system_time(1.0) catch error:badarg -> badarg end),
    %% os:timestamp/0
    {M,Sec,U} = os:timestamp(),
    p("os_ts_shape",   {is_integer(M), is_integer(Sec), is_integer(U)}),
    p("os_ts_mega_ge1", norm_bool(M >= 1)),
    p("os_ts_sec_range", norm_bool((Sec >= 0) andalso (Sec < 1000000))),
    p("os_ts_us_range",  norm_bool((U >= 0) andalso (U < 1000000))),
    %% os:perf_counter/0,1
    p("os_pc_pos",     norm_pos_int(os:perf_counter())),
    p("os_pc_ms_int",  norm_int(os:perf_counter(millisecond))),
    p("os_pc_sec_int", norm_int(os:perf_counter(second))),
    p("os_pc_bad_unit", try os:perf_counter(unknown_unit) catch error:badarg -> badarg end).

%% -------------------------------------------------------------------------
%% 7. os deterministic
%% -------------------------------------------------------------------------
os_deterministic() ->
    %% os:getenv -- hit / miss / default
    p("os_getenv_path_hit",   norm_bool(is_list(os:getenv("PATH")))),
    p("os_getenv_miss",       os:getenv("DREAMVM_DIFF_SWEEP_UNSET_b3c9")),
    p("os_getenv_default",    os:getenv("DREAMVM_DIFF_SWEEP_UNSET_b3c9", "default-val")),

    %% os:putenv round-trip. The key is fixed; each runtime runs as its own
    %% OS process, so the mutation stays inside that child's environment.
    Key = "DREAMVM_DIFF_SWEEP_RT_a7e1",
    os:putenv(Key, "rt-val"),
    p("os_putenv_roundtrip",  os:getenv(Key)),
    p("os_putenv_overwrite", {os:putenv(Key, ["a=", "b"]), os:getenv(Key)}),
    p("os_putenv_child", os:cmd("printf %s \"$DREAMVM_DIFF_SWEEP_RT_a7e1\"")),
    p("os_unsetenv_roundtrip", {os:unsetenv(Key), os:getenv(Key), os:unsetenv(Key)}),
    CatchEnv = fun(F) -> try F() catch error:badarg -> badarg end end,
    p("os_putenv_bad_key", CatchEnv(fun() -> os:putenv("A=B", "v") end)),
    p("os_putenv_bad_value", CatchEnv(fun() -> os:putenv(Key, bad_value) end)),
    p("os_putenv_nul_value", CatchEnv(fun() -> os:putenv(Key, [$a,0,$b]) end)),
    p("os_unsetenv_bad_key", CatchEnv(fun() -> os:unsetenv("A=B") end)),
    p("os_env_after_bad_mutation", os:getenv(Key)),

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
    p("os_find_sh",           norm_bool(is_list(os:find_executable("sh")))),
    p("os_find_missing",      os:find_executable("DREAMVM_NOEXEC_b8a4")),

    %% os:env/0 -- list of 2-tuples
    Env = os:env(),
    AllPairs = lists:all(fun({K,V}) -> is_list(K) andalso is_list(V); (_) -> false end, Env),
    p("os_env_pairs",         norm_bool(is_list(Env) andalso length(Env) > 0 andalso AllPairs)).

%% -------------------------------------------------------------------------
%% 8. os:cmd/{1,2} argument acceptance
%%
%% `os_command()` is `atom() | io_lib:chars()`, and `io_lib:chars()` is a DEEP
%% list, so flattening is part of the contract. Each case prints either
%% `{ok, Charlist}` or the `{Class, Reason}` pair, so an engine that accepts
%% what the other rejects (or vice versa) shows up as a value difference
%% rather than as a crash.
%% -------------------------------------------------------------------------
os_cmd_argument_shapes() ->
    %% Accepted: deep lists, nesting, `[]` segments, atoms.
    pw("os_cmd_deep_two_segments",    cmd(["echo ", "hi"])),
    pw("os_cmd_deep_nested_empties",  cmd([[], ["echo"], [[" "]], ["de", ["ep"]]])),
    pw("os_cmd_atom",                 cmd('echo atomcmd')),
    pw("os_cmd_flat_charlist",        cmd("echo flat")),
    pw("os_cmd_latin1_codepoint",     cmd([$e,$c,$h,$o,$ ,16#E9])),

    %% Rejected: a binary is not `io_lib:chars()`, at any depth.
    pw("os_cmd_binary_toplevel",      cmd(<<"echo bin">>)),
    pw("os_cmd_binary_nested",        cmd(["echo ", <<"nested">>])),

    %% Rejected: improper lists and out-of-domain elements.
    pw("os_cmd_improper_atom_tail",   cmd([$e,$c,$h,$o|foo])),
    pw("os_cmd_improper_int_tail",    cmd([$e,$c,$h,$o|42])),
    pw("os_cmd_negative_codepoint",   cmd([$e,$c,$h,$o,-1])),
    pw("os_cmd_surrogate",            cmd([$e,$c,$h,$o,$ ,16#D800])),
    pw("os_cmd_above_max_codepoint",  cmd([$e,$c,$h,$o,$ ,16#110000])),
    pw("os_cmd_float_element",        cmd([$e,$c,$h,$o,1.0])),
    pw("os_cmd_tuple_element",        cmd([$e,$c,$h,$o,{a}])),
    pw("os_cmd_integer_toplevel",     cmd(42)),
    pw("os_cmd_map_toplevel",         cmd(#{})),

    %% Zeros: `validate2/1` hands the rest to `validate3/1`, which allows only
    %% more zeros; `string:trim(List, trailing, [0])` then strips them.
    pw("os_cmd_trailing_zeros",       cmd("echo trail\0\0")),
    pw("os_cmd_nested_trailing_zero", cmd(["echo nz", [0]])),
    pw("os_cmd_atom_trailing_nul",    cmd(list_to_atom("echo an" ++ [0]))),
    pw("os_cmd_interior_zero_flat",   cmd("echo a\0b")),
    %% A command trimmed to nothing is the empty-command case: the shell
    %% reports a syntax error, and the exact wording depends on how the
    %% command reaches the shell, so only the syntax error itself is pinned.
    pw("os_cmd_only_zeros_syntax_err",
       norm_bool(case cmd([0,0]) of
                     {ok, Out} -> string:find(Out, "syntax error") =/= nomatch;
                     _ -> false
                 end)),

    %% The `orelse` short-circuit in `validate2([List|Rest])`: once a NESTED
    %% segment ends in the trailing-zero state, `Rest` is never validated. So
    %% an interior zero reached that way runs (the flat form above does not),
    %% and an unvalidated binary can reach the shell through this one path.
    pw("os_cmd_interior_zero_nested", cmd(["echo a", [0], "b"])),
    pw("os_cmd_skipped_binary",       cmd(["echo pre", [0], <<" post">>])),

    %% os:cmd/2 reads its options before validating the command, so a call
    %% wrong in both arguments is a complaint about argument 2.
    pw("os_cmd2_deep_segments",       cmd(["echo ", "two"], #{})),
    pw("os_cmd2_binary_toplevel",     cmd(<<"echo b2">>, #{})),
    pw("os_cmd2_badcmd_and_badopt",   cmd(<<"echo x">>, not_a_map)).

cmd(C) -> try {ok, os:cmd(C)} catch Class:Reason -> {Class, Reason} end.
cmd(C, O) -> try {ok, os:cmd(C, O)} catch Class:Reason -> {Class, Reason} end.
"#;

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Compile an escript-shaped driver once with the pinned `erlc` and return the
/// directory holding its `.beam`. Both engines then run the same bytes, so the
/// comparison measures the time, calendar and `os` surfaces rather than each
/// engine's compiler.
fn precompile_driver(otp_root: &std::path::Path, module: &str, escript: &str) -> support::TempDir {
    let body = escript
        .split_once("\n%%! -noshell\n")
        .expect("driver carries an escript header")
        .1;
    let source = format!("-module({module}).\n-export([main/1]).\n{body}");
    let dir = tempdir(module);
    support::erlc(
        &otp_root.join("bin").join("erlc"),
        &dir,
        &[(module, &source)],
    );
    dir
}

/// The `erl` argument list that runs `Module:main([])` from `dir`.
fn run_driver_args(dir: &std::path::Path, module: &str) -> Vec<String> {
    vec![
        "-noshell".to_owned(),
        "-pa".to_owned(),
        dir.to_string_lossy().into_owned(),
        "-eval".to_owned(),
        format!("{module}:main([]), halt(0)."),
    ]
}

/// Run the DRIVER escript on both the pinned OTP and DREAM, then diff line by line.
///
/// Variable values (timestamps, monotonic, TZ-dependent) have been normalised
/// to shape tags inside the driver -- the printed tag must match on both sides.
/// Deterministic values (calendar, convert_time_unit, os:cmd) print the raw
/// term and must match exactly.
#[test]
fn time_calendar_os_diff_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };

    let dir = precompile_driver(&otp_root, "time_cal_diff_main", DRIVER);
    let args = run_driver_args(&dir, "time_cal_diff_main");
    // The driver's `os:getenv` miss and putenv round-trip assume these keys
    // start out unset in each child.
    let driver_env_keys = [
        "DREAMVM_DIFF_SWEEP_UNSET_b3c9",
        "DREAMVM_DIFF_SWEEP_RT_a7e1",
    ];

    // --- Run on the pinned OTP ---
    let mut otp_cmd = Command::new(support::tool_bin(&otp_root, "erl"));
    otp_cmd.args(&args);
    for key in driver_env_keys {
        otp_cmd.env_remove(key);
    }
    let (otp_stdout, otp_stderr) = run(otp_cmd, Duration::from_secs(60)).expect("OTP escript run");
    if !otp_stderr.is_empty() {
        // Warnings from the deprecated `catch` form in OTP 29 go to stderr;
        // that is fine.  A non-empty stderr only warrants logging.
        eprintln!("[OTP stderr] {otp_stderr}");
    }

    // --- Run on DREAM ---
    let mut dream_cmd = Command::new(support::dream_bin());
    dream_cmd.arg("erl").args(&args);
    for key in driver_env_keys {
        dream_cmd.env_remove(key);
    }
    let (dream_stdout, dream_stderr) =
        run(dream_cmd, Duration::from_secs(60)).expect("DREAM erl run");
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
        failures.sort();
        panic!(
            "time/calendar/os differential sweep found {} divergence(s):\n{}",
            failures.len(),
            failures.join("\n")
        );
    }
}

const LOCALTIME_DST_DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    p("spring_unknown", erlang:localtime_to_universaltime({{2024,3,10},{2,30,0}}, undefined)),
    p("spring_true", erlang:localtime_to_universaltime({{2024,3,10},{2,30,0}}, true)),
    p("spring_false", erlang:localtime_to_universaltime({{2024,3,10},{2,30,0}}, false)),
    p("ramadan_true", erlang:localtime_to_universaltime({{2024,3,20},{12,0,0}}, true)),
    p("ramadan_false", erlang:localtime_to_universaltime({{2024,3,20},{12,0,0}}, false)),
    p("invalid_dst_hint", try erlang:localtime_to_universaltime({{2024,3,20},{12,0,0}}, unknown)
        catch error:badarg -> badarg end),
    p("invalid_local_day", try erlang:localtime_to_universaltime({{2023,2,29},{0,0,0}})
        catch error:badarg -> badarg end),
    p("local_below_floor", try erlang:localtime_to_universaltime({{1901,1,1},{0,0,0}})
        catch error:badarg -> badarg end),
    p("large_year", erlang:localtime_to_universaltime({{300000,1,1},{0,0,0}}, undefined)),
    p("utc_to_local_large", erlang:universaltime_to_localtime({{300000,1,1},{0,0,0}})),
    %% Transition edges, both hemispheres, and dates before and after each
    %% zone's table. Calls run in a fixed order because glibc's mktime starts
    %% from the offset its previous call found.
    Edges = [{{2024,3,10},{1,59,59}}, {{2024,3,10},{2,0,0}}, {{2024,3,10},{2,30,0}},
             {{2024,3,10},{3,0,0}}, {{2024,11,3},{0,59,59}}, {{2024,11,3},{1,0,0}},
             {{2024,11,3},{1,30,0}}, {{2024,11,3},{2,0,0}}, {{2024,4,7},{1,45,0}},
             {{2024,4,7},{2,15,0}}, {{2024,10,6},{2,15,0}}, {{2024,1,15},{12,0,0}},
             {{2024,7,15},{12,0,0}}, {{2024,3,20},{12,0,0}}, {{2024,4,14},{2,30,0}},
             {{2039,7,1},{12,0,0}}, {{2100,1,1},{0,0,0}}, {{300000,7,1},{12,0,0}},
             {{1902,1,1},{0,0,0}}, {{1950,6,1},{12,0,0}}],
    Indexed = lists:zip(lists:seq(1, length(Edges)), Edges),
    [p(lists:flatten(io_lib:format("edge_~w_~w", [N, Hint])),
       try erlang:localtime_to_universaltime(Local, Hint) catch error:badarg -> badarg end)
     || {N, Local} <- Indexed, Hint <- [undefined, true, false]],
    [p(lists:flatten(io_lib:format("edge_~w_u2l", [N])),
       try erlang:universaltime_to_localtime(Utc) catch error:badarg -> badarg end)
     || {N, Utc} <- Indexed].
p(Key, Value) -> io:format("~s=~0p~n", [Key, Value]).
"#;

/// Compare fixed-TZ `mktime(tm_isdst)` cases the shape sweep cannot cover.
#[test]
fn localtime_dst_and_large_year_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = precompile_driver(&otp_root, "time_cal_dst_diff", LOCALTIME_DST_DRIVER);
    let args = run_driver_args(&dir, "time_cal_dst_diff");
    for zone in [
        "America/New_York",
        "Africa/Casablanca",
        "Australia/Lord_Howe",
        "Australia/Sydney",
        "America/Santiago",
        "Asia/Tokyo",
        "UTC",
    ] {
        let mut otp_cmd = Command::new(support::tool_bin(&otp_root, "erl"));
        otp_cmd.args(&args).env("TZ", zone);
        let (otp_stdout, otp_stderr) =
            run(otp_cmd, Duration::from_secs(20)).expect("OTP localtime escript");
        assert!(otp_stderr.is_empty(), "OTP {zone}: {otp_stderr}");

        let mut dream_cmd = Command::new(support::dream_bin());
        dream_cmd.arg("erl").args(&args).env("TZ", zone);
        let (dream_stdout, dream_stderr) =
            run(dream_cmd, Duration::from_secs(20)).expect("DREAM localtime escript");
        assert!(dream_stderr.is_empty(), "DREAM {zone}: {dream_stderr}");
        assert_eq!(
            parse_lines(&dream_stdout),
            parse_lines(&otp_stdout),
            "localtime conversion differs in {zone}"
        );
    }
}
