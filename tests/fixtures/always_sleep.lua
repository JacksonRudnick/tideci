return {
  steps = {
    { name = "work", run = { "true" } },
  },
  always = function(ctx)
    cmd({ "sleep", "40421" })
  end,
}
