return {
  steps = {
    { name = "work", run = function(ctx)
        cmd({ "sh", "-c", "echo home=$HOME; touch $HOME/dotfile; env" })
      end },
  },
}
