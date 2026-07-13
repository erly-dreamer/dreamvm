//! Differential sweep of Elixir's metaprogramming surface on DREAM vs the
//! pinned OTP 29.0.1 + Elixir 1.20.0-rc.6.
//!
//! `Code`, `Macro`, `Module`, and `Kernel.SpecialForms` (`quote`/`unquote`)
//! are how Elixir compiles itself, how `mix` builds, and how every macro
//! expands. They exercise the parser, the eval engine, and code loading hard:
//! `Code.eval_string`/`eval_quoted` route into the interpreter's evaluator;
//! `Code.string_to_quoted` exercises the tokenizer + parser AST shapes;
//! `Macro.to_string` and `Code.format_string!` are AST->source round-trips
//! whose output must match byte-for-byte; `Module.create` + `__info__`
//! exercise runtime code loading and module metadata; and a real macro that
//! generates functions exercises `quote`/`unquote`/`unquote_splicing`/
//! `bind_quoted` plus hygiene end-to-end.
//!
//! This battery runs a corpus of small `inspect`-printed expressions on both
//! VMs and asserts byte-identical stdout.
//!
//! ## The atom-keyed-map order normalisation
//!
//! `Code.string_to_quoted_with_comments` returns comment metadata as an
//! atom-keyed map (`%{line:, column:, text:, ...}`). OTP iterates atom-keyed
//! flatmaps in atom-table-index (interning) order, which is non-portable and
//! has no deterministic oracle (see the "Map iteration order is NOT a
//! BEAM-compat bug" entry in `docs/process/backlog.md`, re-verified against
//! the `erts_cmp_flatmap_keys` C source). The probe sorts the comment map's
//! `Map.to_list` before comparison so this known, adjudicated divergence does
//! not leak into the test. Every other probe in the battery is byte-identical
//! between DREAM and OTP without any normalisation.
//!
//! ## Why `#[ignore]`
//!
//! Each run boots the full Elixir runtime on DREAM (~1.5s cold) plus the OTP
//! reference. That is too heavy for the default `cargo test` inner loop; run
//! explicitly with `cargo test -p dreamvm-cli --test
//! dream_elixir_metaprogramming_diff -- --ignored`.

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

/// The metaprogramming battery. Each line prints `label => inspect(value)`
/// (or the raw binary, for source-text round-trips). Covers eval + bindings,
/// `string_to_quoted` AST shapes, `Macro.to_string` / `Code.format_string!`
/// byte exactness, `Module.create` + `__info__`, the full `Macro` helper set,
/// a real function-generating macro (with hygiene / splicing / `bind_quoted`),
/// and runtime compilation.
const BATTERY: &str = r####"
defmodule B do
  def t(label, fun) do
    res = try do
      v = fun.()
      if is_binary(v), do: v, else: inspect(v, limit: :infinity, printable_limit: :infinity)
    rescue
      e -> "RAISE " <> inspect(e.__struct__) <> " " <> Exception.message(e)
    end
    IO.puts(label <> " => " <> res)
  end
end

# --- Code.eval_string / eval_quoted (evaluator + bindings) ---
B.t("eval.basic", fn -> Code.eval_string("1 + 2") end)
B.t("eval.bind", fn -> Code.eval_string("a + b", [a: 1, b: 2]) end)
B.t("eval.newbind", fn -> Code.eval_string("c = a + b", [a: 1, b: 2]) end)
B.t("eval.list", fn -> Code.eval_string("[x, y, z]", [x: 1, y: 2, z: 3]) end)
B.t("eval.fun", fn -> {f, _} = Code.eval_string("fn x -> x * 2 end"); f.(21) end)
B.t("eval.multistmt", fn -> Code.eval_string("a = 1\nb = 2\na + b") end)
B.t("eval.map_access", fn -> Code.eval_string("m.k", [m: %{k: 99}]) end)
B.t("eval.comprehension", fn -> Code.eval_string("for x <- 1..3, do: x*x") |> elem(0) end)
B.t("eval.try", fn -> Code.eval_string("try do raise \"x\" rescue e -> e.__struct__ end") |> elem(0) end)
B.t("eval.quoted", fn -> Code.eval_quoted(quote(do: 3 * 4)) end)
B.t("eval.quoted_bind", fn -> Code.eval_quoted(quote(do: n + 1), [n: 41]) end)

# --- Code.string_to_quoted AST shapes (parser) ---
B.t("s2q.add", fn -> Code.string_to_quoted("1 + 2") end)
B.t("s2q.call", fn -> Code.string_to_quoted("foo(1, 2)") end)
B.t("s2q.tuple", fn -> Code.string_to_quoted("{1, 2, 3}") end)
B.t("s2q.list", fn -> Code.string_to_quoted("[1, 2, 3]") end)
B.t("s2q.map", fn -> Code.string_to_quoted("%{a: 1, b: 2}") end)
B.t("s2q.var", fn -> Code.string_to_quoted("x") end)
B.t("s2q.pipe", fn -> Code.string_to_quoted("a |> b |> c") end)
B.t("s2q.string", fn -> Code.string_to_quoted(~s|"hello"|) end)
B.t("s2q.atom", fn -> Code.string_to_quoted(":foo") end)
B.t("s2q.case", fn -> Code.string_to_quoted("case x do 1 -> :a; _ -> :b end") end)
B.t("s2q.fn", fn -> Code.string_to_quoted("fn x -> x + 1 end") end)
B.t("s2q.sigil", fn -> Code.string_to_quoted("~r/abc/i") end)
B.t("s2q.struct", fn -> Code.string_to_quoted("%Foo{a: 1}") end)
B.t("s2q.binary", fn -> Code.string_to_quoted("<<1, 2, 3>>") end)
B.t("s2q.cons", fn -> Code.string_to_quoted("[h | t]") |> elem(1) end)
B.t("s2q.capture", fn -> Code.string_to_quoted("&(&1 + &2)") |> elem(1) end)
B.t("s2q.range", fn -> Code.string_to_quoted("1..10//2") |> elem(1) end)
B.t("s2q.bitsize", fn -> Code.string_to_quoted("<<x::8, y::16>>") |> elem(1) end)
B.t("s2q.dotcall", fn -> Code.string_to_quoted("a.b.c()") |> elem(1) end)
B.t("s2q.charlist", fn -> Code.string_to_quoted("~c\"abc\"") |> elem(1) end)
B.t("s2q.interp", fn -> Code.string_to_quoted(~S|"a#{b}c"|) |> elem(1) end)
B.t("s2q.err", fn -> Code.string_to_quoted("1 +") end)

# string_to_quoted_with_comments: the comment map is atom-keyed, so its
# Map.to_list is sorted before comparison (OTP iterates atom-keyed flatmaps
# in non-portable atom-table-index order -- documented known divergence).
B.t("s2qc.ast", fn ->
  {:ok, ast, _comments} = Code.string_to_quoted_with_comments("x = 1 # note")
  ast
end)
B.t("s2qc.comment", fn ->
  {:ok, _ast, [comment]} = Code.string_to_quoted_with_comments("x = 1 # note")
  Enum.sort(Map.to_list(comment))
end)

# --- Macro.to_string round-trips (AST -> source) ---
B.t("m2s.add", fn -> Macro.to_string(quote(do: 1 + 2 * 3)) end)
B.t("m2s.call", fn -> Macro.to_string(quote(do: foo(a, b, c))) end)
B.t("m2s.pipe", fn -> Macro.to_string(quote(do: a |> b() |> c())) end)
B.t("m2s.case", fn -> Macro.to_string(quote(do: (case x do 1 -> :a; _ -> :b end))) end)
B.t("m2s.fn", fn -> Macro.to_string(quote(do: fn x -> x + 1 end)) end)
B.t("m2s.map", fn -> Macro.to_string(quote(do: %{a: 1, b: 2})) end)
B.t("m2s.list", fn -> Macro.to_string(quote(do: [1, 2, 3])) end)
B.t("m2s.kw", fn -> Macro.to_string(quote(do: [a: 1, b: 2])) end)
B.t("m2s.tuple", fn -> Macro.to_string(quote(do: {1, 2, 3})) end)
B.t("m2s.if", fn -> Macro.to_string(quote(do: (if x, do: 1, else: 2))) end)
B.t("m2s.neg", fn -> Macro.to_string(quote(do: -x + 1)) end)
B.t("m2s.access", fn -> Macro.to_string(quote(do: foo[:bar])) end)
B.t("m2s.struct", fn -> Macro.to_string(quote(do: %Foo{a: 1})) end)
B.t("m2s.binop", fn -> Macro.to_string(quote(do: (a && b) || c)) end)
B.t("m2s.remote", fn -> Macro.to_string(quote(do: String.length("x"))) end)
B.t("m2s.capture", fn -> Macro.to_string(quote(do: &String.length/1)) end)
B.t("m2s.with", fn -> Macro.to_string(quote(do: (with {:ok, x} <- f(), do: x))) end)

# --- Code.format_string! (the formatter -- byte exactness) ---
B.t("fmt.basic", fn -> IO.iodata_to_binary(Code.format_string!("1+2")) end)
B.t("fmt.call", fn -> IO.iodata_to_binary(Code.format_string!("foo(1,2,3)")) end)
B.t("fmt.list", fn -> IO.iodata_to_binary(Code.format_string!("[1,2,    3]")) end)
B.t("fmt.def", fn -> IO.iodata_to_binary(Code.format_string!("def foo(x),do: x+1")) end)
B.t("fmt.pipe", fn -> IO.iodata_to_binary(Code.format_string!("a|>b|>c")) end)
B.t("fmt.map", fn -> IO.iodata_to_binary(Code.format_string!("%{a: 1,b: 2}")) end)
B.t("fmt.long", fn -> IO.iodata_to_binary(Code.format_string!("some_function_call(argument_one, argument_two, argument_three, argument_four, argument_five)")) end)
B.t("fmt.case", fn -> IO.iodata_to_binary(Code.format_string!("case x do\n1->:a\n_->:b\nend")) end)
B.t("fmt.string", fn -> IO.iodata_to_binary(Code.format_string!(~s|x = "hello world"|)) end)
B.t("fmt.comment", fn -> IO.iodata_to_binary(Code.format_string!("x = 1 # comment")) end)
B.t("fmt.with", fn -> IO.iodata_to_binary(Code.format_string!("with {:ok,x}<-f(),{:ok,y}<-g(x),do: x+y")) end)
B.t("fmt.opts_width", fn -> IO.iodata_to_binary(Code.format_string!("foo(aaaa, bbbb, cccc)", line_length: 10)) end)

# quoted_to_algebra (AST -> algebra doc -> source)
B.t("q2a.doc", fn ->
  Code.quoted_to_algebra(quote(do: 1 + 2)) |> Inspect.Algebra.format(80) |> IO.iodata_to_binary()
end)

# --- Module.create at runtime + __info__ ---
defmodule MakeIt do
  def go do
    Module.create(RuntimeMod, quote do
      def hello, do: :world
      def add(a, b), do: a + b
    end, Macro.Env.location(__ENV__))
  end
end
B.t("modcreate.ret", fn -> {kind, mod, _bin, _val} = MakeIt.go(); {kind, mod} end)
B.t("modcreate.call", fn -> RuntimeMod.hello() end)
B.t("modcreate.add", fn -> RuntimeMod.add(40, 2) end)
B.t("info.functions", fn -> RuntimeMod.__info__(:functions) |> Enum.sort() end)
B.t("info.module", fn -> RuntimeMod.__info__(:module) end)
B.t("info.macros", fn -> Enum.__info__(:macros) end)
B.t("info.enum_funcs", fn -> Enum.__info__(:functions) |> Enum.member?({:map, 2}) end)
B.t("info.attributes", fn -> is_list(String.__info__(:attributes)) end)
B.t("info.compile_keys", fn -> Keyword.keys(String.__info__(:compile)) |> Enum.sort() end)
B.t("info.md5_size", fn -> byte_size(String.__info__(:md5)) end)

# --- Module introspection ---
B.t("mod.concat2", fn -> Module.concat(Foo, Bar) end)
B.t("mod.concat_list", fn -> Module.concat([Foo, Bar, Baz]) end)
B.t("mod.split", fn -> Module.split(Foo.Bar.Baz) end)
B.t("mod.safe_concat", fn -> Module.safe_concat(Enum, "") end)
B.t("mod.fun_exported", fn -> function_exported?(Enum, :map, 2) end)
B.t("mod.fun_not", fn -> function_exported?(Enum, :nope, 9) end)
B.t("mod.macro_exported", fn -> macro_exported?(Kernel, :defmodule, 2) end)

# --- Macro helper set ---
B.t("macro.escape", fn -> Macro.escape({:a, [1, 2], %{k: :v}}) end)
B.t("macro.escape_tuple", fn -> Macro.escape({1, 2, 3}) end)
B.t("macro.escape_opt", fn -> Macro.escape(quote(do: x + y), unquote: true) end)
B.t("macro.var", fn -> Macro.var(:x, nil) end)
B.t("macro.var_ctx", fn -> Macro.var(:x, MyMod) end)
B.t("macro.unique_var", fn -> {a, _, c} = Macro.unique_var(:foo, __MODULE__); {a, is_atom(c)} end)
B.t("macro.camelize", fn -> Macro.camelize("foo_bar_baz") end)
B.t("macro.underscore", fn -> Macro.underscore("FooBarBaz") end)
B.t("macro.underscore_acr", fn -> Macro.underscore("HTTPServer") end)
B.t("macro.gen_args", fn -> Macro.generate_arguments(3, __MODULE__) end)
B.t("macro.quoted_lit", fn -> {Macro.quoted_literal?(quote do: [1, {2, 3}]), Macro.quoted_literal?(quote do: foo())} end)
B.t("macro.validate", fn -> {Macro.validate(quote do: {:ok, 1}), Macro.validate({self(), 1})} end)
B.t("macro.prewalk", fn -> Macro.prewalk(quote(do: 1 + 2), [], fn n, acc -> {n, [n | acc]} end) |> elem(1) |> length() end)
B.t("macro.expand_builtin_if", fn -> Macro.expand(quote(do: if(x, do: 1, else: 2)), __ENV__) |> elem(0) end)
B.t("macro.traverse_double", fn ->
  quote(do: 1 + 2 * 3)
  |> Macro.postwalk(fn
    n when is_integer(n) -> n * 10
    other -> other
  end)
  |> Code.eval_quoted()
  |> elem(0)
end)

# --- A real macro that generates functions (quote/unquote/splice/hygiene) ---
defmodule Gen do
  defmacro defgetters(fields) do
    for f <- fields do
      quote do
        def unquote(:"get_#{f}")(map), do: Map.get(map, unquote(f))
      end
    end
  end

  defmacro triple(x) do
    quote do: unquote(x) * 3
  end

  # hygiene: this temp var must NOT clash with the caller's `result`
  defmacro hygienic_inc(x) do
    quote do
      result = unquote(x) + 1
      result
    end
  end

  defmacro sum_all(list) do
    quote do: Enum.sum([unquote_splicing(list)])
  end

  defmacro show(val) do
    quote bind_quoted: [val: val] do
      "value is #{val} and again #{val}"
    end
  end
end

defmodule Use do
  require Gen
  Gen.defgetters([:name, :age])

  def t1, do: Gen.triple(14)

  def t2 do
    result = 100
    inner = Gen.hygienic_inc(5)
    {result, inner}
  end

  def t3, do: Gen.sum_all([1, 2, 3, 4])
  def t4, do: Gen.show(42)
end

B.t("macro.getter_name", fn -> Use.get_name(%{name: "Zaphod", age: 42}) end)
B.t("macro.getter_age", fn -> Use.get_age(%{name: "Zaphod", age: 42}) end)
B.t("macro.triple", fn -> Use.t1() end)
B.t("macro.hygiene", fn -> Use.t2() end)
B.t("macro.splice", fn -> Use.t3() end)
B.t("macro.bind_quoted", fn -> Use.t4() end)
B.t("macro.generated_exports", fn -> Use.__info__(:functions) |> Enum.sort() end)

# quote location: :keep
defmodule Loc do
  defmacro boom do
    quote location: :keep do
      raise "kaboom"
    end
  end
end
defmodule UseLoc do
  require Loc
  def go, do: Loc.boom()
end
B.t("macro.loc_keep", fn ->
  try do
    UseLoc.go()
  rescue
    e -> {e.__struct__, Exception.message(e)}
  end
end)

# --- Runtime compilation ---
B.t("compile.string", fn ->
  [{mod, bin}] = Code.compile_string("defmodule CompiledOne do def x, do: 7 end")
  {mod, is_binary(bin), CompiledOne.x()}
end)
B.t("compile.quoted", fn ->
  ast = quote do: (defmodule CompiledTwo do def y, do: 9 end)
  [{mod, _}] = Code.compile_quoted(ast)
  {mod, CompiledTwo.y()}
end)
B.t("ensure.compiled", fn -> Code.ensure_compiled(Enum) end)
B.t("ensure.loaded", fn -> Code.ensure_loaded(Enum) end)
B.t("ensure.missing", fn -> Code.ensure_loaded(NoSuchModuleXyz) end)

# --- Module attributes (register_attribute accumulate) ---
defmodule AttrMod do
  Module.register_attribute(__MODULE__, :tags, accumulate: true)
  @tags :a
  @tags :b
  def tags, do: @tags
end
B.t("attr.accumulate", fn -> AttrMod.tags() end)

# --- Error shapes from eval ---
B.t("err.bad_match", fn ->
  try do Code.eval_string("{:ok, x} = :error") rescue e -> e.__struct__ catch k,v -> {k, v} end
end)
B.t("err.arith", fn ->
  try do Code.eval_string("1 / 0") rescue e -> e.__struct__ end
end)
"####;

#[test]
fn elixir_metaprogramming_battery_matches_otp() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root(), mise_elixir_root()) else {
        eprintln!(
            "skip: elixir_metaprogramming_battery_matches_otp requires mise OTP 29.0.1 + \
             Elixir 1.20.0-rc.6-otp-29"
        );
        return;
    };

    let script_path = std::env::temp_dir().join(format!(
        "dream_elixir_metaprogramming_battery_{}.exs",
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
    // 28s isolated, ~95s under a saturated full-workspace sweep -- the old 120s
    // cap left only ~1.3x contended headroom (~4.3x isolation). Sized to ~10x
    // isolation per the env-fragile cap class; the scoped nextest override keeps
    // the harness cap above this bound. See .config/nextest.toml.
    let actual = run_bounded(dream, Duration::from_secs(300));
    let _ = std::fs::remove_file(&script_path);

    assert!(
        !actual.timed_out,
        "dreamvm elixir timed out; stderr:\n{}",
        actual.stderr
    );
    assert_eq!(actual.code, 0, "dreamvm elixir stderr:\n{}", actual.stderr);

    assert_eq!(
        actual.stdout, reference.stdout,
        "DREAM Elixir-metaprogramming output diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        reference.stdout, actual.stdout
    );
}
