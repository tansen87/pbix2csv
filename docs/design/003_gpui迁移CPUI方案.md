# pbix2csv GUI：gpui → CPUI 迁移方案

> 状态：已完成迁移（CPUI 0.4，2026-12-21）
> 目标版本：0.2.0
> 参考项目：`D:\init\Deaktop\workspace\rs\mysql2csv`（CPUI 0.4 实战项目）

## 1. 背景与结论

当前 `pbix2csv-gui` 基于 `gpui-kit 1.0` / `gpui 0.3`，release exe 约 37.1 MB。项目界面不依赖 GPU 特效，且用户环境中存在老式笔记本；同时 CPUI 0.4 已经提供纯 CPU 渲染、无边框窗口、系统文件对话框、拖拽文件、IME 输入、主题和离屏渲染测试能力，`mysql2csv` 已验证这些能力在 Windows 桌面上的可用性（含 `sqlx/tokio` 后 exe 为 7.7 MB）。

**结论：迁移到 CPUI 可行，且风险可控。** 但这是一次 GUI 层重写，不是替换依赖即可完成：

- `pbix2csv-core`、`pbix2csv-cli`、`crates/gui/src/worker.rs`、`crates/gui/src/paths.rs` 的逻辑基本原样复用。
- `crates/gui/src/app.rs`（约 5150 行）是 gpui 状态/渲染混合代码，需要用 CPUI 的即时模式重写。
- gpui 版保留在 `main` 直到 CPUI 版完成功能对齐和验收，再在 0.2.0 切换，避免中断现有用户。

## 2. 目标与非目标

### 目标

1. 用 `cpui = "0.4.0"` 重写 pbix2csv 桌面 UI。
2. 保持现有全部功能与交互语义：
   - 单个/多个 pbix 选择、拖入；多文件队列（添加、移除、树形分组、展开/收起、表搜索）
   - 表/列勾选、隐藏列开关、列搜索、三态总开关
   - CSV / Parquet 导出、行数上限、取消、CSV 规则设置
   - 导出后校验进度、manifest 提示、CSV/Parquet 输出命名规则
   - 设置页（外观 / 导出 / 更新 / 关于）的卡片分组、搜索、导航滚动、恢复默认、自动保存
   - 检查更新卡片、下载进度、安装器调用
   - 空页面整块投放区 + 最近打开列表 + 「已加载」toast 5 秒自动关闭
   - 浅色/深色暖米色主题、窗口图标、无边框标题栏、窗口三键
3. 显著降低 release 体积与 GPU 依赖，目标：exe 明显小于 37.1 MB，具体数值以迁移后的 release 构建为准。
4. 保留离屏渲染能力：可把关键界面状态渲染成 PNG 做视觉回归。

### 非目标

- 不改 `core` 导出格式、校验逻辑、解压缓存、CLI 参数。
- 不新增 JSON 输出、不新增其他导出格式。
- 不改变设置文件 `<exe目录>/data/settings.json` 和 manifest 的位置与格式（`recent_files` 等字段继续兼容）。
- 不在本次迁移中重做产品功能，只做 UI 技术栈迁移与必要适配。

## 3. 参考项目：mysql2csv 的 CPUI 用法

| 能力 | mysql2csv 位置 | 迁移用法 |
|---|---|---|
| 应用入口 / 窗口选项 | `src/main.rs`：`Options::new(...).decorations(false).icon(...).themes(...).keymap(...)` + `cpui::run` | 照搬结构，改用 `p2c.ico` / PNG 图标和 1040×720 左右窗口尺寸 |
| 即时模式状态 | `src/app.rs`：`AppState` + `impl App for AppState { fn ui(&mut self, ui: &mut Ui<'_>) }` | 所有 UI 状态放进 `AppState`，渲染是状态的纯函数 |
| 后台任务通信 | `std::sync::mpsc` + 在 `ui()` 中 `try_recv()` 轮询；`ui.request_repaint()` / `request_repaint_after()` 驱动刷新 | `worker.rs` 的 `Worker::drain()` 改为/包装成 channel 事件，UI 每帧搬运事件；导出中 80ms 刷新一次 |
| 无边框窗口 | `src/win_frame.rs`：DWM 描边处理、Win10 `WS_THICKFRAME` 清理、`SetWindowSubclass` 接管拖边缩放 | 直接移植并按 pbix2csv 最小窗口尺寸（880×560）调整 `MIN_WIDTH/MIN_HEIGHT` |
| 自定义标题栏 | `app.rs` 中 32px 顶栏、拖动区域、最小化/最大化/关闭 | 改为 pbix2csv 的左右双卡片布局与窗口三键（关闭 hover 红底） |
| 主题 | `warm_light()` / `warm_dark()` 返回 `cpui::Theme` | 把 `palette.rs` 的颜色映射成 CPUI Theme 字段 |
| 文件选择 | `FileDialog::open_files()` / `open_folder()` / `save_file()` | 打开 pbix 使用 `open_files().filter("Power BI 文件", &["pbix"])`；设置「打开设置文件」用 `open_folder` 定位（或保留原 explorer 行为） |
| 拖拽文件 | `ui.dropped_files()` | 空页面投放区与主窗口接收 `.pbix` 路径，多文件直接进入队列加载 |
| 文本输入 / IME | `ui.text_input(&mut String)`，CPUI 内部处理 IME 区域 | 表名搜索、列名搜索、设置搜索、前缀、行数上限、空值占位全部用 `String` 状态 |
| 离屏渲染测试 | `cargo test --offline preview_screens -- --ignored --nocapture` | 新增类似测试，输出空页面、主界面、设置页、导出中、完成状态 PNG 到 `target/ui-preview/` |
| release 体积配置 | `opt-level = 2`、`lto = "thin"`、`codegen-units = 1`、`strip = true` | 写入 workspace release profile 并对比体积 |

## 4. 当前 GUI 盘点

### 4.1 文件

```
crates/gui/
├─ Cargo.toml          # gpui-kit / serde / image / embed-resource / windows / raw-window-handle
├─ build.rs            # embed-resource 写入 exe 图标资源
├─ icons/p2c.ico       # 可执行文件图标
├─ src/
│  ├─ main.rs          # gpui 初始化、窗口选项、图标、window_fix/window_icon
│  ├─ app.rs           # 约 5150 行：全部状态、渲染、设置、更新、导出事件状态机
│  ├─ palette.rs       # 暖米色 + 墨青亮/暗主题
│  ├─ paths.rs         # <exe目录>/data、cache 目录与迁移逻辑
│  ├─ worker.rs        # 后台线程：Open/Export、校验、manifest、缓存
│  ├─ window_fix.rs    # 去 DWM 强调色细线
│  └─ window_icon.rs   # Windows 窗口图标设置
```

### 4.2 现有功能清单（必须对齐）

**A. 窗口与主题**
- 无边框窗口、自绘标题栏拖动、最小化/最大化/关闭
- 亮/暗主题切换并持久化到 `settings.json`
- 窗口图标、DWM 描边清理、窗口拖边缩放

**B. 空页面（右侧）**
- 整块虚线投放区：上传图标、`拖入 .pbix 文件到虚线框内`、`也可以点击下方按钮，一次选择多个文件`、`选择文件` 按钮
- 最近打开列表（最多 6 条、自动过滤不存在文件、点击载入）
- 拖入时背景/边框高亮（CPUI 可做 `drag_over` 等价状态）
- 空页面无标题说明文字

**C. 左侧文件队列与树**
- 顶部工具图标：设置、检查更新、主题切换、添加文件、打开文件
- 单行表头工具栏：三态全选、`表 2/2`（「表」加粗/正文色 + 计数紧跟）、浅底色无图标搜索框、全部展开/收起图标按钮（tooltip 在下方）
- 文件树：每个 pbix 一个根节点（展开箭头、文件名、已勾选/总表数、移除 `×`）、表节点缩进 + 左侧竖线
- 默认全部展开；支持全展开/全收起
- 表搜索：按表名或文件名匹配、自动展开匹配文件、无结果提示
- 表勾选三态、点击表切换右侧列清单、导出中禁用
- 文件队列：多选打开、拖入多文件、`添加`追加更多 pbix（去重）、从队列移除

**D. 右侧列清单**
- 当前表所有列（按 `include_hidden` 过滤隐藏列）
- 列搜索、三态全选列、逐列勾选
- 表未勾选时显示「该表不导出」
- 隐藏列勾选重设为默认打开
- 无文件时显示空页面

**E. 标题栏导出区**
- 路径显示（目录中间省略 + 完整文件名）
- CSV / Parquet 下拉（导出中禁用）
- 导出按钮：`导出` / `导出 N 张表` / 导出中变 `取消` / `取消中…`
- 窗口三键（最小化、最大化/还原、关闭；关闭 hover 红底）

**F. 导出状态机与 Toast**
- 队列 `Vec<(file_ix, table_ix)>`；每张表导出前按需让 worker `Open` 切换模型
- 状态：准备列 → 写行（段/行进度）→ 校验（CSV 或 Parquet）→ Exported
- Toast 标题：`正在导出 …` / `正在校验 CSV …` / `正在批量导出 · 文件 x/y · 表 n/m` / `正在取消 …`
- 详情：准备第 x/N 列、行数 / 段、校验字节与百分比
- 取消时删除未完成文件；错误/完成提示；`已加载 N 个文件 · M 张表` 通知 5 秒自动关闭
- 导出完成后表行出现「已导出 · 耗时 · 大小」标记；按设置自动打开输出目录

**G. 设置弹窗**
- 单层圆角弹窗（14px），头部标题 + 关闭；顶部搜索框；左侧导航（外观/导出/更新/关于）滚动跳转；底部固定条（改动会自动保存 + 恢复默认）
- 右侧四个分组卡片（外边距 24，卡片内行间小横线；行布局：标签 112px / 说明 / 右侧控件）
- 字段：
  - 外观：主题（亮色/暗色分段）
  - 导出：分隔符（`,` `|` `;` `^`）、引号（全部字段/仅必要）、引号字符（下划线 `_` / 双写 `""`）、换行（CRLF / LF）、字段内换行（换空格 / 保留）、空值占位
  - 行数上限输入框、导出后校验开关、文件名前缀输入框、自动打开文件夹开关
  - 更新：自动检查更新开关、更新源（GitHub/Gitee 分段）
  - 关于：版本号、GitHub/Gitee 仓库按钮、打开设置文件按钮
- 设置搜索：按标签/说明/分组名过滤，清空恢复全部；点击左侧导航清空搜索并滚动到分组
- 点遮罩关闭弹窗，卡片内部点击不误关
- 设置项改动即时保存到 `<exe目录>/data/settings.json`

**H. 检查更新**
- 手工检查按钮（刷新图标）打开卡片（方案 B 发布单样式）；自动检查每天最多一次
- 状态：检查中 / 已是最新 / 有新版本（下载说明 + 下载并安装按钮）/ 下载中（已下载 MB / 总 MB + 百分比 + 进度条）/ 安装中 / 失败 / 无发布
- sha256 校验后运行安装器并退出；从 GitHub/Gitee 拉 release 与附件

**I. 其他**
- 全局拖放：多文件进入批量队列；单个文件直接打开
- 单文件打开失败 / 多文件部分失败的错误提示
- 最近文件列表持久化（最多 10 条，空页面显示 6 条）

## 5. 目标架构

### 5.1 依赖调整

`crates/gui/Cargo.toml`：

```toml
[package]
name = "pbix2csv-gui"
version.workspace = true
edition.workspace = true
license.workspace = true
description = "pbix2csv 桌面端(CPUI)"

[dependencies]
pbix2csv-core = { path = "../core" }
cpui = "0.4.0"
serde = { version = "1", features = ["derive"] }
serde_json = "1"

[build-dependencies]
embed-resource = "3"
```

- 移除：`gpui-kit`、`image`、`raw-window-handle`（CPUI 重导出 `cpui::raw_window_handle`）。
- `worker.rs` 当前用 `windows` crate 的 `GetLocalTime`：保留最小 `windows` 依赖 feature `Win32_System_SystemInformation`，或改成 std 实现，二选一。
- 图标：`icons/p2c.ico` 继续由 `build.rs` 嵌入；窗口图标用 `cpui::Bitmap::from_png(include_bytes!(...))`（复用 `docs/p2c_icon.png` 或导出一份 64px png）。
- workspace 根 `Cargo.toml` 增加：

```toml
[profile.release]
opt-level = 2
lto = "thin"
codegen-units = 1
strip = true
```

### 5.2 模块划分

```
crates/gui/src/
├─ main.rs       # cpui::run(Options::new("pbix2csv")...)，图标、主题、键位
├─ app.rs        # AppState（状态 + 事件轮询 + 业务动作）
├─ ui/           # 可选：拆分渲染函数，避免单文件继续膨胀
│  ├─ mod.rs
│  ├─ titlebar.rs
│  ├─ empty.rs
│  ├─ tree.rs
│  ├─ columns.rs
│  ├─ settings.rs
│  ├─ update.rs
│  └─ toast.rs
├─ theme.rs      # 由 palette.rs 改成 CPUI warm_light()/warm_dark() 映射
├─ win_frame.rs  # 从 mysql2csv 移植，按 880×560 调整
├─ paths.rs      # 原样复用
├─ worker.rs     # 原样复用（仅事件接收方式/线程启动可微调）
└─ icon.rs       # 图标 PNG / SVG 资源
```

### 5.3 状态与数据流

- `AppState` 保留原有业务字段：
  - `worker: Arc<Worker>`、`settings: Settings`、`dark: bool`
  - `files: Vec<LoadedFile>`、`active`、`selected`
  - `queue: Vec<(usize, usize)>`、`queue_pos`、`current_table`
  - `worker_loaded`、`export_wait_open`
  - `stage: Stage`、`rows_done/rows_total/segment/segments`、`preparing`、`verify_progress`
  - `toast_open`、`toast_id`、`toast_deadline: Option<Instant>`
  - `settings_open`、`settings_nav`、设置搜索字符串及 Input 状态
  - `update: UpdatePhase`、`update_open`
  - 搜索字符串：`table_filter: String`、`column_filter: String`、设置搜索 `settings_filter: String`、前缀 `prefix`、行数上限 `row_limit`、空值占位 `null_text`
- gpui 的 `Entity<InputState>` 全部换成 `String`（CPUI `ui.text_input(&mut self.table_filter)`）；设置输入框改动后直接比较旧值写回 `settings.save()`。
- 下拉改为 `ui.select(...)` 或在即时模式里用 `popover` / 自定义 `enum` 状态；分段按钮用普通按钮 + 选中态样式。
- worker 事件轮询：保留 `Worker::drain()` 或改为 `mpsc::Receiver<Event>`；在 `ui()` 入口优先处理事件，再渲染；有事件或进行中时 `ui.request_repaint_after(Duration::from_millis(80))`；导出完成后停止轮询计时。
- 后台更新下载沿用 `std::thread` + channel + `request_repaint_after(150ms)`。
- 自动关闭 toast：在 `ui()` 中检查 `Instant::now() >= deadline` 隐藏，并用 `request_repaint_after` 在到期时刻刷新（替代 gpui 的 `cx.spawn timer`）。
- 鼠标悬停/ tooltip：用 CPUI 的 `response().tooltip(...)` / 组件 tooltip；确认 tooltip 可设置显示在控件下方（与当前全部展开/收起/移除按钮一致）。
- 滚动：文件树/列清单/设置内容使用 CPUI `scroll` / `virtual_list`；设置导航滚动到分组用 CPUI scroll offset 或分组矩形定位。
- 弹窗：设置弹窗作为顶层 overlay 绘制，先渲染主界面再在最后绘制遮罩 + 卡片；点击遮罩关闭前先判断点击是否在卡片矩形外（等价 gpui 的 stop_propagation）。
- 文件选择：`FileDialog::open_files()` 过滤 `pbix`；获取结果后调用现有 `load_files(paths)` 逻辑。
- 拖放：在 `ui()` 顶部读取 `ui.dropped_files()`，收集 `.pbix` 路径，调用 `load_files` / `append_files`；拖拽悬停高亮用输入状态或窗口 drag-hover（CPUI 提供 drag/drop 事件时接入，否则只保证 drop 后立即进入加载态）。

## 6. 分阶段迁移计划

### Phase 0：脚手架与最小窗口（先合并可运行空壳）
- 新建分支 `feat/cpui-gui`。
- 复制 `mysql2csv/src/win_frame.rs` 并调整最小尺寸。
- `main.rs` 换成 CPUI `Options` + `run`；`theme.rs` 提供 `warm_light/warm_dark`。
- 空窗口能打开、拖动、最大化/还原、四边缩放、关闭；无 DWM 蓝线、最小化/关闭按钮自绘。
- 验收：`cargo build --release -p pbix2csv-gui` 通过；对比 exe 体积；窗口操作正常。

### Phase 1：核心数据流与空页面
- 接入 `settings` 加载/保存（保留 `data/settings.json` 与旧位置迁移）。
- 实现 CPUI 空页面：整块虚线框投放区、上传图标、文案、选择文件按钮、最近打开 6 条（点击载入）。
- 接入 `FileDialog::open_files` 多选、`dropped_files` 拖入；多文件进入 `load_files`。
- 实现左右卡片外壳、标题栏路径显示、格式下拉（占位）、导出按钮禁用态、窗口三键。
- 验收：单选/多选/拖入 pbix 能读取模型并列出左侧文件树（先不做美化）。

### Phase 2：左侧文件队列 + 列清单 + 手动导出
- 单行工具栏（三态全选、`表 N/M`、浅底无图标搜索框、全展开/全收起 + 下方 tooltip）。
- 树形文件节点（默认展开、勾选计数、移除按钮、点击折叠）；文件搜索过滤与无匹配提示；`添加`追加文件。
- 列清单面板：列搜索、列勾选、全选列、隐藏列开关、未勾选提示。
- 导出状态机：`queue Vec<(file_ix, table_ix)>`、按需 `Open`、CSV/Parquet 输出命名、取消、失败提示、成功标记。
- Toast：准备/写行/校验/取消/完成/加载提示 5 秒自动关闭；进度条。
- 验收：单文件与多文件队列导出结果与 gpui 版逐字节一致；导出中界面流畅；取消能删除半截文件。

### Phase 3：设置弹窗与主题
- 单层圆角设置弹窗（头部、搜索、左导航、右卡片分组、行间分隔线、底部固定条）。
- 八组设置字段全部接入并即时保存；搜索过滤；点击导航清空搜索并滚动定位；恢复默认；点遮罩关闭。
- 亮/暗主题切换并持久化；卡片、树、输入框、开关、下拉、按钮、文本样式全部走 CPUI Theme。
- 验收：设置项改完重启保持；搜索过滤命中标签/说明/分组；浅/暗主题对比度与现版一致。

### Phase 4：检查更新与收尾
- 检查更新卡片：状态机、下载进度（MB/总 MB/百分比）、sha256 校验、安装并退出、手动/自动检查、GitHub/Gitee 更新源。
- 离屏渲染测试：空页面、主界面（多文件+树）、设置页、导出中、完成、检查更新，输出到 `target/ui-preview/`。
- 细化视觉：颜色、圆角、间距、字体、tooltip 定位、hover/选中/禁用态、窗口按钮 hover。
- 验收：逐项对照第 4 节功能清单打勾；与原型图/现版截图视觉回归。

### Phase 5：发布
- 更新 `installer/pbix2csv.nsi` 如需要（exe 名称不变）。
- 版本升到 `0.2.0`，打 tag `v0.2.0`，推送 GitHub/Gitee，确认 Actions 构建与 Gitee 镜像。
- 保留 gpui 代码在 git 历史中；如用户反馈问题可回退到 0.1.4。

## 7. 风险与对策

| 风险 | 影响 | 对策 |
|---|---|---|
| CPUI 版式/控件能力与 gpui 有差异（弹窗遮罩、tooltip 定位、下拉搜索、滚动条样式） | UI 还原度不足 | 先在 Phase 0/3 做小原型验证；必要时用 `ui.paint`/`canvas` 自绘简单控件；优先保证功能与层级，不追求逐像素一致 |
| 中文输入法在 `text_input` 中的行为差异 | 搜索/设置输入异常 | 复用 mysql2csv 的 `text_input` 用法；在真实 Windows 上用微软拼音验证表搜索、设置搜索、前缀输入 |
| 多文件导出时频繁 `Open` 的耗时/进度反馈 | 切换文件时界面像卡住 | 保留解压缓存；读取模型期间显示「正在读取模型」不确定进度；与 gpui 版一致的 `export_wait_open` 状态 |
| 拖入文件 / 多选文件对话框行为差异 | 用户无法批量导入 | Phase 1 实测 `open_files` 过滤与 `dropped_files`；目录拖入可选支持（当前版本只要求多文件） |
| release 体积下降不及预期（arrow/parquet/rusqlite 占大头） | 迁移收益降低 | 先做 Phase 0 最小壳 + core 的体积测量；如体积不降仍能获得无 GPU 依赖、启动快、内存低的收益；可再评估 arrow/parquet feature 精简 |
| 即时模式每帧重建成本 | 表/列很多时帧率低 | 列表使用虚拟滚动；输入/悬停高频交互只做轻量布局；只在必要时 `request_repaint`，导出中按 80ms 节流 |
| 更新安装需要替换 exe / 退出进程 | 安装流程出错 | 保持现有下载校验与安装器调用逻辑；退出前释放 worker/缓存文件句柄；在 Windows 上回归测试一次 |
| 设置文件/最近文件兼容性 | 老用户设置丢失 | 保留 `Settings` 结构、`serde(default)` 和旧 `%APPDATA%` 迁移；新增字段只做向后兼容 |
| 并行开发期间 monorepo 冲突 | 版本发布混乱 | 迁移在 `feat/cpui-gui` 分支进行；0.1.x 修复继续走现有分支；0.2.0 合并前冻结 gpui 新功能 |

## 8. 验收标准

- [ ] `cargo check --workspace`、`cargo test -p pbix2csv-core` 全部通过
- [ ] `cargo build --release -p pbix2csv-gui` 生成 `target/release/pbix2csv-gui.exe`
- [ ] 单文件打开/多选/添加/移除/拖入、树展开收起/搜索、表列勾选全部与 gpui 版行为一致
- [ ] CSV 与 Parquet 导出结果与 gpui 版一致；导出后校验与 manifest 正常；取消删除半截文件
- [ ] 设置全部项保存/恢复/搜索/滚动定位/遮罩关闭正常；旧 `settings.json` 可直接读取
- [ ] 空页面与投放区、最近打开列表、加载提示 5 秒自动关闭与原型一致
- [ ] 检查更新卡片各状态、下载进度、sha256 校验与安装流程可用
- [ ] 窗口无 DWM 蓝线、标题栏拖动、最小化/最大化/还原/关闭、四边缩放、窗口图标正常
- [ ] 浅色/深色主题正常；离屏预览 PNG 产出
- [ ] release exe 体积与旧版对比记录，且明显小于 37.1 MB（以实测为准）
- [ ] 至少在一台老式笔记本/无独显环境验证无 GPU 依赖、可正常导出

## 9. 工作量提示

- 预计主要工作在 `app.rs` 到 CPUI 的 UI 重写：约 5000 行 gpui 代码不能直接转译，但业务逻辑、状态机、事件名称可 1:1 保留。
- 建议每完成 Phase 就构建一次并记录 exe 体积、内存、启动时间，方便后续评估是否继续精简依赖。

## 10. 迁移结果（实测）

- 依赖：`cpui = "0.4.0"`（`Cargo.lock` 解析为 0.4.3），移除 `gpui-kit`、`image`、`raw-window-handle`；`windows` 仅保留 `Win32_System_SystemInformation`。
- 代码拆分：`crates/gui/src/app.rs`（状态与业务逻辑）、`ui.rs`（主界面/空页面/树/列清单/提示条）、`ui_settings.rs`（设置弹窗与更新卡片）、`theme.rs`（暖色亮暗主题）、`win_frame.rs`（无边框窗口与拖边缩放，移植自 mysql2csv）、`preview.rs`（离屏渲染与端到端测试）。
- 构建体积：`target/release/pbix2csv-gui.exe` 从 **37.1 MB** 降到 **12.5 MB**（`opt-level = 2`、`lto = "thin"`、`codegen-units = 1`、`strip = true`）。
- 验证：
  - `cargo test -p pbix2csv-gui preview_screens --offline -- --ignored --nocapture`：13 个界面状态离屏 PNG 正常生成，设置弹窗遮罩关闭、单页切换、搜索过滤通过。
  - `gui_export_small_pbix`：通过界面点击导出，`small.pbix` 导出 CSV 并写校验文件成功。
  - `gui_export_multi_file_queue`：两个 pbix 队列导出，生成带文件名的 `p2c_alpha_GL_TEST.csv` / `p2c_beta_GL_TEST.csv`。
  - `click_recent_loads_without_toggling`：空页面点击最近文件加载后所有列保持勾选。
  - 真机 Windows 窗口检查：无 DWM 蓝线、标题栏/窗口三键、读取 `s6_types.pbix`、点击最近文件、关闭窗口正常退出。