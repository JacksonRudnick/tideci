return {
  steps = {
    { name = "work", run = { "sh", "-c", [[perl -MPOSIX -e 'POSIX::setsid(); exec("sleep", "40419")' & sleep 100]] } },
  },
}
