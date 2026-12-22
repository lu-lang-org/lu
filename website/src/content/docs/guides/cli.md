---
title: CLI Reference
description: Complete reference for every `lu` compiler and toolchain subcommand.
---

| Command | Description |
| --- | --- |
| `lu version` / `--version` / `-V` | Print the installed Lu compiler version |
| `lu run [--js\|--wasm\|--llvm] <module> [args...]` | Compile and run a module |
| `lu build [--js\|--wasm\|--llvm] <module> [-o out]` | Compile a module to a native binary, LLVM IR object, WebAssembly, or JavaScript |
| `lu check [--wasm] [--json] <module>` | Typecheck, ownership-check, and capability-check without emitting binaries |
| `lu test [--js\|--wasm\|--llvm] [--json] [-j N] [--filter text] [path...]` | Run `test fn` suites in isolated tasks |
| `lu fmt [--check\|--stdout] [path...]` | Format `.lu` source files in place |
| `lu doc [--html] [-o out] <file\|dir\|std/*>` | Generate Markdown or self-contained HTML documentation from `///` comments |
| `lu lint [--json] <file\|dir>` | Run fast AST static lint checks (`L001`–`L006`) |
| `lu watch [--test] [--interval ms] <module> [args...]` | Watch `.lu` and `lu.pkg` files and automatically rebuild & restart on save |
| `lu bench <path>` | Run native `-O2` adaptive microbenchmarks |
| `lu caps <module>` | Audit capabilities and taint flow for limited functions and AI tools |
| `lu pkg init\|add\|replace\|install\|lock\|verify\|audit` | Manage `lu.pkg` dependencies, local `replace` overrides, and `lu.lock` integrity |
| `lu lsp` | Start the JSON-RPC 2.0 Language Server over stdio |

## Lint Rules (`lu lint`)

| Code | Name | What it catches |
| --- | --- | --- |
| `L001` | `duplicate-import` | The same module imported more than once in a file |
| `L002` | `unused-variable` | Local `let`/`var` never referenced (prefix with `_` to silence) |
| `L003` | `unused-mut` | Local `var` never reassigned or mutated (use `let` instead) |
| `L004` | `unreachable-code` | Statement after an unconditional `return`, `break`, or `continue` |
| `L005` | `empty-block` | Empty `if`, `else`, or `for` block |
| `L006` | `shadowed-variable` | Inner local variable shadowing an active outer binding |
