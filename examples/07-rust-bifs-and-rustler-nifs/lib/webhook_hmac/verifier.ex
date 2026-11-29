defmodule WebhookHmac.Verifier do
  @moduledoc """
  Accepts incoming webhook deliveries using both kinds of Rust code.

  * `:webhook_fast_bif` holds DREAM native functions written with
    `#[bif(typed)]` in `native/webhook_bifs`.
  * `WebhookHmac.LegacyNif` is an existing Rustler NIF crate in
    `native/legacy_rustler`.

  Both are called like any other Elixir or Erlang module.
  """
  alias WebhookHmac.LegacyNif

  # `:webhook_fast_bif` is implemented in Rust, so the Elixir compiler has no
  # Elixir or Erlang source for it to check calls against.
  @compile {:no_warn_undefined, :webhook_fast_bif}

  @doc """
  Checks one delivery's signature.

  Returns `{:ok, timestamp}`, or `{:error, reason}` where `reason` is
  `:missing_signature`, `:malformed_headers`, `:malformed_header`,
  `:payload_too_large` (over 64 KiB), or `:bad_signature`.
  """
  def verify(secret, %{headers: headers, body: body}) do
    case LegacyNif.normalize_headers(headers) do
      %{"webhook-signature" => header} ->
        :webhook_fast_bif.verify_signature(secret, header, body)

      %{} ->
        {:error, :missing_signature}
    end
  catch
    # A panic inside the Rustler NIF arrives as an ordinary Elixir error.
    :error, :nif_panicked -> {:error, :malformed_headers}
  end

  @doc """
  Keeps the deliveries in `deliveries` that are correctly signed and not
  duplicates of a payload already recorded in `window`, in their original
  order.
  """
  def accept_batch(secret, window, deliveries) do
    signed = Enum.filter(deliveries, &match?({:ok, _}, verify(secret, &1)))
    # One dirty-CPU call fingerprints the whole batch.
    fingerprints = :webhook_fast_bif.digest_batch(Enum.map(signed, & &1.body))

    signed
    |> Enum.zip(fingerprints)
    |> Enum.filter(fn {_delivery, fingerprint} ->
      LegacyNif.window_record(window, fingerprint)
    end)
    |> Enum.map(fn {delivery, _fingerprint} -> delivery end)
  end
end
