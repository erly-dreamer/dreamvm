# Self-contained Plug+Bandit differential driver.
#
# Boots the `:plug_bandit` app (Bandit serving `PlugBandit.Router` on a loopback
# ephemeral port), discovers the bound port, drives a fixed battery of real
# HTTP/1.1 requests against itself over raw `gen_tcp` (the client side exercises
# the inet/socket BIF path directly -- this lane's target), prints one
# normalized `LABEL=VALUE` line per probe, then halts. Run identically under OTP
# `elixir` and `dream`; the differential test byte-compares the `LABEL=` lines.
#
# Determinism: every response body is fixed (no clocks/randomness); headers are
# normalized (volatile `date`/`server` dropped, the rest sorted) so the
# comparison is exact across both VMs.

defmodule HTTP do
  @moduledoc "A minimal blocking HTTP/1.1 client over gen_tcp."

  # Open a fresh connection, send `req`, read the full response until the peer
  # closes (the requests below send `Connection: close`), return raw bytes.
  def roundtrip(port, req) do
    {:ok, sock} =
      :gen_tcp.connect(~c"127.0.0.1", port, [:binary, {:active, false}, {:packet, :raw}], 5000)

    :ok = :gen_tcp.send(sock, req)
    resp = recv_until_closed(sock, "")
    :gen_tcp.close(sock)
    resp
  end

  # Two sequential requests on ONE keep-alive connection: parse the first
  # response (Content-Length framed), then issue the second. Returns the two
  # status codes. Proves Bandit holds the socket open between requests.
  def keepalive(port, req1, req2) do
    {:ok, sock} =
      :gen_tcp.connect(~c"127.0.0.1", port, [:binary, {:active, false}, {:packet, :raw}], 5000)

    :ok = :gen_tcp.send(sock, req1)
    {status1, leftover} = recv_one_framed(sock, "")
    :ok = :gen_tcp.send(sock, req2)
    resp2 = leftover <> recv_until_closed(sock, "")
    {status2, _h, _b} = parse_full(resp2)
    :gen_tcp.close(sock)
    {status1, status2}
  end

  defp recv_until_closed(sock, acc) do
    case :gen_tcp.recv(sock, 0, 5000) do
      {:ok, data} -> recv_until_closed(sock, acc <> data)
      {:error, :closed} -> acc
    end
  end

  # Read exactly one Content-Length-framed response off a keep-alive socket;
  # return {status, leftover_bytes}.
  defp recv_one_framed(sock, buf) do
    {head, rest} = read_until_headers(sock, buf)
    [status_line | header_lines] = String.split(head, "\r\n")
    status = status_line |> String.split(" ") |> Enum.at(1) |> String.to_integer()
    headers = parse_headers(header_lines)
    n = content_length(headers) || 0
    {_body, leftover} = read_n(sock, rest, n)
    {status, leftover}
  end

  defp read_until_headers(sock, buf) do
    case String.split(buf, "\r\n\r\n", parts: 2) do
      [head, rest] ->
        {head, rest}

      [_] ->
        {:ok, data} = :gen_tcp.recv(sock, 0, 5000)
        read_until_headers(sock, buf <> data)
    end
  end

  defp read_n(_sock, buf, n) when byte_size(buf) >= n do
    <<body::binary-size(^n), leftover::binary>> = buf
    {body, leftover}
  end

  defp read_n(sock, buf, n) do
    {:ok, data} = :gen_tcp.recv(sock, 0, 5000)
    read_n(sock, buf <> data, n)
  end

  # Parse a fully-buffered response (Connection: close path).
  # Returns {status, headers, reassembled_body}.
  def parse_full(raw) do
    [head, rest] = String.split(raw, "\r\n\r\n", parts: 2)
    [status_line | header_lines] = String.split(head, "\r\n")
    status = status_line |> String.split(" ") |> Enum.at(1) |> String.to_integer()
    headers = parse_headers(header_lines)

    body =
      if List.keyfind(headers, "transfer-encoding", 0), do: dechunk(rest, ""), else: rest

    {status, headers, body}
  end

  defp parse_headers(lines) do
    lines
    |> Enum.reject(&(&1 == ""))
    |> Enum.map(fn line ->
      [k, v] = String.split(line, ":", parts: 2)
      {String.downcase(String.trim(k)), String.trim(v)}
    end)
  end

  defp content_length(headers) do
    case List.keyfind(headers, "content-length", 0) do
      {_, v} -> String.to_integer(v)
      nil -> nil
    end
  end

  defp dechunk(buf, acc) do
    [size_hex, rest] = String.split(buf, "\r\n", parts: 2)
    size = String.to_integer(String.trim(size_hex), 16)

    if size == 0 do
      acc
    else
      <<chunk::binary-size(^size), rest2::binary>> = rest
      dechunk(String.replace_prefix(rest2, "\r\n", ""), acc <> chunk)
    end
  end
end

defmodule Driver do
  def port do
    {_, ti_server, _, _} =
      PlugBandit.Supervisor
      |> Supervisor.which_children()
      |> List.first()

    {:ok, {_ip, port}} = ThousandIsland.listener_info(ti_server)
    port
  end

  # Normalize a header list into a stable string: drop volatile date/server,
  # sort the rest.
  def norm_headers(headers) do
    drop = ~w(date server)

    headers
    |> Enum.reject(fn {k, _} -> k in drop end)
    |> Enum.sort()
    |> Enum.map(fn {k, v} -> "#{k}: #{v}" end)
    |> Enum.join("|")
  end

  def get_req(path) do
    "GET #{path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
  end

  def post_json_req(path, body) do
    "POST #{path} HTTP/1.1\r\nHost: 127.0.0.1\r\n" <>
      "Content-Type: application/json\r\nContent-Length: #{byte_size(body)}\r\n" <>
      "Connection: close\r\n\r\n" <> body
  end

  def emit(label, {status, headers, body}) do
    IO.puts("#{label}.status=#{status}")
    IO.puts("#{label}.headers=#{Driver.norm_headers(headers)}")
    IO.puts("#{label}.body=#{inspect(body)}")
  end

  # For JSON bodies, the textual key order of a small map is OTP-undefined (see
  # `maps:to_list/1` docs: "the order ... is not defined"), so DREAM and OTP may
  # serialize the same map with keys in a different order. Both are valid. Decode
  # the body and emit a CANONICAL deterministic form (recursively sorted
  # key/value pairs) so the differential test asserts SEMANTIC JSON equality,
  # independent of the undefined serialization order.
  def emit_json(label, {status, headers, body}) do
    canonical = body |> Jason.decode!() |> canon() |> inspect()
    IO.puts("#{label}.status=#{status}")
    IO.puts("#{label}.headers=#{Driver.norm_headers(headers)}")
    IO.puts("#{label}.canon=#{canonical}")
  end

  # Map -> sorted list of {k, canon(v)} pairs; lists recurse; scalars as-is.
  defp canon(%{} = m), do: m |> Enum.map(fn {k, v} -> {k, canon(v)} end) |> Enum.sort()
  defp canon(list) when is_list(list), do: Enum.map(list, &canon/1)
  defp canon(other), do: other
end

# Boot the app tree (Bandit + deps) and drive the battery.
{:ok, _} = Application.ensure_all_started(:plug_bandit)

p = Driver.port()
probe = fn req -> HTTP.parse_full(HTTP.roundtrip(p, req)) end

Driver.emit("root", probe.(Driver.get_req("/")))
Driver.emit_json("json", probe.(Driver.get_req("/json")))
Driver.emit("query", probe.(Driver.get_req("/query?name=example")))
Driver.emit("teapot", probe.(Driver.get_req("/teapot")))
Driver.emit("missing", probe.(Driver.get_req("/nope")))
Driver.emit("chunked", probe.(Driver.get_req("/chunked")))
Driver.emit_json("echo", probe.(Driver.post_json_req("/echo", ~s({"hi":"there","n":7}))))

# Keep-alive: two requests on one connection both succeed.
ka1 = "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: keep-alive\r\n\r\n"
ka2 = "GET /json HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
{s1, s2} = HTTP.keepalive(p, ka1, ka2)
IO.puts("keepalive.both_ok=#{s1 == 200 and s2 == 200}")

# Halt directly rather than `Application.stop/1`: on DREAM, stopping the
# Bandit/ThousandIsland listener supervision tree currently hangs (filed as a
# gap with a minimal repro -- `dream_plug_bandit_diff.rs` notes it). `halt/0`
# tears the whole node down the way an OTP escript exit does, so the smoke test
# still exercises the full request/response cycle without tripping that bug.
System.halt(0)
