return {
  steps = {
    { name = "work", run = { "sleep", "100" } },
  },
  always = function(ctx)
    log("always", ctx.status, ctx.failed_step)
    cmd({ "echo", "cleanup" })
  end,
}
