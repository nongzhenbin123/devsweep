# devsweep

English | [简体中文](README_CN.md)

**A blazing-fast, safe, cross-platform CLI & TUI tool written in Rust to find and clean heavy build artifacts (`target/`, `node_modules/`, `.venv/`, `build/`, etc.) across multi-language workspaces.**

## Why `devsweep`?

Developer disks silently fill up with gigabytes of stale `target/`, `node_modules/`, `.venv/`, and `build/` folders across forgotten side projects. Existing cleaners usually target only a single ecosystem or immediately `rm -rf` directories.

`devsweep` focuses on three things:
1. **Multi-language & Marker-Verified**: Never blindly deletes any folder named `build` or `target`. Every match is verified against sibling project markers (e.g. `Cargo.toml`, `package.json`, `pyproject.toml`, `pom.xml`, `*.csproj`, `CMakeLists.txt`).
2. **Safe by Default**: Moves directories to your **OS Trash / Recycle Bin** by default (Windows, macOS, Linux). Permanent deletion requires an explicit `--permanent` flag, and CLI cleaning supports `--dry-run` and interactive confirmation.
3. **Blazing Fast**: Prunes matched artifact subtrees during traversal and computes directory sizes in parallel with `rayon`.

## Supported Ecosystems

| Ecosystem | Artifact Directories | Required Sibling Marker(s) |
| :--- | :--- | :--- |
| **Rust** | `target` | `Cargo.toml` |
| **Node.js** | `node_modules`, `.next`, `.nuxt`, `.svelte-kit`, `.turbo`, `.parcel-cache` | `package.json` |
| **Python** | `.venv`, `venv`, `.pytest_cache`, `.mypy_cache`, `.ruff_cache`, `.tox` | `pyproject.toml`, `requirements.txt`, `setup.py`, `Pipfile` |
| **Java / Kotlin** | `target`, `build`, `.gradle` | `pom.xml`, `build.gradle(.kts)`, `settings.gradle(.kts)` |
| **.NET** | `bin`, `obj` | `*.csproj`, `*.fsproj`, `*.vbproj` |
| **Zig** | `.zig-cache`, `zig-cache`, `zig-out` | `build.zig` |
| **Swift** | `.build` | `Package.swift` |
| **C / C++** | `cmake-build-*`, `build` | `CMakeLists.txt` |

Run `devsweep rules` at any time to inspect the built-in rules.

## Installation

### From source (Cargo)
```bash
git clone https://github.com/<your-username>/devsweep.git
cd devsweep
cargo install --path .
```

### Prebuilt binaries
Push a version tag (e.g. `v0.1.0`) to trigger GitHub Actions in `.github/workflows/release.yml`, which builds single binaries for Linux, macOS (Apple Silicon & Intel), and Windows.

## Usage

### 1. Interactive TUI (default)
```bash
# Scan current directory in interactive TUI
devsweep

# Scan one or more workspaces
devsweep D:\Projects ~/code

# Show only Rust and Node caches >= 100MB that have been idle for 30+ days
devsweep ~/code --lang rust,node --min-size 100MB --older-than 30d
```

**TUI Keybindings**

| Key | Action |
| :--- | :--- |
| `↑` / `↓` or `j` / `k` | Move cursor |
| `Space` | Toggle select current item |
| `a` | Select / deselect all visible items |
| `s` | Cycle sort order (`Size ↓`, `Idle ↓`, `Path ↑`) |
| `/` | Live filter by project, language, or path |
| `d` or `Enter` | Clean selected items (with confirmation modal) |
| `r` | Rescan workspace |
| `q` or `Esc` | Clear filter / Quit |

### 2. Scriptable CLI Mode
```bash
# List artifacts as a formatted table
devsweep scan ~/code --min-size 50MB

# Export machine-readable JSON
devsweep scan ~/code --json

# Dry-run cleanup for projects idle > 60 days
devsweep clean ~/code --older-than 60d --dry-run

# Move matching artifacts to Trash without prompting
devsweep clean ~/code --older-than 60d --yes

# Permanently delete instead of moving to Trash (cannot be undone!)
devsweep clean ~/code --older-than 90d --permanent
```

## Project Structure

```text
src/
├── main.rs      # CLI entry point & table formatting
├── lib.rs       # Library exports for integration testing
├── cli.rs       # Clap subcommands & human-readable size/duration parsers
├── rules.rs     # Multi-language artifact rules with sibling marker verification
├── scanner.rs   # Tree pruning walker + Rayon parallel directory sizing
├── cleaner.rs   # Safe Trash / permanent deletion engine
└── tui.rs       # Ratatui interactive dashboard & confirmation modal
```

## Roadmap

- [ ] Custom rules via `.devsweep.toml` configuration file
- [ ] Live streaming scan progress indicator inside the TUI
- [ ] Exclude / ignore path glob patterns (`--exclude`)
- [ ] Publish to crates.io and Homebrew / Scoop

## License

MIT License — see [LICENSE](LICENSE) for details.
