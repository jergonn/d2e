<p align="center">
  <img src="apps/desktop/app-icon.png" width="96" alt="3D2Everything 应用图标">
</p>

<h1 align="center">3D2Everything</h1>

<p align="center"><strong>本地优先的 Windows 三维建模与装配工作台，为 DeepSeek Harness 而建。</strong></p>

<p align="center">
  <strong>简体中文</strong> · <a href="README.md">English</a>
</p>

<p align="center">
  <a href="https://github.com/jergonn/d2e/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/jergonn/d2e/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="https://github.com/jergonn/d2e/releases/latest"><img alt="最新版本" src="https://img.shields.io/github/v/release/jergonn/d2e?display_name=tag&sort=semver"></a>
  <a href="LICENSE"><img alt="许可证：Apache 2.0" src="https://img.shields.io/badge/License-Apache%202.0-blue.svg"></a>
  <a href="https://github.com/jergonn/dsh-d2e-plugin"><img alt="DSH 插件" src="https://img.shields.io/badge/DSH%20plugin-dsh--d2e--plugin-4c6ef5"></a>
  <img alt="Windows x64" src="https://img.shields.io/badge/Windows-x64-0078D6?logo=windows&logoColor=white">
  <img alt="Tauri 2" src="https://img.shields.io/badge/Tauri-2-24C8DB?logo=tauri&logoColor=white">
</p>

3D2Everything（`d2e`）是一个本地优先的 Windows 桌面工作台，用来处理零件、装配体、Sculta 几何和 STL/3MF 导出。**DeepSeek Harness（DSH）负责对话、模型选择和模型凭据。** d2e 是确定性的建模与装配应用，DSH 通过独立的 [dsh-d2e-plugin](https://github.com/jergonn/dsh-d2e-plugin) 驱动它。

d2e 内部没有聊天面板、模型提供商设置或 API Key。

<p align="center">
  <img src="docs/assets/d2e-race-car-assembly.png" width="900" alt="3D2Everything 展示包含 30 个实例、带真实 Sculta 几何的旋风冲锋赛车装配体">
</p>

## 目录

- [功能](#功能)
- [下载与安装](#下载与安装)
- [连接 DeepSeek Harness](#连接-deepseek-harness)
- [截图](#截图)
- [从源码构建](#从源码构建)
- [自动发布](#自动发布)
- [工作原理](#工作原理)
- [项目数据](#项目数据)
- [仓库结构](#仓库结构)
- [常用命令](#常用命令)
- [已知限制](#已知限制)
- [许可证与第三方声明](#许可证与第三方声明)
- [文档](#文档)

## 功能

- **纯文件项目。** 每个项目是当前项目根目录（默认 `<Documents>\3D2Everything`，可改为任意绝对路径）下的一个文件夹。`project.json`、`parts/<part>/part.json`、`assemblies/<name>.assembly.json`、`geometry/`、`drawings/`、`exports/` 和 `history/` 都是原子写入的普通文件，保持可编辑、可检查、易备份。
- **零件与锚点。** 零件带有预定义锚点，例如 `top`、`bottom`、`axis-x`、`axis-z` 和点锚点 `origin` / 中心点，也支持零件专属锚点。没有配方的零件显示占位符。
- **手动与程序化装配。** 装配体保存已放置的实例，以及 `faceCoincident`、`coaxial` 或 `pointCoincident` 锚点约束。纯 Rust 求解器计算变换，冲突时拒绝保存。实例可在工作台或 DSH 工具中增删、移动、旋转、固定/取消固定和添加约束。
- **真实 Sculta 几何与一键导出。** 零件保存的 `model.sculta` 配方由随应用附带的 Sculta 进程求值为真实 GLB，并加载到 Three.js 视口，成功结果必须是单个闭合实体。**文件 → 导出项目或零件…** 会打开导出对话框：可选择导出单个零件或整个项目，并勾选 STEP / GLB / STL / 3MF，或导出 **四视图机械参考工程图**（PDF / SVG / DXF）。对话框的 **导出位置** 可选择任意绝对路径文件夹（按项目记住），或恢复为默认的项目 `exports/` 目录。导出项目会生成一个交付 ZIP，包含逐零件文件、适用的装配 STEP/GLB，以及带正/右/俯/等轴测线框、总体尺寸和标题栏的装配四视图工程图。该图纸是参考级工程图，不含完整公差、形位公差和 BOM，不能直接代替生产用图。建模面板也支持单件导出。
- **STEP 是参考几何，不是原生 CAD 特征历史。** 应用只提供 STEP、GLB、STL、3MF。STEP 为 AP214、毫米单位，带装配层级、实例位置和基础颜色样式，但几何是多面体 B-Rep。导入 SolidWorks / UG 后可用于查看、测量、定位和边界参考，不能像原生草图、特征或光滑曲面那样直接编辑；导出对话框会明确说明这一点。需要按特征编辑时，应在目标 CAD 中重新建模，或修改 3D2Everything 原生工程。
- **工作台界面。** 包含三维视口、模型校验、属性、Sculta 编辑器、装配编辑器、插件描述、项目文件浏览器、撤销/重做历史和外观/视口偏好。IDE 风格的 **新建项目** 对话框提供可搜索模板（空白项目 / 示例装配）、项目名称、可编辑的保存位置、原生文件夹选择器和实时创建路径预览；示例项目创建后可直接打开 `底盘总成` 装配体。项目文件树支持右键菜单：新建零件/装配体/文件夹，重命名或删除零件、装配体及普通文件/文件夹，在文件资源管理器中打开所在文件夹，复制完整路径以及刷新。
- **DeepSeek Harness 桥接。** 独立的 [dsh-d2e-plugin](https://github.com/jergonn/dsh-d2e-plugin) 提供 16 个 `d2e_*` 工具，并在 DSH 模式选择器后增加紧凑的 **3D2Everything** 控件。它按对话显式启用：启用并绑定项目之前，工具不会执行。绑定按 DSH Session id 保存，子智能体继承绑定，每次读取状态或修改都会携带绑定的 `projectId`。插件每两秒发送一次心跳，驱动 d2e 的 **DSH 在线 / DSH 离线** 实时状态。
- **不内嵌 AI。** 之前的聊天和提供商界面已经移除。模型选择、凭据和对话全部留在 DSH 中。

## 下载与安装

从 [GitHub Releases](https://github.com/jergonn/d2e/releases/latest) 安装最新版本：

- `3D2Everything_<version>_x64-setup.exe`：按当前用户安装，默认位置不需要管理员权限。
- `3D2Everything-windows-x64-portable.zip`：便携文件夹，包含 `d2e-desktop.exe`、WebView2 加载器、随附的 Sculta 资源和许可证文件。

系统要求：

- Windows 10 或 Windows 11，x64。
- [WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/)（Windows 11 和当前 Windows 10 通常已预装）。
- 打包后的应用不需要安装 Node.js、Rust 或 Sculta。

安装程序和可执行文件目前**没有代码签名**，Windows SmartScreen 可能弹出警告。只支持 x64 Windows。

## 连接 DeepSeek Harness

DSH 桥接插件位于独立仓库：**[jergonn/dsh-d2e-plugin](https://github.com/jergonn/dsh-d2e-plugin)**。它是一个适用于 DSH 0.4.x 的 Host + Client 插件；d2e 内部不配置模型或 API Key。

1. 克隆插件，然后在 DSH 中打开 **插件（Plugins）→ 添加插件**，选择本地插件目录。它的 Host 入口 id 是 `d2e-dsh`。
2. 启动 3D2Everything。它在 `127.0.0.1` 上暴露经过认证的 API，并把地址和本次启动的令牌写入 `%APPDATA%\com.threed2everything.desktop\d2e-automation.json`。
3. 在 DSH 对话中点击模式选择器后的 **3D2Everything** 控件，选择项目并点击 **启用并绑定**。
4. 用自然语言让 DSH 建模或装配。DSH 决定工具调用顺序，d2e 针对已绑定项目校验并保存每次修改。

在对话启用之前，所有 `d2e_*` 调用都会返回 `d2e_not_enabled`。绑定按 DSH Session 保存，不会根据 DSH Workspace 文件夹推断。不存在“当前项目”兜底，也没有让模型切换项目的工具。

## 截图

<table>
  <tr>
    <td width="50%"><img src="docs/assets/d2e-new-project-dialog.png" alt="带可搜索模板的新建项目对话框"></td>
    <td width="50%"><img src="docs/assets/dsh-e2e-connected.png" alt="通过 DSH 生成、在 3D2Everything 工作台中显示的零件"></td>
  </tr>
  <tr>
    <td align="center">带可搜索模板的新建项目对话框</td>
    <td align="center">通过 DSH 生成、拥有真实 Sculta 几何的零件</td>
  </tr>
</table>

## 从源码构建

### 前置条件

- **Rust stable（MSVC 工具链）**，通过 `rustup` 安装，并安装 **Visual Studio Build Tools** 和 **使用 C++ 的桌面开发** 工作负载（MSVC v143 与 Windows 10/11 SDK）。这是标准的 [Tauri v2 Windows 前置条件](https://v2.tauri.app/start/prerequisites/)。
- **Node.js ≥ 22.12** 和 **pnpm 10**。本仓库通过 `packageManager` 固定 `pnpm@10.34.5`。
- 运行应用需要 **WebView2 Runtime**。
- 首次构建需要网络，用于下载 pnpm 和 Cargo 依赖，以及 Tauri CLI 下载的 NSIS 工具。

Sculta 已随应用放在 `apps/desktop/src-tauri/resources/` 中，并附带许可证和声明，无需单独安装。

### 开发

```powershell
pnpm install
pnpm desktop:dev
```

`pnpm dev` 只启动 <http://localhost:1420> 上的 Vite 开发服务器。普通浏览器没有 Tauri 运行时；真实应用请使用 `pnpm desktop:dev`。

### 测试

```powershell
pnpm build
cargo test --workspace
```

在全新检出的仓库中，请先构建前端再运行 `cargo test`：桌面宿主程序的 Tauri 构建脚本需要 `apps/desktop/dist`。

### 构建发布包

```powershell
pnpm desktop:build
```

产物位于根目录的 `target/` 下：

| 产物 | 位置 |
| --- | --- |
| 桌面可执行文件 | `target/release/d2e-desktop.exe` |
| NSIS 安装程序 | `target/release/bundle/nsis/3D2Everything_<version>_x64-setup.exe` |

手动制作便携文件夹时，请把 `d2e-desktop.exe`、`WebView2Loader.dll`（如果生成）和 `target/release/resources/` 复制到同一目录下。发布工作流会自动完成这一步。

## 自动发布

发布由 GitHub Actions 在 Windows 上构建，不需要手动上传任何文件。

- **CI** — [.github/workflows/ci.yml](.github/workflows/ci.yml) 在推送 `main`、Pull Request 和手动触发时运行前端构建和 `cargo test --workspace`。
- **Release** — [.github/workflows/release.yml](.github/workflows/release.yml) 在推送任意 `v*` 标签时运行。它会先构建和测试，再生成 NSIS 安装程序和便携 ZIP，最后创建或更新该标签的 GitHub Release，并把两个文件附加上去。

发布一个版本：

1. 更新 `package.json`、`apps/desktop/package.json`、`Cargo.toml` 和 `apps/desktop/src-tauri/tauri.conf.json` 中的版本号。
2. 本地检查通过后提交修改，并创建匹配的标签：

   ```powershell
   git tag v0.1.0
   git push origin v0.1.0
   ```

3. 打开仓库的 [Actions](https://github.com/jergonn/d2e/actions) 页面。**Release** 会构建产物并附加到 [Releases](https://github.com/jergonn/d2e/releases)。工作流会在构建前校验标签与 `tauri.conf.json` 的版本是否一致。

如需重新构建已有标签，手动运行 **Release** 工作流并填入那个标签即可。产物目前没有代码签名，以后可以在工作流里加入签名。

## 工作原理

```mermaid
flowchart LR
    DSH["DeepSeek Harness<br/>对话 · 模型 · 凭据"]
    Plugin["dsh-d2e-plugin<br/>Host 插件 + 输入框控件"]
    App["3D2Everything 桌面应用<br/>Tauri 2 · Rust · React"]
    Files[("项目文件夹<br/>JSON · GLB · STL / 3MF")]

    DSH -->|"16 个 d2e_* 工具"| Plugin
    Plugin -->|"经认证的 127.0.0.1 API"| App
    App --> Files
```

- d2e 在随机的 `127.0.0.1` 端口上启动仅限回环的自动化服务器。它把端口和本次启动的 Bearer 令牌写入 `%APPDATA%\com.threed2everything.desktop\d2e-automation.json`。可用 `D2E_CONTROL_FILE` 覆盖路径，用 `D2E_AUTOMATION_PORT` 固定端口。
- DSH 插件每次调用都会读取这个发现文件。已绑定的 Session 会发送明确的 `projectId`；没有启用绑定的对话会在发出任何 HTTP 请求之前被 Host 插件以 `d2e_not_enabled` 拦截。
- d2e 串行执行自动化操作，并从目标选择到写入及回读整个过程持有工作区锁，因此在工作台切换项目不会把一次修改重定向到别处。异步几何任务会固定目标，若期间界面切换了项目就拒绝提交。
- 所有修改都经过与手动工作台相同的校验和项目操作。自动化 API 不提供任意 shell、文件系统或外部网络能力。
- 重启任一应用都不需要重新配置插件。先启动 d2e，再在 DSH 中启用并绑定项目。

完整路由、请求体和错误格式见 [docs/dsh-integration.md](docs/dsh-integration.md)。

## 项目数据

- **项目根目录** — 默认是 `<Documents>\3D2Everything`。在 **新建项目** 对话框里可以直接输入任意绝对路径，或点 **浏览…** 选择文件夹；所选位置会写入应用数据目录下的 `projects-root.json`，下次启动继续使用。`D2E_PROJECTS_ROOT` 的优先级最高。在另一个文件夹里创建项目会把当前项目根目录切换到该位置，原位置的文件和项目不会被移动或删除（点资源管理器“根目录”旁的 **更改** 即可重新打开之前的位置）。每个包含有效 `project.json` 的直接子文件夹是一个项目，文件夹名就是项目 id。项目包含 `project.json`、`parts/<part>/part.json`、`assemblies/<assembly>.assembly.json`，以及 `geometry/`、`drawings/`、`exports/` 和 `history/`。
- **应用状态** — 位于 `%APPDATA%\com.threed2everything.desktop`：`session.json`（当前项目 id）、`projects-root.json`（上次选择的项目根目录）、`d2e-automation.json`（回环端口和本次启动令牌）、按根目录隔离的 `history/` 撤销/重做状态，以及旧版迁移备份。DSH 桥接的绑定保存在 DSH 中，不在 d2e 中。
- **已移除的 AI 数据** — 早期版本在 `ai-settings.json` 中保存提供商设置和密钥。启动时会尽力删除密钥文件；d2e 现在没有模型配置、API Key 或聊天历史。DSH 保留自己的凭据和对话。
- **工作台偏好** — WebView `localStorage` 中的 `3d2everything.workbench.settings.v1`；每个项目上次选择的导出文件夹保存在 `3d2everything.export.destination.v1:<projectId>`。

发现文件包含本次启动的 Bearer 令牌，不应分享。该 API 仅限本机，不是远程控制服务。

## 仓库结构

```text
.github/workflows/            CI 与由标签触发的 Release 自动化
apps/desktop/                 Tauri 桌面宿主 + React 工作台
  src/                        React + TypeScript 工作台
  src-tauri/src/              Tauri 命令、状态、Sculta 桥接和 automation.rs 回环 API
crates/d2e-core/              领域模型、求解器、纯文件项目、历史记录、几何流水线
crates/d2e-sculta/            Sculta 适配器
crates/d2e-plugin-api/        编译进应用的展示型插件边界
plugins/d2e-plugin-demo/      编译进应用的示例插件描述
docs/                         架构、约定和 DSH 集成
fixtures/                     示例 Sculta 夹具
apps/desktop/src-tauri/resources/  随应用附带的 Sculta 可执行文件和声明
```

可执行的 DSH 桥接插件不属于这个仓库；它在 [jergonn/dsh-d2e-plugin](https://github.com/jergonn/dsh-d2e-plugin) 独立维护。

## 常用命令

| 命令 | 用途 |
| --- | --- |
| `pnpm install` | 安装工作区依赖 |
| `pnpm desktop:dev` | 以开发模式运行桌面应用（Vite + Tauri） |
| `pnpm dev` | 只启动 Vite 开发服务器，用于浏览器界面调试 |
| `pnpm typecheck` | TypeScript 类型检查 |
| `pnpm build` | 类型检查并构建前端到 `apps/desktop/dist` |
| `pnpm desktop:build` | 完整发布构建：前端、可执行文件和 NSIS 安装程序 |
| `cargo test --workspace` | Rust 测试：核心、插件、宿主、自动化 API 和 Sculta 适配器 |
| `cargo check --workspace` | 快速 Rust 编译检查 |

## 已知限制

- 真实几何需要保存的 `model.sculta` 配方，并成功运行 Sculta。只接受单个闭合实体。没有参数化特征树、BOM 或原生 CAD 特征历史；导出的工程图是四视图参考图。
- 只支持 `faceCoincident`、`coaxial` 和 `pointCoincident` 约束。DSH 的 `d2e_add_assembly_constraint` 工具暴露 `faceCoincident` 和 `coaxial`。没有旋转/滑动关节或锚点编辑器。
- 同一时间只激活一个项目根目录：不同文件夹中的项目不会合并到同一列表。文件树可以重命名/删除零件、装配体及普通文件/文件夹，但应用内没有项目文件夹级的重命名/删除/复制命令、文件监视器或修订历史界面。外部修改需要刷新或重新打开后才能看到。
- 编译进应用的插件注册表仅用于展示，不会动态加载第三方 d2e 插件。可执行的 DSH 扩展是独立的 `dsh-d2e-plugin` 仓库。
- 安装程序没有代码签名，只支持 x64 Windows。

## 许可证与第三方声明

[![许可证：Apache 2.0](https://img.shields.io/badge/License-Apache%202.0-blue.svg)](LICENSE)

3D2Everything 自己的源代码基于 [Apache License, Version 2.0](LICENSE) 发布，© 2026 jergonn。你可以按照该许可的条款使用、修改和再分发。

Sculta 是单独随附的程序，基于 GPL-3.0-or-later。未经修改的可执行文件及声明位于 [apps/desktop/src-tauri/resources](apps/desktop/src-tauri/resources)。它的许可证和声明不会被 d2e 自己的许可证替代。

## 文档

- [架构](docs/architecture.md)
- [文件项目约定](docs/file-project-contract.md)
- [DSH 集成](docs/dsh-integration.md)
- [Sculta 集成](docs/sculta-integration.md)
- [DSH 插件仓库](https://github.com/jergonn/dsh-d2e-plugin)
