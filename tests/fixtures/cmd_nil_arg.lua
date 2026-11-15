return {
  steps = {
    { name = "work", run = function(ctx)
        cmd({ "echo", nil, "should-be-here" })
      end },
  },
}
