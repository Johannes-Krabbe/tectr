-- The parts of the tectr module written in Lua that every config has. Runs before the config,
-- with the module, the functions Rust provides, the events there are and `require`. Returns
-- what Rust reads back, the handlers and the client's binds, which the side's own prelude
-- adds to.

local tectr, raw, events, require_module = ...

require = require_module
print = raw.print

-- Text only: a binary chunk can crash the interpreter.
local load_text = load
load = function(chunk, name, _, env)
  return load_text(chunk, name, "t", env)
end

local handlers, binds = {}, {}
local known = {}
for _, name in ipairs(events) do
  known[name] = true
end

--- Runs `handler` with the event's context whenever it happens.
function tectr.on(event, handler)
  if not known[event] then
    error(("there's no event called %q. There are: %s"):format(tostring(event), table.concat(events, ", ")), 2)
  end
  if type(handler) ~= "function" then
    error("tectr.on needs a function to run", 2)
  end
  handlers[event] = handlers[event] or {}
  table.insert(handlers[event], handler)
end

local function merge(into, from)
  for key, value in pairs(from) do
    if type(value) == "table" and type(into[key]) == "table" and #value == 0 and next(value) ~= nil then
      merge(into[key], value)
    elseif type(value) == "table" then
      into[key] = merge({}, value)
    else
      into[key] = value
    end
  end
  return into
end

--- A new table with every table merged into it in turn, nested tables included. Lists are
--- replaced rather than joined.
function tectr.merge(...)
  local out = {}
  for _, from in ipairs({ ... }) do
    merge(out, from)
  end
  return out
end

return { handlers = handlers, binds = binds }
