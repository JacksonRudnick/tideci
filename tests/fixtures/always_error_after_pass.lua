return {
  steps = { { name = "work", run = { "echo", "ok" } } },
  always = function(ctx) error("cleanup broke") end,
}
