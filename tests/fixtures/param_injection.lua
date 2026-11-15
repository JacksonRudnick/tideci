return {
  params = { msg = required() },
  steps = {
    { name = "work", run = { "sh", "-c", [[echo "argc=$#"; echo "arg=$1"]], "sh", "{{msg}}" } },
  },
}
