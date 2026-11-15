return {
  steps = {
    { name = "fetch", run = { "echo", "fetched" } },
    { name = "test", run = { "false" } },
    { name = "deploy", run = { "echo", "never" } },
  },
}
