-- The `indentexpr` of `indent/chezzi.lua`. -1 means "keep the current indent".
local M = {}

-- Read lines 1 to `last`. For each line:
--   code   the line without its comment, each string replaced by `"`
--   base   the line where its statement starts (another line when it closes a bracket opened there)
--   inside the line of the innermost bracket that is open where it starts, or nil
-- Also returns the line of the bracket that is open at the end, and whether the end is in a string.
local function scan(last)
  local info, open, quote, raw = {}, {}, nil, false
  for l, line in ipairs(vim.api.nvim_buf_get_lines(0, 0, last, false)) do
    local code, base, inside, i = {}, l, open[#open], 1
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
        code[#code + 1] = '"'
      elseif c == "#" then
        break
      else
        if c:match("[%(%[{]") then
          open[#open + 1] = l
        elseif c:match("[%)%]}]") and #open > 0 then
          local from = table.remove(open)
          if from < l then
            base = info[from].base
          end
        end
        code[#code + 1] = c
      end
      i = i + 1
    end
    -- Only a triple-quoted string goes on to the next line.
    if quote and #quote == 1 then
      quote = nil
    end
    info[l] = { code = table.concat(code):gsub("%s+$", ""), base = base, inside = inside }
  end
  return info, open[#open], quote ~= nil
end

-- A `match` or `recover:` block whose `else` guard comes after it.
local function is_block_value(code)
  return code:match(":=%s*match%f[^%w_].*:$") or code:match(":=%s*recover%s*:$") or code:match("^%s*recover%s*:$")
end

-- The indent of the block that an `else`/`elif` typed on line `lnum` continues: the nearest one
-- above it that no `else` has closed yet. `else e:` (`binder`) continues a block value only.
local function else_indent(lnum, binder)
  local info, inside = scan(lnum - 1)
  local limit = vim.fn.indent(lnum)
  for l = lnum - 1, 1, -1 do
    local code, indent = info[l].code, vim.fn.indent(l)
    if code ~= "" and indent <= limit and info[l].inside == inside then
      local word = code:match("^%s*([%w_]+)")
      if is_block_value(code) or not binder and (word == "if" or word == "elif") then
        return indent
      end
      -- An `else` closes its block; any other line closes the deeper blocks above it.
      limit = word == "else" and indent - 1 or indent
    end
  end
  return -1
end

function M.expr()
  local lnum, mode = vim.v.lnum, vim.fn.mode(1)
  local text = vim.fn.getline(lnum)
  local typed = ""
  if mode:sub(1, 1) == "i" then
    typed = text:sub(1, vim.fn.col(".") - 1)
    if typed:match("^%s*else%s*:$") or typed:match("^%s*elif%f[^%w_].*:$") then
      return else_indent(lnum, false)
    elseif typed:match("^%s*else%s+[%w_]+%s*:$") then
      return else_indent(lnum, true)
    end
  elseif mode ~= "n" or text:match("%S") then
    return -1 -- `cc` or `=`
  end
  local closes = text:match("^%s*[%)%]}]")
  if typed:match("%S") and not (closes and typed == closes) then
    return -1
  end
  -- Enter before the first character of a line: that line keeps its place.
  if text:match("%S") and typed:match("^%s*$") and not vim.fn.getline(lnum - 1):match("%S") then
    return -1
  end

  local info, open, in_string = scan(lnum - 1)
  if in_string then
    return -1
  elseif closes and open then
    return vim.fn.indent(open)
  end
  local prev = lnum - 1
  while prev > 0 and vim.fn.getline(prev):match("^%s*$") do
    prev = prev - 1
  end
  if prev == 0 then
    return 0
  end
  local deeper = info[prev].code:match(":$") or open == prev
  return vim.fn.indent(info[prev].base) + (deeper and vim.fn.shiftwidth() or 0)
end

return M
