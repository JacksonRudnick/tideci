return {
  steps = {
    { name = "work", run = function(ctx)
        log("path is", ctx.job.path, "name is", ctx.job.name)
      end },
  },
}
