defmodule Tokenboard.HostProbe do
  @moduledoc false
  @compile {:no_warn_undefined, [:dreamvm_liveview, :leaf_contract_native]}

  # Keeps a BEAM frame between a suspended callback and the BIF it re-enters.
  def reenter(value), do: {:ok, :leaf_contract_native.twice(value)}

  def prepare(assigns) do
    # This is the production companion, not a descriptor-shaped stand-in.
    rendered = DreamVM.LiveView.Adapter.render(assigns)
    rendered.dynamic.(false)
  end

  def evaluate(dynamics) do
    Enum.reduce(dynamics, 0, &evaluate_child/2)
  end

  defp evaluate_child(%Phoenix.LiveView.Rendered{dynamic: dynamic}, count) do
    count + evaluate(dynamic.(false))
  end

  defp evaluate_child(%Phoenix.LiveView.Comprehension{entries: entries}, count) do
    Enum.reduce(entries, count, fn {_key, _snapshot, render}, count ->
      # Prepared row closures must remain wholly BEAM, including tracked reuse.
      first = render.(%{row: true}, false)
      true = first == render.(%{row: true}, true)
      true = Enum.all?(render.(%{}, true), &is_nil/1)
      count + 1 + evaluate(first)
    end)
  end

  defp evaluate_child(value, count) when is_binary(value) or is_nil(value), do: count

  def fairness(assigns) do
    1 = :erlang.system_info(:schedulers)
    1 = :erlang.system_info(:schedulers_online)
    parent = self()
    sibling = spawn(fn -> sibling(parent, :before, 0, System.monotonic_time(:microsecond), 0) end)

    try do
      _ = phase(sibling, :before)
      before = phase(sibling, :before)
      _ = phase(sibling, :during)
      started = System.monotonic_time(:microsecond)
      dynamics = prepare(assigns)
      prepare_elapsed = System.monotonic_time(:microsecond) - started
      rows = evaluate(dynamics)
      elapsed = System.monotonic_time(:microsecond) - started
      during = phase(sibling, :after)
      _ = phase(sibling, :after)
      after_render = phase(sibling, :after)

      {rows, prepare_elapsed, elapsed, elem(during, 1), elem(before, 0), elem(during, 0),
       elem(after_render, 0)}
    after
      reference = Process.monitor(sibling)
      send(sibling, :stop)

      receive do
        {:DOWN, ^reference, :process, ^sibling, :normal} -> :ok
      after
        1000 -> raise "render sibling did not stop"
      end
    end
  end

  # Native production and Adapter preparation progress are separate resource
  # observations. Full Adapter latency remains visible without a relaxed ceiling.
  def phase_sample(mode, assigns) when mode in [:native, :adapter] do
    1 = :erlang.system_info(:schedulers)
    1 = :erlang.system_info(:schedulers_online)
    adapter_loaded = :code.is_loaded(DreamVM.LiveView.Adapter) != false
    parent = self()
    sibling = spawn(fn -> sibling(parent, :before, 0, System.monotonic_time(:microsecond), 0) end)

    try do
      _ = phase(sibling, :before)
      before = phase(sibling, :before)
      _ = phase(sibling, :during)
      key = Map.fetch!(assigns, :__dreamvm_view__)
      started = System.monotonic_time(:microsecond)

      {header_us, dynamic_us, output} =
        case mode do
          :native ->
            render_gen = Map.fetch!(assigns, :__dreamvm_render_gen__)
            {_, _, _} = :dreamvm_liveview.template_paired(key, render_gen)
            header_done = System.monotonic_time(:microsecond)
            dynamics = :dreamvm_liveview.render_dynamics_paired(key, assigns, false, render_gen)
            done = System.monotonic_time(:microsecond)
            {header_done - started, done - header_done, dynamics}

          :adapter ->
            rendered = DreamVM.LiveView.Adapter.render(assigns)
            header_done = System.monotonic_time(:microsecond)
            dynamics = rendered.dynamic.(false)
            done = System.monotonic_time(:microsecond)
            {header_done - started, done - header_done, dynamics}
        end

      during = phase(sibling, :after)
      _ = phase(sibling, :after)
      after_render = phase(sibling, :after)

      # Inspect the actual complete output outside the timed phase; no manually
      # constructed descriptors or shortened rows stand in for either producer.
      normalized = Enum.map(output, if(mode == :native, do: &raw/1, else: &prepared/1))
      [_marker, _detail, {:rows, _statics, _fingerprint, entries}] = normalized
      true = length(entries) == 1024

      true =
        Enum.map(entries, fn {key, snapshot, _} ->
          true = map_size(snapshot) == 6
          key
        end) == Enum.to_list(0..1023)

      %{
        header_us: header_us,
        dynamic_us: dynamic_us,
        maximum_gap_us: elem(during, 1),
        before_ticks: elem(before, 0),
        during_ticks: elem(during, 0),
        after_ticks: elem(after_render, 0),
        rows: length(entries),
        adapter_loaded: adapter_loaded
      }
    after
      stop_sibling(sibling)
    end
  end

  def equivalent(assigns) do
    key = Map.fetch!(assigns, :__dreamvm_view__)
    render_gen = Map.fetch!(assigns, :__dreamvm_render_gen__)
    {statics, fingerprint, root} = :dreamvm_liveview.template_paired(key, render_gen)
    {^statics, ^fingerprint, ^root} = :dreamvm_liveview.template(key)
    actual_raw = :dreamvm_liveview.render_dynamics_paired(key, assigns, false, render_gen)
    rendered = DreamVM.LiveView.Adapter.render(assigns)
    true = {statics, fingerprint, root} == {rendered.static, rendered.fingerprint, rendered.root}
    actual_prepared = rendered.dynamic.(false)
    true = Enum.map(actual_raw, &raw/1) == Enum.map(actual_prepared, &prepared/1)
    1024 = evaluate(actual_prepared)
    1024 = evaluate(actual_prepared)
    true
  end

  defp raw({:rendered, statics, fingerprint, root, dynamics}),
    do: {:rendered, statics, fingerprint, root, Enum.map(dynamics, &raw/1)}

  defp raw({:rows, statics, fingerprint, entries}),
    do:
      {:rows, statics, fingerprint,
       Enum.map(entries, fn {key, snapshot, dynamics} ->
         {key, snapshot, Enum.map(dynamics, &raw/1)}
       end)}

  defp raw(value) when is_binary(value) or is_nil(value), do: value

  defp prepared(%Phoenix.LiveView.Rendered{} = value),
    do:
      {:rendered, value.static, value.fingerprint, value.root,
       Enum.map(value.dynamic.(false), &prepared/1)}

  defp prepared(%Phoenix.LiveView.Comprehension{has_key?: true, stream: nil} = value),
    do:
      {:rows, value.static, value.fingerprint,
       Enum.map(value.entries, fn {key, %{row: snapshot}, render} ->
         {key, snapshot, Enum.map(render.(%{row: true}, false), &prepared/1)}
       end)}

  defp prepared(value) when is_binary(value) or is_nil(value), do: value

  defp stop_sibling(sibling) do
    reference = Process.monitor(sibling)
    send(sibling, :stop)

    receive do
      {:DOWN, ^reference, :process, ^sibling, :normal} -> :ok
    after
      1000 -> raise "render sibling did not stop"
    end
  end

  defp phase(sibling, next) do
    reference = make_ref()
    send(sibling, {:phase, self(), reference, next})

    receive do
      {^reference, ticks, gap} -> {ticks, gap}
    after
      2000 -> raise "render sibling made no progress"
    end
  end

  defp sibling(parent, phase, ticks, previous, maximum) do
    now = System.monotonic_time(:microsecond)
    maximum = max(maximum, now - previous)

    receive do
      {:phase, ^parent, reference, next} ->
        send(parent, {reference, ticks, maximum})

        sibling(
          parent,
          next,
          if(next == phase, do: ticks + 1, else: 0),
          now,
          if(next == phase, do: maximum, else: 0)
        )

      :stop ->
        :ok
    after
      0 -> sibling(parent, phase, ticks + 1, now, maximum)
    end
  end
end
