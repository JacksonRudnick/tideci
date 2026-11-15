return {
  steps = {
    { name = "work", run = function(ctx)
        cmd({ "sh", "-c", "yes 'some longer line of text to fill the log quickly' | head -n 2000000" })
      end },
  },
}
