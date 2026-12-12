# 更新日志

按版本记录公开 API、行为、依赖和使用要求的变化；新版本记录放在最前面。
开发期间将每次变更补入当前未发布版本，按新增、变更、修复、依赖和文档分类。
发布时将「未发布」替换为实际发布日期（`YYYY-MM-DD`），并固定对应 Git tag。

## 未发布

### 修复

- 兼容 API 26 `screenLocked` 表格，修正 HDC 合并输出时 `has_file()` 对缺失文件的误判。
- `has_app()` 遇到特定的模糊参数错误时，按完整包名复核设备包列表。
- 真机冒烟测试在错误或断言失败时也显式关闭会话，手势在预先准备的界面执行。

### 验证

- ARM64 Agent `v1.2.5` 在 API 26、UITest `7.0.0.1` 上通过[真机验证](docs/testing.md#真机验证范围)，标记为 `locally_verified`。

## 1.2.0

### 新增

- Hypium `26.0.1.105` 来源基线与 ARM64 Agent `v1.2.5`；其余四个 Agent 保持不变，
  版本分流和 `localabstract:uitest_socket` transport 沿用现有规则。
- `InputTextMode`、`input_text_at_with_mode()`、`Element::input_text_with_mode()` 和
  `input_text_on_current_cursor()`；`KeyPressMode`、`press_key_with_mode()`、
  `press_key_code_with_mode()` 以及 `CursorDirection` / `move_cursor()`。
- `DisplayDensity`、`display_density()`、`set_display_rotation_enabled()`、
  `set_sleep_time()`、`restore_sleep_time()`、`suspend_display()` 和 `is_display_locked()`。
- `start_app_with_params()`、`install_app_with_options()`、`has_app()` 和 `has_file()`。
- `start_network_simulation_by_id()`、`start_network_simulation()` 和
  `stop_network_simulation()` 托管网络会话。
- `DeviceLogger` 及 blocking 日志门面：支持 hilog 抓取、过滤、setup/restore 命令、
  停止清理和关键字次数检查。

### 变更

- `HYPIUM_ALIGNMENT_VERSION` 更新为 `26.0.1.105`。`v1.2.5` 保持
  `official_reference_only`，不继承 `v1.2.3` 的真机验证状态。
- API Level 20 及以上时，`XPathElement::input_text()` 使用当前焦点输入路径；旧版或
  API Level 未知时保留原坐标输入路径。

### 修复

- DeviceLogger 在拉取或远端删除失败时保留设备端日志以便重试；进程树终止采用
  TERM→KILL 升级，并在终止失败时继续执行可执行的 killall、拉取和 restore 清理。
  整理停止失败、restore 待重试和关键字精确次数检查语义，避免失败后丢失清理状态。
- `has_app()` 优先解析合法 JSON，不再把 JSON 内容中的 `not found` / `未安装`
  误判为不存在；无法识别的成功输出返回 `Protocol`。
- `has_file()` 只按 stderr 诊断行判定缺失：独立中文原因行或以不存在原因后缀结尾的
  诊断行返回 `false`；stdout 内容、警告文本、权限和协议错误不再误判。
- 复审修复：DeviceLogger 状态改由 Driver 长期持有，外部句柄全部释放后 `close()` 仍能
  停止抓取、拉取日志、删除设备临时文件并执行 restore；`start_log()` 与关闭共用门闩，
  关闭开始后启动返回 `DriverClosed`，进行中的启动会让关闭等待其结束。释放句柄不再
  终止本地进程。
- 复审修复：托管网络启动在发送启动命令前记录待确认状态；调用取消、超时或输出无法
  识别时保留该状态，后续 `stop_network_simulation()` 或新的托管启动会先停止并按需
  删除自定义配置，准备阶段失败回到空闲状态。
- 复审修复：进程终止在组长退出后继续检测进程组，后代忽略 TERM 时等待超时后对整个
  进程组发送 SIGKILL；Windows 保留 `taskkill /T /F`，其他平台回退直接强制终止。
  Unix 下只要进程组仍有存活成员就继续发送组信号，组长退出不再使 `try_wait()` 提前
  标记清理完成。
- 复审修复：`has_app()` 的查询路径保留退出码、stdout 与 stderr；合法 JSON 返回
  `true`，明确不存在/未安装返回 `false`，`Error: device offline`、`failed to ...`
  等明确 HDC 错误（包括退出码为 0 但回显错误文本）返回 `HdcCommand`，只有无法识别
  的成功输出返回 `Protocol`。
- 复审修复：`has_file()` 改用 `ls -d -- <path>`，缺失判定只读取 stderr 的诊断行，
  支持独立中文原因行；前导连字符路径、回显路径中的同名单词、stdout 内容和权限错误
  不再被误判为不存在。
- 复审修复：长短 HDC 命令的 DEBUG 日志记录脱敏命令行，`-t` / `--target` 后的参数与
  参数内出现的序列号原文都替换为 `<redacted>`；文件发送、接收和安装日志中的路径
  同样经由脱敏 helper 输出。
- 复审修复：`check_log()` / `check_not_exist_keyword()` 先在同一状态锁内停止抓取并
  打开日志文件，再编译正则并在锁外读取该快照；非法正则不会留下仍在运行的抓取任务，
  停止失败时优先返回清理错误。过滤字面量模式使用 `grep -F`，正则模式使用
  `grep -E`，两者都保留 `--`。
- 复审修复（第二轮）：托管自定义场景被设备明确拒绝启动（带退出码，或 0 退出但回显
  失败标记）时立即尝试删除刚创建的配置：删除成功回到空闲状态，删除失败返回清理错误
  并保留场景记录供后续重试（该阶段的本地状态在第三轮统一为「已停止、待删除」，重试
  只再做删除）；退出码未知（信号终止、超时）一律保留待确认，由后续停止或新的托管
  启动清理。按 ID 启动同样区分退出码未知，不再直接回到空闲状态。
- 复审修复（第三轮）：托管自定义场景的停止与删除拆成两个阶段。停止成功后进入「已停止、
  待删除」状态，只有删除配置成功才回到空闲；删除失败保留场景 ID，重试只再做删除，不再
  要求先成功发送停止命令，连续删除失败也不会丢失 ID。停止命令本身失败时保留原状态等待
  重试；设备明确拒绝启动后的清理失败同样停在「已停止、待删除」，不再回退到需要先停止
  的待确认状态。
- 复审修复（第三轮）：`has_app()` 的明确 HDC 错误识别扩展到 `Permission denied` /
  `Access denied`，退出码为 0 但回显权限拒绝时返回 `HdcCommand`，不再退化成
  `Protocol`；合法 JSON 仍优先判为已安装，明确缺失仍返回 `false`。
- 复审修复（第三轮）：`has_file()` 在退出码为 0 且 stderr 是设备离线、连接失败或权限
  拒绝时返回 `HdcCommand`，不再当作路径存在；缺失判定只匹配诊断原因后缀（已知缺失后缀
  或独立中文原因行），回显路径中含 `Permission denied` 不再遮盖真实的缺失后缀。
- 复审修复（第三轮）：公开文件与安装入口（`push_file()`、`pull_file()`、
  `install_app_with_options()`）的 DEBUG 日志只记录操作类别；HDC 命令行日志中
  `file send` / `file recv` 的路径操作数与 `install` 的包路径替换为 `<path>`，
  日志不再出现主机或设备原始路径。

### 文档与测试

- 修正 `HmDriver::close()` 文档：再次关闭会重试日志清理，仍失败则返回该错误。
- 补充本轮 API 的用法、feature/API Level 限制、DeviceLogger 清理要求、托管与显式
  网络 API 的混用限制，以及存在性查询对设备输出的依赖。
- 补充复审修复后的语义：logger 句柄释放与关闭门闩、托管网络待确认状态、进程组终止、
  查询路径的退出码与诊断分类、`has_file()` 的 stderr 诊断、命令行与文件日志脱敏，
  以及 `grep -F` / `grep -E` 两种过滤方言。
- 主机侧验证覆盖单元测试、模拟 HDC/RPC、feature 组合、文档测试、Clippy、格式检查、
  Cargo 打包清单和五个 Agent 的字节/哈希核验；复审修复新增挂起命令取消、并发启动/
  关闭、重复关闭、字面量过滤和 unix 真实进程组清理的回归测试。
- 第二轮复审在 WSL Ubuntu 22.04 上执行 unix 真实进程组清理测试，并补充模拟 HDC
  覆盖：自定义场景拒绝后删除、删除失败重试、信号终止保留待确认；`has_app()` 的
  `device offline` 诊断；`has_file()` 的 stderr 诊断与 stdout 干扰；文件日志脱敏；
  以及非法正则先停止抓取。
- 第三轮复审补充的回归测试：托管停止/删除分阶段的可重试路径（首次删除失败后只重试
  删除、连续删除失败保留 ID、停止命令失败重试、待确认场景同样覆盖）、`has_app()` /
  `has_file()` 的零退出码离线与权限诊断、回显路径含 `Permission denied` 时的真实缺失
  后缀判定，以及公开入口日志不含原始路径（捕获 tracing 事件校验）。
- 本轮新增能力均尚未完成真机验证；`v1.2.5` 的连接、部署、forward、RPC 与 UI 操作
  仍列为待补真机验证。第三轮复审同样只在主机侧（Windows 与 WSL Ubuntu 22.04）验证，
  未执行真实设备命令。

[查看相对 1.1.0 的变更](https://github.com/shenjackyuanjie/hm_driver_rs/compare/v1.1.0...HEAD)

## 1.1.0（2026-10-08）

### 新增

- 深浅色模式、系统时间和 IANA 时区设置/读取、文本剪贴板及字体管理接口。
- 网络模拟启用/禁用、场景查询、内置/自定义场景启动及按 ID 停止/删除接口。
- `ViewMode`、`BuiltinNetworkScenario`、`NetworkScenario` 和
  `NetworkScenarioInfo` 公开类型；上述系统辅助能力同时提供异步与阻塞 API。
- `HYPIUM_ALIGNMENT_VERSION` 公开常量，记录官方 Hypium 对齐版本并用于
  Agent catalog 来源校验。

### 变更

- 官方 Hypium 对齐版本更新至 `26.0.0.500`；五个 Agent 与 `.400` 的内容及
  SHA-256 一致，沿用现有架构/版本选择和 transport 规则。
- 最低 Rust 版本由 `1.86` 调整为 `1.88`，与现有 let chains 写法一致。

### 修复

- 剪贴板读取按数据前缀识别正文，正确读取含 `Error:`、`[Fail]` 等文本的内容。
- 隐藏键盘的工具探测在 `testhelper` 缺失时返回 `DriverError::Unsupported`。

### 依赖

- Tokio 宏改由开发依赖启用，多线程 runtime 随 `blocking` feature 启用，
  移除未使用的 `test-util`。
- 按使用场景精简 tracing 和 SHA-2 features，移除 `tracing-attributes` 和
  `const-oid` 依赖。
- 移除 `thiserror` 直接依赖，手写 `DriverError` 的 `Display`、`Error` 和
  `From` 实现，保留错误消息、source 链及 I/O、JSON 错误转换。

### 文档与测试

- 补齐阻塞窗口方法及同步门面的 `//!` 文档，统一链接异步 API 的详细说明，
  记录同步条件闭包的执行与超时语义；启用公开项缺失文档警告，补充 Rustdoc、
  文档测试与 MSRV 检查指南。
- 补齐公开 API 的参数、返回值、错误条件和生命周期说明，新增 crate 接入、Selector、
  UI 快照、Gesture 和 Agent 解析文档示例，补充领域模块的 `//!` 职责说明及入口导航。
- 修正恢复后句柄重新定位、`Element::info()` 多次 RPC、XPath 快照存在性、索引和
  类型路径等说明；按当前实现区分异步查询、UI 树采集与同步条件等待的超时范围，
  将 UI 树等待单次采集的截止时间列为待补扩展。
- 精简 README，将接入、功能、Agent 兼容性和测试指南拆到 `docs/`。
- 新增 [Hypium 对齐记录](docs/hypium-alignment.md)，逐项列出已有功能、待补
  功能和验证记录；同一份内容收录在 crate 文档中。
- 明确 Driver 默认坐标文本输入和 XPath 文本输入的现有调用路径，修正 Rustdoc 链接。
- 新增模拟 HDC 系统辅助测试，以及覆盖错误格式、source 链和 `?` 转换的回归测试。
- 建立本更新日志，并在 README 添加入口。

[查看相对 1.0.1 的变更](https://github.com/shenjackyuanjie/hm_driver_rs/compare/v1.0.1...v1.1.0)

## 1.0.1

### 修复

- HDC 失败检测支持行内 `msg:error:` 和 `failed to install` 标记，正确返回
  应用安装失败，并增加对应回归测试。

[查看相对 1.0.0 的变更](https://github.com/shenjackyuanjie/hm_driver_rs/compare/v1.0.0...v1.0.1)

## 1.0.0

### 新增

- 首个 `1.x` 版本，提供基于 HDC 和官方 UITest Agent 的原生 Rust 异步驱动，
  以及默认启用的阻塞门面和内嵌 Agent。
- 设备发现/连接、应用与文件管理、截图、会话恢复和资源清理。
- Selector、控件交互、UI 树、XPath、Toast/UI 事件和窗口管理。
- 触控、多指、指关节、鼠标、触控笔、触控板和表冠输入。

### 许可

- crate 采用 Apache-2.0 许可，官方 Agent 和参考项目记录在
  [第三方说明](THIRD_PARTY_NOTICES.md)中。

[查看 1.0.0 源码](https://github.com/shenjackyuanjie/hm_driver_rs/tree/v1.0.0)
