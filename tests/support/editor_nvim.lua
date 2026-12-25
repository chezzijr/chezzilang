-- The cases of `tests/editor_nvim.rs`, run inside `nvim --clean --headless` on a `.chz` buffer.
-- Each case sets the buffer, sends keys as a user would, and compares the whole buffer.
-- Prints one line per failed case and `cases=<n> failed=<n>` at the end.

local failed, count = 0, 0

local function case(name, before, keys, after)
  count = count + 1
  vim.api.nvim_buf_set_lines(0, 0, -1, false, before)
  local typed = vim.api.nvim_replace_termcodes(keys, true, false, true)
  vim.api.nvim_feedkeys(typed, "xt", false)
  local got = vim.api.nvim_buf_get_lines(0, 0, -1, false)
  if not vim.deep_equal(got, after) then
    failed = failed + 1
    io.stdout:write(("FAIL %s\n  want %s\n  got  %s\n"):format(name, vim.inspect(after), vim.inspect(got)))
  end
end

count = count + 1
if vim.bo.filetype ~= "chezzi" then
  failed = failed + 1
  io.stdout:write(("FAIL filetype: got [%s]\n"):format(vim.bo.filetype))
end

local body = { "fn f() {", "    x := 1", "}" }
case("# on a new line keeps the indent", body, "2Go# hi<Esc>", { "fn f() {", "    x := 1", "    # hi", "}" })
case("# after a header gets the body indent", body, "ggo# hi<Esc>", { "fn f() {", "    # hi", "    x := 1", "}" })
case("# with Enter in insert mode", body, "2GA<CR># hi<Esc>", { "fn f() {", "    x := 1", "    # hi", "}" })

local block = { "fn f() {", "    x := 1", "    if x {", "", "        y := 2", "    }", "}" }
local commented = { "fn f() {", "    # x := 1", "    # if x {", "    #", "    #     y := 2", "    # }", "}" }
case("gc comments a selected block", block, "2GV6Ggc", commented)
case("gc restores a commented block", commented, "2GV6Ggc", block)
case("gc twice restores the block", block, "2GV6Ggc2GV6Ggc", block)
case("gcc comments one line", body, "2Ggcc", { "fn f() {", "    # x := 1", "}" })

case("Enter after a header", { "fn f() {" }, "A<CR>x := 1<Esc>", { "fn f() {", "    x := 1" })
case("Enter between a pair of braces", { "fn f() {}" }, "$i<CR><Esc>Ox := 1<Esc>", { "fn f() {", "    x := 1", "}" })
case("o after a header with a comment", { "if x {  # why" }, "oy()<Esc>", { "if x {  # why", "    y()" })
case("a typed } moves back to its header", { "fn f() {", "    if x {", "        y()" }, "Go}<CR>}<Esc>",
  { "fn f() {", "    if x {", "        y()", "    }", "}" })
case("o after a } keeps its indent", { "    if x {", "        y()", "    }" }, "Goz()<Esc>",
  { "    if x {", "        y()", "    }", "    z()" })
case("no indent after a comment that ends in {", { "    # note {" }, "ox<Esc>", { "    # note {", "    x" })
case("no indent after a string with { #'", { 'x := "a { # b"' }, "oy<Esc>", { 'x := "a { # b"', "y" })
case("no indent after a plain line", body, "2Goy()<Esc>", { "fn f() {", "    x := 1", "    y()", "}" })
case("no indent after a line that ends in :", { "if x: # value" }, "oy()<Esc>", { "if x: # value", "y()" })
case("o skips blank lines", { "if x {", "" }, "Goy()<Esc>", { "if x {", "", "    y()" })
case("an open bracket indents, its closer moves back", { "    xs := [" }, "o1,<CR>]<Esc>",
  { "    xs := [", "        1,", "    ]" })

local iff = { "    if a {", "        x()" }
case("} else { moves back to its if", iff, "Go} else {<CR>y()<CR>}<Esc>",
  { "    if a {", "        x()", "    } else {", "        y()", "    }" })
case("} elif moves back to its if", iff, "Go} elif b {<CR>y()<Esc>",
  { "    if a {", "        x()", "    } elif b {", "        y()" })
case("else on the line after a }", iff, "Go}<CR>else {<CR>y()<Esc>",
  { "    if a {", "        x()", "    }", "    else {", "        y()" })
case("} takes the nearest open block", { "if a {", "    if b {", "        x()", "    }" }, "Go}<Esc>",
  { "if a {", "    if b {", "        x()", "    }", "}" })
case("} else e { ends a block value", { "    x := recover {", "        f()" }, "Go} else e {<CR>g()<Esc>",
  { "    x := recover {", "        f()", "    } else e {", "        g()" })
case("a match arm with a block", { "match y {", "    A {" }, "ox()<CR>}<CR>B: 1<CR>}<Esc>",
  { "match y {", "    A {", "        x()", "    }", "    B: 1", "}" })
case("a block lambda in a call", { "xs.each(fn(n) {" }, "oy()<CR>})<Esc>", { "xs.each(fn(n) {", "    y()", "})" })
case("a name that starts with else stays", iff, "Goelsewhere()<Esc>",
  { "    if a {", "        x()", "        elsewhere()" })

local two = { "if a {", "    x()", "}", "y()" }
case("Enter before a line keeps its indent", two, "GI<CR><Esc>", { "if a {", "    x()", "}", "", "y()" })
case("cc keeps the line's indent", two, "Gccz()<Esc>", { "if a {", "    x()", "}", "z()" })
case("Enter in a one-line body", { "if a { x() }" }, "fxi<CR><Esc>", { "if a { ", "    x() }" })

case("a comment with a quote after a header", { "if x {  # don't" }, "oy()<Esc>", { "if x {  # don't", "    y()" })
case("a comment that looks like a header", { 'y()  # like "a" {' }, "oz()<Esc>", { 'y()  # like "a" {', "z()" })
case("a string that ends in an open bracket", { 'x := "a ["' }, "oy()<Esc>", { 'x := "a ["', "y()" })
case("the body of a header over two lines", { "fn f(a: int,", "        b: int) -> int {" }, "oy()<CR>}<Esc>",
  { "fn f(a: int,", "        b: int) -> int {", "    y()", "}" })
case("the line after a call over two lines", { "x := f(a,", "        b)" }, "oy()<Esc>",
  { "x := f(a,", "        b)", "y()" })
case("a closer after a bracket in a string", { "    f(", '        ":(",' }, "Go)<Esc>",
  { "    f(", '        ":(",', "    )" })
case("a closer after a bracket in a comment", { "xs := [", "    1,  # a ] b" }, "Go]<Esc>",
  { "xs := [", "    1,  # a ] b", "]" })
case("text in a triple-quoted string", { 'x := """', "  if a {" }, "Gob<Esc>", { 'x := """', "  if a {", "  b" })

-- The braces hold the structure, so `=` may move every line but the text of a string.
case("= indents by the brackets",
  { "if a {", "x()", "  } else {", "      f(", "1,", ")", "}", "y()", "  fn f() {", "z()", "# end", "  }" }, "gg=G",
  { "if a {", "    x()", "} else {", "    f(", "        1,", "    )", "}", "y()", "fn f() {", "    z()", "    # end", "}" })
local text = { "fn f() {", '    x := """', "  a {", 'b"""', "    y()", "}" }
case("= keeps the text of a string", text, "gg=G", text)
case("= keeps an indented program", block, "gg=G", block)
case("> shifts by 4 spaces", body, "2G>>", { "fn f() {", "        x := 1", "}" })
case("> shifts a comment at column 0", { "# hi" }, ">>", { "    # hi" })

io.stdout:write(("cases=%d failed=%d\n"):format(count, failed))
