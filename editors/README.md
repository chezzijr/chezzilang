# Chezzi editor tooling

Two layers are single-sourced from the compiler, so language changes flow through automatically. A third,
`editors/nvim`, is a few hand-written Neovim settings:

| Layer | What it does | Source of truth |
| --- | --- | --- |
| `chezzi-lsp` (LSP server) | Diagnostics + semantic-token highlighting + hover types (`K`) + completion (members, imports, bare names) + go-to-definition (`gd`) + document highlight + signature help + parameter-name inlay hints + find references + rename in any LSP editor (neovim, VSCode, …) | The compiler front-end (lexer / parser / checker). A new keyword in the lexer highlights with **no** extra config. |
| `vscode/syntaxes/chezzi.tmLanguage.json` (TextMate grammar) | Static syntax highlighting in VSCode (works with no server) | Generated from the lexer's `KEYWORDS` / `PUNCTUATION` tables — **never hand-edit it.** |
| `nvim/` (Neovim runtime files) | The `.chz` filetype, comments (`gc`), and indentation (after `:` and an open bracket, `else`/`elif`, 4 spaces) | Hand-written; tested by `cargo test --test editor_nvim`. |

The LSP is the primary, auto-extending path; the TextMate grammar is a static fallback for VSCode.

---

## Neovim (primary target)

`chezzi-lsp` is a stdio language server providing **diagnostics** (type/parse errors as you type),
**semantic tokens** (highlighting straight from the lexer), and **hover** (`K` shows the
checker-inferred type of the symbol under the cursor). A hover on a declared function, method or
struct constructor lists its parameter names (`fn(a: int, b: str) -> bool`), a declaration's
doc-comment appears above the type, and an unrelated error elsewhere in the file does not disable
hover. Stdlib and builtin functions/methods are documented the same way: their text is the `#`
comment above the `native fn` in `std/*.chz` (`math.sqrt`, `xs.push`, `s.upper`).

**Completion** lists what may follow a `.` or `?.`: a value's fields and methods (inherited protocol
defaults too), a type's variants and methods (`Shape.`, `List[int].`, `util.Config.`), a module's functions, constants and types
(`math.`). Each item shows its declared signature and doc. The dot may stand anywhere an expression, a
type or a pattern may: inside a call or a string hole, in a closure or a `match` arm on one line, or on
its own line in a chain. An unfinished statement above the cursor (`b := 1 +`) does not matter. Two
cases still offer nothing: a string above that is not closed (it may span lines, so the cursor could be
inside it), and a file with very many unfinished statements.

Completion also covers **imports** and **bare names**, filtered by the typed prefix. `import ` and
`import x from ` list project modules, dependency aliases and every `std.*` module (`import std.` lists
the std ones), and such an item replaces the whole dotted path. `import sq| from std.math` lists what the
module exports. Bare names fit the place:

| Cursor | Offered |
|---|---|
| an expression | locals, functions, types, modules, variants, builtins, keywords |
| a type (`a: `, `List[`, `-> `) | types, type parameters, modules |
| a bound or a protocol list (`[T: `, `struct S(`) | protocols, modules |
| a call argument | the names above, and the parameters still free (`port=`) |
| a `match` pattern | types, modules, imported variants |
| a comment, string text, a name being declared | nothing |

**Auto-import.** From three letters on, the list also has names that are not in scope, below the ones
that are, each with its module. Accepting `Shared` adds `import Shared from std.concurrency`, or extends an
import of that module above the cursor. The module is the one that declares the name, not one that
imports it. `import sq|` offers `sqrt` and completes the whole statement. The
names are those of every `std.*` module and of up to 300 project and dependency modules, as saved on disk.

**Go to definition** (`textDocument/definition`, Neovim's `gd`) jumps to the declaration of the
symbol under the cursor: a local, parameter, loop/pattern binding, top-level `let`/`const`, free
function, struct, enum, variant, module member or import binding, across modules (the target module
is read from disk). A type name in an annotation jumps to its struct/enum declaration (an alias
lands on its target type). A method reached through its TYPE (`P.make`) resolves to its declaration;
a method/field on a VALUE receiver (`p.get()`, `p.x`) does not yet. It answers nothing for a
builtin or a synthesized symbol.

**Document highlight** (`textDocument/documentHighlight`) marks every occurrence of the identifier
under the cursor in the same buffer, including its declaration. It is token-based, so the same
spelling inside a string literal or a comment never matches. It is spelling-based, so a same-named
shadow also highlights.

**Signature help** (`textDocument/signatureHelp`) shows a call's declared signature while the
cursor is inside its argument list, with the active parameter tracked by top-level commas. The
signature is the same function type hover renders, so a method's receiver is stripped and a
builtin's native signature is shown. It answers nothing for a call of a call result (`f()(`) or a
call opened on an earlier line.

**Parameter-name inlay hints** (`textDocument/inlayHint`) show the declared parameter name before
each call argument (`add(1, "x")` renders `add(a: 1, b: "x")`). An argument the user already wrote
as `name=value`, a defaulted slot the callee fills itself, and a variadic pack produce no hint.

**Find references** (`textDocument/references`) lists every occurrence of the symbol under the
cursor, declaration included, across every module of the project. Identity is the resolved
declaration, never the spelling, so a same-named shadow is excluded. It works from a use or from
the declaration itself (local, parameter, pattern binder, free function, struct/enum, variant,
method, type name in an annotation).

**Rename** (`textDocument/rename`) rewrites exactly those occurrences in every file. It refuses
what it cannot edit correctly: a name that is not a free identifier or is a keyword, a builtin or
embedded-stdlib declaration, a field/method reached through a value (no declaration span yet), and
an import alias (a name of its own). The names in `import` lines change with the declaration;
`import foo as f` becomes `import bar as f`, and each use of `f` stays.

Not yet: document symbols, folding, code actions, definition/references/rename for a field or
method reached through a value receiver.

### 1. Build the server

```sh
cargo build --features lsp --bin chezzi-lsp        # → target/debug/chezzi-lsp
# or release:
cargo build --release --features lsp --bin chezzi-lsp
```

The `lsp` feature keeps the async deps (tower-lsp + tokio) out of the default `cargo build`, so the
server is built on demand only.

### 2. Add the runtime files (filetype, comments, indentation)

```lua
-- init.lua (LunarVim: ~/.config/lvim/config.lua)
vim.opt.rtp:append("/absolute/path/to/chezzilang/editors/nvim") -- adjust to your checkout
```

With lazy.nvim, add the folder as a plugin instead, because lazy.nvim resets the runtimepath (LunarVim
does not):

```lua
{ dir = "/absolute/path/to/chezzilang/editors/nvim", lazy = false }
```

With them, `gc` comments a selection, and a `#` typed on a new line keeps its indent (Neovim's
`smartindent` moves it to column 0 in a file whose type it does not know). `=` leaves every line that
has text as it is, because a guessed indent could change the program.

LunarVim comments with the Comment.nvim plugin, which fails with `[Comment.nvim] nil` on Neovim 0.12
for a filetype that has no treesitter parser. Give it the comment string:

```lua
local comment_hook = lvim.builtin.comment.pre_hook
lvim.builtin.comment.pre_hook = function(ctx)
  if vim.bo.filetype == "chezzi" then
    return vim.bo.commentstring
  end
  return comment_hook(ctx)
end
```

### 3. Register the server (lspconfig, Neovim 0.10+)

```lua
local lspconfig = require("lspconfig")
local configs = require("lspconfig.configs")

-- chezzi-lsp is not in nvim-lspconfig's registry, so define it once:
if not configs.chezzi then
  configs.chezzi = {
    default_config = {
      cmd = { "/absolute/path/to/target/debug/chezzi-lsp" }, -- adjust to your checkout
      filetypes = { "chezzi" },
      -- root = the project dir containing chezzi.toml (so imports resolve), else the file's dir.
      root_dir = lspconfig.util.root_pattern("chezzi.toml") or vim.fn.getcwd,
      single_file_support = true,
    },
  }
end

lspconfig.chezzi.setup({
  on_attach = function(client, bufnr)
    -- Enable LSP semantic-token highlighting (Neovim applies it automatically when the server
    -- advertises the capability, which chezzi-lsp does). Nothing extra is required, but you can
    -- force-refresh with:
    vim.lsp.semantic_tokens.start(bufnr, client.id)

    -- Navigation this server ships today. (<C-]> / :lua vim.lsp.buf.definition() also work with no
    -- keymap. Neovim 0.11+ maps `gd` / `grn` / `grr` by default when it starts the server itself,
    -- but lspconfig's setup does not add them, so bind them here.)
    vim.keymap.set("n", "gd", vim.lsp.buf.definition, { buffer = bufnr, desc = "Go to definition" })

    -- Document highlight: paint every occurrence of the symbol under the cursor, clear on move.
    local hl = vim.api.nvim_create_augroup("chezzi_hl_" .. bufnr, { clear = true })
    vim.api.nvim_create_autocmd({ "CursorHold", "CursorHoldI" }, {
      group = hl,
      buffer = bufnr,
      callback = vim.lsp.buf.document_highlight,
    })
    vim.api.nvim_create_autocmd("CursorMoved", {
      group = hl,
      buffer = bufnr,
      callback = vim.lsp.buf.clear_references,
    })
  end,
})
```

Semantic tokens are on by default in Neovim 0.9+ whenever the server advertises
`semanticTokensProvider` — which `chezzi-lsp` does (legend:
`keyword, operator, string, number, comment, variable, function, type, property, parameter`). If your
colorscheme doesn't map them, link the `@lsp.type.*` groups, e.g.:

```lua
vim.api.nvim_set_hl(0, "@lsp.type.keyword.chezzi",   { link = "Keyword" })
vim.api.nvim_set_hl(0, "@lsp.type.string.chezzi",    { link = "String" })
vim.api.nvim_set_hl(0, "@lsp.type.number.chezzi",    { link = "Number" })
vim.api.nvim_set_hl(0, "@lsp.type.comment.chezzi",   { link = "Comment" })
vim.api.nvim_set_hl(0, "@lsp.type.operator.chezzi",  { link = "Operator" })
vim.api.nvim_set_hl(0, "@lsp.type.variable.chezzi",  { link = "Identifier" })
vim.api.nvim_set_hl(0, "@lsp.type.function.chezzi",  { link = "Function" })
vim.api.nvim_set_hl(0, "@lsp.type.type.chezzi",      { link = "Type" })
vim.api.nvim_set_hl(0, "@lsp.type.property.chezzi",  { link = "Identifier" })
vim.api.nvim_set_hl(0, "@lsp.type.parameter.chezzi", { link = "Identifier" })
```

Diagnostics appear automatically via `textDocument/publishDiagnostics` on open/change/save.

> Note: the server type-checks the **live buffer** for the file you're editing; imported modules are
> read from disk, so an unsaved edit to an imported module isn't reflected until you save it.

> Note: a diagnostic is reported in the file it actually belongs to, not always the file you just
> edited — checking `app.chz`, which `import`s a broken `core/badmod.chz`, squiggles the error in
> `badmod.chz`, not on the `import` line in `app.chz`. If `badmod.chz` isn't open in your editor, its
> LSP client still receives the `publishDiagnostics` for that URI (most editors show it in a
> diagnostics/quickfix list even for an unopened buffer). When the same broken module is imported from
> several buffers you have open at once, its diagnostics are the UNION of what every one of those
> buffers currently reports — fixing your import in one buffer doesn't clear the squiggle while another
> open buffer still imports the same broken module. Closing a buffer always drops its contribution to
> that union (even if a check triggered just before the close is still in flight when it finishes) and
> re-publishes what's left, so a closed buffer's squiggle never lingers on a module you're no longer
> even editing.

---

## VSCode (secondary target)

### Option A — TextMate grammar only (no server)

The `editors/vscode` directory is a minimal extension that contributes the `.chz` language and the
generated TextMate grammar.

```sh
# from the repo root, open the extension in an Extension Development Host:
code editors/vscode
# then press F5 ("Run Extension") — a second VSCode window opens with .chz highlighting active.
```

To install it permanently, package with [`vsce`](https://github.com/microsoft/vscode-vsce)
(`npx vsce package`) and `code --install-extension chezzi-0.1.0.vsix`.

### Option B — add the LSP

Pair the extension with `chezzi-lsp` (build as above) using a generic LSP client extension, or extend
this package with a small `vscode-languageclient` activation that launches `chezzi-lsp` over stdio.
The grammar and the server compose: TextMate paints instantly, the server adds diagnostics + semantic
refinement.

---

## Regenerating the TextMate grammar

`chezzi.tmLanguage.json` is generated from the lexer; the generator and a CI drift-guard live in
`tests/editor_tmlanguage.rs`. After adding a keyword/operator to the lexer:

```sh
UPDATE_EDITOR_ASSETS=1 cargo test --test editor_tmlanguage
```

A plain `cargo test` **fails** if the committed grammar is stale, so regeneration is a script — never a
hand-edit.
