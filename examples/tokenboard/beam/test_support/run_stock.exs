{:ok, _} = Application.ensure_all_started(:tokenboard)
IO.puts("READY")

Enum.reduce_while(IO.stream(:stdio, :line), nil, fn line, pid ->
  case String.split(String.trim(line), " ", parts: 2) do
    ["pid", value] ->
      selected = :erlang.list_to_pid(String.to_charlist(value))
      true = Process.alive?(selected)
      IO.puts("CHANNEL_PID=#{List.to_string(:erlang.pid_to_list(selected))}")
      {:cont, selected}

    ["tick"] when is_pid(pid) ->
      send(pid, :tick)
      IO.puts("TICK_SENT=#{List.to_string(:erlang.pid_to_list(pid))}")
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
IO.puts("STOPPED")
