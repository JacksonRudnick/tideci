return {
  params = { msg = "a b; rm {{msg}}", x = "1" },
  steps = {
    { name = "work", run = { "echo", "-m={{msg}}!", "stray}}end", "{{x}}{{x}}", "pre {{x}} post" } },
  },
}
