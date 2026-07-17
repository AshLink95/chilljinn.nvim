if vim.g.loaded_chilljinn then
    return
end
vim.g.loaded_chilljinn = true

local ok, chilljinn = pcall(require, 'chilljinn')
if ok then
    chilljinn.setup({
        -- max_items = 10,
        -- window = 50,
    })
end
