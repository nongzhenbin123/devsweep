# devsweep

[English](README.md) | 简体中文

**一个用 Rust 编写的高性能、默认安全、跨平台多语言开发缓存清理 CLI & TUI 工具。**

轻松扫描并清理散落在硬盘各处的 `target/`、`node_modules/`、`.venv/`、`build/` 等巨型构建产物，一键释放数十 GB 空间。

## 为什么做 `devsweep`？

开发者的硬盘总会被旧项目的 `target/`（Rust 编译产物动辄几 GB）、`node_modules/`、`.venv/`、`build/` 悄悄占满。现有工具要么只支持单一语言，要么默认直接永久删除，风险较高。

`devsweep` 的三大核心设计：
1. **多语言项目指纹校验（防误删）**：绝不盲目按文件夹名删除。每个命中目录都必须通过**同级项目指纹文件校验**（例如 Rust `target` 必须同级存在 `Cargo.toml`，Maven `target` 必须存在 `pom.xml`，CMake `build` 必须存在 `CMakeLists.txt`）。
2. **默认安全：回收站优先**：默认通过系统回收站 / Trash 移除（支持 Windows / macOS / Linux），误删可一键还原；仅在显式指定 `--permanent` 时才永久删除，CLI 模式内置 `--dry-run` 演练与二次确认。
3. **极速并发扫描**：遍历目录时对已命中的依赖/构建树直接剪枝，不递归钻入嵌套依赖；再通过 `rayon` 线程池并发统计体积与项目闲置天数。

## 支持的语言与生态

| 语言 / 生态 | 识别的产物目录 | 必须存在的同级项目指纹 |
| :--- | :--- | :--- |
| **Rust** | `target` | `Cargo.toml` |
| **Node.js** | `node_modules`, `.next`, `.nuxt`, `.svelte-kit`, `.turbo`, `.parcel-cache` | `package.json` |
| **Python** | `.venv`, `venv`, `.pytest_cache`, `.mypy_cache`, `.ruff_cache`, `.tox` | `pyproject.toml`, `requirements.txt`, `setup.py`, `Pipfile` |
| **Java / Kotlin** | `target`, `build`, `.gradle` | `pom.xml`, `build.gradle(.kts)`, `settings.gradle(.kts)` |
| **.NET** | `bin`, `obj` | `*.csproj`, `*.fsproj`, `*.vbproj` |
| **Zig** | `.zig-cache`, `zig-cache`, `zig-out` | `build.zig` |
| **Swift** | `.build` | `Package.swift` |
| **C / C++** | `cmake-build-*`, `build` | `CMakeLists.txt` |

随时运行 `devsweep rules` 查看所有内置规则。

## 快速安装

### 从源码编译安装
```bash
git clone https://github.com/<你的用户名>/devsweep.git
cd devsweep
cargo install --path .
```

### GitHub Releases 预编译单文件
仓库已内置 `.github/workflows/release.yml`：只需打 tag（如 `git tag v0.1.0 && git push --tags`），GitHub Actions 会自动编译 Windows / macOS / Linux 跨平台单二进制并上传到 Releases。

## 使用方法

### 1. 交互式 TUI 模式（默认）
```bash
# 扫描当前目录并进入交互式界面
devsweep

# 扫描指定目录（支持多个路径）
devsweep D:\AntigravityWorkspace D:\Projects

# 只看 30 天未动、且大于 100MB 的 Rust 和 Node 项目缓存
devsweep D:\Projects --lang rust,node --min-size 100MB --older-than 30d
```

**TUI 快捷键**

| 按键 | 功能 |
| :--- | :--- |
| `↑` / `↓` 或 `j` / `k` | 上下移动光标 |
| `Space` | 勾选 / 取消当前目录 |
| `a` | 全选 / 取消全选当前列表 |
| `s` | 切换排序方式（体积降序 / 闲置天数降序 / 路径升序） |
| `/` | 实时关键字过滤（匹配项目名、语言、路径） |
| `d` 或 `Enter` | 清理已勾选项（弹出二次确认框） |
| `r` | 重新扫描 |
| `q` 或 `Esc` | 清除过滤 / 退出 |

### 2. 非交互式 CLI 模式（适合脚本与定时任务）
```bash
# 终端表格列出扫描结果
devsweep scan D:\Projects --min-size 50MB

# 输出 JSON 供其他脚本处理
devsweep scan D:\Projects --json

# 预览清理 60 天未动的项目缓存（不删任何文件）
devsweep clean D:\Projects --older-than 60d --dry-run

# 直接将匹配目录移入回收站（跳过确认）
devsweep clean D:\Projects --older-than 60d --yes

# 永久删除（不可恢复，谨慎使用）
devsweep clean D:\Projects --older-than 90d --permanent
```

## 开源许可

MIT License — 详见 [LICENSE](LICENSE)。
