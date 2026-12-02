//! End-to-end BEAM/Elixir verification for `Elixir.LazyHTML.NIF` (`0.1.14`) and
//! linked native Rust supervisors (`spawn_supervisor_linked` + `:supervisor` introspection).

use std::process::Command;
use std::time::Duration;

use dreamvm_host_runtime::{
    Child, Delivery, Modules, ProcessExit, ProcessSpec, RestartType, ShutdownOutcome, SpecError,
    SupervisorSpec, Vm, VmConfig, atom,
};
use erly_symbols::{Atom, Pid};

const TIMEOUT: Duration = Duration::from_secs(10);

const LAZY_HTML_EX_SOURCE: &str = r#"
defmodule LazyHTML.NIF do
  @on_load :__on_load__

  def __on_load__ do
    path = :filename.join(:code.priv_dir(:lazy_html), ~c"liblazy_html")
    case :erlang.load_nif(path, 0) do
      :ok -> :ok
      {:error, reason} -> raise "failed to load NIF: #{inspect(reason)}"
    end
  end

  def from_document(_html, _max_depth, _max_memory, _max_attrs, _timeout),
    do: :erlang.nif_error(:not_loaded)

  def from_fragment(_html, _max_depth, _max_memory, _max_attrs, _timeout),
    do: :erlang.nif_error(:not_loaded)

  def to_html(_lh, _skip_ws), do: :erlang.nif_error(:not_loaded)
  def to_tree(_lh, _sort_attrs, _skip_ws), do: :erlang.nif_error(:not_loaded)
  def from_tree(_tree), do: :erlang.nif_error(:not_loaded)
  def query(_lh, _sel), do: :erlang.nif_error(:not_loaded)
  def filter(_lh, _sel), do: :erlang.nif_error(:not_loaded)
  def query_by_id(_lh, _id), do: :erlang.nif_error(:not_loaded)
  def child_nodes(_lh), do: :erlang.nif_error(:not_loaded)
  def parent_node(_lh), do: :erlang.nif_error(:not_loaded)
  def nth_child(_lh), do: :erlang.nif_error(:not_loaded)
  def css_path(_lh), do: :erlang.nif_error(:not_loaded)
  def text(_lh, _sep), do: :erlang.nif_error(:not_loaded)
  def attribute(_lh, _name), do: :erlang.nif_error(:not_loaded)
  def attributes(_lh), do: :erlang.nif_error(:not_loaded)
  def tag(_lh), do: :erlang.nif_error(:not_loaded)
  def nodes(_lh), do: :erlang.nif_error(:not_loaded)
  def num_nodes(_lh), do: :erlang.nif_error(:not_loaded)
end

defmodule LazyHTML do
  defstruct [:resource]

  def from_document(html, opts \\ []) when is_binary(html) do
    LazyHTML.NIF.from_document(
      html,
      opts[:max_depth],
      opts[:max_memory],
      opts[:max_attributes],
      opts[:timeout]
    )
  end

  def from_fragment(html, opts \\ []) when is_binary(html) do
    LazyHTML.NIF.from_fragment(
      html,
      opts[:max_depth],
      opts[:max_memory],
      opts[:max_attributes],
      opts[:timeout]
    )
  end

  def to_html(%LazyHTML{} = lh, opts \\ []),
    do: LazyHTML.NIF.to_html(lh, Keyword.get(opts, :skip_whitespace_nodes, false))

  def to_tree(%LazyHTML{} = lh, opts \\ []),
    do:
      LazyHTML.NIF.to_tree(
        lh,
        Keyword.get(opts, :sort_attributes, false),
        Keyword.get(opts, :skip_whitespace_nodes, false)
      )

  def from_tree(tree) when is_list(tree), do: LazyHTML.NIF.from_tree(tree)
  def query(%LazyHTML{} = lh, sel) when is_binary(sel), do: LazyHTML.NIF.query(lh, sel)
  def filter(%LazyHTML{} = lh, sel) when is_binary(sel), do: LazyHTML.NIF.filter(lh, sel)
  def query_by_id(%LazyHTML{} = lh, id) when is_binary(id), do: LazyHTML.NIF.query_by_id(lh, id)
  def child_nodes(%LazyHTML{} = lh), do: LazyHTML.NIF.child_nodes(lh)
  def parent_node(%LazyHTML{} = lh), do: LazyHTML.NIF.parent_node(lh)
  def nth_child(%LazyHTML{} = lh), do: LazyHTML.NIF.nth_child(lh)
  def css_path(%LazyHTML{} = lh), do: LazyHTML.NIF.css_path(lh)
  def text(%LazyHTML{} = lh, opts \\ []), do: LazyHTML.NIF.text(lh, opts[:separator])
  def attribute(%LazyHTML{} = lh, name) when is_binary(name), do: LazyHTML.NIF.attribute(lh, name)
  def attributes(%LazyHTML{} = lh), do: LazyHTML.NIF.attributes(lh)
  def tag(%LazyHTML{} = lh), do: LazyHTML.NIF.tag(lh)
end

defimpl Enumerable, for: LazyHTML do
  def count(lh), do: {:ok, LazyHTML.NIF.num_nodes(lh)}
  def member?(_lh, _el), do: {:error, __MODULE__}
  def slice(_lh), do: {:error, __MODULE__}

  def reduce(%LazyHTML{} = lh, acc, fun) do
    {nodes, _from_sel} = LazyHTML.NIF.nodes(lh)
    Enumerable.reduce(nodes, acc, fun)
  end
end

defmodule LazyHtmlProbe do
  def verify_all do
    doc = LazyHTML.from_document(~S|<!DOCTYPE html><div id="app"><span data-id="1" class="a b">Hello</span> <span data-id="2">world</span></div>|)
    "<html><head></head><body><div id=\"app\"><span data-id=\"1\" class=\"a b\">Hello</span> <span data-id=\"2\">world</span></div></body></html>" =
      LazyHTML.to_html(doc)

    spans = LazyHTML.query(doc, "div#app > span")
    2 = Enum.count(spans)
    ["Hello", "world"] = Enum.map(spans, &LazyHTML.text/1)
    "Hello, world" = LazyHTML.text(spans, separator: ", ")
    ["1", "2"] = LazyHTML.attribute(spans, "data-id")
    [[{"class", "a b"}, {"data-id", "1"}], [{"data-id", "2"}]] =
      LazyHTML.attributes(LazyHTML.from_tree(LazyHTML.to_tree(spans, sort_attributes: true)))
    ["span", "span"] = LazyHTML.tag(spans)
    [1, 2] = LazyHTML.nth_child(spans)

    parent = LazyHTML.parent_node(spans)
    ["div"] = LazyHTML.tag(parent)
    ["app"] = LazyHTML.attribute(LazyHTML.query_by_id(doc, "app"), "id")
    ["1"] = LazyHTML.attribute(LazyHTML.filter(spans, ".a[data-id^=\"1\"]"), "data-id")
    3 = Enum.count(LazyHTML.child_nodes(parent))

    frag = LazyHTML.from_fragment(~S|<main><!-- note --><span>first</span><span>second</span></main>|)
    [
      "main:nth-child(1) > span:nth-child(1)",
      "main:nth-child(1) > span:nth-child(2)"
    ] = frag |> LazyHTML.query("span") |> LazyHTML.css_path()

    [{"main", [], [{:comment, " note "}, {"span", [], ["first"]}, {"span", [], ["second"]}]}] =
      LazyHTML.to_tree(frag)

    bad_sel_ok =
      try do
        LazyHTML.query(frag, "div >")
        false
      rescue
        e in ArgumentError -> String.contains?(e.message, "got invalid css selector")
      end
    true = bad_sel_ok

    limit_ok =
      try do
        LazyHTML.from_fragment("<div><span><b>too deep</b></span></div>", max_depth: 2)
        false
      rescue
        e in RuntimeError -> String.contains?(e.message, ":max_depth (2)")
      end
    true = limit_ok

    :ok
  end

  def inspect_supervisor(sup_pid) do
    children = Supervisor.which_children(sup_pid)
    counts = Supervisor.count_children(sup_pid)
    raw_counts = :supervisor.count_children(sup_pid)
    {length(children), counts.specs, counts.active, counts.workers, counts.supervisors, Keyword.get(raw_counts, :workers)}
  end

  def start_parent_holder(notify_pid) do
    spawn(fn ->
      send(notify_pid, {:parent_ready, self()})
      receive do
        :stop_parent -> exit(:shutdown)
      end
    end)
  end
end
"#;

#[test]
fn lazy_html_nif_and_linked_native_supervisor_work_end_to_end_on_beam() {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("pinned OTP");
    let Ok(elixir) = dreamvm_test::toolchain::ElixirInstallation::discover() else {
        return;
    };

    let temp = tempfile::tempdir().expect("tempdir for lazy_html app");
    let app_dir = temp.path().join("lazy_html-0.1.14");
    let ebin_dir = app_dir.join("ebin");
    let priv_dir = app_dir.join("priv");
    std::fs::create_dir_all(&ebin_dir).expect("create ebin");
    std::fs::create_dir_all(&priv_dir).expect("create priv");
    std::fs::write(
        ebin_dir.join("lazy_html.app"),
        "{application, lazy_html, [{vsn, \"0.1.14\"}, {modules, ['Elixir.LazyHTML', 'Elixir.LazyHTML.NIF']}]}.\n",
    )
    .expect("write lazy_html.app");

    let src_file = temp.path().join("lazy_html_probe.ex");
    std::fs::write(&src_file, LAZY_HTML_EX_SOURCE).expect("write probe source");

    let path_env = format!(
        "{}/bin:{}/bin:{}",
        elixir.root().display(),
        otp.root().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let status = Command::new(elixir.root().join("bin/elixirc"))
        .arg("-o")
        .arg(&ebin_dir)
        .arg(&src_file)
        .env("PATH", &path_env)
        .status()
        .expect("run elixirc");
    assert!(status.success(), "elixirc failed to compile LazyHTML probe");

    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .library_dir(elixir.root().join("lib"))
            .library_dir(temp.path()),
    )
    .expect("boot DREAM with OTP + Elixir + LazyHTML");
    let node = vm.node();

    let _: dreamvm_nif::core_codec::OwnedTerm = node
        .eval_blocking(
            "application",
            "ensure_all_started",
            &[atom("elixir")],
            TIMEOUT,
        )
        .expect("start :elixir application");

    // 1. Exercise real compiled Elixir.LazyHTML + Elixir.LazyHTML.NIF @on_load + all 18 exports!
    let ok_atom: Atom = node
        .eval_blocking(
            "Elixir.LazyHtmlProbe",
            "verify_all",
            &[] as &[Atom],
            TIMEOUT,
        )
        .expect("LazyHtmlProbe.verify_all/0 must succeed on DREAM");
    assert_eq!(ok_atom, atom("ok"));

    // 2. Reject a foreign parent PID cleanly with SpecError::ParentNotLocal.
    let foreign_pid = Pid::new(atom("other@127.0.0.1"), 1, 99, 0);
    let bad_link = node.spawn_supervisor_linked_blocking(SupervisorSpec::new(), foreign_pid);
    assert!(
        matches!(bad_link, Err(SpecError::ParentNotLocal { .. })),
        "expected ParentNotLocal, got {bad_link:?}"
    );

    // 3. Spawn a BEAM parent process, link a native Rust SupervisorSpec to it,
    //    and inspect it from Elixir via `Supervisor.which_children/1` & `Supervisor.count_children/1`!
    let (parent_tx, parent_rx) = std::sync::mpsc::channel::<Pid>();
    let receiver = node
        .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
            ctx.ready();
            if let Some(Delivery::Info((tag, pid))) = ctx.recv::<(Atom, Pid)>()
                && tag == atom("parent_ready")
            {
                let _ = parent_tx.send(pid);
            }
            Ok(())
        }))
        .expect("spawn receiver");

    let _: Pid = node
        .eval_blocking(
            "Elixir.LazyHtmlProbe",
            "start_parent_holder",
            &[receiver.pid()],
            TIMEOUT,
        )
        .expect("start BEAM parent holder");
    let beam_parent_pid = parent_rx
        .recv_timeout(TIMEOUT)
        .expect("receive BEAM parent pid");

    let (worker_down_tx, worker_down_rx) = std::sync::mpsc::channel::<Option<String>>();
    let worker_spec = Child::process(atom("rust_worker"), move || {
        let down_tx = worker_down_tx.clone();
        ProcessSpec::thread(move |mut ctx| {
            ctx.ready();
            while let Some(del) = ctx.recv::<Atom>() {
                if let Delivery::Exit { reason_atom, .. } = del {
                    let _ = down_tx.send(reason_atom);
                    return Err(ProcessExit::shutdown("shutdown"));
                }
            }
            Ok(())
        })
        .trap_exit(true)
    })
    .restart(RestartType::Permanent)
    .modules(Modules::List(vec![atom("Elixir.NativeWorker")]));

    let nested_sup = Child::supervisor(atom("nested_sup"), SupervisorSpec::new());
    let sup_handle = node
        .spawn_supervisor_linked_blocking(
            SupervisorSpec::new()
                .registered(atom("linked_native_sup"))
                .child(worker_spec)
                .child(nested_sup),
            beam_parent_pid.clone(),
        )
        .expect("spawn linked native supervisor");

    let counts: (i64, i64, i64, i64, i64, i64) = node
        .eval_blocking(
            "Elixir.LazyHtmlProbe",
            "inspect_supervisor",
            &[sup_handle.pid()],
            TIMEOUT,
        )
        .expect("Supervisor.which_children/1 and count_children/1 on native supervisor");
    assert_eq!(counts, (2, 2, 2, 1, 1, 1));

    // 4. Stopping the BEAM parent cascades orderly shutdown through the linked Rust supervisor!
    let beam_parent = node
        .try_assume_pid_scope(&beam_parent_pid)
        .expect("assume BEAM parent scope");
    beam_parent
        .send_blocking(atom("stop_parent"))
        .expect("tell BEAM parent to exit");

    let worker_exit_reason = worker_down_rx
        .recv_timeout(TIMEOUT)
        .expect("worker received supervisor shutdown EXIT");
    assert_eq!(worker_exit_reason.as_deref(), Some("shutdown"));

    let _ = sup_handle.wait_blocking();
    assert!(
        !sup_handle.is_alive(),
        "linked supervisor must exit when parent exits"
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
