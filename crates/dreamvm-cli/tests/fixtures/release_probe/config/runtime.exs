import Config

# Applied at release boot by `Config.Provider` (the `{apply,{'Elixir.Config
# .Provider',boot,[]}}` start-script directive). The probe reads back
# `:runtime_hello`, NOT the compile-time `:compile_time_default`, proving the
# provider applied runtime config before the app started.
config :relprobe, greeting: :runtime_hello
