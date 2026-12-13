-- What client.lua has on top of every config's module: binding keys, running the app's global
-- actions, toasts, overrides, and building colors and background layers. Runs after the shared
-- prelude, with the module, the functions Rust provides and the prelude's internal tables.

local tectr, raw, internal = ...

--- Runs `run` when `key` is pressed, anywhere a global key works.
function tectr.bind(key, run)
  if type(key) ~= "string" then
    error("tectr.bind needs a key like \"mod+shift+k\"", 2)
  end
  if type(run) ~= "function" then
    error("tectr.bind needs a function to run", 2)
  end
  local canonical, problem = raw.canonical_key(key)
  if not canonical then
    error(problem, 2)
  end
  table.insert(internal.binds, { key = canonical, run = run })
end

--- Runs a global action, like "global.new_tab". Only in a handler.
function tectr.act(id)
  local problem = raw.act(tostring(id))
  if problem then
    error(problem, 2)
  end
end

--- Shows a toast.
function tectr.notify(text)
  raw.notify(tostring(text))
end

--- Puts settings on top of the config under a name, or takes them away with nil. Later names
--- go on top of earlier ones.
function tectr.override(name, settings)
  if type(name) ~= "string" then
    error("tectr.override needs a name for the override", 2)
  end
  local problem = raw.override(name, settings)
  if problem then
    error(problem, 2)
  end
end

--- A color with some of it see-through: 0 is invisible and 1 as it is.
function tectr.alpha(color, alpha)
  return { color = color, alpha = alpha }
end

--- Two colors mixed: 0 is all of the first and 1 all of the second.
function tectr.mix(from, to, amount)
  return { mix = { from, to }, amount = amount }
end

--- Where a gradient reaches a color, from 0 at its start to 1 at its end.
function tectr.stop(color, at)
  return { color = color, at = at }
end

local function layer(kind)
  return function(spec)
    local out = {}
    for key, value in pairs(spec or {}) do
      out[key] = value
    end
    out.type = kind
    return out
  end
end

tectr.linear = layer("linear")
tectr.radial = layer("radial")
tectr.conic = layer("conic")

function tectr.solid(color)
  return { type = "solid", color = color }
end

