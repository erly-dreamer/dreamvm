import Config

# Compile-time default. The release's `Config.Provider` overrides this at boot
# from `config/runtime.exs` -- the probe asserts the RUNTIME value, proving the
# provider ran.
config :relprobe, greeting: :compile_time_default
