return {
  steps = {
    { name = "work", run = function(ctx)
        cmd({ "sh", "-c", "echo home=$HOME; touch $HOME/dotfile; sleep 100" })
      end },
  },
}
