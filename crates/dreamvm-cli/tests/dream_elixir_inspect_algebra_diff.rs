//! Differential sweep of `Inspect.Algebra` + `Code.Formatter` on DREAM vs the
//! pinned OTP 29.0.1 + Elixir 1.20.0-rc.6.
//!
//! `Inspect.Algebra` is the document-algebra engine behind every `inspect/2`
//! line-wrap. `Code.Formatter` is the engine `mix format` uses, driven through
//! `Code.format_string!/2`. Both are exactness-critical: `mix format` must be
//! byte-identical to OTP; `inspect/2` wrap points and indentation must match
//! exactly at every width. A divergence here routes into DREAM's BIF/interp
//! substrate -- the engine is pure Elixir `.beam`, so any bug is in DREAM
//! executing it wrong.
//!
//! ## What is deliberately NOT asserted
//!
//! Map key iteration order. OTP's flatmap stores atom keys by atom-table index
//! (a per-run, non-portable order); DREAM stores them in stable term-sorted
//! order. Erlang/Elixir document map iteration order as undefined. Cases that
//! depend on map key order either sort the pairs first or compare structurally.
//! See the io_lib sweep for the same note.
//!
//! ## Why `#[ignore]`
//!
//! Each run boots the full Elixir runtime on DREAM (~1.5s cold) plus the OTP
//! reference. Run explicitly with:
//!   cargo test -p dreamvm-cli --test dream_elixir_inspect_algebra_diff -- --ignored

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
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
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

/// Inspect.Algebra primitives: empty, concat, glue, line, group, nest, break,
/// flex_break, fold_doc, color, to_doc/2, format/2, container_doc/6.
/// All cases are map-key-order-free (no raw map renders).
const ALGEBRA_BATTERY: &str = r#"
defmodule AlgebraBattery do
  import Inspect.Algebra

  def run do
    # empty / concat / glue basics
    d = concat("hello", concat(glue("", " "), "world"))
    IO.puts("a1 " <> format(d, 80))

    # line doc
    IO.puts("a2 " <> format(line("hello", "world"), 80))

    # group + nest: fits vs overflows
    d = group(concat(nest(glue("(", "  ", "x"), 2), ")"))
    IO.puts("a3-80 " <> format(d, 80))
    IO.puts("a3-5 " <> format(d, 5))

    # break: group fits vs breaks
    d = group(concat(["abc", break(" "), "def", break(" "), "ghi"]))
    IO.puts("a4-80 " <> format(d, 80))
    IO.puts("a4-8 " <> format(d, 8))

    # flex_break: greedy per-break decisions
    d = group(concat(["abc", flex_break(" "), "def", flex_break(" "), "ghi"]))
    IO.puts("a5-80 " <> format(d, 80))
    IO.puts("a5-4 " <> format(d, 4))

    # fold_doc with glue/2 combinator
    docs = Enum.map(["a", "bb", "ccc"], &string/1)
    d = fold_doc(docs, &glue/2)
    IO.puts("a6-80 " <> format(group(d), 80))
    IO.puts("a6-4 " <> format(group(d), 4))

    # color (ANSI escape bytes must match)
    d = color("hello", :cyan, %Inspect.Opts{syntax_colors: [cyan: :cyan]})
    IO.puts("a7 " <> format(d, 80))

    # to_doc/2 of scalar types (map-key-free)
    opts = %Inspect.Opts{limit: :infinity, printable_limit: :infinity}
    IO.puts("a8a " <> format(to_doc([1, 2, 3], opts), 80))
    IO.puts("a8b " <> format(to_doc({:a, :b, :c}, opts), 80))
    IO.puts("a8c " <> format(to_doc(:hello, opts), 80))
    IO.puts("a8d " <> format(to_doc(42, opts), 80))
    IO.puts("a8e " <> format(to_doc(3.14, opts), 80))
    IO.puts("a8f " <> format(to_doc("hello", opts), 80))
    IO.puts("a8g " <> format(to_doc(<<1, 2, 255>>, opts), 80))

    # container_doc/6 with :flex and :strict break modes
    opts2 = %Inspect.Opts{limit: :infinity}
    items = Enum.map(1..5, &to_doc(&1, opts2))
    d_flex   = container_doc("[", items, "]", opts2, fn d, _ -> d end, break: :flex)
    d_strict = container_doc("[", items, "]", opts2, fn d, _ -> d end, break: :strict)
    IO.puts("a9a-80 " <> format(d_flex, 80))
    IO.puts("a9b-80 " <> format(d_strict, 80))
    IO.puts("a9a-10 " <> format(d_flex, 10))
    IO.puts("a9b-10 " <> format(d_strict, 10))

    # format/2 at :infinity width (never breaks)
    d = group(concat(["very_long_word", break(" "), "another_long_word"]))
    IO.puts("a10-inf " <> format(d, :infinity))
    IO.puts("a10-10 " <> format(d, 10))

    # next_break_fits: inner group does not trigger outer break
    d = group(concat([string("prefix"), next_break_fits(concat(["(", break(""), "body", break(""), ")"]))]))
    IO.puts("a11-80 " <> format(d, 80))
    IO.puts("a11-10 " <> format(d, 10))

    # fold at many items across several widths
    words = Enum.map(~w(alpha beta gamma delta epsilon zeta eta theta iota kappa), &string/1)
    folded = fold_doc(words, fn a, b -> glue(a, b) end)
    IO.puts("a12-80 " <> format(group(folded), 80))
    IO.puts("a12-40 " <> format(group(folded), 40))
    IO.puts("a12-20 " <> format(group(folded), 20))

    # force_unfit: always breaks regardless of available space
    d = force_unfit(group(concat(["a", break(" "), "b"])))
    IO.puts("a13-80 " <> format(d, 80))
  end
end

AlgebraBattery.run()
"#;

/// inspect/2 of deeply nested structures at width 80 -- the exactness-
/// critical break-decision boundary test. Map key order is avoided by either
/// sorting pairs or using non-map terms.
const INSPECT_BATTERY: &str = r#"
defmodule InspectBattery do
  def run do
    opts80  = [width: 80,  limit: :infinity, printable_limit: :infinity, pretty: true]
    opts40  = [width: 40,  limit: :infinity, printable_limit: :infinity, pretty: true]
    inf_opt = [width: :infinity, limit: :infinity, printable_limit: :infinity]

    # Nested lists (no maps) at 80 / 40
    nested = [[[[1, 2, 3], [4, 5, 6]], [[7, 8, 9], [10, 11, 12]]], [[[13, 14], [15, 16]]]]
    IO.puts("i1-80 " <> inspect(nested, opts80))
    IO.puts("i1-40 " <> inspect(nested, opts40))

    # Mixed struct/keyword (no raw map render)
    kw = [a: [b: [c: [d: 1, e: 2, f: 3]], g: [h: 4]], i: 5]
    IO.puts("i2-80 " <> inspect(kw, opts80))
    IO.puts("i2-30 " <> inspect(kw, [width: 30, limit: :infinity, pretty: true]))

    # Just-fits vs just-overflows list at width 80
    # 78-char string fits inside ["..."]: 1 + 1 + 78 + 1 + 1 = 82 -> does not fit
    # Actually inspect adds quotes: ["\"" <> str <> "\""] -> 1 + 1 + 1 + 78 + 1 + 1 + 1 = 84
    # Use a list of atoms instead: [:ok] = "[" <> ":ok" <> "]" = 5 chars
    long_atom_list = Enum.map(1..10, fn _ -> :ok end)
    IO.puts("i3-20 " <> inspect(long_atom_list, [width: 20, limit: :infinity, pretty: true]))
    IO.puts("i3-80 " <> inspect(long_atom_list, opts80))

    # Tuple at various widths
    t = {:ok, "a long string that might cause wrapping", [1, 2, 3, 4, 5]}
    IO.puts("i4-80 " <> inspect(t, opts80))
    IO.puts("i4-40 " <> inspect(t, opts40))
    IO.puts("i4-20 " <> inspect(t, [width: 20, limit: :infinity, pretty: true]))

    # :limit truncation
    IO.puts("i5a " <> inspect([1, 2, 3, 4, 5], limit: 3))
    IO.puts("i5b " <> inspect([1, 2, 3], limit: 0))

    # :printable_limit truncation
    IO.puts("i6 " <> inspect("hello world foo bar baz", printable_limit: 10))

    # :width :infinity -- no wrapping
    IO.puts("i7 " <> inspect([[1, 2], [3, 4]], inf_opt))

    # :pretty false vs true interaction
    IO.puts("i8a " <> inspect([1, 2, 3], [width: 5, pretty: false]))
    IO.puts("i8b " <> inspect([1, 2, 3], [width: 5, pretty: true]))

    # Binary edge cases
    IO.puts("i9a " <> inspect(<<1, 2, 3, 4, 5>>, limit: :infinity))
    IO.puts("i9b " <> inspect(<<1, 2, 3, 4, 5>>, limit: 3))
    IO.puts("i9c " <> inspect(<<1::1, 0::1, 1::1>>))

    # Charlists
    IO.puts("i10a " <> inspect(~c"hello"))
    IO.puts("i10b " <> inspect([65, 66, 67]))
    IO.puts("i10c " <> inspect([0, 1, 2, 3]))

    # Special atoms
    IO.puts("i11a " <> inspect(nil))
    IO.puts("i11b " <> inspect(true))
    IO.puts("i11c " <> inspect(false))
    IO.puts("i11d " <> inspect(:"hello world"))
    IO.puts("i11e " <> inspect(:"123"))

    # Float edge cases
    IO.puts("i12a " <> inspect(1.0))
    IO.puts("i12b " <> inspect(0.0))
    IO.puts("i12c " <> inspect(-0.0))
    IO.puts("i12d " <> inspect(1.0e10))
    IO.puts("i12e " <> inspect(1.0e-10))
    IO.puts("i12f " <> inspect(:math.pi()))

    # Struct inspection (not a raw map)
    IO.puts("i13a " <> inspect(1..10))
    IO.puts("i13b " <> inspect(Date.new!(2024, 6, 15)))
    IO.puts("i13c " <> inspect(MapSet.new([3, 1, 2])))

    # IO.inspect with :label
    x = IO.inspect([1, 2, 3], label: "my_list")
    IO.puts("i14-ret " <> inspect(x))

    # Exception struct
    ex = try do
      raise ArgumentError, "test message"
    rescue
      e -> e
    end
    IO.puts("i15 " <> inspect(ex))

    # :limit interaction with nesting
    IO.puts("i16a " <> inspect([1, [2, [3, [4, [5]]]]], limit: 3))

    # List of structs at 80 (common pattern; sort by :id to stabilise)
    users = Enum.map(1..5, fn i -> %{id: i, name: "User#{i}", active: rem(i, 2) == 0} end)
    sorted_users = Enum.sort_by(users, & &1.id)
    IO.puts("i17-80:")
    IO.puts(inspect(sorted_users, opts80))
    IO.puts("---")

    # Big keyword opts list at 80
    opts_kw = [
      timeout: 5000, retry: 3, backoff: :exponential, max_retries: 10,
      pool_size: 20, pool_overflow: 5, queue_target: 50, queue_interval: 1000
    ]
    IO.puts("i18-80:")
    IO.puts(inspect(opts_kw, opts80))
    IO.puts("---")
  end
end

InspectBattery.run()
"#;

/// Code.Formatter via Code.format_string!/2. Every assertion is byte-exact
/// (no map renders). Covers: pipelines, with/case/receive/try/cond, keyword
/// args, structs, typespecs, @doc heredocs, comments, :line_length 40/80/98/120,
/// :locals_without_parens, comprehensions, bitstrings, macros/quote/unquote,
/// guards, anonymous fns, idempotency, and the syntax-error raise path.
const FORMATTER_BATTERY: &str = r#"
defmodule FormatterBattery do
  def fmt(src, opts \\ [line_length: 80]) do
    Code.format_string!(src, opts) |> IO.iodata_to_binary()
  end

  def run do
    # basic: fits on one line
    IO.puts("f1:\n" <> fmt("result = some_function(argument1, argument2, argument3, argument4, argument5)") <> "\n---")

    # pipeline |> wrapping
    IO.puts("f2:\n" <> fmt("result = some_list |> Enum.filter(fn x -> x > 0 end) |> Enum.map(fn x -> x * 2 end) |> Enum.sum()") <> "\n---")

    # multi-clause anonymous fn
    IO.puts("f3:\n" <> fmt("""
    f = fn
      {:ok, val} -> val * 2
      {:error, reason} -> raise "Error: \#{reason}"
      nil -> 0
    end
    """) <> "\n---")

    # with expression
    IO.puts("f4:\n" <> fmt("""
    with {:ok, a} <- fetch_a(), {:ok, b} <- fetch_b(a), {:ok, c} <- fetch_c(b, extra_arg) do
      process(a, b, c)
    else
      {:error, :not_found} -> default_value
      {:error, reason} -> {:error, reason}
    end
    """) <> "\n---")

    # case with multi-clause guards
    IO.puts("f5:\n" <> fmt("""
    case value do
      {:ok, result} when is_integer(result) and result > 0 -> {:processed, result * multiplier}
      {:ok, result} when is_float(result) -> {:processed, round(result)}
      {:error, reason} -> {:failed, reason}
      other -> {:unexpected, other}
    end
    """) <> "\n---")

    # keyword list in function call
    IO.puts("f6:\n" <> fmt("GenServer.start_link(__MODULE__, opts, name: __MODULE__, timeout: 5000, spawn_opt: [max_heap_size: 1_000_000])") <> "\n---")

    # struct literal
    IO.puts("f7:\n" <> fmt("%User{id: user_id, name: name, email: email, role: :admin, created_at: DateTime.utc_now(), metadata: %{source: :registration, ip: remote_ip}}") <> "\n---")

    # binary operators precedence + wrapping
    IO.puts("f8:\n" <> fmt("result = (first_value + second_value) * (third_value - fourth_value) / (fifth_value + sixth_value)") <> "\n---")

    # @doc heredoc (content preserved verbatim)
    IO.puts("f9:\n" <> fmt("""
    @doc \"\"\"
    This is a documentation string.

    It spans multiple paragraphs.

        some_code()

    And has more text.
    \"\"\"
    def my_func, do: :ok
    """) <> "\n---")

    # comments preservation
    IO.puts("f10:\n" <> fmt("""
    # top-level comment
    def foo(x) do
      # inner comment
      x + 1 # inline comment
    end
    """) <> "\n---")

    # :line_length 40
    IO.puts("f11:\n" <> fmt("result = some_function(argument1, argument2, argument3)", line_length: 40) <> "\n---")

    # :line_length 120 (long call fits on one line)
    IO.puts("f12:\n" <> fmt("result = some_function(argument1, argument2, argument3, argument4, argument5, argument6)", line_length: 120) <> "\n---")

    # :locals_without_parens
    IO.puts("f13:\n" <> fmt("use GenServer\nrequire Logger\nimport Ecto.Query\nalias MyApp.User\n",
      locals_without_parens: [use: 1, require: 1, import: 1, alias: 1]) <> "\n---")

    # nested function calls
    IO.puts("f14:\n" <> fmt("result = outer_function(inner_function_one(arg1, arg2), inner_function_two(arg3, arg4), inner_function_three(arg5))") <> "\n---")

    # long list wrapping
    IO.puts("f15-80:\n" <> fmt("list = [:alpha, :beta, :gamma, :delta, :epsilon, :zeta, :eta, :theta, :iota, :kappa]") <> "\n---")
    IO.puts("f15-40:\n" <> fmt("list = [:alpha, :beta, :gamma, :delta, :epsilon, :zeta, :eta, :theta, :iota, :kappa]", line_length: 40) <> "\n---")

    # def with when guard
    IO.puts("f16:\n" <> fmt("""
    def handle_call({:get, key}, _from, state) when is_atom(key) and map_size(state) > 0 do
      {:reply, Map.get(state, key), state}
    end
    """) <> "\n---")

    # import with :only
    IO.puts("f17:\n" <> fmt("import Ecto.Query, only: [from: 2, where: 3, select: 3, join: 5, preload: 3]") <> "\n---")

    # string concat wrapping
    IO.puts("f18:\n" <> fmt("msg = \"Hello, \" <> name <> \"! Welcome to \" <> application_name <> \" version \" <> version") <> "\n---")

    # defmodule with various defs
    IO.puts("f19:\n" <> fmt("""
    defmodule MyModule do
      @moduledoc "A simple module"
      @type t :: %__MODULE__{name: String.t(), age: non_neg_integer()}
      defstruct [:name, :age]
      def new(name, age) when is_binary(name) and is_integer(age) and age >= 0, do: %__MODULE__{name: name, age: age}
    end
    """) <> "\n---")

    # idempotency
    formatted_once = fmt("""
    defmodule Foo do
      use Bar
      @impl true
      def callback(x, y, z) do
        {:ok, x + y + z}
      end
    end
    """)
    formatted_twice = fmt(formatted_once)
    IO.puts("f20-idem: " <> if(formatted_once == formatted_twice, do: "SAME", else: "DIFFERENT"))

    # receive with after
    IO.puts("f21:\n" <> fmt("""
    receive do
      {:message, from, content} when is_binary(content) -> handle_message(from, content)
      {:ping, from} -> send(from, :pong)
      :stop -> :stopped
    after
      5000 -> :timeout
    end
    """) <> "\n---")

    # try/rescue/catch/after
    IO.puts("f22:\n" <> fmt("""
    try do
      result = risky_operation(arg1, arg2, arg3)
      post_process(result)
    rescue
      ArgumentError -> {:error, :invalid_args}
      e in RuntimeError -> {:error, {:runtime, e.message}}
    catch
      :exit, {:shutdown, reason} -> {:stopped, reason}
    after
      cleanup()
    end
    """) <> "\n---")

    # map update wrapping
    IO.puts("f23:\n" <> fmt("state = %{state | counter: state.counter + 1, last_updated: DateTime.utc_now(), status: :processing}") <> "\n---")

    # complex typespec
    IO.puts("f24:\n" <> fmt("@spec process(input :: String.t() | integer() | [atom()], opts :: keyword()) :: {:ok, map()} | {:error, String.t() | atom()}") <> "\n---")

    # quote/unquote
    IO.puts("f25:\n" <> fmt("""
    quote do
      def unquote(name)(unquote_splicing(args)) do
        unquote(body)
      end
    end
    """) <> "\n---")

    # bitstring matching
    IO.puts("f26:\n" <> fmt("<<header::binary-size(4), version::16, flags::8, rest::binary>> = data") <> "\n---")

    # module attributes
    IO.puts("f27:\n" <> fmt("""
    @external_resource Path.join(__DIR__, "some/resource/file.json")
    @default_timeout Application.compile_env(:my_app, :timeout, 5_000)
    @behaviour GenServer
    @derive [Jason.Encoder, Inspect]
    """) <> "\n---")

    # callback specs (multi-line typespec alignment)
    IO.puts("f28:\n" <> fmt("""
    @callback init(args :: term()) :: {:ok, state :: term()} | {:error, reason :: term()}
    @callback handle_call(request :: term(), from :: GenServer.from(), state :: term()) :: {:reply, reply :: term(), new_state :: term()} | {:noreply, new_state :: term()}
    @optional_callbacks handle_info: 2, terminate: 2
    """) <> "\n---")

    # if/unless nesting
    IO.puts("f29:\n" <> fmt("""
    result = if condition1 do
      if condition2 do
        value_a
      else
        value_b
      end
    else
      unless condition3 do
        value_c
      end
    end
    """) <> "\n---")

    # line_length boundary: 35-char expression
    src30 = "a_var = some_func(arg1, arg2, arg3)"
    IO.puts("f30-35:\n" <> fmt(src30, line_length: 35) <> "\n---")
    IO.puts("f30-34:\n" <> fmt(src30, line_length: 34) <> "\n---")

    # syntax error raises the right exception class
    result = try do
      Code.format_string!("def foo do :unclosed")
      "NO_RAISE"
    rescue
      SyntaxError -> "SYNTAX_ERROR"
      TokenMissingError -> "TOKEN_MISSING"
    end
    IO.puts("f31: " <> result)

    # pipeline at :line_length 98 (fits vs breaks at boundary)
    src32 = "result = input |> String.trim() |> String.downcase() |> String.split(\"_\") |> Enum.reject(fn x -> x == \"\" end) |> Enum.join(\"-\")"
    IO.puts("f32-98:\n" <> fmt(src32, line_length: 98) <> "\n---")
    IO.puts("f32-80:\n" <> fmt(src32) <> "\n---")

    # comprehension with multiple generators and filters
    IO.puts("f33:\n" <> fmt("""
    result =
      for {k, v} <- map,
          is_atom(k),
          is_integer(v),
          v > threshold,
          into: [] do
        {k, v * multiplier}
      end
    """) <> "\n---")

    # defprotocol
    IO.puts("f34:\n" <> fmt("""
    defprotocol MyProtocol do
      @doc "Converts value to a string representation"
      @spec to_repr(t) :: String.t()
      def to_repr(value)

      @doc "Returns the size of the value"
      def size(value)
    end
    """) <> "\n---")
  end
end

FormatterBattery.run()
"#;

fn run_differential(battery: &str, battery_name: &str, elixir_root: &Path, otp_root: &Path) {
    let script_path = std::env::temp_dir().join(format!(
        "dream_inspect_algebra_{}_{}.exs",
        battery_name,
        std::process::id()
    ));
    std::fs::write(&script_path, battery).expect("write battery .exs");

    // Reference: pinned OTP + Elixir.
    let mut sys = Command::new(elixir_root.join("bin").join("elixir"));
    sys.arg(&script_path)
        .env("PATH", oracle_path(otp_root, elixir_root))
        .env("ELIXIR_ERL_OPTIONS", "+fnu");
    let reference = run_bounded(sys, Duration::from_secs(30));
    assert!(
        !reference.timed_out,
        "{battery_name}: system elixir timed out"
    );
    assert_eq!(
        reference.code, 0,
        "{battery_name}: system elixir stderr:\n{}",
        reference.stderr
    );

    // DREAM consuming the same pinned Elixir ebins.
    let mut dream = Command::new(dream_bin());
    dream
        .arg("elixir")
        .arg(&script_path)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_ELIXIR_ROOT", elixir_root)
        .env("ELIXIR_ERL_OPTIONS", "+fnu")
        .env("RUST_LOG", "off");
    // ~36s under a saturated full-workspace sweep left only ~1.7x headroom on
    // the old 60s cap. Bumped to 120s (~2x contended, ~8-10x isolation) per the
    // env-fragile cap class -- still under the 180s harness default, so no
    // nextest override is needed. See .config/nextest.toml.
    let actual = run_bounded(dream, Duration::from_secs(120));
    let _ = std::fs::remove_file(&script_path);

    assert!(
        !actual.timed_out,
        "{battery_name}: dreamvm elixir timed out; stderr:\n{}",
        actual.stderr
    );
    assert_eq!(
        actual.code, 0,
        "{battery_name}: dreamvm elixir exit {}, stderr:\n{}",
        actual.code, actual.stderr
    );

    assert_eq!(
        actual.stdout, reference.stdout,
        "{battery_name}: DREAM output diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        reference.stdout, actual.stdout
    );
}

#[test]
fn inspect_algebra_primitives_match_otp() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root(), mise_elixir_root()) else {
        eprintln!(
            "skip: inspect_algebra_primitives_match_otp requires mise OTP 29.0.1 + \
             Elixir 1.20.0-rc.6-otp-29"
        );
        return;
    };
    run_differential(ALGEBRA_BATTERY, "algebra", &elixir_root, &otp_root);
}

#[test]
fn inspect_deep_wrap_matches_otp() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root(), mise_elixir_root()) else {
        eprintln!(
            "skip: inspect_deep_wrap_matches_otp requires mise OTP 29.0.1 + \
             Elixir 1.20.0-rc.6-otp-29"
        );
        return;
    };
    run_differential(INSPECT_BATTERY, "inspect", &elixir_root, &otp_root);
}

#[test]
fn code_formatter_matches_otp() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root(), mise_elixir_root()) else {
        eprintln!(
            "skip: code_formatter_matches_otp requires mise OTP 29.0.1 + \
             Elixir 1.20.0-rc.6-otp-29"
        );
        return;
    };
    run_differential(FORMATTER_BATTERY, "formatter", &elixir_root, &otp_root);
}
