return {
  steps = { { name = "work", run = { "echo", "ok" } } },
  always = function(ctx) log("always", ctx.status, tostring(ctx.failed_step)) end,
}
