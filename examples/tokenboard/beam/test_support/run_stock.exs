fixture = Path.expand("../../fixtures/Elixir.Tokenboard.StockStructuralLive.beam", __DIR__)
{:module, Tokenboard.StockStructuralLive} = :code.load_binary(Tokenboard.StockStructuralLive, String.to_charlist(fixture), File.read!(fixture))
{:ok, _} = Application.ensure_all_started(:tokenboard)
IO.puts("READY")

Enum.reduce_while(IO.stream(:stdio, :line), nil, fn line, pid ->
  case String.split(String.trim(line), " ", parts: 2) do
    ["pid", value] ->
      selected = :erlang.list_to_pid(String.to_charlist(value))
      true = Process.alive?(selected)
      IO.puts("CHANNEL_PID=#{List.to_string(:erlang.pid_to_list(selected))}")
      {:cont, selected}

    ["observe", value] ->
      selected = :erlang.list_to_pid(String.to_charlist(value))
      IO.puts("CHANNEL_PID=#{List.to_string(:erlang.pid_to_list(selected))}")
      {:cont, selected}

    ["tick"] when is_pid(pid) ->
      send(pid, :tick)
      IO.puts("TICK_SENT=#{List.to_string(:erlang.pid_to_list(pid))}")
      {:cont, pid}

    ["snapshot"] when is_pid(pid) ->
      IO.puts("HTML=#{Tokenboard.StructuralProbe.html(pid)}")
      {:cont, pid}

    ["retired"] when is_pid(pid) ->
      deadline = System.monotonic_time(:millisecond) + 5000

      wait = fn wait ->
        if Process.alive?(pid) do
          true = System.monotonic_time(:millisecond) < deadline
          Process.sleep(10)
          wait.(wait)
        end
      end

      wait.(wait)
      IO.puts("CHANNEL_RETIRED=#{List.to_string(:erlang.pid_to_list(pid))}")
      {:cont, pid}

    ["quit"] ->
      {:halt, pid}
  end
end)

:ok = Application.stop(:tokenboard)
if System.get_env("TOKENBOARD_STOP_SSL") == "true" do
  # Vm.stop also drains SSL. Keep that scope in the retained-TLS comparison.
  started = System.monotonic_time(:millisecond)
  :ok = Application.stop(:ssl)
  IO.puts("SSL_STOPPED_MS=#{System.monotonic_time(:millisecond) - started}")
end
IO.puts("STOPPED")
