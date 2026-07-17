local M = {}

M.options = {
    enabled = true,  -- constant AI autocomplete
    grammar = true,  -- GBNF anti-hallucination (disable if a grammar ever aborts)
    max_items = 10,
    max_len = 120,   -- drop suggestions longer than this many chars
    window = 50,     -- lines of context each side of the cursor
}

function M.setup(opts)
    M.options = vim.tbl_extend("force", M.options, opts or {})
end

return M
