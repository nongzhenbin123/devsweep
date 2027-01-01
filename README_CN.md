# devsweep

[English](README.md) | 简体中文

**一个用 Rust 编写的高性能、安全优先、跨平台多语言开发缓存清理 CLI & TUI 工具。**

轻松扫描并安全清理散落在硬盘各处的 `target/`、`node_modules/`、`.venv/` 等构建产物，不再担心误删用户文件或卡死界面。

## 核心安全与架构设计

1. **靠项目标记识别，绝不只看目录名**：
   - `target/`：必须同级存在 `Cargo.toml` 或 `pom.xml`。
   - `node_modules/`：必须同级存在 `package.json`；若项目目录及所属 workspace 根目录均无 lockfile，则标记为谨慎项（`[!]`）。
   - `.venv/` / `venv/`：必须**目录内部**存在 `pyvenv.cfg`。
   - `dist/`、`build/`：标记为谨慎项（`[!]`），**默认不参与全选或默认 CLI 清理**（防止误删手写或已提交产物）。
2. **多层防误删护栏**：
   - **保护名单（「永不清理此项目」）**：图形界面右键加入保护名单后持久化保存，扫描、命令行清理及删除前复检全链路遵守，可在界面中随时查看与移除。
   - 不跟随软链接和 Windows NTFS Junction / Reparse Point。
   - 默认不进入用户主目录下的应用目录（如 `.cursor`、`.vscode-server`、`.antigravity`、`.nvm`、`AppData` 等，避免误碰已安装工具；确需扫描时可加 `--include-home-app-dirs`）。
   - 产物目录内部任意深度存在 **`.git`（目录或文件）** 或含有 **Git 已跟踪文件**（`git ls-files`）时直接跳过并说明原因。
   - 删除前再次复检项目标记、软链/Junction、内部 `.git` 与 Git 跟踪状态。
   - 直接使用 `walkdir` 遍历，避开 `ignore` crate 默认遵守 `.gitignore` 和跳过隐藏目录导致漏扫 `target/`、`node_modules/`、`.venv/` 的坑。
3. **明确区分“移入回收站”与“永久释放”**：
   - 默认移入系统回收站 / Trash，并在界面和输出中明确提示：**清空回收站前磁盘占用不会减少**。
   - Windows 上通过 `trash >= 5.4.2` 调用 `ITransferSource::RecycleItem`（而非无法回收时会永久删除或阻塞弹窗的 `IFileOperation::DeleteItem`）；当目录超出回收站容量或驱动器不支持回收站时，会保留原目录并返回错误原因。
   - 永久删除需显式触发（`--permanent` 或 TUI 中按 `Shift+D`），且必须输入 `DELETE` 二次确认。
4. **后台线程流式扫描与清理，绝不卡界面**：
   - 启动即渲染 TUI，扫描在后台线程进行并通过 channel 逐条推送结果；大型 `node_modules/` 清理同样在后台线程执行并实时汇报进度。
5. **“最后活跃时间”只看源码与 Git 提交**：
   - 综合最近一次 `git log` 提交时间与完整源码树修改时间（不设深度和采样上限），绝不使用构建产物目录自身的修改时间；无法确定时保守按“最近活跃（`0d`）”处理。

## 支持的语言与生态

| 语言 / 生态 | 识别的产物目录 | 必须满足的项目标记 | 风险级别 |
| :--- | :--- | :--- | :--- |
| **Rust** | `target` | 同级 `Cargo.toml` | 安全 |
| **Node.js** | `node_modules`, `.next`, `.nuxt`, `.svelte-kit`, `.turbo`, `.parcel-cache` | 同级 `package.json` | 安全 |
| **Node.js** | `dist`, `build` | 同级 `package.json` | 谨慎（`[!]`，默认不选） |
| **Python** | `.venv`, `venv` | 内部含 `pyvenv.cfg` | 安全 |
| **Python** | `.pytest_cache`, `.mypy_cache`, `.ruff_cache`, `.tox` | 同级 Python 项目配置 | 安全 |
| **Java / Kotlin** | `target` / `.gradle` | 同级 `pom.xml` / Gradle 文件 | 安全 |
| **Java / Kotlin** | `build` | 同级 Gradle 文件 | 谨慎（`[!]`，默认不选） |
| **.NET** | `bin`, `obj` | 同级 `*.csproj` / `*.fsproj` / `*.vbproj` | 安全 |
| **Zig** | `.zig-cache`, `zig-cache`, `zig-out` | 同级 `build.zig` | 安全 |
| **Swift** | `.build` | 同级 `Package.swift` | 安全 |
| **C / C++** | `cmake-build-*`, `build` | 同级 `CMakeLists.txt` | 谨慎（`[!]`，默认不选） |

随时运行 `devsweep rules` 查看所有内置规则。

## 快速安装

### 从源码编译安装
```bash
git clone https://github.com/nongzhenbin123/devsweep.git
cd devsweep
cargo install --path .

# 编译桌面图形版（devsweep-gui.exe）
cargo build --release --features gui --bin devsweep-gui
```

### 预编译单文件
可前往 [GitHub Releases](https://github.com/nongzhenbin123/devsweep/releases) 下载 Windows / macOS / Linux 命令行预编译包，以及可直接双击运行的 **Windows 中文图形版**（`devsweep-gui-windows-x86_64.exe`，不弹黑框，默认不勾选，仅移入回收站）。

## 使用方法

### 1. 非阻塞交互式 TUI 模式（默认）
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
| `a` | 全选 / 取消全选所有**安全项**（谨慎项 `[!]` 不自动勾选） |
| `s` | 切换排序方式（体积降序 / 闲置天数降序 / 路径升序） |
| `/` | 实时关键字过滤（匹配项目名、语言、路径） |
| `d` 或 `Enter` | 将已勾选项移入回收站（带确认弹窗） |
| `D`（Shift+D） | 永久删除已勾选项（需输入 `DELETE` 二次确认） |
| `r` | 后台重新扫描 |
| `q` 或 `Esc` | 清除过滤 / 退出 |

### 2. 非交互式 CLI 模式
```bash
# 终端表格列出扫描结果
devsweep scan D:\Projects --min-size 50MB

# 输出 JSON 供脚本处理
devsweep scan D:\Projects --json

# 预览清理 60 天未动的项目缓存（不删任何文件）
devsweep clean D:\Projects --older-than 60d --dry-run

# 将安全项移入回收站（跳过确认）
devsweep clean D:\Projects --older-than 60d --yes

# 包含 dist/build 等谨慎项演练
devsweep clean D:\Projects --older-than 60d --include-caution --dry-run

# 永久删除并立即释放空间（不可恢复，谨慎使用）
devsweep clean D:\Projects --older-than 90d --permanent
```

## 开源许可

MIT License — 详见 [LICENSE](LICENSE)。
