# Vast 代码审计报告（只读分析）

> 本次未修改任何代码文件；工作区原有的 `assets/vast.png` 修改和未跟踪的 `.DS_Store` 保持原状。

## 一、总体结论

总体架构方向是合理的，而且核心层质量明显高于一般桌面项目：

- 文档/编码/行索引/视口/搜索/保存的边界清楚，`Document`、`PageCache`、`LineIndex`、`Row/View`、`Navigation` 等抽象基本成立。
- 对 100 GiB 级文件的读取有明确预算：分页缓存、稀疏索引、检查点、可取消后台任务、固定版本快照。
- 测试和文档投入很高：本次 `cargo test --tests` 共 **540 passed / 16 ignored**，重测试均以 `#[ignore]` 或环境开关隔离；`cargo check`、`cargo clippy --lib --bins`、`cargo fmt --check` 均通过。
- 安全基础不错：没有发现硬编码密钥/令牌/个人信息；保存使用临时文件 + 原子替换；反编译子进程有超时；类文件伴生文件不跟随符号链接。

主要债务集中在 **UI 装配层** 和 **库/二进制边界**，而不是算法层：

- `Reader` 是一个 30 字段的“大对象”，`Reader::document()` 约 450 行，`ui.rs` 中约 2577 行是测试。
- JSON 预览通过“第二个 Session”实现，形成 `self.session` 可能是预览、也可能是原文的隐藏不变量。
- `Session` 同时承担导航、索引、搜索、高亮、Markdown、JSON、编辑、保存协调，公共方法非常多。
- 后台任务模板（线程 + `AtomicBool` 取消 + mpsc + notify + Drop）复制了约 13 次。
- 存在一组可以清理的重复规则和重复状态，详见后文。
- **一个需要优先处理的安全/可靠性问题**：Markdown 远程图片会被自动请求，项目没有设置超时、取消或域名限制。

---

## 二、值得肯定的部分

1. **坐标模型**
   - `position.rs` 定义了 `SourceOffset`、`DocumentOffset`、`WindowOffset`，文档中也明确区分三种坐标。
   - 视口、搜索、高亮最终都回到文档字节区间，跨编码处理的思路一致。

2. **文档与缓存分层**
   - `storage.rs` 管理文件身份和物理读取。
   - `document.rs` 提供统一逻辑字节读取；`PageCache` 只服务视口；`LineIndex` 独立维护稀疏换行摘要。
   - `edit.rs` 的 `EditSnapshot`/`EditHistory` 与磁盘快照共享读取接口，设计干净。

3. **编码处理**
   - `encoding/` 按 UTF-8、UTF-16、GB 拆分；`mapped.rs` 的 `ChunkMap` 被视口、搜索、选区复用。
   - GB 的歧义边界、字节别名、四字节字符、BOM 和手动重开都有专门处理。

4. **后台任务与资源边界**
   - 搜索、高亮、Markdown 页缓存、行索引都有明确上限。
   - 保存、转码、反编译、JSON 格式化都有取消或校验路径。
   - 测试中包含读取字节数上限断言，能防止“结果正确但实际全文件扫描”。

5. **测试设计**
   - `tests/` 覆盖大偏移跳转、索引未完成、编码边界、搜索计数、编辑保存等完整路径。
   - 终端/Vim/100 GiB 等环境相关测试使用 `#[ignore]`，没有用关闭测试来掩盖问题。
   - 本次所有未忽略测试通过。

6. **文档与注释**
   - README 和 `docs/editor-design.md` 非常详细，注释大多解释“为什么”，而不是复述代码。
   - 没有发现明显的敏感信息泄漏。

---

## 三、主要设计问题

### P0：Markdown 远程图片自动加载，缺少超时和域名约束

**位置**

- `Cargo.toml:13` 启用了 `egui_commonmark` 的 `fetch` 特性。
- `src/ui/markdown/render.rs:439` 使用 `CommonMarkViewer` 渲染。
- `src/ui/markdown/render/prepare.rs` 会收集 `https://...` 图片 URI。
- `src/ui/markdown/render.rs:262` 只对**点击链接**做了 `http/https/mailto/file` 过滤，没有限制**图片加载**。
- `egui_commonmark` 内部会安装 `egui_extras` 的 HTTP loader，后者使用 `ehttp::fetch`；项目没有设置请求超时、取消或域名白名单。

**影响**

- 打开一个不可信的 Markdown 文件，只要包含远程图片，就会自动发起网络请求。
- 可能泄漏用户 IP、文件来源路径、阅读时间等元数据，也可能造成卡顿、资源占用或不可控的外网访问。
- 如果图片 URL 很多，还可能产生大量并发请求。

**建议**

- 优先只允许 `file:`、`data:`、`bytes:` 或本地相对路径图片。
- 若确实需要远程图片，至少增加：
  - 域名/协议白名单；
  - 明确的超时和取消机制；
  - 用户确认或默认关闭；
  - 并发数和响应大小限制。
- 当前测试 `prepare.rs` 中已把 `https://example.org/a.png` 当作预期 URI，修复时需要同步更新测试。

---

### P1：`Reader` 是 UI 层的大对象，状态和职责过度集中

**证据**

- `src/ui.rs:61-94`：`Reader` 有约 30 个字段，覆盖会话、编辑器、JSON、Markdown、文件操作、复制任务、状态栏、查找、跳转、通知、滚动、尺寸等。
- `src/ui.rs:589-1037`：`document()` 一个方法约 450 行，同时负责：
  - 布局和尺寸计算；
  - 行号栏绘制；
  - 横向/纵向滚动条；
  - 选区、查找命中、跳转标记绘制；
  - 语法高亮绘制；
  - 光标和输入法绘制；
  - 滚轮、键盘、上下文菜单处理。
- `src/ui.rs:1079-1253`：`show_pane()` 又负责快捷键、拖放、查找栏、跳转框、保存、文件轮询、通知、剪贴板。
- `src/ui.rs` 总 3831 行，其中 `mod tests` 从 1255 行开始，约 2577 行是测试。

**影响**

- 新功能很容易继续堆到 `document()` 或 `show_pane()`。
- 测试文件和生产代码混在同一文件，编辑和审查成本高。
- `Reader` 的字段被 `ui/*` 子模块直接读写，模块边界形同虚设。

**建议**

- 把 `ui.rs` 拆成：
  - `ui/reader.rs`：Reader 生命周期和会话切换；
  - `ui/document_view.rs`：布局、绘制、命中测试；
  - `ui/menus.rs`：右键菜单、编码菜单、主题菜单；
  - `ui/notifications.rs`：错误、提示、等待状态；
  - `ui/tests/mod.rs`：测试入口。
- `Reader` 内部按职责聚合状态：
  - `ScrollState`：`wheel_remainder`、`displayed_inset`、`dragging_vertical`、`requested_column`、`widest_visible_line`；
  - `JumpState`：`jump_input`、`jump_open`、`jump_error`、`jump_mark`、`jump_caret_pending`；
  - `NotificationState`：`notice`、`font_notice`、`dismissed_error`、`waiting_since`、`copy_status`；
  - `PaneState`：`is_active`、`can_close_split`、`pane_command`。
- 把绘制函数拆成“计算布局”和“按布局绘制”两步，避免一个函数同时修改会话、发送导航请求、绘制文字和接收输入。

---

### P1：JSON 预览形成“双 Session”隐藏不变量

**证据**

- `src/ui.rs:65`：`session: Option<Session>`。
- `src/ui/json.rs:8-17`：`JsonView { source: Option<SourceView> }`，`SourceView` 里又持有一个 `Session`。
- `src/ui/json.rs:36-42`：`source_session()` 根据 `json.source` 是否存在，决定返回原文会话还是 `self.session`。
- `src/ui/json.rs:60-75`：`restore_json_source()` 手动交换 `session`、`editor`，同步 `word_wrap` 和高亮开关。
- `src/session/json_preview.rs:76-96`：格式化完成后创建一个全新的 `Session` 作为预览会话。

**问题**

- `Reader.session` 有时是原文，有时是只读预览；`source_session()` 用于保存、标题、状态栏、编码菜单，而 `self.session` 用于绘制、查找、导航。两条路径必须人工保持一致。
- `restore_json_source()` 需要手动同步 `word_wrap`、高亮、编辑器状态；未来新增文档级设置时很容易漏。
- 预览会启动第二个搜索线程、高亮线程和文件读取线程，资源开销和生命周期都翻倍。
- 代码中 `ui.rs` 直接使用 `self.session` 约 23 处，`source_session()` 约 13 处，说明这个不变量并没有被类型系统强制。

**建议**

- 用一个明确枚举表达当前视图，例如：
  - `ActiveView::Source(DocumentEditor)`
  - `ActiveView::JsonPreview(PreviewView)`
  - `ActiveView::MarkdownReading(...)`
- 或者让 JSON 预览复用同一个 `Session` 的只读快照，只在 UI 层保留“渲染后的文本页”，不要创建第二个完整会话。
- 如果短期不重构，至少：
  - 把 `self.session` 私有化；
  - 只暴露 `active_session()` 和 `source_session()` 两个入口；
  - 在保存、标题、状态栏等关键路径加断言和测试。

---

### P1：库/二进制边界导致 UI-only API 泄漏

**证据**

- `src/main.rs` 把 `ui`、`window` 作为二进制模块；`ui` 通过外部 crate `vast` 使用库。
- 因为二进制无法访问库的 `pub(crate)`，库必须把 UI 需要的所有类型都标成 `pub`。
- `src/lib.rs:19-33` 导出了：
  - `SaveTask`、`TranscodeTask`、`SelectionTask`、`CaretPositionTask`、`JsonFormatTask`；
  - `MarkdownSource`、`MarkdownPageSearch`、`MARKDOWN_PAGE_BYTES`；
  - `markdown_visible_html`、`markdown_footnote_anchor`、`markdown_footnote_link` 等。
- `Session::viewport_bytes_read()`（`src/session.rs:642`）只在测试中使用，却是公开 API。

**影响**

- 库的公共接口实际上是“应用内部接口”，不是稳定的内核接口。
- Markdown 预览缓存等 UI 关注点被放进核心库，核心层和表现层混在一起。
- 测试可以通过公开 API 访问内部度量，但这会把测试需求固化成生产 API。

**建议**

- 方案 A（单包最简单）：把 `ui`、`window` 也放进库，用 `pub(crate)` 共享内部类型；只保留一个很小的 `pub` facade 给集成测试。
- 方案 B：拆成 `vast-core` 和 `vast-app` 两个 crate，UI 只依赖 core 的稳定接口。
- 至少应把 `viewport_bytes_read` 改成测试专用 API（feature 或 `#[cfg(test)]` 可用的度量结构），不要让测试钩子进入生产公共表面。

---

### P1：后台任务模板重复，取消语义不统一

**证据**

`src/` 中有约 13 处 `thread::Builder::new()`：

- `session.rs` 的读者线程、索引线程；
- `save.rs`、`transcode.rs`；
- `highlight.rs`、`search.rs`；
- `session/markdown_source.rs`、`markdown_scan.rs`、`json_preview.rs`；
- `session/selection.rs` 两处、`caret_position.rs`；
- `class_preview.rs`。

每个任务大多重复：

- `Arc<AtomicBool>` 取消标志；
- `mpsc::channel`；
- `notify` 回调；
- `Drop` 中设置取消；
- `poll()` 中 `try_recv`；
- 某些地方用 `Relaxed`，某些地方用 `Acquire/Release`。

`src/task.rs` 只封装了 `poll_result`，没有封装线程创建和取消；`session/markdown_source.rs:125` 还直接使用 `try_recv`，没有走统一入口。

**影响**

- 新增任务时容易漏掉取消、唤醒或 `Drop` 清理。
- 取消语义不统一，未来出现“任务永不结束”或“结果丢失”的风险。
- 生命周期靠约定维持，而不是由类型保证。

**建议**

- 抽出 `CancellableTask<T>` / `BackgroundTask<T>`：
  - 负责 `spawn`、`cancel`、`poll`、`Drop`；
  - 统一取消标志的内存序；
  - 统一断连错误文案；
  - 保留特殊任务（`SaveTask` 需要完成写入，`TranscodeTask` 需要清理临时文件）的自定义 Drop 行为。
- 对不需要持有结果的短任务，可考虑 `std::thread::scope` 或显式 `JoinHandle`，减少 detached 线程。

---

### P1：关闭/离开状态机分散，存在重复的条件列表

**证据**

- `src/ui/file_actions.rs` 的 `FileActions` 有 7 个状态字段：
  `title_has_asterisk`、`pending`、`save_before_leaving`、`task`、`save_again`、`close_decision`、`failure`。
- `src/ui/workspace.rs` 又有 10 个字段：
  `remaining_on_quit`、`terminal_confirmation`、`opening_terminal_file`、`terminal_notice`、`divider_drag` 等。
- `src/ui/workspace/departure.rs:33-39` 的 `has_modal()` 判断：
  `remaining_on_quit`、`terminal_confirmation`、`opening_terminal_file`、`terminal_notice`、当前窗格 dialog。
- `src/ui/workspace.rs:454-460` 又重复列出 `remaining_on_quit`、`terminal_notice`、`terminal_confirmation`、`opening_terminal_file` 来禁用窗格。
- `src/ui/file_actions.rs` 还维护 `Departure`，`workspace/departure.rs` 又维护 `TerminalAction`。

**影响**

- 新增一种模态/离开场景时，需要同时改多个列表；漏改会导致某些窗格未禁用或关闭流程不一致。
- “关闭分割”“关闭窗口”“打开文件”“打开终端”“取消保存”之间的状态转移难以从单一入口理解。

**建议**

- 用一个 `DepartureState`/`ModalState` 枚举统一表达当前阻止输入的原因。
- 用一个 `is_input_blocked()` 或 `modal()` 查询同时驱动：
  - 窗格禁用；
  - 快捷键屏蔽；
  - 原生关闭拦截；
  - 确认框显示。
- `Reader` 的离开逻辑和 `Workspace` 的终端离开逻辑可以共享一个 `PendingDeparture` 状态机，而不是两套平行的 `pending`/`confirmation`。

---

### P1：错误模型用 `io::ErrorKind` 和字符串承担领域语义

**证据**

- `Session` 用 `WouldBlock` 表示“索引尚未覆盖/字符边界尚未确认”：
  - `src/session.rs:1017` 附近；
  - `src/document.rs:259`；
  - `src/document/gb_boundaries.rs:111`。
- 用 `InvalidInput` 表示“跳转目标越界”：
  - `src/session.rs:1106`。
- 用 `Interrupted` 表示“取消”：
  - `src/session/selection.rs`；
  - `src/session/json_preview.rs`；
  - `src/session/markdown_scan.rs`。
- 用 `PermissionDenied` 表示“只读原因”：
  - `src/session/editing.rs`。
- 大量错误以 `String` 或 `&'static str` 存在：
  - `Session::error()`、`read_only_reason()`；
  - `SearchStatus::Failed(String)`；
  - UI 直接展示字符串；
  - 测试按字符串断言。

**影响**

- `io::ErrorKind` 不是为这些状态设计的，调用方必须知道“哪个函数会把 WouldBlock 当作正常等待”，否则容易把等待当失败。
- 错误无法结构化地携带文件、字节位置、修订号等业务标识。
- 错误文案混在核心层，阻碍本地化和未来替换 UI。

**建议**

- 在会话/视口边界引入 `SessionError` 或 `ViewError`：
  - `NotReady`、`OutOfRange`、`Cancelled`、`Io`、`Conflict`、`InvalidEncoding` 等；
  - 底层 `storage` 仍可返回 `io::Error`，在边界转换。
- UI 层只负责把错误映射为中文/英文文案。
- 配合统一日志/诊断通道，记录文件路径、修订号、任务名，而不是只把字符串塞进 `notice`。

---

### P1：Markdown 预览缓存放在核心库，且每页可能多次解析

**证据**

Markdown 相关代码约 3.4k 行：

- `src/session/markdown_context.rs`（842 行）
- `src/session/markdown_source.rs`（385 行）
- `src/session/markdown_scan.rs`（89 行）
- `src/ui/markdown/*`（约 1.5k 行）

其中：

- `MarkdownSource<T>`（`session/markdown_source.rs:60`）只被 `ui/markdown/render.rs:49` 使用。
- `MarkdownPageSearch<T>`（`session/markdown_scan.rs:19`）只被 `ui/markdown/mod.rs` 和锚点查找使用。
- `MarkdownSource` 直接访问 `Session` 的私有 `Shared` 和 `selection_document()`，与核心会话深度耦合。
- 多页预览准备阶段：
  - `MarkdownContext` 做页首上下文/引用解析；
  - `PreparedDocument::with_anchors` 再次做 CommonMark 解析、HTML 转换、锚点索引；
  - `CommonMarkViewer` 渲染时又会解析一次。

**影响**

- 表现层缓存被放进核心库，导致库 API 和 UI 生命周期互相牵制。
- 每页多次完整解析，64 KiB 页在快速滚动/锚点查找时可能产生不必要的 CPU 开销。
- 如果未来新增 Markdown 渲染器，核心库会继续膨胀。

**建议**

- 把 `MarkdownSource`、`MarkdownPageSearch`、`MarkdownContext` 移到 `ui/markdown`，核心库只提供：
  - 读取固定版本页文本的窄接口；
  - 文档长度、修订号、路径等必要元数据。
- 评估是否能复用一次解析结果：
  - 至少避免 `visible_html`/`render_embedded_html` 对同一页重复执行；
  - 把“页首上下文解析”和“显示准备”合并为一次预处理。
- 如果短期不迁移，至少把 `MarkdownSource` 标为 `pub(crate)` 需要重新设计边界，而不是 `pub` 暴露。

---

### P2：JSON 预览输出缺少容量上限

**证据**

- `src/session/json_preview.rs` 的 `format_snapshot` 会把当前文档完整格式化到匿名临时文件，再交给预览会话读取。
- `src/json_format.rs` 的缩进深度上限是 32 层，但输出体积仍可能随嵌套深度增长；测试 `deep_nesting_stays_linear` 明确允许输出小于输入的 67 倍。
- `JsonFormatTask::start` 没有输出大小、临时磁盘空间或最大深度的上限；对于接近 64 MiB 的输入，临时输出可能达到数 GiB。
- 大文件只读模式下仍会尝试打开预览，因此磁盘占用和格式化耗时会随文件增大而放大。

**影响**

- 打开不可信或极端嵌套的 JSON 文件时，可能长时间占用后台线程并写出很大的临时文件。
- 磁盘空间不足时错误发生在写入阶段，用户只能看到失败，没有明确的容量限制。

**建议**

- 在 `format_snapshot` 中增加输出字节上限（例如与编辑上限同量级），超限时返回明确错误并清理临时文件。
- 为嵌套深度设置与显示缩进一致的硬上限，超出时拒绝预览或降级为原文显示。
- 增加对应回归测试，覆盖超深嵌套、超大输出和取消路径。

---

## 四、冗余逻辑与重复实现

以下问题不一定都值得立刻重构，但都属于明确的重复规则或重复状态。

### 1. 搜索查询上限重复校验

- `src/search.rs:125-131`：
  `text.is_empty() || text.len() > MAX_QUERY_BYTES`，错误文案 `"Enter a search query between 1 byte and 1 MiB in UTF-8"`。
- `src/search/matcher.rs:49-54`：
  再次检查同样的条件，错误文案完全相同。

`MatchProgram::compile` 只被 `SearchWorker` 调用，外层检查已经保证条件成立。建议保留一个权威入口，或把文案抽成常量。

### 2. 64 MiB 限制分散在多个层

- `src/session.rs:787`：`File exceeds 64 MiB`
- `src/edit.rs:324`：`This edit would exceed the 64 MiB limit...`
- `src/session/editing.rs:21`：`validate_range` 检查范围超过 64 MiB
- `src/ui/editor.rs:222`：复制选区再次检查 `EDIT_LIMIT_BYTES`

其中 `ui/editor.rs` 的复制检查在可编辑和只读路径上都可以由 `validate_range`/`read_text` 完成，属于重复防御。更重要的是，编辑上限和复制上限复用了同一个常量，未来调整其中一个会无意改变另一个。建议拆成 `MAX_EDIT_BYTES`、`MAX_COPY_BYTES`、`MAX_RANGE_BYTES`，或至少集中到一个 `limits` 模块。

### 3. 高亮词法器的辅助函数重复

- `is_identifier_start` 的三份基本相同实现：
  - `src/highlight/java.rs:53`
  - `src/highlight/python.rs:77`
  - `src/highlight/rust.rs:60`
- `word_len` 两份相同实现：
  - `src/highlight/python.rs:81`
  - `src/highlight/rust.rs:64`
- `Number` 状态机 5 份：
  - `java.rs:58`、`json.rs:40`、`python.rs:89`、`rust.rs:167`、`sql.rs:75`
- `finish_word` 5 种变体：
  - `json.rs:262`、`python.rs:31`、`rust.rs:119`、`shell.rs:93`、`sql.rs:249`

数字状态机确实存在语言差异，不建议强行统一；但相同的基础字符判断和“词尾提交”骨架可以抽到 `highlight/word.rs` 或 `highlight/lex.rs`，避免新增语言时复制粘贴。

### 4. 两套查找输入 UI

- 文档查找：`src/ui/find.rs`，`TYPE_DELAY = 180ms`。
- 终端查找：`src/ui/terminal/find.rs`，`TYPE_DELAY = 150ms`。

两者都实现：

- 输入框布局；
- `Aa`/`.*` 切换；
- 输入停顿后重新搜索；
- `regex_syntax::escape`；
- Enter/Shift+Enter/Esc。

可以抽出一个 `SearchField`/`QueryState`，只让“执行搜索”委托给不同后端。这样也能统一延迟、快捷键提示和错误展示。

### 5. 原子临时文件写入重复

- `src/save.rs:create_version` / `write_version`：
  - `tempfile` 创建；
  - 写入、flush；
  - `sync_all`；
  - `persist_noclobber` 或平台替换；
  - `sync_directory`。
- `src/transcode.rs:write_copy`：
  - 同样创建临时文件、写入、sync、persist、sync 目录；
  - 只是错误文案和权限策略不同。

可抽出 `write_new_file_atomically(parent, write)` 和 `replace_file_atomically(...)` 两个底层函数，`save` 负责权限/基线，`transcode` 负责编码转换。

### 6. 主题颜色分散

主题相关颜色目前分散在：

- `src/ui.rs:52` `ink_color`
- `src/ui/grid.rs:208` `editor_text_color`
- `src/ui/grid.rs:217` `syntax_inks`
- `src/ui/status.rs:147` `status_strip` 的固定绿色/青色
- `src/ui/scrollbar.rs:39` `ThumbState::color`
- `src/ui/dialog.rs:39` `surface`

没有统一的 `ui/theme.rs`/`Palette`。新增主题或调整对比度时需要改多处，容易不一致。建议集中为 `ThemePalette { editor_ink, syntax, status, scrollbar, dialog }`。

### 7. 行内“字节位置 ↔ 显示列”的实现有多份

- `src/viewport.rs:110` `Row::project_range`
- `src/ui/edit_cursor.rs:185` `row_hit`
- `src/ui/edit_cursor.rs:219` `row_cursor`
- `src/ui.rs:1197` `target_character`
- `src/ui.rs:1154` `match_bounds`
- `src/ui/status.rs` 通过 `row_cursor` 再次计算

这些实现目前大体一致，但都各自处理：

- 制表符展开；
- 宽字符；
- 组合符；
- 行尾预览字符；
- 换行续行边界。

建议在 `Row` 上增加权威方法：

- `column_at(DocumentOffset) -> Option<u64>`
- `offset_at_column(...) -> RowHit`
- `project_range` 作为范围版本

所有 UI 命中测试、状态栏、选区绘制统一调用，减少未来某个分支漏处理制表符/组合符的风险。

### 8. 测试辅助代码重复

- `src/ui/tests/editing.rs:5` `opened`
- `src/ui/tests/selection.rs:11/19` `open_path`/`open`
- `src/ui/terminal/tui_test.rs:8` `frame`
- `src/ui/terminal/vim_test.rs:8` `draw`
- `src/ui/terminal/locale_test.rs:13` `frame`
- `src/ui/terminal/find/tests.rs:10` `frame`
- `src/ui.rs:1283` `frame`、`ready`、`click`、`drag_primary` 等

可以建立 `src/ui/tests/support.rs` 和终端测试的公共 harness，减少每个测试模块自己搭 egui/终端环境。

### 9. 明确的冗余状态/死 API

- **`View.horizontal_max`**

  - 定义：`src/viewport.rs:181`
  - 赋值：`src/viewport/horizontal.rs:319`
  - 生产代码中不被读取；UI 使用自己的 `widest_visible_line` 和历史宽度。
  - 只出现在测试断言中。

  这说明“会话维护的横向最大值”和“UI 实际使用的横向范围”是两套状态。建议删除 `View.horizontal_max`，或让它成为唯一权威来源。

- **`EditSnapshot::is_empty`**

  - 定义：`src/edit.rs:174`
  - 未找到生产调用。

- **`Session::viewport_bytes_read`**

  - 定义：`src/session.rs:642`
  - 只用于测试读取量断言，却作为公开 API 暴露。

- **`word_wrap` 双份状态**

  - `Reader.word_wrap`（`ui.rs:75`）
  - `Session.word_wrap`（`session.rs:248`）
  - 通过 `use_session()` 和菜单手动同步（`ui.rs:165`、`ui.rs:299`）。

  目前测试覆盖了，但长期看应让 `Reader` 只保存 UI 偏好，`Session` 作为运行态唯一来源，或者反过来。

- **`Reader::new_terminal_window` 的临时未命名会话**

  - `Workspace::new_terminal_window` 先 `new_window(ctx, None, startup)` 创建一个未命名文档并启动读者线程，随后 `start_terminal` 将其替换。
  - 这是不必要的会话创建和线程启动；可以直接构造“只有终端”的工作区。

- **初始尺寸 48×120 重复**

  - `src/session.rs:295` 和 `342` 各写一次 `(48, 120)`。
  - 可提取 `INITIAL_DIMENSIONS` 或用一个 `ViewportSize` 类型。

### 10. 命名可读性

- `ui/grid.rs` 实际内容是 `RowInk`（语法着色），叫 `grid` 容易误解；建议 `ink.rs` 或 `row_ink.rs`。
- `src/format.rs` 实际是 `FileFormat`/`LineEnding`，与 `json_format`、`std::fmt` 容易混淆；建议 `file_format.rs`。
- `Reader` 实际是可读写的文档窗格，叫 `Reader` 会让新读者误以为只读；建议 `DocumentPane` 或 `DocumentView`。
- `SyntaxLanguage` 包含 `Log`、`ThreadDump`、`Properties`、`Markdown`，本质是“文件语法/格式”，不是纯语言；可考虑 `FileSyntax`。

---

## 五、测试、文档与工程化

### 测试

- 本次验证结果：
  - `cargo check --lib`：通过；
  - `cargo check --bins`：通过；
  - `cargo clippy --lib --bins -- -W clippy::all`：通过；
  - `cargo fmt --check`：通过；
  - `cargo test --tests`：**540 passed / 16 ignored**，全部未忽略测试通过。
- 测试质量总体很好，尤其是：
  - 读取字节数上限断言；
  - 索引未完成时的跳转；
  - 编码边界/非法字节；
  - 保存冲突和原子替换；
  - 终端真实 Shell 集成（已隔离）。
- 但测试组织不一致：
  - `ui.rs` 内嵌 2577 行测试；
  - `session.rs` 内嵌测试；
  - 同时又有 `ui/tests/*`、`tests/*`；
  - 终端测试的 harness 重复。
- 建议统一策略：生产文件只保留少量局部单元测试，较大的行为测试放到对应 `tests.rs`/`tests/` 模块。

### 文档

- `docs/editor-design.md` 的“目录与职责”表已经落后于实现：
  - 未列出 `ui/workspace.rs`、`ui/split.rs`、`ui/terminal/*`；
  - 未列出 `json_format.rs`、`class_preview.rs`、`macos_documents.rs`；
  - 表中说 `ui/file_actions.rs` 负责保存和退出确认，但实际 `workspace/departure.rs` 也承担了一部分；
  - `src/ui/grid.rs` 的职责描述与当前 `RowInk` 实现不完全对应。
- 建议把设计文档表按当前模块重新对齐，并把“模块依赖方向”和“哪些类型是公共 API”写清楚。

### 工程化

- 未发现 CI 配置；建议增加 macOS/Windows/Linux 的 `check + clippy + fmt + test` 矩阵，至少覆盖：
  - Windows 的 ConPTY/`windows-sys`；
  - macOS 的 AppKit/launcher；
  - Linux 的 shell/terminal 差异。
- `Cargo.toml` 没有 `rust-version`；项目使用 `edition = 2024` 和 let-chains，建议声明 MSRV，避免旧工具链直接失败。
- `vendor/jcdc-decompiler` 是约 5 万行的完整 fork，只修正了缩进；升级上游时需要维护较大 diff。建议在上游提交修复或记录明确的同步流程。
- `egui_commonmark` 的 `fetch` 特性是当前最需要审计的依赖能力，见 P0。

---

## 六、建议的改进顺序

1. **安全止血**
   - 禁止或限制 Markdown 远程图片；
   - 为 JSON 格式化增加输出大小上限或深度上限；
   - 补充对应测试，确保不会自动发起网络请求。

2. **低风险去重**
   - 合并搜索查询校验；
   - 拆分/集中 64 MiB 限制常量；
   - 删除或启用 `View.horizontal_max`、`EditSnapshot::is_empty`；
   - 抽公共高亮辅助函数；
   - 抽主题色板；
   - 清理测试 harness 重复。

3. **UI 状态重构**
   - 拆分 `ui.rs`；
   - 聚合 `Reader` 的滚动/跳转/通知状态；
   - 用单一 `ModalState` 驱动窗格禁用、快捷键屏蔽和关闭确认；
   - 把“轮询后台结果”的调用顺序集中到明确的 `update` 阶段。

4. **边界重构**
   - 决定 `lib + bin` 还是 `core + app`；
   - 把 Markdown 预览缓存迁到 UI 层；
   - 收窄 `Session` 的公共方法，按搜索/高亮/编辑/预览拆分能力；
   - 处理 JSON 预览的双 Session 不变量。

5. **异步与错误模型**
   - 抽 `CancellableTask`；
   - 用类型化错误替代 `io::ErrorKind` 的领域语义；
   - 增加统一诊断/日志通道，至少覆盖后台任务失败和文件变化。

6. **文档与 CI**
   - 更新设计文档目录表；
   - 增加平台 CI；
   - 声明 MSRV；
   - 为 vendor patch 建立升级检查清单。

---

## 七、需要产品/架构确认的点

1. Markdown 远程图片是产品需求，还是无意中由 `fetch` 特性打开？如果是需求，必须补超时、域名、确认和并发限制。
2. JSON 预览是否必须使用独立 `Session`？如果是为了复用搜索/高亮，建议把这个不变量写成显式类型，而不是 `source_session()` 约定。
3. `lib + bin` 的拆分是否主要为集成测试服务？如果是，可以考虑把 UI 收进库，减少当前大量 `pub` 暴露。
4. `View.horizontal_max` 是否计划给外部/未来消费者使用？目前生产代码未读取，建议删除或转为 UI 的唯一横向范围来源。
5. 用户可见文案目前中英文混用（例如 `Could not save...`、`无法格式化 JSON...`、状态栏英文）。需要明确统一策略，否则后续本地化成本会持续上升。

---

**结论：代码质量整体在“良好工程”区间，核心算法和测试基础扎实；当前最值得投入的是 UI 状态边界、库/UI 分层、异步任务模板和安全外部请求，而不是重写文档/编码/视口核心。** 本次仅分析，未修改任何代码。
