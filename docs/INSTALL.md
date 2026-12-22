# Installing Lu

Install the `lu` compiler and CLI toolchain (`run`, `build`, `test`, `fmt`, `doc`, `lint`, `bench`, `pkg`, `lsp`) on macOS, Linux, or Windows in under a minute.

## Quick install

Pick your platform and run one command:

### macOS & Linux

```sh
curl -fsSL https://raw.githubusercontent.com/lu-lang-org/lu/main/install.sh | sh
```

### Windows (PowerShell)

```powershell
irm https://raw.githubusercontent.com/lu-lang-org/lu/main/install.ps1 | iex
```

### Homebrew (macOS & Linux)

```sh
brew install lu-lang-org/tap/lu
```

## Verify your installation

Open a new terminal (so `PATH` updates take effect) and run:

```sh
lu --version
# Expected: lu 0.50.0
```

Run your first Lu program:

```sh
echo 'fn main() { print("hello from Lu") }' > hello.lu
lu run hello.lu
```

## Supported platforms & prerequisites

| Platform | Architecture | Release artifact | Runtime requirement for `lu build` / `lu run` |
| --- | --- | --- | --- |
| macOS 13+ | Apple Silicon (`arm64`) | `lu-darwin-arm64.tar.gz` | Xcode Command Line Tools (`xcode-select --install`) |
| macOS 13+ | Intel (`x86_64`) | `lu-darwin-x86_64.tar.gz` | Xcode Command Line Tools (`xcode-select --install`) |
| Linux | `x86_64` | `lu-linux-x86_64.tar.gz` | `cc` (`gcc` or `clang`) + `libc` headers |
| Linux | `arm64` | `lu-linux-arm64.tar.gz` | `cc` (`gcc` or `clang`) + `libc` headers |
| Windows 10/11 | `x86_64` / `arm64` | `lu-windows-x86_64.zip` | Bundled runtime included; optional `gcc`/`clang` for native builds |

### Optional target toolchains

| Target | Command | Optional tool required |
| --- | --- | --- |
| Native C11 (default) | `lu build app.lu` | System C11 compiler (`CC`, default `cc`) |
| Native LLVM IR | `lu build --llvm app.lu` | `clang` (`LU_LLVM_CC`) |
| WebAssembly (`wasm32-wasip1`) | `lu build --wasm app.lu` | `clang` + WASI sysroot (`LU_WASM_CC`, `LU_WASI_SYSROOT`), `wasmtime` or `node` for `lu run --wasm` |
| JavaScript (browser / Node) | `lu build --js app.lu` | `node` for `lu run --js` |

## Installer options

### Pin a specific version

**macOS / Linux:**

```sh
curl -fsSL https://raw.githubusercontent.com/lu-lang-org/lu/main/install.sh | sh -s -- --version v0.50.0
```

**Windows (PowerShell):**

```powershell
$env:LU_VERSION = "v0.50.0"
irm https://raw.githubusercontent.com/lu-lang-org/lu/main/install.ps1 | iex
```

### Custom install directory

By default, Lu installs to `~/.lu/bin` (macOS/Linux) or `%USERPROFILE%\.lu\bin` (Windows).

**macOS / Linux:**

```sh
curl -fsSL https://raw.githubusercontent.com/lu-lang-org/lu/main/install.sh | sh -s -- --prefix /usr/local
```

**Windows (PowerShell):**

```powershell
$env:LU_PREFIX = "C:\tools\lu"
irm https://raw.githubusercontent.com/lu-lang-org/lu/main/install.ps1 | iex
```

> Both installers automatically download `checksums.txt` from the GitHub Release and verify the archive's **SHA-256** hash before installing.

## PATH configuration

If `lu` is not found after installing, add the binary directory to your shell profile:

| Shell | Command |
| --- | --- |
| **zsh** (macOS default) | `echo 'export PATH="$HOME/.lu/bin:$PATH"' >> ~/.zshrc && source ~/.zshrc` |
| **bash** (Linux default) | `echo 'export PATH="$HOME/.lu/bin:$PATH"' >> ~/.bashrc && source ~/.bashrc` |
| **fish** | `fish_add_path ~/.lu/bin` |
| **Windows PowerShell** | Handled automatically by `install.ps1` (restart your terminal) |

## Build from source

Lu is self-hosted and ships a fixed-point C11 bootstrap seed (`bootstrap/lu.c`), so building from source requires **only a C11 compiler** (no Rust or other toolchain needed):

```sh
git clone https://github.com/lu-lang-org/lu.git
cd lu
./install.sh --from-source
```

Or compile the binary directly:

```sh
cc -std=gnu11 -O2 -pthread -w bootstrap/lu.c -lm -o lu
./lu --version
```

## Editor setup (VS Code)

The official VS Code extension lives in [`editors/vscode/`](../editors/vscode/) and connects directly to `lu lsp` for diagnostics, hover, go-to-definition, and `lu fmt` formatting:

```sh
cd editors/vscode
npm install && npm run build
```

Make sure `lu` is on your `PATH` so the extension can launch `lu lsp`.

## Updating & uninstalling

- **Update (macOS / Linux / Windows):** re-run the quick install command above (or `brew upgrade lu` for Homebrew).
- **Uninstall (macOS / Linux):** `rm -rf ~/.lu` (or `rm -f /usr/local/bin/lu` if installed with `--prefix /usr/local`).
- **Uninstall (Windows PowerShell):** `Remove-Item -Recurse -Force "$env:USERPROFILE\.lu"` and remove `%USERPROFILE%\.lu\bin` from your User `PATH`.
- **Uninstall (Homebrew):** `brew uninstall lu`.

## Troubleshooting

| Symptom | Cause | Fix |
| --- | --- | --- |
| `lu: command not found` | `~/.lu/bin` is not in `PATH` | Follow [PATH configuration](#path-configuration) and open a new terminal |
| `lu run` fails with `cc: command not found` | No C compiler installed | macOS: `xcode-select --install`; Debian/Ubuntu: `sudo apt install build-essential` |
| Installer cannot reach GitHub Releases | Offline / air-gapped environment | Clone the repo and run `./install.sh --from-source` |
| macOS Gatekeeper warning on downloaded binary | Unsigned binary from quarantine | Run `xattr -d com.apple.quarantine ~/.lu/bin/lu` or install with `--from-source` |

## Verification checklist

- [ ] `lu --version` prints the installed version
- [ ] `lu run hello.lu` compiles and runs a program
- [ ] `lu doc std/http` prints documentation for `std/http`
- [ ] `lu lint hello.lu` exits cleanly with code `0`

## Next steps

- Read the language specification in [`SPEC.md`](../SPEC.md).
- Explore runnable examples in [`examples/`](../examples/).
- Create a new project with `lu pkg init my-app`.
