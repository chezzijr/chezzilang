-- The `indentexpr` of `indent/chezzi.lua`. -1 means "keep the current indent".
local M = {}

-- Read lines 1 to `last`. For each line, `base` is the line where its statement starts (another line
-- when it closes a bracket opened there, or when a string goes on from there).
-- Also returns the line of the bracket that is open at the end, and whether the end is in a string.
local function scan(last)
  local base, open, quote, raw = {}, {}, nil, false
  for l, line in ipairs(vim.api.nvim_buf_get_lines(0, 0, last, false)) do
    local i = 1
    base[l] = quote and base[l - 1] or l
    while i <= #line do
      local c = line:sub(i, i)
      if quote then
        if c == "\\" and not raw then
          i = i + 1
        elseif line:sub(i, i + #quote - 1) == quote then
          i = i + #quote - 1
          quote = nil
        end
      elseif c == '"' or c == "'" then
        quote = line:sub(i, i + 2) == c:rep(3) and c:rep(3) or c
        raw = line:sub(1, i - 1):match("%f[%w_][rR]$") ~= nil
        i = i + #quote - 1
      elseif c == "#" then
        break
      elseif c:match("[%(%[{]") then
        open[#open + 1] = l
      elseif c:match("[%)%]}]") and #open > 0 then
        local from = table.remove(open)
        if from < l then
          base[l] = base[from]
        end
      end
      i = i + 1
    end
    -- Only a triple-quoted string goes on to the next line.
    if quote and #quote == 1 then
      quote = nil
    end
  end
  return base, open[#open], quote ~= nil
end

function M.expr()
  local lnum = vim.v.lnum
  local base, open, in_string = scan(lnum - 1)
  if in_string then
    return -1
  elseif open and vim.fn.getline(lnum):match("^%s*[%)%]}]") then
    return vim.fn.indent(base[open])
  end
  local prev = vim.fn.prevnonblank(lnum - 1)
  if prev == 0 then
    return 0
  end
  return vim.fn.indent(base[prev]) + (open == prev and vim.fn.shiftwidth() or 0)
end

return M
