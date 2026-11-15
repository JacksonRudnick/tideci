return {
  params = { out_dir = "/srv/site", msg = required() },
  steps = { { name = "build", run = { "make", "OUT={{out_dir}}", "-m", "{{msg}}", "{{msg}}-{{out_dir}}!" } } },
}
