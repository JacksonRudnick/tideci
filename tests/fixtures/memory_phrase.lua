return {
  steps = {
    { name = "work", run = function(ctx)
        error("not enough memory for the batch, retry later")
      end },
  },
}
