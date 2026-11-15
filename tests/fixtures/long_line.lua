return {
  steps = {
    { name = "work", run = { "sh", "-c", "head -c 200000 /dev/zero | tr '\\0' x" } },
  },
}
