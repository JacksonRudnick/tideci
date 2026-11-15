return {
  params = {
    commit = "main",
    out_dir = "/srv/site",
    api_key = required(),
  },

  steps = {
    { name = "clone", run = function(ctx)
        cmd({ "git", "-C", "site", "fetch", "origin" }, { ignore_failure = true })
        cmd({ "git", "clone", "git@github.com:me/site.git", "site" }, { ignore_failure = true })
        cmd({ "git", "-C", "site", "checkout", ctx.params.commit })
      end },
    { name = "build", run = { "make", "-C", "site", "OUT={{out_dir}}" } },
    { name = "deploy", run = function(ctx)
        cmd({ "cp", "-r", "site/dist", ctx.params.out_dir })
        log("deployed " .. ctx.params.commit)
      end },
  },

  always = function(ctx)
    if ctx.status ~= "passed" then
      notify(ctx.job.name .. " ended with " .. ctx.status)
    end
  end,
}
