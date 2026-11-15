return {
  steps = {
    { name = "fetch", run = { "echo", "fetched" } },
    { name = "test", run = { "false" } },
    { name = "deploy", run = { "echo", "never" } },
  },
  always = function(ctx) log("always", ctx.status, ctx.failed_step) end,
}
