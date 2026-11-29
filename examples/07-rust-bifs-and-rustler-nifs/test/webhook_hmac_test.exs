defmodule WebhookHmacTest do
  use ExUnit.Case, async: true

  alias WebhookHmac.{LegacyNif, Sender, Verifier}

  @compile {:no_warn_undefined, :webhook_fast_bif}

  @secret "whsec_test"
  @now 1_700_000_000

  describe "typed BIF verify_signature/3" do
    test "accepts a header signed with OTP's :crypto and returns its timestamp" do
      body = ~s({"id":1})
      header = Sender.signature_header(@secret, body, @now)
      assert :webhook_fast_bif.verify_signature(@secret, header, body) == {:ok, @now}
    end

    test "rejects a changed body or the wrong secret" do
      header = Sender.signature_header(@secret, "original", @now)

      assert :webhook_fast_bif.verify_signature(@secret, header, "changed") ==
               {:error, :bad_signature}

      assert :webhook_fast_bif.verify_signature("other", header, "original") ==
               {:error, :bad_signature}
    end

    test "rejects a timestamp rewritten to the same number" do
      # The signature covers the timestamp text, so "t=01" no longer matches
      # a signature made over "1.<body>".
      header = Sender.signature_header(@secret, "body", 1)
      assert :webhook_fast_bif.verify_signature(@secret, header, "body") == {:ok, 1}

      for rewritten <- ["t=01,", "t=+1,"] do
        forged = String.replace(header, "t=1,", rewritten)

        assert :webhook_fast_bif.verify_signature(@secret, forged, "body") ==
                 {:error, :bad_signature}
      end
    end

    test "rejects a header that is not t=...,v1=<64 hex digits>" do
      digest = String.duplicate("ab", 32)

      for header <- [
            "",
            "v1=#{digest}",
            "t=soon,v1=#{digest}",
            "t=1,v1=00",
            "t=1,v1=#{digest}00",
            "t=1,v1=" <> String.duplicate("zz", 32)
          ] do
        assert :webhook_fast_bif.verify_signature(@secret, header, "") ==
                 {:error, :malformed_header}
      end
    end

    test "verifies payloads up to 64 KiB and rejects larger ones before hashing" do
      limit = 64 * 1024
      largest = :binary.copy("a", limit)
      header = Sender.signature_header(@secret, largest, @now)
      assert :webhook_fast_bif.verify_signature(@secret, header, largest) == {:ok, @now}

      too_large = largest <> "a"
      header = Sender.signature_header(@secret, too_large, @now)

      assert :webhook_fast_bif.verify_signature(@secret, header, too_large) ==
               {:error, :payload_too_large}
    end

    test "raises badarg for arguments that do not decode, like any BIF" do
      assert_raise ArgumentError, fn -> :webhook_fast_bif.verify_signature(:secret, "", "") end
    end
  end

  describe "dirty CPU BIF digest_batch/1" do
    test "returns the SHA-256 of every payload, matching OTP's :crypto" do
      payloads = for id <- 1..500, do: :crypto.strong_rand_bytes(rem(id, 64))
      expected = Enum.map(payloads, &Base.encode16(:crypto.hash(:sha256, &1), case: :lower))
      assert :webhook_fast_bif.digest_batch(payloads) == expected
    end

    test "an empty batch is an empty list" do
      assert :webhook_fast_bif.digest_batch([]) == []
    end
  end

  describe "Rustler NIF" do
    test "normalize_headers/1 lowercases names and trims values into a map" do
      headers = [{"Content-Type ", " application/json"}, {"X-Id", "7"}]

      assert LegacyNif.normalize_headers(headers) == %{
               "content-type" => "application/json",
               "x-id" => "7"
             }
    end

    test "a ResourceArc window drops repeats and forgets the oldest entry when full" do
      window = LegacyNif.window_new(2)
      assert LegacyNif.window_record(window, "a")
      assert LegacyNif.window_record(window, "b")
      refute LegacyNif.window_record(window, "a")
      # "c" pushes out "a", so "a" is new again.
      assert LegacyNif.window_record(window, "c")
      assert LegacyNif.window_size(window) == 2
      assert LegacyNif.window_record(window, "a")
    end

    test "a panic in the NIF is a catchable :nif_panicked error and the NIF keeps working" do
      assert catch_error(LegacyNif.normalize_headers([{"Content-Length", "lots"}])) ==
               :nif_panicked

      assert LegacyNif.normalize_headers([{"Content-Length", "12"}]) == %{
               "content-length" => "12"
             }
    end

    test "verify/2 reports headers the NIF cannot parse as malformed" do
      delivery = %{headers: [{"Content-Length", "lots"}], body: ""}
      assert Verifier.verify(@secret, delivery) == {:error, :malformed_headers}
    end

    test "a window of capacity zero remembers nothing" do
      window = LegacyNif.window_new(0)
      assert LegacyNif.window_record(window, "a")
      assert LegacyNif.window_record(window, "a")
      assert LegacyNif.window_size(window) == 0
    end

    test "a window is shared by reference, not copied, between processes" do
      window = LegacyNif.window_new(10)
      task = Task.async(fn -> LegacyNif.window_record(window, "from task") end)
      assert Task.await(task)
      refute LegacyNif.window_record(window, "from task")
    end
  end

  describe "Verifier" do
    test "verify/2 reports a missing signature header" do
      assert Verifier.verify(@secret, %{headers: [{"Content-Type", "text/plain"}], body: ""}) ==
               {:error, :missing_signature}
    end

    test "accept_batch/3 keeps signed, first-seen deliveries in order" do
      a = Sender.delivery(@secret, "a", @now)
      b = Sender.delivery(@secret, "b", @now)
      forged = Sender.delivery("forged", "c", @now)
      window = LegacyNif.window_new(10)

      assert Verifier.accept_batch(@secret, window, [a, forged, b, a]) == [a, b]
      # The window remembers earlier batches too.
      assert Verifier.accept_batch(@secret, window, [b]) == []
    end
  end
end
