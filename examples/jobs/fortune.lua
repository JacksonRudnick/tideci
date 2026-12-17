-- Captures the output of a command and logs it. Uses `cmd(..., { capture = true })`.
return {
  steps = {
    { name = "date", run = function()
        local r = cmd({ "date", "+%A" }, { capture = true })
        log("today is " .. r.out:gsub("%s+$", ""))
      end },
    { name = "uptime", run = { "uptime" } },
  },

  always = function(ctx)
    log("run finished: " .. ctx.status)
  end,
}
