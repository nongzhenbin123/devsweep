# devsweep

English | [简体中文](README_CN.md)

**A fast, safe, cross-platform CLI & TUI tool written in Rust to find and clean heavy build artifacts (`target/`, `node_modules/`, `.venv/`, etc.) across multi-language workspaces.**

## Key Design Principles

1. **Project-Marker Verification (Never Name-Only)**:
   - `target/` is only matched when a sibling `Cargo.toml` or `pom.xml` exists.
   - `node_modules/` is only matched when a sibling `package.json` exists.
   - `.venv/` / `venv/` is only matched when `pyvenv.cfg` exists **inside** the directory.
   - `dist/` and `build/` are marked as **Caution (`[!]`)** and are **never bulk-selected** by default (`a` in TUI and `devsweep clean` skip them unless explicitly selected or `--include-caution` is passed).
2. **Defense in Depth Before Deletion**:
   - Never follows symlinks or Windows NTFS junctions / reparse points.
   - Skips any directory containing **Git-tracked files** (verified via `git ls-files`).
   - Re-verifies markers, symlink/junction status, and Git tracking right before deleting.
   - Traverses with `walkdir` directly (never silently hides `.venv/` or `.gitignore`-d build folders).
3. **Honest Trash vs. Permanent Delete**:
   - **Move to Trash (default)** does *not* free disk space until you empty the Trash / Recycle Bin. Both CLI and TUI strictly separate **Moved to Trash** from **Permanently Freed**.
   - On Windows, uses `IFileOperation` to avoid silently falling back to permanent deletion when a directory exceeds Recycle Bin capacity.
   - **Permanent Delete** requires explicit opt-in (`--permanent` or `D` in TUI) and typing `DELETE` to confirm.
4. **Non-Blocking Streaming TUI**:
   - Scanning and deletion run in background threads, streaming results to `ratatui` over channels so the UI stays responsive even on large workspaces or huge `node_modules/`.
5. **Accurate Project Activity Age**:
   - Idle age is computed from **source files and the latest Git commit**, never from build directory timestamps.

## Supported Ecosystems

| Ecosystem | Artifact Directories | Required Marker(s) | Risk |
| :--- | :--- | :--- | :--- |
| **Rust** | `target` | Sibling `Cargo.toml` | Safe |
| **Node.js** | `node_modules`, `.next`, `.nuxt`, `.svelte-kit`, `.turbo`, `.parcel-cache` | Sibling `package.json` | Safe |
| **Node.js** | `dist`, `build` | Sibling `package.json` | Caution (`[!]`) |
| **Python** | `.venv`, `venv` | Inside `pyvenv.cfg` | Safe |
| **Python** | `.pytest_cache`, `.mypy_cache`, `.ruff_cache`, `.tox` | Sibling Python project config | Safe |
| **Java / Kotlin** | `target` / `.gradle` | Sibling `pom.xml` / Gradle files | Safe |
| **Java / Kotlin** | `build` | Sibling Gradle files | Caution (`[!]`) |
| **.NET** | `bin`, `obj` | Sibling `*.csproj` / `*.fsproj` / `*.vbproj` | Safe |
| **Zig** | `.zig-cache`, `zig-cache`, `zig-out` | Sibling `build.zig` | Safe |
| **Swift** | `.build` | Sibling `Package.swift` | Safe |
| **C / C++** | `cmake-build-*`, `build` | Sibling `CMakeLists.txt` | Caution (`[!]`) |

Run `devsweep rules` at any time to inspect the full built-in rule table.

## Installation

### From source (Cargo)
```bash
git clone https://github.com/nongzhenbin123/devsweep.git
cd devsweep
cargo install --path .
```

### Prebuilt binaries
Download single-file binaries for Linux, macOS (Apple Silicon & Intel), and Windows from [GitHub Releases](https://github.com/nongzhenbin123/devsweep/releases).

## Usage

### 1. Non-Blocking Interactive TUI (default)
```bash
# Scan current directory in interactive TUI
devsweep

# Scan one or more workspaces
devsweep D:\Projects ~/code

# Show only Rust and Node caches >= 100MB from projects idle for 30+ days
devsweep ~/code --lang rust,node --min-size 100MB --older-than 30d
```

**TUI Keybindings**

| Key | Action |
| :--- | :--- |
| `↑` / `↓` or `j` / `k` | Move cursor |
| `Space` | Toggle select current item |
| `a` | Toggle select all **safe** visible items (leaves `[!]` caution items unchecked) |
| `s` | Cycle sort order (`Size ↓`, `Idle ↓`, `Path ↑`) |
| `/` | Live filter by project, language, or path |
| `d` or `Enter` | Move selected items to Trash (with confirmation modal) |
| `D` (Shift+D) | Permanently delete selected items (requires typing `DELETE`) |
| `r` | Rescan workspace in background |
| `q` or `Esc` | Clear filter / Quit |

### 2. Scriptable CLI Mode
```bash
# List artifacts as a formatted table
devsweep scan ~/code --min-size 50MB

# Export machine-readable JSON
devsweep scan ~/code --json

# Dry-run cleanup for projects idle > 60 days (never touches disk)
devsweep clean ~/code --older-than 60d --dry-run

# Move safe artifacts to Trash without prompting
devsweep clean ~/code --older-than 60d --yes

# Also include caution directories (dist/, build/)
devsweep clean ~/code --older-than 60d --include-caution --dry-run

# Permanently delete instead of moving to Trash (cannot be undone!)
devsweep clean ~/code --older-than 90d --permanent
```

## Project Structure

```text
src/
├── main.rs      # CLI entry point & table formatting
├── lib.rs       # Library exports for integration testing
├── cli.rs       # Clap subcommands & human-readable size/duration parsers
├── rules.rs     # Multi-language artifact rules with sibling/inside markers & risk levels
├── safety.rs    # Symlink/Windows junction detection & Git tracked-file/commit checks
├── scanner.rs   # Non-blocking streaming walkdir scanner & source-based activity age
├── cleaner.rs   # Pre-delete re-validation, safe Trash & permanent deletion engine
└── tui.rs       # Ratatui streaming dashboard & confirmation modals
```

## License

MIT License — see [LICENSE](LICENSE) for details.
