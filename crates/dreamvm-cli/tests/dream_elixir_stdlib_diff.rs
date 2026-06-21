//! Differential sweep of the Elixir standard library on DREAM vs the pinned
//! OTP 29.0.1 + Elixir 1.20.0-rc.6.
//!
//! Elixir's `Enum` / `Stream` / `Map` / `Keyword` / `String` / `Integer` /
//! `Float` / `List` / `Tuple` / `MapSet` / `Regex` modules are pure Elixir
//! compiled to BEAM bytecode. A divergence in any of them routes into DREAM's
//! BIF/interp substrate (the same surface the Erlang stdlib sweeps exercised,
//! reached here through Elixir's idioms which hit different BIF combinations).
//! This test runs a battery of small `inspect`-printed expressions on both VMs
//! and asserts byte-identical stdout.
//!
//! ## The `~r` sigil regression this guards
//!
//! On OTP 28.1+, Elixir's `Regex.__escape__/1` compiles a sigil at AST-escape
//! time via `:re.compile(source, [:export | opts])` and re-materialises it with
//! `:re.import/1`. DREAM's `re:compile/2` previously rejected the `:export`
//! option as `{error, badopt}`, so EVERY `~r` sigil raised a `MatchError` in
//! `Regex.__escape__/1` -- the entire Elixir `Regex` API was unusable. The
//! `re.compile_export_*` unit tests in `dreamvm-bif-erlang::re` pin the BIF
//! fix; this differential pins the end-to-end Elixir-level contract.
//!
//! ## Encoding discipline
//!
//! Both VMs run with `ELIXIR_ERL_OPTIONS=+fnu` so the source file and the I/O
//! device agree on UTF-8. The battery compares unicode *values* as codepoint
//! lists (`String.to_charlist`) so each assertion pins the stdlib result
//! directly rather than going through `inspect`'s latin1-device escape render.
//! (DREAM's device write path now down-codes to the latin1 standard_io device
//! byte-for-byte with OTP -- see `dream_elixir_io_latin1_diff` -- so the render
//! would match too; codepoint lists keep the failure message legible.)
//!
//! ## Why `#[ignore]`
//!
//! Each run boots the full Elixir runtime on DREAM (~1.5s cold) plus the OTP
//! reference. That is too heavy for the default `cargo test` inner loop; run
//! explicitly with `cargo test -p dreamvm-cli --test dream_elixir_stdlib_diff
//! -- --ignored`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn mise_elixir_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/elixir/1.20.0-rc.6-otp-29");
    root.join("lib")
        .join("elixir")
        .join("ebin")
        .is_dir()
        .then_some(root)
}

/// PATH pinned to the explicit OTP 29.0.1 + Elixir 1.20.0-rc.6 install bins.
///
/// The pinned `bin/elixir` resolves `erl` from PATH (ERL_EXEC="erl"), so the
/// oracle must front-load the pinned `erl`. Without this the oracle silently
/// inherits whatever `erl`/`elixir` the ambient mise context resolves -- and
/// `mise exec elixir` from outside the project tree falls back to a GLOBAL
/// default (Elixir 1.19.4 / OTP 28), the WRONG oracle. Pin explicitly so no
/// ambient-PATH drift can swap the reference version under us.
fn oracle_path(otp_root: &Path, elixir_root: &Path) -> std::ffi::OsString {
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let mut parts = vec![otp_root.join("bin"), elixir_root.join("bin")];
    parts.extend(std::env::split_paths(&existing));
    std::env::join_paths(parts).expect("join pinned PATH")
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

struct Run {
    stdout: String,
    stderr: String,
    code: i32,
    timed_out: bool,
}

fn run_bounded(mut cmd: Command, wall: Duration) -> Run {
    let start = Instant::now();
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bounded command");

    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll bounded command") {
            Some(_) => break,
            None if start.elapsed() >= wall => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }

    let out = child.wait_with_output().expect("collect bounded command");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        code: out.status.code().unwrap_or(-1),
        timed_out,
    }
}

/// The Elixir-stdlib battery. Each line prints `label => inspect(value)`.
/// Unicode is compared by codepoint list (`String.to_charlist`) to stay
/// independent of the latin1-device escape render.
const BATTERY: &str = r#"
defmodule B do
  def t(label, fun) do
    res = try do
      inspect(fun.(), limit: :infinity, printable_limit: :infinity)
    rescue
      e -> "RAISE " <> inspect(e.__struct__)
    end
    IO.puts(label <> " => " <> res)
  end
end

# Regex (the ~r sigil regression -- compile-time :export path)
B.t("re.run", fn -> Regex.run(~r/\d+/, "abc123def") end)
B.t("re.scan", fn -> Regex.scan(~r/(\w)(\d)/, "a1b2") end)
B.t("re.replace", fn -> Regex.replace(~r/(\w)(\d)/, "a1b2", "\\2\\1") end)
B.t("re.named", fn -> Regex.named_captures(~r/(?<y>\d{4})-(?<m>\d{2})/, "2024-06") end)
B.t("re.split", fn -> Regex.split(~r/,/, "a,b,c", parts: 2) end)
B.t("re.match_i", fn -> Regex.match?(~r/hello/i, "HELLO") end)
B.t("re.runtime", fn -> {:ok, r} = Regex.compile("\\d+"); Regex.run(r, "x99") end)
B.t("re.str_split", fn -> String.split("a1b2c3", ~r/\d/) end)

# Enum (sort stability + sorters; reduce_while; chunk_by; the order-sensitive ops)
B.t("enum.sort_stable", fn -> Enum.sort_by([{1,:a},{1,:b},{0,:c},{1,:d}], &elem(&1,0)) end)
B.t("enum.sort_desc", fn -> Enum.sort(["aa","b","ccc"], :desc) end)
B.t("enum.sort_by_desc", fn -> Enum.sort_by(["aa","b","ccc"], &String.length/1, :desc) end)
B.t("enum.sort_module", fn -> Enum.sort([~D[2020-01-01], ~D[2019-01-01]], Date) end)
B.t("enum.chunk_by", fn -> Enum.chunk_by([1,1,2,3,3,3,1], &(&1)) end)
B.t("enum.reduce_while", fn -> Enum.reduce_while(1..100, 0, fn x, a -> if a>10, do: {:halt,a}, else: {:cont,a+x} end) end)
B.t("enum.scan", fn -> Enum.scan(1..5, &+/2) end)
B.t("enum.dedup_by", fn -> Enum.dedup_by([1,2,2,3,4,4], &rem(&1,2)) end)

# Stream (laziness: only the forced prefix runs)
B.t("stream.take_inf", fn -> Stream.take(1..1000000, 4) |> Enum.to_list() end)
B.t("stream.iterate", fn -> Stream.iterate(1, &(&1*2)) |> Enum.take(6) end)
B.t("stream.unfold", fn -> Stream.unfold(5, fn 0 -> nil; n -> {n, n-1} end) |> Enum.to_list() end)
B.t("stream.lazy_count", fn -> ref = :counters.new(1, []); Stream.map(1..100, fn x -> :counters.add(ref,1,1); x end) |> Enum.take(3); :counters.get(ref,1) end)

# Keyword (order-preserving)
B.t("kw.merge3", fn -> Keyword.merge([a: 1, b: 2], [b: 9], fn _k, v1, v2 -> v1+v2 end) end)
B.t("kw.get_values", fn -> Keyword.get_values([a: 1, a: 2, b: 3], :a) end)
B.t("kw.split", fn -> Keyword.split([a: 1, b: 2, c: 3], [:a, :c]) end)

# Map (compared via sorted to_list, since map iteration order is documented-unspecified)
B.t("map.merge3", fn -> Map.merge(%{a: 1, b: 2}, %{b: 9}, fn _k, x, y -> x+y end) |> Map.to_list() |> Enum.sort() end)
B.t("map.get_and_update", fn -> Map.get_and_update(%{a: 1}, :a, fn v -> {v, v+100} end) |> elem(0) end)

# String (unicode VALUES as codepoint lists -- render-independent)
B.t("str.graphemes", fn -> String.graphemes("ábc") |> Enum.map(&String.to_charlist/1) end)
B.t("str.upcase_eszett", fn -> String.upcase("strasse ß") |> String.to_charlist() end)
B.t("str.upcase_turkic", fn -> String.upcase("i", :turkic) |> String.to_charlist() end)
B.t("str.normalize_nfc", fn -> String.normalize("á", :nfc) |> String.to_charlist() end)
B.t("str.length", fn -> String.length("ábc") end)
B.t("str.jaro", fn -> Float.round(String.jaro_distance("dwayne", "duane"), 4) end)
B.t("str.pad_leading", fn -> String.pad_leading("42", 5, "0") end)
B.t("str.chars_protocol", fn -> to_string(:hi) <> to_string(42) <> to_string(3.5) end)

# Integer / Float
B.t("int.digits_base", fn -> Integer.digits(255, 16) end)
B.t("int.parse_base", fn -> Integer.parse("ff", 16) end)
B.t("int.gcd", fn -> Integer.gcd(48, 36) end)
B.t("int.mod", fn -> Integer.mod(-5, 3) end)
B.t("float.round_half_even", fn -> Float.round(2.5, 0) end)
B.t("float.ratio", fn -> Float.ratio(0.5) end)
B.t("float.parse", fn -> Float.parse("3.14xyz") end)

# List / Tuple / MapSet
B.t("list.myers", fn -> List.myers_difference([1,2,3], [1,4,3]) end)
B.t("tuple.product", fn -> Tuple.product({2,3,4}) end)
B.t("mapset.ops", fn -> MapSet.union(MapSet.new([1,2]), MapSet.new([2,3])) |> MapSet.to_list() |> Enum.sort() end)
"#;

#[test]
#[ignore = "boots the full Elixir runtime on DREAM (~1.5s); run with --ignored"]
fn elixir_stdlib_battery_matches_otp() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root(), mise_elixir_root()) else {
        eprintln!(
            "skip: elixir_stdlib_battery_matches_otp requires mise OTP 29.0.1 + \
             Elixir 1.20.0-rc.6-otp-29"
        );
        return;
    };

    // The battery is a multi-line module, so it goes through a `.exs` file
    // rather than `-e`: DREAM's `-e` value is routed into the vm.args
    // line-based flag parser (an erly-layer launcher concern), which treats
    // embedded newlines as flag lines. A `.exs` file is the realistic Elixir
    // path for multi-statement scripts regardless.
    let script_path = std::env::temp_dir().join(format!(
        "dream_elixir_stdlib_battery_{}.exs",
        std::process::id()
    ));
    std::fs::write(&script_path, BATTERY).expect("write battery .exs");

    // Reference: pinned OTP + Elixir.
    let mut sys = Command::new(elixir_root.join("bin").join("elixir"));
    sys.arg(&script_path)
        .env("PATH", oracle_path(&otp_root, &elixir_root))
        .env("ELIXIR_ERL_OPTIONS", "+fnu");
    let reference = run_bounded(sys, Duration::from_secs(20));
    assert!(!reference.timed_out, "system elixir timed out");
    assert_eq!(
        reference.code, 0,
        "system elixir stderr:\n{}",
        reference.stderr
    );

    // DREAM consuming the same pinned Elixir ebins.
    let mut dream = Command::new(dream_bin());
    dream
        .arg("elixir")
        .arg(&script_path)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("ELIXIR_ERL_OPTIONS", "+fnu")
        .env("RUST_LOG", "off");
    let actual = run_bounded(dream, Duration::from_secs(40));
    let _ = std::fs::remove_file(&script_path);

    assert!(
        !actual.timed_out,
        "dream elixir timed out; stderr:\n{}",
        actual.stderr
    );
    assert_eq!(actual.code, 0, "dream elixir stderr:\n{}", actual.stderr);

    assert_eq!(
        actual.stdout, reference.stdout,
        "DREAM Elixir-stdlib output diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        reference.stdout, actual.stdout
    );
}
