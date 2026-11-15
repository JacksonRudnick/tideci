return {
  params = {
    commit = "main",
    api_key = required(),
  },
  steps = {
    { name = "clone", run = { "git", "clone", "x" } },
    { name = "deploy", run = function(ctx) end },
  },
  always = function(ctx) end,
}
