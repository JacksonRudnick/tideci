-- Counts to `max` and prints FizzBuzz. Try: tide run fizzbuzz.lua --param max=30
return {
  params = { max = "15" },

  steps = {
    { name = "count", run = function(ctx)
        for i = 1, tonumber(ctx.params.max) do
          local word = (i % 15 == 0 and "FizzBuzz") or (i % 3 == 0 and "Fizz") or (i % 5 == 0 and "Buzz") or tostring(i)
          log(word)
        end
      end },
  },
}
