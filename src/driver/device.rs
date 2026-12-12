//! 设备信息、显示与电源状态相关能力。
//!
//! 显示尺寸、密度和旋转通过 Hypium RPC 获取/设置，系统参数、网络接口与电源状态通过 HDC 读取。
//! 点亮、休眠、条件熄屏及上滑使用设备命令或 RPC；电源状态和锁屏状态分别记录在 API 说明中。

use super::HmDriver;
use crate::keycode::KeyCode;
use crate::types::{DeviceInfo, DisplayDensity, DisplayRotation, DisplaySize, Point, ScreenState};
use crate::{DriverError, Result};
use regex::Regex;
use serde_json::json;
use std::net::IpAddr;
use std::time::Duration;
use tracing::{debug, trace};

impl HmDriver {
    /// 获取当前显示设备的尺寸（宽度 x 高度，单位为像素）。
    pub async fn display_size(&self) -> Result<DisplaySize> {
        let value = self.driver_call("getDisplaySize", json!([])).await?;
        parse_display_size(&value)
    }

    /// 获取指定显示设备的尺寸（宽度 x 高度，单位为像素）。
    ///
    /// `display_id` 必须大于 0；该能力需要 API Level 18 及以上。
    ///
    /// ID 为零返回 [`DriverError::InvalidArgument`]，已知 API Level 不足返回 [`DriverError::Unsupported`]。
    pub async fn display_size_for(&self, display_id: u32) -> Result<DisplaySize> {
        if display_id == 0 {
            return Err(DriverError::InvalidArgument(
                "显示设备 ID 必须大于 0".into(),
            ));
        }
        self.require_api_level(18, "指定显示设备尺寸").await?;
        let value = self
            .driver_call("getDisplaySize", json!([display_id]))
            .await?;
        parse_display_size(&value)
    }

    /// 获取当前显示密度。
    ///
    /// 该能力需要 API Level 9 及以上；已知较低版本返回 [`DriverError::Unsupported`]。
    /// 响应必须包含可表示为 `u32` 的整数 `x`、`y`，否则返回 [`DriverError::Protocol`]。
    pub async fn display_density(&self) -> Result<DisplayDensity> {
        self.require_api_level(9, "显示密度").await?;
        let value = self.driver_call("getDisplayDensity", json!([])).await?;
        parse_display_density(&value)
    }

    /// 获取当前显示旋转角度。
    ///
    /// 返回 [`DisplayRotation`]；未知旋转值或响应格式错误返回 [`DriverError::Protocol`]。
    pub async fn display_rotation(&self) -> Result<DisplayRotation> {
        let value = self.driver_call("getDisplayRotation", json!([])).await?;
        let result = DisplayRotation::try_from(
            value
                .as_u64()
                .ok_or_else(|| DriverError::Protocol("显示旋转响应无效".into()))?,
        );
        trace!(target: "hm_driver_rs::device", ?result, "display_rotation");
        result
    }

    /// 设置当前显示旋转角度（0°/90°/180°/270°）。
    ///
    /// 立即修改设备显示方向；成功返回 `()`，设备命令失败返回 [`DriverError::HdcCommand`]。
    pub async fn set_display_rotation(&self, rotation: DisplayRotation) -> Result<()> {
        self.driver_call("setDisplayRotation", json!([rotation as u8]))
            .await
            .map(|_| ())
    }

    /// 启用或禁用设备自动旋转。
    ///
    /// 该能力需要 API Level 9 及以上；已知较低版本返回 [`DriverError::Unsupported`]。
    pub async fn set_display_rotation_enabled(&self, enabled: bool) -> Result<()> {
        self.require_api_level(9, "设置自动旋转").await?;
        self.driver_call("setDisplayRotationEnabled", json!([enabled]))
            .await
            .map(|_| ())
    }

    /// 收集完整的设备信息（型号、系统版本、CPU ABI、WLAN IP、显示尺寸与旋转角度等）。
    ///
    /// 逐项读取；设备参数读取失败时字符串为空、API 版本为 `None`。
    /// WLAN、显示尺寸和旋转查询错误直接返回。
    pub async fn device_info(&self) -> Result<DeviceInfo> {
        debug!(target: "hm_driver_rs::device", "收集设备信息");
        let product_name = self
            .parameter("const.product.name")
            .await
            .unwrap_or_default();
        let model = self
            .parameter("const.product.model")
            .await
            .unwrap_or_default();
        let brand = self
            .parameter("const.product.brand")
            .await
            .unwrap_or_default();
        let system_version = self
            .parameter("const.product.software.version")
            .await
            .unwrap_or_default();
        let cpu_abi = self
            .parameter("const.product.cpu.abilist")
            .await
            .unwrap_or_default();
        let api_version = self
            .parameter("const.ohos.apiversion")
            .await
            .ok()
            .and_then(|value| value.parse().ok());
        Ok(DeviceInfo {
            product_name,
            model,
            brand,
            api_version,
            system_version,
            cpu_abi,
            wlan_ip: self.wlan_ip().await?,
            display_size: self.display_size().await?,
            display_rotation: self.display_rotation().await?,
        })
    }

    /// 点亮屏幕（通过 `power-shell wakeup`）。
    ///
    /// 修改设备电源状态；成功返回 `()`，设备命令失败返回 [`DriverError::HdcCommand`]。
    pub async fn screen_on(&self) -> Result<()> {
        debug!(target: "hm_driver_rs::device", "点亮屏幕");
        self.inner.hdc.shell("power-shell wakeup").await.map(|_| ())
    }

    /// 设置临时熄屏时间。
    ///
    /// 先点亮屏幕，再执行 `power-shell timeout -o <毫秒>`。时长按毫秒向下截断；
    /// 超出 `u32` 毫秒范围返回 [`DriverError::InvalidArgument`]，零值会原样传递给设备。
    pub async fn set_sleep_time(&self, sleep_time: Duration) -> Result<()> {
        let milliseconds = u32::try_from(sleep_time.as_millis())
            .map_err(|_| DriverError::InvalidArgument("熄屏时间超出 u32 毫秒范围".into()))?;
        self.screen_on().await?;
        self.inner
            .hdc
            .shell(format!("power-shell timeout -o {milliseconds}"))
            .await
            .map(|_| ())
    }

    /// 恢复系统设置中的熄屏时间。
    ///
    /// 执行 `power-shell timeout -r`。
    pub async fn restore_sleep_time(&self) -> Result<()> {
        self.inner
            .hdc
            .shell("power-shell timeout -r")
            .await
            .map(|_| ())
    }

    /// 熄灭屏幕。仅在屏幕当前为亮屏状态时发送电源键。
    ///
    /// 已 Sleep/Inactive 时直接成功，未知电源状态返回 [`DriverError::Protocol`]。
    pub async fn screen_off(&self) -> Result<()> {
        debug!(target: "hm_driver_rs::device", "熄灭屏幕");
        if should_toggle_for_screen_off(&self.screen_state().await?)? {
            self.toggle_screen_power().await
        } else {
            Ok(())
        }
    }

    /// 通过系统电源命令挂起显示。
    ///
    /// 执行 `power-shell suspend`，不读取电源状态，也不发送电源键。
    pub async fn suspend_display(&self) -> Result<()> {
        self.inner
            .hdc
            .shell("power-shell suspend")
            .await
            .map(|_| ())
    }

    /// 无条件发送一次电源键，用于显式切换屏幕电源状态。
    ///
    /// 每次调用都会发送按键，可能点亮或熄灭屏幕；设备命令失败返回 [`DriverError::HdcCommand`]。
    pub async fn toggle_screen_power(&self) -> Result<()> {
        self.press_key_code(KeyCode::Power).await
    }

    /// 获取当前屏幕电源状态（Awake / Sleep / Inactive）。
    ///
    /// 从 PowerManagerService 读取；未识别的状态保存在 [`ScreenState::Unknown`]，
    /// 输出缺少状态字段返回 [`DriverError::Protocol`]。
    pub async fn screen_state(&self) -> Result<ScreenState> {
        let output = self
            .inner
            .hdc
            .shell("hidumper -s PowerManagerService -a -s")
            .await?;
        parse_screen_state(&output.stdout)
    }

    /// 判断当前屏幕是否锁定。
    ///
    /// 优先解析 `hidumper -s ScreenlockService -a -all` 中的 `screenLocked`；
    /// 明确字段存在但值非法时返回 [`DriverError::Protocol`]。字段缺失时回退到
    /// [`screen_state`](Self::screen_state)，非 `Awake` 状态视为锁定。
    pub async fn is_display_locked(&self) -> Result<bool> {
        let output = self
            .inner
            .hdc
            .shell("hidumper -s ScreenlockService -a -all")
            .await?;
        match parse_display_locked(&output.stdout)? {
            Some(locked) => Ok(locked),
            None => Ok(self.screen_state().await? != ScreenState::Awake),
        }
    }

    /// 获取 WLAN 接口的非回环 IPv4/IPv6 地址。
    ///
    /// 优先 WLAN/Wi-Fi 接口，随后回退到其他接口；没有非回环、非未指定地址时返回 `None`。
    pub async fn wlan_ip(&self) -> Result<Option<IpAddr>> {
        trace!(target: "hm_driver_rs::device", "获取 WLAN IP");
        let output = self.inner.hdc.shell("ifconfig").await?;
        parse_wlan_ip(&output.stdout)
    }

    /// 解锁屏幕：先亮屏，再从底部向上滑动。
    ///
    /// 执行亮屏与上滑操作；密码/PIN 等解锁流程由调用方组织。
    pub async fn unlock(&self) -> Result<()> {
        debug!(target: "hm_driver_rs::device", "解锁屏幕");
        self.screen_on().await?;
        let size = self.display_size().await?;
        self.swipe(
            Point::new((size.width / 2) as i32, (size.height * 4 / 5) as i32),
            Point::new((size.width / 2) as i32, (size.height / 5) as i32),
            6000,
        )
        .await
    }
}

/// 从 x/y 非负整数响应解析 DisplaySize；缺失、负数或溢出返回 Protocol。
fn parse_display_size(value: &serde_json::Value) -> Result<DisplaySize> {
    let width = value
        .get("x")
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let height = value
        .get("y")
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let result = match (width, height) {
        (Some(width), Some(height)) => Ok(DisplaySize { width, height }),
        _ => Err(DriverError::Protocol("显示尺寸响应无效".into())),
    };
    trace!(target: "hm_driver_rs::device", ?result, "display_size");
    result
}

/// 从 x/y 非负整数响应解析 DisplayDensity；格式错误返回 Protocol。
fn parse_display_density(value: &serde_json::Value) -> Result<DisplayDensity> {
    let x = value
        .get("x")
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let y = value
        .get("y")
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| u32::try_from(v).ok());
    let result = match (x, y) {
        (Some(x), Some(y)) => Ok(DisplayDensity { x, y }),
        _ => Err(DriverError::Protocol("显示密度响应无效".into())),
    };
    trace!(target: "hm_driver_rs::device", ?result, "display_density");
    result
}

/// 解析 screenLocked 字段为 Some(bool)；字段缺失返回 None，存在但值非法返回 Protocol。
fn parse_display_locked(output: &str) -> Result<Option<bool>> {
    let field_pattern = Regex::new(r"(?i)\bscreenLocked\b")
        .map_err(|error| DriverError::Protocol(error.to_string()))?;
    let Some(field) = field_pattern.find(output) else {
        return Ok(None);
    };
    let line = output[field.end()..]
        .lines()
        .next()
        .unwrap_or_default()
        .trim();
    let value = if let Some(value) = line.strip_prefix([':', '=']) {
        value.split_whitespace().next()
    } else {
        // API 26 的表格行是「* screenLocked <布尔值> <用户 ID>」。
        let mut columns = line.split_whitespace();
        let value = columns.next();
        let user = columns.next().and_then(|id| id.parse::<u32>().ok());
        value.filter(|_| user.is_some() && columns.next().is_none())
    };
    match value {
        Some(v) if v.eq_ignore_ascii_case("true") => Ok(Some(true)),
        Some(v) if v.eq_ignore_ascii_case("false") => Ok(Some(false)),
        _ => Err(DriverError::Protocol("screenLocked 字段值无效".into())),
    }
}

/// 仅在屏幕为 Awake 时才需要发送电源键关屏。
pub(super) fn should_toggle_for_screen_off(state: &ScreenState) -> Result<bool> {
    match state {
        ScreenState::Awake => Ok(true),
        ScreenState::Inactive | ScreenState::Sleep => Ok(false),
        ScreenState::Unknown(value) => Err(DriverError::Protocol(format!(
            "无法根据未知电源状态 {value} 安全关闭屏幕"
        ))),
    }
}

/// 从 `hidumper -s PowerManagerService -a -s` 的输出中解析屏幕电源状态。
pub(super) fn parse_screen_state(output: &str) -> Result<ScreenState> {
    let pattern = Regex::new(r"Current State:\s*([A-Za-z_]+)")
        .map_err(|error| DriverError::Protocol(error.to_string()))?;
    let raw = pattern
        .captures(output)
        .and_then(|capture| capture.get(1))
        .map(|value| value.as_str().to_ascii_uppercase())
        .ok_or_else(|| DriverError::Protocol("无法解析屏幕电源状态".into()))?;
    Ok(match raw.as_str() {
        "INACTIVE" => ScreenState::Inactive,
        "SLEEP" => ScreenState::Sleep,
        "AWAKE" => ScreenState::Awake,
        _ => ScreenState::Unknown(raw),
    })
}

/// 从 `ifconfig` 输出中解析 WLAN 接口的非回环 IP 地址。
pub(super) fn parse_wlan_ip(output: &str) -> Result<Option<IpAddr>> {
    let address_pattern = Regex::new(r"(?:inet addr:|inet\s+)([0-9A-Fa-f:.]+)")
        .map_err(|error| DriverError::Protocol(error.to_string()))?;
    let normalized = output.replace("\r\n", "\n");
    let preferred = normalized.split("\n\n").find(|block| {
        block
            .lines()
            .next()
            .map(str::trim_start)
            .is_some_and(|line| line.starts_with("wlan") || line.starts_with("wifi"))
    });
    Ok(
        parse_non_loopback_ip(preferred.unwrap_or(output), &address_pattern)
            .or_else(|| preferred.and_then(|_| parse_non_loopback_ip(output, &address_pattern))),
    )
}

/// 用给定正则提取首个非回环且非未指定 IP；无匹配返回 None。
fn parse_non_loopback_ip(output: &str, pattern: &Regex) -> Option<IpAddr> {
    pattern
        .captures_iter(output)
        .filter_map(|capture| capture.get(1)?.as_str().parse::<IpAddr>().ok())
        .find(|address| !address.is_loopback() && !address.is_unspecified())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hdc::{CommandOutput, HdcRunner};
    use crate::rpc::{ApiDialect, RpcClient};
    use serde_json::Value;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex as StdMutex};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;
    use tokio::sync::Mutex;

    struct HdcStep {
        arguments: Vec<String>,
        result: crate::Result<String>,
    }

    fn shell_step(command: &str, output: &str) -> HdcStep {
        HdcStep {
            arguments: vec!["shell".into(), command.into()],
            result: Ok(output.into()),
        }
    }

    async fn mock_hdc_driver(
        steps: Vec<HdcStep>,
        api_level: Option<u32>,
    ) -> (HmDriver, Arc<StdMutex<VecDeque<HdcStep>>>) {
        let pending = Arc::new(StdMutex::new(VecDeque::from(steps)));
        let handler_pending = pending.clone();
        let hdc = HdcRunner::with_test_handler(move |arguments| {
            let arguments: Vec<_> = arguments
                .iter()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect();
            let expected = handler_pending
                .lock()
                .unwrap()
                .pop_front()
                .expect("非预期 HDC 调用");
            assert_eq!(arguments, expected.arguments);
            expected.result.map(|stdout| CommandOutput {
                stdout,
                stderr: String::new(),
                status: 0,
            })
        });
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let rpc = RpcClient::connect(
            listener.local_addr().unwrap().port(),
            Duration::from_secs(1),
            Duration::from_secs(1),
            4096,
        )
        .await
        .unwrap();
        let mut driver = HmDriver::with_test_rpc_api_level(rpc, ApiDialect::Modern, api_level);
        driver.with_test_hdc(hdc);
        (driver, pending)
    }

    async fn scripted_driver(
        api_level: Option<u32>,
        responses: Vec<Value>,
    ) -> (HmDriver, Arc<Mutex<Vec<(String, Value)>>>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let server_calls = calls.clone();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            for result in responses {
                let request: Value =
                    serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                server_calls.lock().await.push((
                    request["params"]["api"].as_str().unwrap().to_owned(),
                    request["params"]["args"].clone(),
                ));
                let response = json!({
                    "request_id": request["request_id"],
                    "result": result,
                    "exception": null
                });
                writer
                    .write_all(serde_json::to_string(&response).unwrap().as_bytes())
                    .await
                    .unwrap();
                writer.write_all(b"\n").await.unwrap();
            }
        });
        let rpc = RpcClient::connect(port, Duration::from_secs(1), Duration::from_secs(1), 4096)
            .await
            .unwrap();
        (
            HmDriver::with_test_rpc_api_level(rpc, ApiDialect::Modern, api_level),
            calls,
        )
    }

    #[test]
    fn parses_display_size_and_rejects_invalid_shapes() {
        assert_eq!(
            parse_display_size(&json!({"x": 1320, "y": 2856})).unwrap(),
            DisplaySize {
                width: 1320,
                height: 2856
            }
        );
        assert!(matches!(
            parse_display_size(&json!({"width": 1320, "height": 2856})),
            Err(DriverError::Protocol(_))
        ));
    }

    #[test]
    fn parses_display_density_and_rejects_invalid_shapes() {
        assert_eq!(
            parse_display_density(&json!({"x": 320, "y": 640})).unwrap(),
            DisplayDensity { x: 320, y: 640 }
        );
        for value in [
            json!({}),
            json!({"x": -1, "y": 2}),
            json!({"x": 1.5, "y": 2}),
            json!({"x": u64::from(u32::MAX) + 1, "y": 2}),
        ] {
            assert!(matches!(
                parse_display_density(&value),
                Err(DriverError::Protocol(_))
            ));
        }
    }

    #[test]
    fn parses_explicit_lock_state_and_rejects_malformed_fields() {
        for (output, expected) in [
            ("screenLocked: true", Some(true)),
            ("screenLocked = FALSE", Some(false)),
            (" * screenLocked  \t\tfalse\t\t100\r\n", Some(false)),
            (" * screenLocked true 101", Some(true)),
            ("Screenlock service without field", None),
        ] {
            assert_eq!(parse_display_locked(output).unwrap(), expected);
        }
        for output in [
            "screenLocked: perhaps",
            "screenLocked:",
            "screenLocked true",
            "* screenLocked false unknown",
            "* screenLocked perhaps 100",
        ] {
            assert!(matches!(
                parse_display_locked(output),
                Err(DriverError::Protocol(_))
            ));
        }
    }

    #[tokio::test]
    async fn set_sleep_time_truncates_milliseconds_and_wakes_first() {
        for (duration, milliseconds) in [
            (Duration::from_millis(1500), 1500),
            (Duration::from_nanos(1_999_999), 1),
            (Duration::ZERO, 0),
        ] {
            let command = format!("power-shell timeout -o {milliseconds}");
            let (driver, pending) = mock_hdc_driver(
                vec![
                    shell_step("power-shell wakeup", ""),
                    shell_step(&command, ""),
                ],
                Some(9),
            )
            .await;
            driver.set_sleep_time(duration).await.unwrap();
            assert!(pending.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn set_sleep_time_rejects_overflow_before_touching_the_device() {
        let (driver, pending) = mock_hdc_driver(Vec::new(), Some(9)).await;
        assert!(matches!(
            driver.set_sleep_time(Duration::MAX).await,
            Err(DriverError::InvalidArgument(_))
        ));
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn restore_and_suspend_use_exact_power_commands() {
        let (driver, pending) = mock_hdc_driver(
            vec![
                shell_step("power-shell timeout -r", ""),
                shell_step("power-shell suspend", ""),
            ],
            Some(9),
        )
        .await;
        driver.restore_sleep_time().await.unwrap();
        driver.suspend_display().await.unwrap();
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn display_lock_uses_explicit_field_without_power_fallback() {
        for (output, expected) in [("screenLocked: true", true), ("screenLocked: false", false)] {
            let (driver, pending) = mock_hdc_driver(
                vec![shell_step("hidumper -s ScreenlockService -a -all", output)],
                Some(9),
            )
            .await;
            assert_eq!(driver.is_display_locked().await.unwrap(), expected);
            assert!(pending.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn display_lock_falls_back_to_power_state_only_when_field_is_missing() {
        for (state, expected) in [
            ("AWAKE", false),
            ("SLEEP", true),
            ("INACTIVE", true),
            ("DOZE", true),
        ] {
            let (driver, pending) = mock_hdc_driver(
                vec![
                    shell_step(
                        "hidumper -s ScreenlockService -a -all",
                        "Screenlock service without field",
                    ),
                    shell_step(
                        "hidumper -s PowerManagerService -a -s",
                        &format!("Current State: {state}\n"),
                    ),
                ],
                Some(9),
            )
            .await;
            assert_eq!(driver.is_display_locked().await.unwrap(), expected);
            assert!(pending.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn display_lock_rejects_malformed_explicit_field_without_fallback() {
        let (driver, pending) = mock_hdc_driver(
            vec![shell_step(
                "hidumper -s ScreenlockService -a -all",
                "screenLocked: perhaps",
            )],
            Some(9),
        )
        .await;
        assert!(matches!(
            driver.is_display_locked().await,
            Err(DriverError::Protocol(_))
        ));
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn rotation_switch_checks_api_level_and_sends_boolean() {
        for (api_level, enabled, supported) in [
            (Some(8), true, false),
            (Some(9), true, true),
            (None, false, true),
        ] {
            let responses = if supported {
                vec![Value::Null]
            } else {
                Vec::new()
            };
            let (driver, calls) = scripted_driver(api_level, responses).await;
            let result = driver.set_display_rotation_enabled(enabled).await;
            if supported {
                result.unwrap();
                assert_eq!(
                    *calls.lock().await,
                    vec![("Driver.setDisplayRotationEnabled".into(), json!([enabled]))]
                );
            } else {
                assert!(matches!(result, Err(DriverError::Unsupported(_))));
                assert!(calls.lock().await.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn display_density_checks_api_level_and_parses_response() {
        for (api_level, supported) in [(Some(8), false), (Some(9), true), (None, true)] {
            let responses = if supported {
                vec![json!({"x": 320, "y": 640})]
            } else {
                Vec::new()
            };
            let (driver, calls) = scripted_driver(api_level, responses).await;
            let result = driver.display_density().await;
            if supported {
                assert_eq!(result.unwrap(), DisplayDensity { x: 320, y: 640 });
                assert_eq!(
                    *calls.lock().await,
                    vec![("Driver.getDisplayDensity".into(), json!([]))]
                );
            } else {
                assert!(matches!(result, Err(DriverError::Unsupported(_))));
                assert!(calls.lock().await.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn display_density_rejects_invalid_rpc_response() {
        let (driver, calls) = scripted_driver(Some(9), vec![json!({"x": 320, "y": "bad"})]).await;
        assert!(matches!(
            driver.display_density().await,
            Err(DriverError::Protocol(_))
        ));
        assert_eq!(
            *calls.lock().await,
            vec![("Driver.getDisplayDensity".into(), json!([]))]
        );
    }

    #[cfg(feature = "blocking")]
    #[test]
    fn blocking_display_power_api_compiles() {
        use crate::blocking::HmDriver;

        let _: fn(&HmDriver, Duration) -> Result<()> = HmDriver::set_sleep_time;
        let _: fn(&HmDriver) -> Result<()> = HmDriver::restore_sleep_time;
        let _: fn(&HmDriver) -> Result<()> = HmDriver::suspend_display;
        let _: fn(&HmDriver) -> Result<bool> = HmDriver::is_display_locked;
        let _: fn(&HmDriver, bool) -> Result<()> = HmDriver::set_display_rotation_enabled;
        let _: fn(&HmDriver) -> Result<DisplayDensity> = HmDriver::display_density;
    }
}
