local dictionary = {}

local plugin_path = vim.fn.fnamemodify(debug.getinfo(1).source:sub(2), ":h:h:h")
-- Self-contained: works via :luafile too, not just as an rtp plugin.
package.path = package.path..";"..plugin_path.."/lua/?.lua;"..plugin_path.."/lua/?/init.lua"
package.cpath = package.cpath..";"..plugin_path.."/target/release/?.so"
local chilljinn = require('libchilljinn')
local config = require('chilljinn.config')

function dictionary:new()
  return setmetatable({}, { __index = dictionary })
end

-- Constant autocomplete: served instantly from the trie every keystroke.
-- The Rust side runs the model asynchronously and fills the trie in the
-- background, so nvim never blocks. Disable with config.options.enabled=false.
function dictionary:complete(params, callback)
    if config.options.enabled == false then
        callback({ items = {} })
        return
    end

    local bufnr = vim.api.nvim_get_current_buf()
    local win = config.options.window or 50
    local row, col = unpack(vim.api.nvim_win_get_cursor(0)) -- row 1-based
    local filename = vim.api.nvim_buf_get_name(bufnr)
    local cur = vim.api.nvim_get_current_line()

    local before = vim.api.nvim_buf_get_lines(bufnr, math.max(0, row - win - 1), row - 1, false)
    local after = vim.api.nvim_buf_get_lines(bufnr, row, row + win, false)
    local prefix = table.concat(before, "\n") .. "\n" .. cur:sub(1, col)
    local suffix = cur:sub(col + 1) .. "\n" .. table.concat(after, "\n")

    local use_grammar = config.options.grammar ~= false
    local max_len = config.options.max_len or 120

    local items = {}
    for _, text in ipairs(chilljinn.complete(filename, row, prefix, suffix, use_grammar)) do
        text = vim.trim(text) -- comments already stripped Rust-side
        if #text > 0 and #text <= max_len then
            -- cmp reads item.cmp.kind_text/kind_hl_group -> "AI" tag, no user config.
            table.insert(items, { label = text, cmp = { kind_text = "AI", kind_hl_group = "CmpItemKindAI" } })
        end
    end
    callback({ items = items })
end

require("cmp").register_source("chilljinn", dictionary:new())

-- Neon-green "AI" kind, applied by the plugin — no user cmp config needed.
-- Re-assert after colorscheme changes so it isn't wiped.
local function ai_hl()
    vim.api.nvim_set_hl(0, "CmpItemKindAI", { fg = "#39FF14", bold = true })
end
ai_hl()
vim.api.nvim_create_autocmd("ColorScheme", { callback = ai_hl })

-- :CJ start  -> load the model + index (nothing loads until then)
-- :CJ stop   -> free the model + depopulate every trie
-- Notify on an imply outcome (shared by the poll callback).
local function report_imply(s)
    if s == "empty" then
        vim.notify("Nothing to imply — :CJ sample some code first", vim.log.levels.WARN)
    elseif s == "full" then
        vim.notify("ChillJinn's already learned plenty — ruleset full", vim.log.levels.WARN)
    elseif s == "added 0" then
        vim.notify("ChillJinn saw nothing new to learn", vim.log.levels.WARN)
    elseif s:match("^added ") then
        vim.notify("ChillJinn absorbed your style (" .. s:gsub("added ", "") .. " new rule(s))")
    else
        vim.notify("ChillJinn couldn't make sense of it", vim.log.levels.WARN)
    end
end

-- :CJ sample -> stash real-code snippets from this file into examples
-- :CJ imply  -> distill stashed examples into style rules (clears examples)
vim.api.nvim_create_user_command("CJ", function(o)
    if o.args == "start" then
        chilljinn.activate()
        vim.notify("ChillJinn inbound")
    elseif o.args == "stop" then
        chilljinn.deactivate()
        vim.notify("ChillJinn back in the bottle")
    elseif o.args == "sample" then
        local buf = vim.api.nvim_get_current_buf()
        local code = table.concat(vim.api.nvim_buf_get_lines(buf, 0, -1, false), "\n")
        local n = chilljinn.sample(code)
        if n > 0 then
            vim.notify("ChillJinn tasted " .. n .. " bit(s) of your style")
        else
            vim.notify("ChillJinn found no real code to sip", vim.log.levels.WARN)
        end
    elseif o.args == "imply" then
        local r = chilljinn.imply()
        if r == "asleep" then
            vim.notify("ChillJinn is bottled — :CJ start first", vim.log.levels.WARN)
        elseif r == "busy" then
            vim.notify("ChillJinn is already pondering — hold on", vim.log.levels.WARN)
        elseif r == "started" then
            vim.notify("ChillJinn is pondering your style…")
            -- Poll the worker without blocking nvim.
            local uv = vim.uv or vim.loop
            local timer = uv.new_timer()
            timer:start(300, 300, vim.schedule_wrap(function()
                local s = chilljinn.imply_poll()
                if s == "pending" then return end
                timer:stop()
                timer:close()
                report_imply(s)
            end))
        end
    else
        vim.notify("usage: :CJ start | stop | sample | imply", vim.log.levels.WARN)
    end
end, { nargs = 1, complete = function() return { "start", "stop", "sample", "imply" } end })

return { dictionary = dictionary, setup = config.setup, activate = chilljinn.activate, deactivate = chilljinn.deactivate }
