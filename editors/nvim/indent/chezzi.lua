-- Indentation for Chezzi source: a line goes one step deeper than the line of the bracket it is in, and
-- a closing bracket goes back to that line.
if vim.b.did_indent then
  return
end
vim.b.did_indent = 1

vim.bo.autoindent = true
vim.bo.indentexpr = "v:lua.require'chezzi_indent'.expr()"
vim.bo.indentkeys = "o,O,!^F,0),0],0}"

vim.b.undo_indent = "setlocal autoindent< indentexpr< indentkeys<"
