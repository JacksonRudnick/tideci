return {
  steps = {
    { name = "work", run = function(ctx)
        while true do pcall(function() while true do end end) end
      end },
  },
}
