return {
  params = {
    out_dir = "/srv/site",
  },

  steps = {
    { name = "pull",  run = { "git", "pull", "origin", "{{ctx.params.branch}}" } },
    { name = "build", run = { "cargo", "build", "--release" } },
    {
      name = "deploy",
      run = function(ctx)
        cmd({"cp", "-r", "target/site", ctx.params.out_dir})
        log("deployed to " .. ctx.params.out_dir)
      end,
    },
  },

  always = function(ctx)
    if ctx.status == "failed" then
      notify(ctx.task.name .. " failed at " .. ctx.failed_step)
    end
  end,
}