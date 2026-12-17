-- Follows the Collatz sequence from `start` and fails if it takes more than `limit` steps.
return {
  params = { start = "27", limit = "200" },

  steps = {
    { name = "walk", run = function(ctx)
        local n, steps = tonumber(ctx.params.start), 0
        while n ~= 1 do
          n = (n % 2 == 0) and n // 2 or 3 * n + 1
          steps = steps + 1
          if steps > tonumber(ctx.params.limit) then
            error("gave up after " .. steps .. " steps")
          end
        end
        log(ctx.params.start .. " reaches 1 in " .. steps .. " steps")
      end },
  },
}
