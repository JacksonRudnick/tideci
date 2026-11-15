return {
  steps = {
    { name = "work", run = function(ctx)
        local big = string.rep("x", 100 * 1024 * 1024)
        log(#big)
      end },
  },
}
