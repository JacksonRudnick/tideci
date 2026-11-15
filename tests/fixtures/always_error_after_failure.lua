return {
  steps = { { name = "test", run = { "false" } } },
  always = function(ctx) error("cleanup broke") end,
}
