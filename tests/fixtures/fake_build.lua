return {
  params = { commit = "main", out = required() },
  steps = {
    { name = "fetch", run = { "echo", "fetching {{commit}}" } },
    { name = "build", run = { "echo", "OUT={{out}}" } },
  },
}
