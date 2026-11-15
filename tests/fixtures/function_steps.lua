return {
  params = { out = "dist" },
  steps = {
    { name = "work", run = function(ctx)
        log("job", ctx.job.name, "out", ctx.params.out)
        log("task", tostring(ctx.task))
        notify("done")
      end },
  },
}
