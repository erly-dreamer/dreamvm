defmodule WebhookHmac.LegacyNif do
  @moduledoc """
  The standard Elixir wrapper for the Rustler crate in `native/legacy_rustler`.

  This is the same module you would write for stock Erlang/OTP: `@on_load`
  calls `:erlang.load_nif/2`, and each function body is a placeholder that the
  native implementation replaces once it loads. DREAM links the Rust crate
  into the VM, so the load succeeds without a shared library on disk.
  """
  @on_load :load_nif

  def load_nif do
    :webhook_hmac
    |> :code.priv_dir()
    |> :filename.join(~c"liblegacy_rustler")
    |> :erlang.load_nif(0)
  end

  def normalize_headers(_headers), do: :erlang.nif_error(:nif_not_loaded)
  def window_new(_capacity), do: :erlang.nif_error(:nif_not_loaded)
  def window_record(_window, _fingerprint), do: :erlang.nif_error(:nif_not_loaded)
  def window_size(_window), do: :erlang.nif_error(:nif_not_loaded)
end
