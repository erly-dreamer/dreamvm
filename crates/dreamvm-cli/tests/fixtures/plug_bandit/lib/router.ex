defmodule PlugBandit.Router do
  @moduledoc """
  A minimal `Plug.Router` exercising the request/response shapes the
  differential test pins: a plain-text GET, a JSON GET, a body-echoing POST,
  a custom-status + custom-header route, a chunked-transfer route, a query
  reflector, and the default 404. Deterministic on any box -- no clocks, no
  randomness -- so OTP and DREAM produce byte-identical bodies.
  """
  use Plug.Router

  plug(:match)
  plug(:dispatch)

  get "/" do
    conn
    |> put_resp_content_type("text/plain")
    |> send_resp(200, "hello plug")
  end

  get "/json" do
    body = Jason.encode!(%{message: "ok", items: [1, 2, 3], nested: %{a: true}})

    conn
    |> put_resp_content_type("application/json")
    |> send_resp(200, body)
  end

  # Echo a JSON body back, wrapped so the round-trip through Jason.decode +
  # Jason.encode is observable.
  post "/echo" do
    {:ok, raw, conn} = read_body(conn)
    decoded = Jason.decode!(raw)
    out = Jason.encode!(%{echoed: decoded})

    conn
    |> put_resp_content_type("application/json")
    |> send_resp(200, out)
  end

  # Reflect a query parameter so query-string parsing is exercised.
  get "/query" do
    conn = fetch_query_params(conn)
    name = Map.get(conn.query_params, "name", "none")

    conn
    |> put_resp_content_type("text/plain")
    |> send_resp(200, "name=" <> name)
  end

  # Custom status + custom response header.
  get "/teapot" do
    conn
    |> put_resp_header("x-dream", "teapot")
    |> put_resp_content_type("text/plain")
    |> send_resp(418, "short and stout")
  end

  # Chunked transfer-encoding: three chunks, no Content-Length.
  get "/chunked" do
    conn =
      conn
      |> put_resp_content_type("text/plain")
      |> send_chunked(200)

    {:ok, conn} = chunk(conn, "chunk-a\n")
    {:ok, conn} = chunk(conn, "chunk-b\n")
    {:ok, conn} = chunk(conn, "chunk-c\n")
    conn
  end

  match _ do
    conn
    |> put_resp_content_type("text/plain")
    |> send_resp(404, "not found")
  end
end
