return {
  params = { token = required() },
  steps = {
    { name = "work", run = function(ctx)
        log("token is", ctx.params.token)
        cmd({ "echo", ctx.params.token })
        cmd({ "sh", "-c", "echo $0 >&2", ctx.params.token })
      end },
  },
}
