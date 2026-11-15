return {
  steps = {
    { name = "work", run = function(ctx)
        local r = cmd({ "echo", "hi" }, { capture = true })
        log("got", (r.out:gsub("\n", "")))
      end },
  },
}
