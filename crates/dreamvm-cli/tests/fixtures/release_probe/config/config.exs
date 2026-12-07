import Config

# Compile-time default. The release's `Config.Provider` overrides this at boot
# from `config/runtime.exs` -- the probe asserts the RUNTIME value, proving the
# provider ran.
config :relprobe, greeting: :compile_time_default

# A later `-config` sets `overridden` and the metadata, but not `release_only`.
# `kernel` applies the metadata at start, before the config provider runs.
config :relprobe, release_only: :release, overridden: :release
config :kernel, logger_metadata: %{source: :release}
