-- Conway's Game of Life on a small torus, one step per generation. Each generation is its own step.
local W, H = 12, 6

local function grid_text(g)
  local rows = {}
  for y = 1, H do
    local row = {}
    for x = 1, W do row[x] = g[y][x] == 1 and "#" or "." end
    rows[y] = table.concat(row)
  end
  return table.concat(rows, "\n")
end

local function next_gen(g)
  local out = {}
  for y = 1, H do
    out[y] = {}
    for x = 1, W do
      local n = 0
      for dy = -1, 1 do
        for dx = -1, 1 do
          if not (dx == 0 and dy == 0) then
            n = n + g[(y + dy - 1) % H + 1][(x + dx - 1) % W + 1]
          end
        end
      end
      out[y][x] = (n == 3 or (n == 2 and g[y][x] == 1)) and 1 or 0
    end
  end
  return out
end

-- A glider.
local start = {}
for y = 1, H do
  start[y] = {}
  for x = 1, W do start[y][x] = 0 end
end
for _, p in ipairs({ { 2, 1 }, { 3, 2 }, { 1, 3 }, { 2, 3 }, { 3, 3 } }) do
  start[p[2]][p[1]] = 1
end

local state = start
local steps = {}
for gen = 0, 4 do
  steps[#steps + 1] = { name = "gen " .. gen, run = function()
    log(grid_text(state))
    state = next_gen(state)
  end }
end

return { steps = steps }
