-- Buffer settings for Chezzi source: comments (`gc`) and 4-space indentation.
if vim.b.did_ftplugin then
  return
end
vim.b.did_ftplugin = 1

vim.bo.commentstring = "# %s"
vim.bo.comments = "b:#"
vim.bo.expandtab = true
vim.bo.shiftwidth = 4
vim.bo.softtabstop = 4
vim.bo.tabstop = 4
-- `smartindent` reads `#` as a C preprocessor line: it moves a typed `#` to column 0, and `>` skips it.
vim.bo.smartindent = false

vim.b.undo_ftplugin = "setlocal commentstring< comments< expandtab< shiftwidth< softtabstop< tabstop< smartindent<"
