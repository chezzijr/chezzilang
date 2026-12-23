-- Indentation for Chezzi source. Indentation is part of the grammar, so this only places a new line
-- and moves back `else`, `elif` and a closing bracket; it never re-indents other text.
if vim.b.did_indent then
  return
end
vim.b.did_indent = 1

vim.bo.autoindent = true
vim.bo.indentexpr = "v:lua.require'chezzi_indent'.expr()"
vim.bo.indentkeys = "o,O,!^F,<:>,0),0],0}"

vim.b.undo_indent = "setlocal autoindent< indentexpr< indentkeys<"
