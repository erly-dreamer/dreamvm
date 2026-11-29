defmodule WebhookHmac.Walkthrough do
  @moduledoc """
  The guided tour `dreamvm run` starts. Each step prints what it observed.
  """
  alias WebhookHmac.{LegacyNif, Sender, Verifier}

  @compile {:no_warn_undefined, :webhook_fast_bif}

  @secret "whsec_walkthrough"
  @timestamp 1_700_000_000

  def run do
    step_1_verify_with_a_typed_bif()
    step_2_fingerprint_a_batch_on_dirty_cpu()
    step_3_call_the_rustler_nif()
    step_4_accept_a_batch()
  end

  # Step 1: Call a `#[bif(typed)]` function from Elixir.
  defp step_1_verify_with_a_typed_bif do
    body = ~s({"event":"invoice.paid","id":1})
    header = Sender.signature_header(@secret, body, @timestamp)
    tampered = String.replace(body, "1", "2")

    valid = :webhook_fast_bif.verify_signature(@secret, header, body)
    rejected = :webhook_fast_bif.verify_signature(@secret, header, tampered)
    IO.puts("Step 1: signed body   -> #{inspect(valid)}")
    IO.puts("Step 1: tampered body -> #{inspect(rejected)}")
  end

  # Step 2: Fingerprint a batch of payloads on a dirty CPU thread.
  defp step_2_fingerprint_a_batch_on_dirty_cpu do
    payloads = for id <- 1..2_000, do: ~s({"event":"order.created","id":#{id}})
    [first | _] = fingerprints = :webhook_fast_bif.digest_batch(payloads)

    IO.puts(
      "Step 2: fingerprinted #{length(fingerprints)} payloads; " <>
        "the first is #{binary_part(first, 0, 16)}..."
    )
  end

  # Step 3: Run the unchanged Rustler NIF and its `ResourceArc` window.
  defp step_3_call_the_rustler_nif do
    headers = LegacyNif.normalize_headers([{" Webhook-Signature ", " t=1,v1=00 "}])
    IO.puts("Step 3: normalized headers -> #{inspect(headers)}")

    window = LegacyNif.window_new(2)
    recorded = Enum.map(["a", "b", "a", "c", "a"], &LegacyNif.window_record(window, &1))
    IO.puts("Step 3: a window of 2 records a, b, a, c, a -> #{inspect(recorded)}")

    # A bad Content-Length makes the NIF panic. The panic is raised in Elixir as
    # `:nif_panicked`; the VM and the NIF keep working.
    panicked =
      try do
        LegacyNif.normalize_headers([{"Content-Length", "lots"}])
      catch
        :error, reason -> {:caught, reason}
      end

    still_works = LegacyNif.window_record(window, "d")

    IO.puts(
      "Step 3: a Rust panic in the NIF -> #{inspect(panicked)}; next NIF call -> #{still_works}"
    )
  end

  # Step 4: Accept a batch using both kinds of native code together.
  defp step_4_accept_a_batch do
    first = Sender.delivery(@secret, ~s({"id":10}), @timestamp)
    second = Sender.delivery(@secret, ~s({"id":11}), @timestamp)
    forged = Sender.delivery("not the secret", ~s({"id":12}), @timestamp)

    window = LegacyNif.window_new(100)
    accepted = Verifier.accept_batch(@secret, window, [first, forged, second, first])
    ids = Enum.map(accepted, & &1.body)
    IO.puts("Step 4: accepted #{inspect(ids)} from 4 deliveries (one forged, one repeated)")
  end
end
