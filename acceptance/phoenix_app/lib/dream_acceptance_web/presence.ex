defmodule DreamAcceptanceWeb.Presence do
  @moduledoc """
  Phoenix.Presence tracker for the acceptance app.

  This is the cross-node assertion surface for the v0.5 headline: a user
  connected to the LiveView on node B is tracked here, and because
  Phoenix.Presence replicates its CRDT over Phoenix.PubSub, a LiveView
  mounted on node A sees that user in its presence list. The G1 harness
  drives exactly this -- connect on one node, observe the present-user
  count change on another -- to prove cross-node Presence works across
  the DREAM cluster.

  Presence rides on the same `DreamAcceptance.PubSub` instance the counter
  broadcast uses, so a single PubSub server backs both headline paths.
  """

  use Phoenix.Presence,
    otp_app: :dream_acceptance,
    pubsub_server: DreamAcceptance.PubSub
end
