//! 设备、坐标、应用、输入、窗口与系统辅助的公共数据类型。
//!
//! [`DeviceSerial`] 封装敏感设备标识，[`AppIdentifier`] 校验设备命令中的应用标识。
//! [`Position`] 接受绝对像素或归一化位置，[`Bounds`] 解析布局边界；其余枚举与结构
//! 为 Driver API 提供状态、操作选项和返回值。各类型的方法说明定义单位、取值范围与转换规则。

use crate::{DriverError, Result};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::net::IpAddr;

/// 设备序列号。格式化和调试输出始终脱敏。
#[derive(Clone)]
pub struct DeviceSerial(SecretString);

impl DeviceSerial {
    /// 创建序列号包装类型。
    pub fn new(value: impl Into<Box<str>>) -> Self {
        Self(SecretString::from(value.into()))
    }

    /// 显式取得原始序列号。调用方不得将结果写入日志。
    pub fn expose_secret(&self) -> &str {
        self.0.expose_secret()
    }
}

impl PartialEq for DeviceSerial {
    /// 比较两个设备序列号的明文值，返回 bool；输出和日志仍保持脱敏。
    fn eq(&self, other: &Self) -> bool {
        self.expose_secret() == other.expose_secret()
    }
}

impl Eq for DeviceSerial {}

impl fmt::Debug for DeviceSerial {
    /// 输出固定脱敏调试文本 `DeviceSerial(<redacted>)`，不泄露序列号。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DeviceSerial(<redacted>)")
    }
}

impl fmt::Display for DeviceSerial {
    /// 输出固定 `<redacted>` 占位符，不泄露序列号。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Builder 的设备选择策略。
#[derive(Clone, Debug, Default)]
pub enum DeviceSelector {
    /// 仅有一台在线设备时自动选择。
    #[default]
    Auto,
    /// 使用指定序列号。
    Serial(DeviceSerial),
}

/// HDC 报告的设备状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceStatus {
    /// 设备在线。
    Online,
    /// 设备离线。
    Offline,
    /// 设备未授权。
    Unauthorized,
    /// 未知状态。
    Unknown(String),
}

/// 发现到的设备摘要。
#[derive(Clone, Debug)]
pub struct DeviceDescriptor {
    /// 设备序列号。
    pub serial: DeviceSerial,
    /// 设备状态。
    pub status: DeviceStatus,
    /// 设备详情。
    pub details: Vec<String>,
}

/// 屏幕绝对像素坐标，原点为显示区域左上角，向右/下为正方向。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Point {
    /// 横坐标。
    pub x: i32,
    /// 纵坐标。
    pub y: i32,
}

impl Point {
    /// 使用给定的 x、y 坐标创建一个绝对坐标点。
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

/// 0 到 1 范围内的归一化坐标。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NormalizedPoint {
    /// 归一化后的横坐标。
    pub x: f64,
    /// 归一化后的纵坐标。
    pub y: f64,
}

impl NormalizedPoint {
    /// 创建一个归一化坐标点，坐标值须为有限数且在 `0.0..=1.0` 内，否则返回 [`DriverError::InvalidCoordinate`]。
    pub fn new(x: f64, y: f64) -> Result<Self> {
        if x.is_finite() && y.is_finite() && (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) {
            Ok(Self { x, y })
        } else {
            Err(DriverError::InvalidCoordinate(
                "归一化坐标必须位于 0 到 1".into(),
            ))
        }
    }

    /// 按显示区域换算为绝对像素坐标，四舍五入到整数。
    ///
    /// `0` 对应首个像素，`1` 对应 `width - 1` / `height - 1`；显示尺寸须非零，
    /// 最大像素坐标须能放入 `i32`，否则返回 [`DriverError::InvalidCoordinate`]。
    /// 坐标范围由 [`new`](Self::new) 验证；直接修改公开字段后应维持该范围。
    pub fn resolve(self, display: DisplaySize) -> Result<Point> {
        let max_x = display
            .width
            .checked_sub(1)
            .ok_or_else(|| DriverError::InvalidCoordinate("显示宽度不能为 0".into()))?;
        let max_y = display
            .height
            .checked_sub(1)
            .ok_or_else(|| DriverError::InvalidCoordinate("显示高度不能为 0".into()))?;
        let max_x = i32::try_from(max_x)
            .map_err(|_| DriverError::InvalidCoordinate("显示宽度超出范围".into()))?;
        let max_y = i32::try_from(max_y)
            .map_err(|_| DriverError::InvalidCoordinate("显示高度超出范围".into()))?;
        Ok(Point::new(
            (self.x * f64::from(max_x)).round() as i32,
            (self.y * f64::from(max_y)).round() as i32,
        ))
    }
}

/// 可接受绝对或归一化坐标的位置。
///
/// 绝对坐标原样使用；归一化坐标在注入时按当前显示尺寸换算，`1` 对应最后一个像素。
///
/// ```
/// use hm_driver_rs::{DisplaySize, Point, Position};
/// # fn main() -> hm_driver_rs::Result<()> {
/// let display = DisplaySize { width: 1080, height: 1920 };
/// let point = Position::normalized(0.5, 0.25)?.resolve(display)?;
/// assert_eq!(point, Point::new(540, 480));
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Position {
    /// 绝对坐标。
    Absolute(Point),
    /// 归一化坐标。
    Normalized(NormalizedPoint),
}

impl Position {
    /// 使用绝对坐标创建一个位置。
    pub const fn absolute(x: i32, y: i32) -> Self {
        Self::Absolute(Point::new(x, y))
    }

    /// 使用归一化坐标创建一个位置。
    pub fn normalized(x: f64, y: f64) -> Result<Self> {
        NormalizedPoint::new(x, y).map(Self::Normalized)
    }

    /// 绝对坐标原样返回，归一化坐标按 [`NormalizedPoint::resolve`] 换算。
    pub fn resolve(self, display: DisplaySize) -> Result<Point> {
        match self {
            Self::Absolute(point) => Ok(point),
            Self::Normalized(point) => point.resolve(display),
        }
    }
}

impl From<Point> for Position {
    /// 把绝对 Point 转换为 Position::Absolute，不修改坐标。
    fn from(value: Point) -> Self {
        Self::Absolute(value)
    }
}

impl From<NormalizedPoint> for Position {
    /// 把 NormalizedPoint 转换为 Position::Normalized，不执行显示尺寸换算。
    fn from(value: NormalizedPoint) -> Self {
        Self::Normalized(value)
    }
}

/// 控件边界。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bounds {
    /// 左边界。
    pub left: i32,
    /// 上边界。
    pub top: i32,
    /// 右边界。
    pub right: i32,
    /// 下边界。
    pub bottom: i32,
}

impl Bounds {
    /// 返回控件边界的中心点坐标。
    pub const fn center(self) -> Point {
        Point::new((self.left + self.right) / 2, (self.top + self.bottom) / 2)
    }

    /// 检查边界是否有效（right >= left 且 bottom >= top）。
    pub const fn is_valid(self) -> bool {
        self.right >= self.left && self.bottom >= self.top
    }

    /// 返回边界的宽度（right - left）。
    pub const fn width(self) -> i32 {
        self.right - self.left
    }

    /// 返回边界的高度（bottom - top）。
    pub const fn height(self) -> i32 {
        self.bottom - self.top
    }

    /// 解析 bounds 对象、四整数数组或 [`parse_text`](Self::parse_text) 支持的字符串。
    ///
    /// 对象字段为 `left`、`top`、`right`、`bottom`；整数须可表示为 `i32`。
    /// 字段/格式错误或右/下边界小于左/上边界时返回 `None`。
    pub fn parse_value(value: &serde_json::Value) -> Option<Bounds> {
        match value {
            serde_json::Value::Object(object) => {
                let integer = |name: &str| {
                    object
                        .get(name)?
                        .as_i64()
                        .and_then(|v| i32::try_from(v).ok())
                };
                Some(Bounds {
                    left: integer("left")?,
                    top: integer("top")?,
                    right: integer("right")?,
                    bottom: integer("bottom")?,
                })
            }
            serde_json::Value::Array(values) if values.len() == 4 => {
                let mut numbers = [0_i32; 4];
                for (index, value) in values.iter().enumerate() {
                    numbers[index] = i32::try_from(value.as_i64()?).ok()?;
                }
                Some(Bounds {
                    left: numbers[0],
                    top: numbers[1],
                    right: numbers[2],
                    bottom: numbers[3],
                })
            }
            serde_json::Value::String(value) => Bounds::parse_text(value),
            _ => None,
        }
        .filter(|bounds| bounds.is_valid())
    }

    /// 解析官方 `uitest` 常见的 bounds 文本形式，例如 `[1,2][30,40]`。
    pub fn parse_text(value: &str) -> Option<Bounds> {
        let numbers: Vec<i32> = value
            .split(|ch: char| !ch.is_ascii_digit() && ch != '-')
            .filter(|part| !part.is_empty())
            .filter_map(|part| part.parse().ok())
            .collect();
        if numbers.len() != 4 {
            return None;
        }
        let bounds = Bounds {
            left: numbers[0],
            top: numbers[1],
            right: numbers[2],
            bottom: numbers[3],
        };
        bounds.is_valid().then_some(bounds)
    }
}

/// 显示区域大小。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplaySize {
    /// 显示宽度（像素）。
    pub width: u32,
    /// 显示高度（像素）。
    pub height: u32,
}

/// 显示密度。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayDensity {
    /// 横向密度。
    pub x: u32,
    /// 纵向密度。
    pub y: u32,
}

/// 显示旋转方向。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum DisplayRotation {
    /// 默认方向（0 度）。
    Rotation0 = 0,
    /// 顺时针旋转 90 度。
    Rotation90 = 1,
    /// 顺时针旋转 180 度。
    Rotation180 = 2,
    /// 顺时针旋转 270 度。
    Rotation270 = 3,
}

impl TryFrom<u64> for DisplayRotation {
    type Error = DriverError;

    /// 把 0..=3 整数映射为旋转方向；其他值返回 Protocol。
    fn try_from(value: u64) -> Result<Self> {
        match value {
            0 => Ok(Self::Rotation0),
            1 => Ok(Self::Rotation90),
            2 => Ok(Self::Rotation180),
            3 => Ok(Self::Rotation270),
            _ => Err(DriverError::Protocol("显示旋转值超出范围".into())),
        }
    }
}

/// 设备系统与显示信息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    /// 产品名称。
    pub product_name: String,
    /// 设备型号。
    pub model: String,
    /// 设备品牌。
    pub brand: String,
    /// API 版本。
    pub api_version: Option<u32>,
    /// 系统版本。
    pub system_version: String,
    /// CPU ABI。
    pub cpu_abi: String,
    /// WLAN IP 地址。
    pub wlan_ip: Option<IpAddr>,
    /// 显示区域大小。
    pub display_size: DisplaySize,
    /// 显示旋转方向。
    pub display_rotation: DisplayRotation,
}

/// 设备当前屏幕电源状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScreenState {
    /// 屏幕未激活。
    Inactive,
    /// 屏幕休眠。
    Sleep,
    /// 屏幕唤醒。
    Awake,
    /// 未知状态。
    Unknown(String),
}

/// 系统界面显示模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
    /// 深色模式。
    Dark,
    /// 浅色模式。
    Light,
}

impl ViewMode {
    /// 返回设备命令使用的模式值。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }
}

/// 官方内置网络模拟场景。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum BuiltinNetworkScenario {
    /// 进出电梯。
    Elevator = 1,
    /// 离家断开 WLAN。
    HomeWifiDisconnect = 2,
    /// 到家连接 WLAN。
    HomeWifiConnect = 3,
    /// 人员拥挤的饭堂。
    CrowdedCafeteria = 4,
    /// 信号弱的地库。
    UndergroundGarage = 5,
    /// 乘坐地铁。
    Subway = 6,
    /// 乘坐高铁并发生多 SIM 切换。
    HighSpeedRail = 7,
    /// 高速公路自驾。
    HighwayDriving = 8,
}

impl BuiltinNetworkScenario {
    /// 返回设备端场景 ID。
    pub const fn id(self) -> u32 {
        self as u32
    }
}

/// 自定义网络模拟场景参数。
///
/// [`new`](Self::new) 及场景启动时校验：名称非空且无控制字符，丢包率为有限数，
/// 范围 `0.0..=1.0`；非法值返回 [`DriverError::InvalidArgument`]。
/// 带宽/延迟以给定整数传递给设备工具。
#[derive(Clone, Debug, PartialEq)]
pub struct NetworkScenario {
    /// 场景名称。
    pub name: String,
    /// 上行带宽，单位由设备端 `netcopilot` 定义。
    pub uplink_bandwidth: u64,
    /// 下行带宽，单位由设备端 `netcopilot` 定义。
    pub downlink_bandwidth: u64,
    /// 上行延迟，单位毫秒。
    pub uplink_latency: u64,
    /// 下行延迟，单位毫秒。
    pub downlink_latency: u64,
    /// 上行丢包率，范围 `0.0..=1.0`。
    pub uplink_drop_rate: f64,
    /// 下行丢包率，范围 `0.0..=1.0`。
    pub downlink_drop_rate: f64,
}

impl NetworkScenario {
    /// 创建并校验自定义网络模拟场景。
    ///
    /// 带宽和延迟按给定整数传给设备工具；两个丢包率须为 `0.0..=1.0` 内的有限数，
    /// 名称须非空且不含控制字符。返回校验通过的场景；非法值返回
    /// [`DriverError::InvalidArgument`]。本方法只构造主机配置，不启动设备模拟。
    ///
    /// ```
    /// use hm_driver_rs::NetworkScenario;
    /// # fn main() -> hm_driver_rs::Result<()> {
    /// let scenario = NetworkScenario::new(
    ///     "弱网", 1_000_000, 2_000_000, 20, 40, 0.01, 0.02,
    /// )?;
    /// assert_eq!(scenario.name, "弱网");
    /// # Ok(())
    /// # }
    /// ```
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        name: impl Into<String>,
        uplink_bandwidth: u64,
        downlink_bandwidth: u64,
        uplink_latency: u64,
        downlink_latency: u64,
        uplink_drop_rate: f64,
        downlink_drop_rate: f64,
    ) -> Result<Self> {
        let scenario = Self {
            name: name.into(),
            uplink_bandwidth,
            downlink_bandwidth,
            uplink_latency,
            downlink_latency,
            uplink_drop_rate,
            downlink_drop_rate,
        };
        scenario.validate()?;
        Ok(scenario)
    }

    /// 校验名称非空无控制字符、丢包率为 0..=1 有限数；非法返回 InvalidArgument。
    pub(crate) fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty() || self.name.chars().any(char::is_control) {
            return Err(DriverError::InvalidArgument(
                "网络模拟场景名称不能为空或包含控制字符".into(),
            ));
        }
        if !self.uplink_drop_rate.is_finite()
            || !self.downlink_drop_rate.is_finite()
            || !(0.0..=1.0).contains(&self.uplink_drop_rate)
            || !(0.0..=1.0).contains(&self.downlink_drop_rate)
        {
            return Err(DriverError::InvalidArgument(
                "网络模拟丢包率必须位于 0.0 到 1.0".into(),
            ));
        }
        Ok(())
    }
}

/// 设备端网络模拟场景摘要。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkScenarioInfo {
    /// 场景 ID。
    pub id: u32,
    /// 场景名称。
    pub name: String,
}

/// 打开 URL 时使用的目标。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OpenUrlMode {
    /// 通过系统浏览器打开。
    #[default]
    SystemBrowser,
    /// 使用系统默认的 URL 路由规则。
    Default,
}

/// 截图命令选择。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScreenshotMethod {
    /// 优先使用 snapshot_display，失败时回退到 UITest screenCap。
    #[default]
    Auto,
    /// 使用 `snapshot_display` 截图，返回 JPEG 字节。
    SnapshotDisplay,
    /// 使用 `uitest screenCap` 截图，返回 PNG 字节。
    ScreenCap,
}

/// HDC forward 的端点。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForwardEndpoint {
    /// TCP 端点。
    Tcp(u16),
    /// 本地抽象套接字端点。
    LocalAbstract(String),
    /// 其他类型的端点。
    Other(String),
}

/// 一条 HDC forward 映射。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForwardEntry {
    /// 本地端点。
    pub local: ForwardEndpoint,
    /// 远程端点。
    pub remote: ForwardEndpoint,
}

/// 页面滑动方向。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwipeDirection {
    /// 向上滑动。
    Up,
    /// 向下滑动。
    Down,
    /// 向左滑动。
    Left,
    /// 向右滑动。
    Right,
}

/// 鼠标按键。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum MouseButton {
    /// 鼠标左键。
    #[default]
    Left = 0,
    /// 鼠标右键。
    Right = 1,
    /// 鼠标中键。
    Middle = 2,
}

impl MouseButton {
    /// 返回设备 API 使用的鼠标按键数值，不执行设备操作。
    pub(crate) const fn value(self) -> u8 {
        self as u8
    }
}

/// 控件文本输入模式。
///
/// 未设置的选项不会序列化；显式设置的 `false` 会保留。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputTextMode {
    /// 是否指定通过剪贴板粘贴输入。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paste: Option<bool>,
    /// 是否追加到控件已有文本之后。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub addition: Option<bool>,
}

impl InputTextMode {
    /// 设置是否指定通过剪贴板粘贴输入。
    pub fn paste(mut self, value: bool) -> Self {
        self.paste = Some(value);
        self
    }

    /// 设置是否追加到控件已有文本之后。
    pub fn addition(mut self, value: bool) -> Self {
        self.addition = Some(value);
        self
    }
}

/// 单个按键的触发模式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyPressMode {
    /// 普通单次按键。
    #[default]
    Normal,
    /// 长按按键。
    Long,
    /// 双击按键。
    Double,
}

/// 输入框中光标移动的方向。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorDirection {
    /// 向左移动。
    Left,
    /// 向右移动。
    Right,
    /// 向上移动。
    Up,
    /// 向下移动。
    Down,
    /// 移动到文本开头。
    Begin,
    /// 移动到文本末尾。
    End,
}

/// UI 事件监听类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiEventType {
    /// Toast 出现。
    ToastShow,
    /// Dialog 出现。
    DialogShow,
}

impl UiEventType {
    /// 返回 Agent API 使用的事件名称 toastShow 或 dialogShow。
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::ToastShow => "toastShow",
            Self::DialogShow => "dialogShow",
        }
    }
}

/// UITest Agent 返回的一次 UI 事件。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UiEvent {
    /// 产生事件的应用包名。
    #[serde(rename = "bundleName", default)]
    pub bundle_name: Option<String>,
    /// 事件关联文本。
    #[serde(default)]
    pub text: Option<String>,
    /// 控件或事件类型，如 `Toast`、`AlertDialog`。
    #[serde(rename = "type", default)]
    pub event_type: Option<String>,
    /// Agent 返回的其他字段。
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// 窗口显示模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum WindowMode {
    /// 全屏窗口。
    Fullscreen = 0,
    /// 主分屏窗口。
    Primary = 1,
    /// 次分屏窗口。
    Secondary = 2,
    /// 悬浮窗口。
    Floating = 3,
}

impl TryFrom<i64> for WindowMode {
    type Error = DriverError;

    /// 把 0..=3 整数映射为窗口模式；未知值返回 Protocol。
    fn try_from(value: i64) -> Result<Self> {
        match value {
            0 => Ok(Self::Fullscreen),
            1 => Ok(Self::Primary),
            2 => Ok(Self::Secondary),
            3 => Ok(Self::Floating),
            _ => Err(DriverError::Protocol(format!("未知窗口模式：{value}"))),
        }
    }
}

/// 调整窗口大小时选择的边缘或角点，传给 [`crate::UiWindow::resize`]。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ResizeDirection {
    /// 从左边缘调整。
    Left = 0,
    /// 从右边缘调整。
    Right = 1,
    /// 从上边缘调整。
    Up = 2,
    /// 从下边缘调整。
    Down = 3,
    /// 从左上角调整。
    LeftUp = 4,
    /// 从左下角调整。
    LeftDown = 5,
    /// 从右上角调整。
    RightUp = 6,
    /// 从右下角调整。
    RightDown = 7,
}

impl ResizeDirection {
    /// 返回设备 API 使用的调整方向数值，不执行设备操作。
    pub(crate) const fn value(self) -> u8 {
        self as u8
    }
}

/// 用于查找窗口的组合条件。
///
/// 各条件同时生效，重复设置同一字段以最后一次为准。
/// [`crate::HmDriver::find_window`] 要求至少一个条件。Builder 方法只更新主机过滤器，
/// 返回 `Self`，不会查询设备。
///
/// ```
/// use hm_driver_rs::WindowFilter;
/// # fn main() -> hm_driver_rs::Result<()> {
/// let filter = WindowFilter::new().title("设置").focused(true);
/// let value = serde_json::to_value(filter)?;
/// assert_eq!(value["title"], "设置");
/// assert_eq!(value["focused"], true);
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowFilter {
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bundle_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    focused: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    actived: Option<bool>,
}

impl WindowFilter {
    /// 创建空窗口过滤器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 按窗口标题过滤。
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// 按应用包名过滤。
    pub fn bundle(mut self, bundle: &AppIdentifier) -> Self {
        self.bundle_name = Some(bundle.as_str().to_owned());
        self
    }

    /// 按焦点状态过滤。
    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = Some(focused);
        self
    }

    /// 按活动状态过滤。
    pub fn active(mut self, active: bool) -> Self {
        self.actived = Some(active);
        self
    }

    /// 判断四个过滤字段是否均未设置，返回 bool。
    pub(crate) fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.bundle_name.is_none()
            && self.focused.is_none()
            && self.actived.is_none()
    }
}

/// 方向滑动使用的屏幕区域。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum SwipeArea {
    /// 全屏区域。
    #[default]
    FullScreen,
    /// 绝对坐标区域。
    Absolute(Bounds),
    /// 归一化坐标区域。
    Normalized {
        /// 左上角归一化坐标。
        top_left: NormalizedPoint,
        /// 右下角归一化坐标。
        bottom_right: NormalizedPoint,
    },
}

impl SwipeArea {
    /// 使用归一化坐标创建一个方向滑动区域。
    ///
    /// 所有坐标须为有限数且在 `0.0..=1.0` 内，右/下边界须大于左/上边界，
    /// 否则返回 [`DriverError::InvalidCoordinate`]。
    pub fn normalized(left: f64, top: f64, right: f64, bottom: f64) -> Result<Self> {
        let top_left = NormalizedPoint::new(left, top)?;
        let bottom_right = NormalizedPoint::new(right, bottom)?;
        if right <= left || bottom <= top {
            return Err(DriverError::InvalidCoordinate(
                "归一化滑动区域必须具有正宽度和正高度".into(),
            ));
        }
        Ok(Self::Normalized {
            top_left,
            bottom_right,
        })
    }

    /// 把全屏、绝对或归一化区域按 display 换算为有效 Bounds；无效尺寸或区域返回 InvalidCoordinate。
    pub(crate) fn resolve(self, display: DisplaySize) -> Result<Bounds> {
        let width = i32::try_from(display.width)
            .map_err(|_| DriverError::InvalidCoordinate("显示宽度超出范围".into()))?;
        let height = i32::try_from(display.height)
            .map_err(|_| DriverError::InvalidCoordinate("显示高度超出范围".into()))?;
        let bounds = match self {
            Self::FullScreen => Bounds {
                left: 0,
                top: 0,
                right: width.saturating_sub(1),
                bottom: height.saturating_sub(1),
            },
            Self::Absolute(bounds) => bounds,
            Self::Normalized {
                top_left,
                bottom_right,
            } => {
                let top_left = top_left.resolve(display)?;
                let bottom_right = bottom_right.resolve(display)?;
                Bounds {
                    left: top_left.x,
                    top: top_left.y,
                    right: bottom_right.x,
                    bottom: bottom_right.y,
                }
            }
        };
        if !bounds.is_valid() || bounds.width() <= 0 || bounds.height() <= 0 {
            return Err(DriverError::InvalidCoordinate("滑动区域无效".into()));
        }
        Ok(bounds)
    }
}

/// 从 bundle 元数据中解析出的 Ability。
#[derive(Clone, Debug, PartialEq)]
pub struct AbilityInfo {
    /// Ability 名称。
    pub name: String,
    /// 模块名称。
    pub module_name: String,
    /// 模块主 Ability。
    pub module_main_ability: Option<String>,
    /// 主模块名称。
    pub main_module: Option<String>,
    /// 是否为启动器 Ability。
    pub is_launcher: bool,
    /// `bm dump` 中对应 Ability 的原始对象，保留平台扩展字段。
    pub raw: serde_json::Value,
}

/// 已校验的 HarmonyOS bundle 标识。
///
/// 包装值可安全用于设备命令和日志；非法标识应在构造时拒绝。
///
/// ```
/// use hm_driver_rs::AppIdentifier;
/// # fn main() -> hm_driver_rs::Result<()> {
/// let bundle = AppIdentifier::new("com.example.demo")?;
/// assert_eq!(bundle.as_str(), "com.example.demo");
/// assert!(AppIdentifier::new("1bad").is_err());
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppIdentifier(String);

impl AppIdentifier {
    /// 校验并包装用于设备命令的应用标识符。
    ///
    /// 总长度为 1–255 字节，点分段长度为 1–127 字节，每段以 ASCII 字母或下划线
    /// 开始，其余为 ASCII 字母、数字或下划线；非法值返回 [`DriverError::InvalidIdentifier`]。
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let value = value.into();
        if is_valid_identifier(&value) {
            Ok(Self(value))
        } else {
            Err(DriverError::InvalidIdentifier(value))
        }
    }

    /// 返回原始 bundle 标识字符串。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 校验 Ability 类名是否符合 HarmonyOS 标识符规则，供在 [`crate::HmDriver::start_app`]
/// 之前预先检查使用。规则同 [`AppIdentifier::new`]，非法值返回 [`DriverError::InvalidIdentifier`]。
pub fn validate_ability(value: &str) -> Result<()> {
    if is_valid_identifier(value) {
        Ok(())
    } else {
        Err(DriverError::InvalidIdentifier(value.to_owned()))
    }
}

/// 按 HarmonyOS 点分段标识符规则检查 value 并返回 bool，不执行设备命令。
fn is_valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 255
        && value.split('.').all(|part| {
            !part.is_empty()
                && part.len() <= 127
                && part.chars().enumerate().all(|(index, ch)| {
                    ch == '_' || ch.is_ascii_alphanumeric() && (index > 0 || !ch.is_ascii_digit())
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_text_mode_serializes_only_explicit_fields() {
        let cases = [
            (InputTextMode::default(), serde_json::json!({})),
            (
                InputTextMode::default().paste(false),
                serde_json::json!({"paste": false}),
            ),
            (
                InputTextMode::default().addition(true),
                serde_json::json!({"addition": true}),
            ),
            (
                InputTextMode::default().paste(true).addition(false),
                serde_json::json!({"paste": true, "addition": false}),
            ),
        ];
        for (mode, expected) in cases {
            assert_eq!(serde_json::to_value(mode).unwrap(), expected);
        }
    }

    #[test]
    fn validates_network_scenario_parameters_and_builtin_ids() {
        assert_eq!(ViewMode::Dark.as_str(), "dark");
        assert_eq!(ViewMode::Light.as_str(), "light");
        let builtins = [
            BuiltinNetworkScenario::Elevator,
            BuiltinNetworkScenario::HomeWifiDisconnect,
            BuiltinNetworkScenario::HomeWifiConnect,
            BuiltinNetworkScenario::CrowdedCafeteria,
            BuiltinNetworkScenario::UndergroundGarage,
            BuiltinNetworkScenario::Subway,
            BuiltinNetworkScenario::HighSpeedRail,
            BuiltinNetworkScenario::HighwayDriving,
        ];
        assert_eq!(
            builtins.map(BuiltinNetworkScenario::id),
            [1, 2, 3, 4, 5, 6, 7, 8]
        );
        assert!(NetworkScenario::new("边界", 0, u64::MAX, 0, u64::MAX, 0.0, 1.0).is_ok());
        for name in ["", "   ", "line\n", "name\0", "tab\t"] {
            assert!(NetworkScenario::new(name, 0, 0, 0, 0, 0.0, 0.0).is_err());
        }
        for rate in [-0.1, 1.1, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(NetworkScenario::new("test", 0, 0, 0, 0, rate, 0.0).is_err());
            assert!(NetworkScenario::new("test", 0, 0, 0, 0, 0.0, rate).is_err());
        }
    }

    #[test]
    fn serial_format_is_always_redacted() {
        let serial = DeviceSerial::new("sensitive-device-id");
        assert_eq!(serial.to_string(), "<redacted>");
        assert_eq!(format!("{serial:?}"), "DeviceSerial(<redacted>)");
        assert_eq!(serial.expose_secret(), "sensitive-device-id");
    }

    #[test]
    fn validates_application_identifiers() {
        assert!(AppIdentifier::new("com.example.demo").is_ok());
        assert!(AppIdentifier::new("com.example;rm").is_err());
        assert!(AppIdentifier::new("1com.example").is_err());
    }

    #[test]
    fn resolves_normalized_swipe_area() {
        let area = SwipeArea::normalized(0.1, 0.2, 0.9, 0.8).unwrap();
        assert_eq!(
            area.resolve(DisplaySize {
                width: 1000,
                height: 2000,
            })
            .unwrap(),
            Bounds {
                left: 100,
                top: 400,
                right: 899,
                bottom: 1599,
            }
        );
    }

    #[test]
    fn normalized_position_stays_inside_display() {
        let display = DisplaySize {
            width: 1000,
            height: 2000,
        };
        assert_eq!(
            Position::normalized(1.0, 1.0)
                .unwrap()
                .resolve(display)
                .unwrap(),
            Point::new(999, 1999)
        );
        assert!(
            NormalizedPoint::new(0.5, 0.5)
                .unwrap()
                .resolve(DisplaySize {
                    width: 0,
                    height: 2000,
                })
                .is_err()
        );
    }
}
