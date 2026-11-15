return {
  steps = {
    { name = "work", run = function(ctx)
        cmd({ "sh", "-c", "seq 1 200000; seq 1 200000 >&2" })
      end },
  },
}
