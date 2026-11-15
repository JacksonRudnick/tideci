assert(io == nil and require == nil and load == nil and dofile == nil and loadfile == nil)
assert(os.execute == nil and os.remove == nil)
assert(print == nil and collectgarbage == nil and string.dump == nil)
assert(os.time and os.date and os.getenv)
assert(string and table and math)
return { steps = { { name = "ok", run = { "true" } } } }
