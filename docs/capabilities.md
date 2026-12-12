# 功能与用法

[返回首页](../README.md)

## 设备、屏幕和输入

- `device_info()`：产品名、型号、品牌、API 版本、系统版本、CPU ABI、WLAN IP、
  显示尺寸和旋转方向；
- `display_size()`、API Level 18 以上可用的 `display_size_for(display_id)`、
  `display_rotation()`、`set_display_rotation()`；
- API Level 9 以上可用的 `display_density()` 和 `set_display_rotation_enabled()`；
- `screen_on()`、`screen_off()`、`toggle_screen_power()`、`screen_state()` 和
  `unlock()`；
- `set_sleep_time()` 先亮屏再按毫秒设置临时熄屏时间，`restore_sleep_time()` 恢复系统
  设置；`suspend_display()` 直接挂起显示；`is_display_locked()` 优先读取
  `ScreenlockService.screenLocked`，字段缺失时回退到电源状态；
- `press_key_code()` 使用完整的 `KeyCode` 按键枚举，`press_key(u32)` 用于未类型化的
  平台扩展码（接受 `0..=3200`）；
- `press_key_combination()` 支持两个或三个按键，另有 `go_back()` 和 `go_home()`；
- `KeyPressMode` 支持普通、长按和双击；`press_key_with_mode()` /
  `press_key_code_with_mode()` 在长按和双击时使用设备端 `uinput`；
- `move_cursor()` 按方向移动当前焦点光标，支持 Left/Right/Up/Down/Begin/End，零次不操作；
- 绝对坐标和归一化坐标的点击、双击、长按，以及可指定持续时间的长按；
- 直线滑动、拖拽、抛滑、按方向滑动和 `wait_for_idle()`；
- `Gesture`/`GesturePath` 自定义多指轨迹，最多十根手指。采样间隔支持 10–100 毫秒，
  注入速度支持 200–40000；
- API Level 22 以上支持单/双指关节的单次或双次敲击、指关节自定义轨迹和闭合圈选，
  并同时提供绝对坐标、归一化位置、控件中心及阻塞接口；
- 鼠标左/中/右键点击、双击、长按、滚轮、移动和拖拽，点击与滚轮支持最多两个组合键；
- 触控笔点击、双击、带压力长按、滑动和自定义轨迹；
- 触控板多指四向滑动及终点停留，手表表冠正反向旋转；
- `hide_keyboard()` 隐藏软键盘，`clear_text_on_current_cursor()` 清空当前焦点输入框；
- `InputTextMode` 支持粘贴/追加选项，`input_text_at_with_mode()` 和
  `Element::input_text_with_mode()` 在指定模式时要求 API Level 20 及以上；
- `input_text_on_current_cursor()` 直接输入当前焦点，要求 API Level 20 及以上，文本会
  作为单个引用参数传给设备 shell。

`hide_keyboard()` 使用设备端 `testhelper`；工具缺失时返回 `DriverError::Unsupported`。

```rust,no_run
use hm_driver_rs::{CursorDirection, HmDriver, InputTextMode, KeyPressMode, Point, Result};

async fn input_modes(driver: &HmDriver) -> Result<()> {
    driver.press_key_with_mode(7, KeyPressMode::Long).await?;
    driver.move_cursor(CursorDirection::Left, 2).await?;
    driver.input_text_on_current_cursor("焦点文本").await?;
    driver
        .input_text_at_with_mode(
            Point::new(1, 1),
            "追加文本",
            Some(InputTextMode::default().addition(true)),
        )
        .await
}
```

`Position::normalized(x, y)` 的两个值都必须位于 `0.0..=1.0`，会按当前显示区域换算
到有效像素范围 `[0, width - 1]` 和 `[0, height - 1]`。方向滑动支持全屏、绝对坐标区域
和归一化坐标区域。

```rust,no_run
use hm_driver_rs::{Gesture, GesturePath, Position, Result, SwipeArea, SwipeDirection};
use std::time::Duration;

async fn gestures(driver: &hm_driver_rs::HmDriver) -> Result<()> {
    driver
        .click_position(Position::normalized(0.5, 0.5)?)
        .await?;
    driver
        .swipe_direction(SwipeDirection::Up, SwipeArea::FullScreen, 0.8, 2_000)
        .await?;
    driver
        .knuckle_knock_positions(&[Position::normalized(0.5, 0.5)?], 1)
        .await?;
    driver
        .knuckle_select_position(Position::normalized(0.5, 0.5)?, 80, 2_000)
        .await?;

    let path = GesturePath::new(
        Position::normalized(0.4, 0.5)?,
        Duration::from_millis(100),
    )?
    .move_to(
        Position::normalized(0.2, 0.5)?,
        Duration::from_millis(300),
    )?;
    driver.perform_gesture(&Gesture::new(path)).await
}
```

## 系统辅助能力（Hypium 26.0.1.105 基线）

官方包内 `CHANGELOG.txt` 的最新条目仍为 `26.0.0.500`，没有独立的 `26.0.1.105`
条目；以下按当前实现记录。接口均提供异步和 `blocking` 门面，通过原生 Rust 调用设备端工具：

| 能力 | 接口 | 官方标注的设备要求 |
| --- | --- | --- |
| 深浅色模式 | `set_view_mode(ViewMode::Dark / Light)` | `testhelper >= 1.0.0` |
| 系统时间 | `set_system_time()`、`system_time()` | `testhelper`，系统版本 >= 7.0.0 |
| IANA 时区 | `set_timezone()`、`timezone()` | `testhelper`，系统版本 >= 7.0.0 |
| 文本剪贴板 | `write_clipboard()`、`read_clipboard()`、`clear_clipboard()` | `testhelper`，系统版本 >= 7.0.0 |
| 字体管理 | `font_name()`、`install_font()`、`uninstall_font()` | `testhelper >= 1.0.0` |
| 网络模拟 | `enable_network_simulation()`、`disable_network_simulation()`、`network_scenarios()`，以及场景启停/删除接口 | `netcopilot`，API Level >= 20、系统版本 >= 6.0.0 |

工具不存在时返回 `DriverError::Unsupported`；网络模拟也会拒绝已知低于 20 的 API
Level，未知 API Level 时按工具能力探测。其余系统/工具版本要求是官方参考条件，
驱动先探测设备端工具，再执行对应子命令。命令执行失败返回 HDC 错误，无法识别的
回显返回 `DriverError::Protocol`。系统辅助能力的单元测试使用模拟 HDC 验证调用链；
实机覆盖范围见[验证记录](hypium-alignment.md#验证记录)。

- 时间使用有效的 `YYYY-MM-DD HH:MM:SS` 字符串，时区使用如 `Asia/Shanghai` 的
  IANA 标识；时区有效性最终由设备判断。
- 剪贴板允许多行文本和空字符串，拒绝 NUL；读取时保留内容空格与内部换行，只移除
  回显前缀和一组末尾行结束符。无法识别的输出返回协议错误。
- 字体文件推送到唯一命名的设备端临时路径，完成、错误或取消时尽力清理；已安装同一
  字体视为成功。卸载按字体名称调用，不是传入本地路径。
- `BuiltinNetworkScenario` 提供八个内置场景；`NetworkScenario::new()` 校验自定义
  场景名称与丢包率（`0.0..=1.0`），带宽和延迟使用非负整数，带宽单位沿用设备工具，
  延迟为毫秒。调用时会重新校验公开字段，拒绝 NaN、无穷大等非法参数。
- `start_custom_network_scenario()` 返回新场景 ID；启动失败时尽力删除刚创建的场景。
  通过 ID 显式 `stop_network_scenario()`、`delete_network_scenario()` 分别管理停止与删除。
  `close()` 清理会话资源；系统设置恢复和网络模拟停止由调用方安排。切换场景前先停止
  原场景，网络配置操作由调用方串行执行。
- 托管接口 `start_network_simulation_by_id()` / `start_network_simulation()` 会先停止
  上一个托管场景；`stop_network_simulation()` 停止当前场景，并在自定义场景停止后删除
  配置。启动命令发出前先把本地状态记为待确认：调用被取消、超时或输出无法识别时保留
  该状态，后续停止或新的托管启动仍会先停止该场景、再按需删除配置；准备阶段（API
  Level、工具探测、启用模拟）失败回到空闲状态。自定义场景被设备明确拒绝启动（带退出
  码，或 0 退出但回显失败标记）时会立即尝试删除刚创建的配置：删除成功回到空闲，删除
  失败保留「已停止、待删除」阶段并返回清理错误。自定义场景停止命令成功后同样进入该
  阶段，只有删除成功才回到空闲，重试只补做删除、不再重复发送停止命令。退出码未知
  （信号终止等）保留待确认状态，不做破坏性删除。托管会话期间不建议与显式场景 API
  混用，以免本地状态与设备状态不一致。

```rust,no_run
use hm_driver_rs::{HmDriver, NetworkScenario, Result, ViewMode};

async fn system_helpers(driver: &HmDriver) -> Result<()> {
    driver.set_view_mode(ViewMode::Dark).await?;
    driver.write_clipboard("Hello, HarmonyOS!").await?;
    let _text = driver.read_clipboard().await?;
    let _time = driver.system_time().await?;
    let _timezone = driver.timezone().await?;

    let scenario = NetworkScenario::new("弱网", 100_000, 500_000, 200, 200, 0.05, 0.01)?;
    let id = driver.start_custom_network_scenario(&scenario).await?;
    // 在此执行测试；实际应用应在测试失败时也安排这些清理操作。
    driver.stop_network_scenario(id).await?;
    driver.delete_network_scenario(id).await?;
    driver.disable_network_simulation().await
}
```

这些操作会改变系统设置、剪贴板、已安装字体或网络状态，应只在明确允许修改的测试
设备上调用，并由调用方恢复原状态。

## 应用管理

- `install_app()` / `uninstall_app()`：通过 HDC 安装和卸载应用；
- `install_app_with_options()` 将选项作为独立 HDC 参数，顺序为 install、options、package；
- `start_app()`：指定 bundle 和可选 Ability；不指定 Ability 时自动选择 main Ability；
- `start_app_with_params()` 在每个参数外加设备 shell 引用，不经过主机 shell；
- `stop_app()`、`clear_app()`；
- `app_info()`：返回 `bm dump` 的原始 JSON；
- `has_app()` 复用 `bm dump -n` 的查询路径并保留退出码、stdout 与 stderr：退出码
  为 0 且输出可解析为 JSON 时返回 `true`，明确不存在/未安装时返回 `false`。API 26
  对未安装包返回特定的模糊参数错误时，用 `bm dump -a` 的非空列表按完整包名复核；
  `Error: device offline`、`failed to ...` 等明确 HDC 错误（包括退出码为 0 但回显
  错误文本）返回 `DriverError::HdcCommand`，只有无法识别的成功输出返回 `Protocol`；
- `app_abilities()`、`main_ability_info()`、`main_ability()`：解析所有模块的 Ability，
  兼容根级和外层结果对象，并保留每项原始 JSON；
- `current_app()`：读取当前前台应用及 Ability；
- `open_url()`：使用系统浏览器或系统默认路由打开 URL。

`AppIdentifier` 和 Ability 名称会在进入设备命令前校验，避免把非法标识符拼入命令。
存在性查询依赖设备端输出格式和语言；无法识别的成功输出不会猜测为“不存在”。

```rust,no_run
use hm_driver_rs::{AppIdentifier, HmDriver, Result};
use std::path::Path;

async fn app_parameters(driver: &HmDriver) -> Result<()> {
    let bundle = AppIdentifier::new("com.example.app")?;
    driver
        .start_app_with_params(&bundle, Some("EntryAbility"), &["--demo".into()])
        .await?;
    driver
        .install_app_with_options(Path::new("app.hap"), &["-r".into()])
        .await?;
    let _installed = driver.has_app(&bundle).await?;
    let _exists = driver.has_file("/data/local/tmp/demo.txt").await?;
    Ok(())
}
```

## 文件、截图和 HDC forward

- `push_file()` / `pull_file()`：设备与主机之间传输文件；
- `has_file()` 对去除首尾空白后的路径执行 `ls -d -- <path>`，前导连字符不会被
  当作选项；空路径返回 `false`。优先检查 stderr 的缺失诊断；stderr 为空时兼容 HDC
  合并输出，只按 `ls: <本次路径>: <缺失原因>` 完整匹配 stdout。权限拒绝和设备离线
  返回 `DriverError::HdcCommand`，不会误判为路径缺失；
- `raw_shell()`：执行设备端 shell 并返回 `stdout`、`stderr` 和退出状态；
- `screenshot()` / `screenshot_to()`：自动截图，优先使用 `snapshot_display`，失败时
  回退到 UITest `screenCap`；
- `screenshot_with_method()` / `screenshot_to_with_method()`：显式选择
  `ScreenshotMethod::SnapshotDisplay` 或 `ScreenshotMethod::ScreenCap`；
- `list_forwards()`、`forward()`、`remove_forward()`：查询和管理自定义 HDC forward，
  不与 Driver 自己建立的 RPC forward 混用。

截图和 UI 树抓取使用的设备端临时文件带有清理守卫。调用被取消或发生错误时，驱动会
尽力移除这些临时文件。

## UI 树、Selector 和控件

`ui_tree()` 通过 `uitest dumpLayout` 获取当前界面，适合分析整棵树、父子关系和保存失败
现场。它会传输并解析完整布局，开销明显高于 RPC 元素查询。只需按属性定位或高频轮询
控件时，应优先使用 `Selector` 配合 `find()`、`find_all()`、`exists()` 或 `wait_for()`；
这些接口直接调用 Hypium RPC，不抓取完整 UI 树。

UI 树节点支持属性读取、bounds 解析、深度优先 `find()` 和 `find_all()`；还支持
`/0/1/2` 层级路径、`/Column/Text[1]` 类型路径、以 `..` 表示父节点的相对路径，以及
按 Selector 在本地快照中查询。`save_json()` / `load_json()` 可保存和加载离线快照。
解析器同时接受直接根节点和带 `root` 包装层的 JSON。

`Selector` 支持以下条件的链式组合：

- `id()`、`key()`、`text()`、`original_text()`、`type_name()`、`description()`、`hint()`；
- `selected()`、`checked()`、`enabled()`、`focused()`、`checkable()`、`clickable()`、
  `long_clickable()`、`scrollable()`；
- `before()`、`after()`、`within()`、`in_window()` 和结果 `index()`；
- 字符串匹配支持精确、包含、前缀、后缀、正则表达式和忽略大小写正则匹配
  （`MatchPattern`）。

通过 Driver 可以调用：

- `find()`、`find_all()`、`exists()`、`count()`、`click_if_exists()`；
- `wait_for()`、`wait_for_text()`、`wait_for_ui()`；
- `Element` 的属性、布尔状态、bounds、`all_properties()`、`original_text()`、`info()`；
- 控件点击、双击、长按、相对控件边界偏移点击、输入/清除文本、滚动到顶部/底部、
  横向或纵向滚动搜索、拖到其他控件、捏合缩放以及等待控件消失或属性变化。

Selector 链、未选中的控件引用和滚动搜索产生的临时引用会分批释放，避免长时间轮询
耗尽 Agent 端对象。

`find()` 和 `exists()` 遵循 Selector 的匹配列表索引（默认 `0`）；`find_all()` 和
`count()` 保留全部匹配。`info()` 顺序执行 15 次属性 RPC，汇总为类型化属性集合；
一次属性 RPC 使用 `all_properties()`。

`all_properties()` 需要 API Level 12 及以上。`original_text()` 在 API Level 20 及以上
调用 `Component.getOriginalText`，API Level 12 到 19 从 `Component.getAllProperties`
读取；低于 12 返回 `DriverError::Unsupported`。API Level 未知时会按这个顺序做能力探测，
且仅在方法不存在时回退，RPC、协议和设备通信错误仍原样返回。

## XPath

`xpath()`、`xpath_optional()`、`xpath_all()`、`xpath_exists()` 和
`xpath_click_if_exists()` 在当前 UI 树快照上执行 XPath 1.0 查询。`XPathElement` 保存
查询时的属性和 bounds 快照，并提供：

- 属性、全部属性、文本、bounds 和中心点读取；
- 点击、双击、长按和输入文本。

XPath 查询先抓取 UI 树，再在主机端构造 XML 并执行。
表达式须返回节点集合，标量结果或语法错误返回 `InvalidXPath`。
`XPathElement::exists()` 检查快照是否含有效 bounds，设备当前存在性使用
`HmDriver::xpath_exists()`；页面变化后重新查询可取得当前属性和坐标。

## DeviceLogger

`HmDriver::device_logger()` 返回共享任务状态的日志服务，支持设置过滤条件、开始前
setup 命令和停止后 restore 命令：

```rust,no_run
use hm_driver_rs::{HmDriver, Result};

async fn capture_log(driver: &HmDriver) -> Result<()> {
    let logger = driver.device_logger();
    logger.start_log("device.log").await?;
    // 在此执行需要收集日志的设备操作。
    logger.stop_log().await?;
    Ok(())
}
```

`start_log()` 会停止旧任务、执行 setup、清理旧 hilog 并启动长期 HDC 子进程。
`stop_log()` 负责终止进程、拉取日志、删除远端临时文件并执行 restore；`close()` 也会
停止日志任务。日志状态由 Driver 持有，释放 logger 句柄不会中断抓取，也不会丢失设备
临时路径与待执行的 restore；关闭开始后新的 `start_log()` 返回
`DriverError::DriverClosed`，进行中的启动会让关闭流程等待其结束。
`check_log()` 按“每行最多一次、实际次数精确等于 expected_times”判断；检查会先停止
抓取并在同一状态锁内打开日志文件，然后编译正则并读取该快照。非法正则不会留下仍在
运行的抓取任务，停止失败时优先返回清理错误；其他句柄重新启动抓取不会让本次检查读到
新文件。

过滤条件中 `regex = false` 时设备端使用 `grep -F` 按字面量匹配（`a.b` 不匹配
`acb`），`regex = true` 时使用 `grep -E`；`ignore_case` 以 `-i` 叠加，模式一律位于
`--` 之后。

## Toast、UI 事件和窗口

- `start_listen_toast()` / `get_latest_toast()`：监听并读取下一条 Toast；
- `start_listen_ui_event()` / `get_latest_ui_event()`：监听 `toastShow` 或 `dialogShow`，
  返回包名、文本、事件类型和 Agent 的扩展字段；
- 同一 Driver 只允许一个尚未读取的事件监听，读取、错误或取消都会结束本次监听；
- `find_window()` 使用 `WindowFilter` 按标题、包名、焦点或活动状态查找窗口；
- `current_window()`、`window_size()` 读取当前窗口；
- `UiWindow` 可读取包名、标题、bounds、模式和状态，并支持聚焦、移动、调整大小、
  分屏、最大化、最小化、恢复和关闭。

`UiWindow` 与 `Element` 一样记录会话代际。调用 `recover()` 后，旧窗口句柄会按原
`WindowFilter` 重新定位。

## 待补功能

本轮暂缓自定义光标图片导出、完整多屏、图像识别/OCR、Hooks/DFX；其他待补功能
逐项列在 [Hypium 对齐记录](hypium-alignment.md#待补功能设备与显示)。

其他平台扩展：

- Android 支持；
- iOS 支持；
- Windows Service 支持。
