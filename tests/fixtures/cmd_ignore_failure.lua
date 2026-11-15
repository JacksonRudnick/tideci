return {
  steps = {
    { name = "work", run = function(ctx)
        local r = cmd({ "false" }, { ignore_failure = true })
        log("ok", tostring(r.ok), r.code)
      end },
  },
}
