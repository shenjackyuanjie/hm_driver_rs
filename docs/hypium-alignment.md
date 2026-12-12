# Hypium 对齐记录

对齐版本：`26.0.1.105`。核查日期：2026-12-02。

公开常量 `hm_driver_rs::HYPIUM_ALIGNMENT_VERSION` 保存当前对齐版本。
`AgentCatalog::load()` 使用它校验 `assets/agents.json` 的 ZIP 和 wheel 来源字段。
升级时同时更新常量、来源清单和本记录，并验证 Agent 大小、内容及 SHA-256。

本文件同时作为仓库 Markdown 文档和 crate 的 Rust 代码文档使用。

## 核查来源

依据本地官方 `devecotesting-hypium-26.0.1.105.zip` 中的 Python OHOS 设备/UI API：

- `hypium-26.0.1.105.zip/CHANGELOG.txt`：包内最新条目仍为 `26.0.0.500`，
  未提供 `26.0.1.105` 专门条目。
- `hypium-26.0.1.105-py3-none-any.whl`：按当前统计口径，
  `action/device/uidriver.py` 有 114 个公开入口；既有功能清单的逐项行为核查仍以
  `.500` 为基础，`.105` 的入口差异待后续逐项审计。同时还检查
  `uidriver/ohos/uidriver.py`、`arkuidriver.py`、`by.py`、`uicomponent.py`、
  `uiwindow.py`、`model/basic_data_type.py`。
- OHOS 辅助模块：`clipboard.py`、`time_locale.py`、`system.py`、
  `font_manager.py`、`netcopilot.py`、`mouse.py`。
- `xdevice_devicetest-26.0.1.105-py3-none-any.whl`：五个 UITest Agent。

对照公开入口、底层命令/RPC、参数和生命周期，按下列功能清单记录当前实现。
官方 ZIP、wheel 和 Python 源码作为本地分析材料保存。

## 已有功能

| 功能 | Rust 接口与行为 |
| --- | --- |
| 设备发现与连接 | `discover_devices()`、`HmDriverBuilder::connect()`；选择设备、探测架构/UITest、推送 Agent、HDC forward、创建 RPC Driver |
| Agent 资源 | 前四个 Agent 与 `.500` 官方包一致；ARM64 新分支更新为 `v1.2.5`，大小和 SHA-256 与 `.105` 官方包一致；`v1.2.5` 为 `locally_verified`，按架构/版本选择，支持内嵌资源与外部目录 |
| 会话恢复与清理 | `recover()`、`close()`、远端引用清理；Element/Window 按代际重新定位 |
| 设备与屏幕信息 | `device_info()`、`display_size()`、`display_size_for()`、`display_density()`、`display_rotation()`、`wlan_ip()`；指定显示尺寸要求 API >= 18，显示密度要求 API >= 9 |
| 电源与解锁 | `screen_on()`、`screen_off()`、`toggle_screen_power()`、`screen_state()`、`unlock()`、`set_sleep_time()`、`restore_sleep_time()`、`suspend_display()`、`is_display_locked()` |
| 显示旋转 | `set_display_rotation()` 设置 0°/90°/180°/270°；`set_display_rotation_enabled()` 控制自动旋转，要求 API >= 9 |
| 触控操作 | 点击、双击、长按、指定时长长按、滑动、拖拽、抛滑、方向/区域滑动；支持绝对和归一化坐标 |
| 按键 | `press_key()`、`press_key_code()`、两/三键组合、返回与主页键；`KeyPressMode` 支持长按/双击，`move_cursor()` 移动当前焦点光标 |
| 多指手势 | `Gesture` / `GesturePath` 构造轨迹、停留和暂停，最多十根手指 |
| 指关节敲击 | `knuckle_knock()` 及位置/控件入口；单/双点、单/双次，API >= 22 |
| 指关节轨迹与圈选 | `perform_knuckle_gesture()`、`knuckle_select()` 及位置/控件入口，API >= 22；圈选半径显式校验为至少 50 像素 |
| 鼠标操作 | 点击、双击、长按及指定时长长按、滚轮、移动、轨迹移动、拖拽；点击/滚轮支持最多两个组合键 |
| 触控笔 | 点击、双击、带压力长按、滑动、注入自定义轨迹 |
| 触控板与表冠 | `touchpad_swipe()` 支持方向、手指数、速度和终点停留；`rotate_crown()` 支持正反向和速度 |
| 隐藏键盘与清空焦点文本 | `hide_keyboard()`；`clear_text_on_current_cursor()` 使用全选和删除键；隐藏键盘按官方系统 >= 7.0.0 条件使用 |
| 文本输入 | `Element::input_text()`、`input_text_at_with_mode()` 和 `Element::input_text_with_mode()` 支持 `InputTextMode`；`input_text_on_current_cursor()` 直接输入当前焦点，要求 API >= 20；默认 `HmDriver::input_text()` 仍使用 `(1, 1)` 坐标 |
| 剪贴板 | `write_clipboard()`、`read_clipboard()`、`clear_clipboard()`；支持空字符串和多行，读取保留内容空格，未知回显返回协议错误 |
| 深浅色模式 | `set_view_mode(ViewMode::Dark / Light)` |
| 系统时间/时区 | `set_system_time()`、`system_time()`、`set_timezone()`、`timezone()`；有效日期时间字符串和 IANA 时区 |
| 字体 | `font_name()`、`install_font()`、`uninstall_font()`；唯一临时路径、清理守卫、重复安装视为成功 |
| 网络模拟 | 启用/禁用、场景查询、内置/自定义场景启动、按 ID 停止/删除；另有 `start_network_simulation_by_id()`、`start_network_simulation()`、`stop_network_simulation()` 托管会话，API >= 20 |
| 应用管理 | 安装/卸载、`install_app_with_options()`、`start_app_with_params()`、启动/停止、清除数据、读取应用和 Ability 信息、`has_app()`、前台应用列表、URL 打开 |
| 文件与截图 | `push_file()`、`pull_file()`、`has_file()`、整屏截图及方式选择、本地保存、自定义 HDC forward |
| 设备日志 | `DeviceLogger` 支持 hilog 过滤、setup/restore、`start_log()` / `stop_log()` 和关键字次数检查；完整清理依赖 `stop_log()` 或 `close()` |
| Selector 与控件 | 属性/布尔条件、字符串匹配、前后关系、within、窗口和索引；查找、状态/属性读取、控件交互、滚动搜索、捏合 |
| UI 树与 XPath | 布局快照、本地遍历/谓词/Selector 查询、层级/类型/相对路径、JSON 保存/加载、XPath 1.0 |
| 等待与事件 | 显式等待及截止时间、Toast/UI 事件监听和读取、Toast 文本检查 |
| 窗口 | 查找、属性读取、聚焦、移动、调整大小、分屏、最大化/最小化、恢复和关闭 |
| 原始调用 | `call_hypium_api()`、`raw_shell()`；供调用方直接使用设备能力 |
| 阻塞门面 | 默认 `blocking` feature 提供同步 API |

`.500` 更新日志里的指关节、网络模拟、深色模式、时间/时区、隐藏键盘、剪贴板和
字体管理，均在上述已有功能中有对应实现。

## 待补功能：设备与显示

| 待补功能 | 官方入口/行为 | 当前基础 |
| --- | --- | --- |
| 多屏坐标 | `Point.to_dict()` 可携带 `displayId` | 现有 `Point` 包含 x/y |
| 多屏控件筛选 | `BySelector.inDisplay()` | 已有 Selector、UI 树和指定屏幕尺寸 |
| 多屏布局/坐标操作链 | 指定屏幕的布局、坐标和操作目标 | 已有 `display_size_for()`；待将显示 ID 贯穿查询及操作 |

## 待补功能：输入与手势

| 待补功能 | 官方入口/行为 | 当前基础 |
| --- | --- | --- |
| XPath 文本输入目标保持 | 点击查询目标后向该目标输入 | API >= 20 时已使用当前焦点输入；旧版或 API Level 未知时仍回退到坐标输入，目标保持待补 |
| 鼠标光标样式读取 | `Mouse.get_pointer_style()`：`uinput -M -q`；API >= 22、系统 >= 6.0.2 | 已有鼠标输入 |
| 自定义光标图片导出 | 拉取原始光标数据，解析并保存 PNG/JPEG，可指定尺寸 | 已有文件传输；待补图像解析 |
| 鼠标滚轮速度选项 | `mouseScroll(..., speed=None)` | 已有 Point、方向、步数和组合键 |
| 拖拽按压/持续时间选项 | `drag(..., press_time, drag_time)`、`dragBetween(..., duration)` | 已有速度型拖拽与自定义手势 |
| 触控笔拖拽便利入口 | `pen_drag()` 生成包含起点保持和移动的手势 | 可用 `perform_pen_gesture()` 组合 |
| 区域/全屏捏合 | `pinch_in/out(area=Rect/None)` | 已有控件捏合和多指轨迹 |
| 捏合方向/dead zone 选项 | 官方便利层支持水平/对角线及边缘范围 | 已有控件捏合和自定义手势 |
| 回桌面手势 | `swipe_to_home()` | 已有主页键、方向滑动和手势 |
| 返回手势 | `swipe_to_back(side, height, times)` | 已有返回键和手势 |
| 最近任务手势 | `swipe_to_recent_task()` | 已有轨迹移动和终点暂停 |

## 待补功能：应用、文件与查询便利入口

| 待补功能 | 官方入口/行为 | 当前基础 |
| --- | --- | --- |
| 区域截图裁剪 | `capture_screen(area=...)` | 已有整屏截图；待补本地图像裁剪 |
| 截图直接保存到设备 | `capture_screen(in_pc=False)` 的便利入口 | 已有主机截图和原始设备调用 |
| 控件状态切换便利入口 | `switch_component_status(component, checked)` | 可组合状态读取和点击 |
| 窗口属性断言便利入口 | `check_window()` / `check_current_window()` | 已有窗口查找和属性读取 |
| 窗口存在性断言便利入口 | `check_window_exist()` | 已有 `find_window()`，当前由调用方断言 |
| 控件属性断言便利入口 | `check_component()` | 已有控件属性和状态读取 |
| 控件存在性断言便利入口 | `check_component_exist()` | 已有 `exists()` / `wait_for()`，当前由调用方断言 |

## 待补功能：上层服务与识别

| 待补功能 | 官方入口/服务 | 当前基础 |
| --- | --- | --- |
| 图像查找 | `find_image()` | 已有截图 |
| 图像点击 | `touch_image()` | 已有截图、坐标点击 |
| 图像存在性检查 | `check_image_exist()` | 待增加匹配算法 |
| AI 控件定位 | 官方 AI widget finder | 已有 Selector、UI 树和 XPath |
| 自动弹窗服务 | `PopWindowService`、弹窗规则 | 已有窗口/控件查询与事件监听 |
| Launcher 工作流 | `Launcher.start_app()`、`clear_recent_task()` 等桌面操作 | 已有应用启动和手势 |
| 动作 hooks | `add_hook()`、`remove_hook()`、`remove_all_hooks()` | 当前由调用方组织操作流程 |
| 全局隐式等待 | `set/get_implicit_wait_time()` | 已有显式等待和截止时间 |
| 框架断言服务 | `Assert` 及报告集成 | 已有状态读取，Rust 调用方可自行断言 |
| HAP / ABC Agent 部署 | 官方 HAP / ABC / bin 模式选择 | 当前部署 `.so` Agent |
| 录屏/Captures | 测试录屏扩展 | 现有整屏截图用于现场分析 |
| 任务调度与运行状态持久化 | 框架级任务服务 | 当前以设备/UI 操作库提供能力 |

## 其他待补扩展

| 待补功能 | 用途 | 当前基础 |
| --- | --- | --- |
| OCR | 从截图识别文字 | 现有 Selector 文本查询与截图 |
| Inspector | 界面检查工具 | 现有 UI 树、XPath 和属性读取 |
| UI 树等待的单次采集截止时间 | 将一次布局采集纳入调用方总超时 | 当前在每次采集前检查截止时间，采集按 HDC 命令/传输超时执行 |

## 验证记录

- 已有自动验证：单元测试、模拟 HDC/RPC、文档测试、feature 组合编译、Clippy、
  格式检查、Cargo 打包清单和五个 Agent 的字节/哈希核验。第二轮复审的 unix 进程组
  清理测试在 WSL Ubuntu 22.04 上以真实子进程执行，同一环境还运行了全量单元测试。
- 2026-12-13：ARM64、API 26、UITest `7.0.0.1`，Agent `v1.2.5` 已独立完成部署、
  `localabstract` forward、RPC、UI 操作、显示与电源状态读取、应用和文件存在性查询、
  时间与时区读取。详见[真机验证范围](testing.md#真机验证范围)。旧版 `v1.2.3` 的验证记录不作替代。
- 待补真机验证：其他 Agent 分支、文本输入模式、多屏与显示/电源设置、应用启动与安装参数、
  托管网络、DeviceLogger、剪贴板、深浅色、时间与时区写入、字体及其他系统工具版本。

本轮将来源基线更新至 `26.0.1.105`，并替换 ARM64 新分支 Agent。自定义光标图片导出、
完整多屏、图像识别/OCR、Hooks/DFX 暂缓；后续逐项补齐后同步更新此清单。
