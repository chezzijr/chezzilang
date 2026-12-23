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

local body = { "fn f():", "    x := 1" }
case("# on a new line keeps the indent", body, "Go# hi<Esc>", { "fn f():", "    x := 1", "    # hi" })
case("# after a header gets the body indent", body, "ggo# hi<Esc>", { "fn f():", "    # hi", "    x := 1" })
case("# with Enter in insert mode", body, "GA<CR># hi<Esc>", { "fn f():", "    x := 1", "    # hi" })

local block = { "fn f():", "    x := 1", "    if x:", "", "        y := 2" }
local commented = { "fn f():", "    # x := 1", "    # if x:", "    #", "    #     y := 2" }
case("gc comments a selected block", block, "2GVGgc", commented)
case("gc restores a commented block", commented, "2GVGgc", block)
case("gc twice restores the block", block, "2GVGgc2GVGgc", block)
case("gcc comments one line", body, "2Ggcc", { "fn f():", "    # x := 1" })

case("Enter after a header", { "fn f():" }, "A<CR>x := 1<Esc>", { "fn f():", "    x := 1" })
case("o after a header with a comment", { "if x:  # why" }, "oy()<Esc>", { "if x:  # why", "    y()" })
case("no indent after a comment that ends in :", { "    # note:" }, "ox<Esc>", { "    # note:", "    x" })
case("no indent after a string with ': #'", { 'x := "a: # b"' }, "oy<Esc>", { 'x := "a: # b"', "y" })
case("no indent after a plain line", body, "Goy()<Esc>", { "fn f():", "    x := 1", "    y()" })
case("o skips blank lines", { "if x:", "" }, "Goy()<Esc>", { "if x:", "", "    y()" })
case("an open bracket indents, its closer moves back", { "    xs := [" }, "o1,<CR>]<Esc>",
  { "    xs := [", "        1,", "    ]" })

local iff = { "    if a:", "        x()" }
case("else: moves back to its if", iff, "Goelse:<CR>y()<Esc>",
  { "    if a:", "        x()", "    else:", "        y()" })
case("elif moves back to its if", iff, "Goelif b:<CR>y()<Esc>",
  { "    if a:", "        x()", "    elif b:", "        y()" })
case("else takes the nearest open if", { "if a:", "    if b:", "        x()" }, "Goelse:<Esc>",
  { "if a:", "    if b:", "        x()", "    else:" })
case("else skips an if that has its else", { "if a:", "    if b:", "        x()", "    else:", "        y()" },
  "Goelse:<Esc>", { "if a:", "    if b:", "        x()", "    else:", "        y()", "else:" })
case("else skips a loop header", { "if a:", "    for x in xs:", "        p(x)" }, "Goelse:<Esc>",
  { "if a:", "    for x in xs:", "        p(x)", "else:" })
case("else after a block value", { "    x := match y:", "        A: 1" }, "Goelse:<Esc>",
  { "    x := match y:", "        A: 1", "    else:" })
case("else moved back by hand stays", { "if a:", "    if b:", "        x()" }, "Go<C-u>else:<Esc>",
  { "if a:", "    if b:", "        x()", "else:" })
case("a name that starts with else stays", iff, "Goelsewhere()<Esc>",
  { "    if a:", "        x()", "        elsewhere()" })
case("a dedented line with a colon stays", { "if a:", "    x()" }, "Go<BS>n: int = 1<Esc>",
  { "if a:", "    x()", "n: int = 1" })

case("else e: moves back to its block value", { "x := recover:", "    f()" }, "Goelse e:<CR>g()<Esc>",
  { "x := recover:", "    f()", "else e:", "    g()" })
case("else e: is not for an if", { "if a:", "    x := recover:", "        f()" }, "Goelse e:<Esc>",
  { "if a:", "    x := recover:", "        f()", "    else e:" })
case("else skips a guard that is complete", { "if a:", "    x := f() else:", "        return", "    y()" },
  "Goelse:<Esc>", { "if a:", "    x := f() else:", "        return", "    y()", "else:" })
case("else skips a block lambda", { "if a:", "    g := fn(n):", "        n" }, "Goelse:<Esc>",
  { "if a:", "    g := fn(n):", "        n", "else:" })
case("a name that starts with elif stays", iff, "Goelif_n = 1<Esc>",
  { "    if a:", "        x()", "        elif_n = 1" })

local two = { "if a:", "    x()", "y()" }
case("Enter before a line keeps its indent", two, "GI<CR><Esc>", { "if a:", "    x()", "", "y()" })
case("cc keeps the line's indent", two, "Gccz()<Esc>", { "if a:", "    x()", "z()" })
case("Enter in a one-line body", { "if a: x()" }, "fxi<CR><Esc>", { "if a: ", "    x()" })

case("a comment with a quote after a header", { "if x:  # don't" }, "oy()<Esc>", { "if x:  # don't", "    y()" })
case("a comment that looks like a header", { 'y()  # like "a":' }, "oz()<Esc>", { 'y()  # like "a":', "z()" })
case("a string that ends in an open bracket", { 'x := "a ["' }, "oy()<Esc>", { 'x := "a ["', "y()" })
case("the body of a header over two lines", { "fn f(a: int,", "        b: int) -> int:" }, "oy()<Esc>",
  { "fn f(a: int,", "        b: int) -> int:", "    y()" })
case("the line after a call over two lines", { "x := f(a,", "        b)" }, "oy()<Esc>",
  { "x := f(a,", "        b)", "y()" })
case("a closer after a bracket in a string", { "    f(", '        ":(",' }, "Go)<Esc>",
  { "    f(", '        ":(",', "    )" })
case("a closer after a bracket in a comment", { "xs := [", "    1,  # a ] b" }, "Go]<Esc>",
  { "xs := [", "    1,  # a ] b", "]" })
case("text in a triple-quoted string", { 'x := """', "  if a:" }, "Gob<Esc>", { 'x := """', "  if a:", "  b" })

-- Indentation is meaning: `=` has to leave the program as it is.
local program = { "if a:", "    x()", "y()", "fn f():", "  z()", "# end" }
case("= keeps the program", program, "gg=G", program)
case("> shifts by 4 spaces", body, "2G>>", { "fn f():", "        x := 1" })
case("> shifts a comment at column 0", { "# hi" }, ">>", { "    # hi" })

io.stdout:write(("cases=%d failed=%d\n"):format(count, failed))
