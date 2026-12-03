//! 远端 HarmonyOS 窗口句柄。
//!
//! [`UiWindow`] 通过 RPC 读取属性并执行聚焦、移动、缩放和显示模式操作。
//! 句柄保存定位条件与会话代际，恢复后按原过滤器重新定位，释放时将远端引用
//! 排入 Driver 清理队列。定位入口为 [`HmDriver::find_window`]。

use crate::driver::HmDriver;
use crate::{Bounds, DriverError, ResizeDirection, Result, WindowFilter, WindowMode};
use serde_json::{Value, json};
use std::sync::Mutex;
use tracing::trace;

struct WindowState {
    remote_reference: Option<String>,
    generation: u64,
}

/// 通过 [`HmDriver::find_window`] 定位到的远端窗口。
///
/// Driver 恢复成功后，窗口在下一次调用时使用原始 [`WindowFilter`] 重新定位，
/// 未找到返回 [`DriverError::WindowNotFound`]。属性和动作均发送 RPC；设备响应
/// 类型错误返回 [`DriverError::Protocol`]，其他通信或 Hypium 错误原样返回。
/// 释放句柄时将远端引用排入 Driver 清理队列。
///
/// ```no_run
/// use hm_driver_rs::{DriverError, HmDriver, WindowFilter};
///
/// # async fn example(driver: &HmDriver) -> hm_driver_rs::Result<()> {
/// let window = driver
///     .find_window(&WindowFilter::new().title("设置"))
///     .await?
///     .ok_or(DriverError::WindowNotFound)?;
/// window.focus().await
/// # }
/// ```
pub struct UiWindow {
    driver: HmDriver,
    filter: WindowFilter,
    state: Mutex<WindowState>,
}

impl std::fmt::Debug for UiWindow {
    /// 输出 UiWindow 的过滤条件调试信息，不访问设备。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UiWindow")
            .field("filter", &self.filter)
            .finish_non_exhaustive()
    }
}

impl UiWindow {
    /// 用 Driver、过滤器、远端引用和代际构造窗口句柄，不执行 RPC。
    pub(crate) fn new(
        driver: HmDriver,
        filter: WindowFilter,
        remote_reference: String,
        generation: u64,
    ) -> Self {
        Self {
            driver,
            filter,
            state: Mutex::new(WindowState {
                remote_reference: Some(remote_reference),
                generation,
            }),
        }
    }

    /// 返回当前代际窗口引用；代际变化时按过滤器重新定位，缺失返回 WindowNotFound。
    async fn reference(&self) -> Result<String> {
        let generation = self.driver.generation();
        {
            let state = self.state.lock().expect("窗口状态锁中毒");
            if state.generation == generation
                && let Some(reference) = &state.remote_reference
            {
                return Ok(reference.clone());
            }
        }
        let reference = self
            .driver
            .find_window_reference(&self.filter)
            .await?
            .ok_or(DriverError::WindowNotFound)?;
        let mut state = self.state.lock().expect("窗口状态锁中毒");
        state.remote_reference = Some(reference.clone());
        state.generation = generation;
        Ok(reference)
    }

    /// 按方言调用 UiWindow 方法并返回 JSON；引用、会话或 RPC 错误原样返回。
    async fn operate(&self, method: &str, args: Value) -> Result<Value> {
        trace!(target: "hm_driver_rs::window", method, "窗口操作");
        let reference = self.reference().await?;
        let dialect = self.driver.dialect().await?;
        self.driver
            .call_api_raw(
                &format!("{}.{}", dialect.window(), method),
                Some(&reference),
                args,
            )
            .await
    }

    /// 获取窗口所属应用包名。
    ///
    /// 返回当前窗口的 bundle 名称；响应不是字符串时返回 [`DriverError::Protocol`]。
    pub async fn bundle_name(&self) -> Result<String> {
        value_string(
            self.operate("getBundleName", json!([])).await?,
            "bundleName",
        )
    }

    /// 获取窗口边界。
    ///
    /// 返回屏幕绝对像素边界，响应格式或边界错误返回 [`DriverError::Protocol`]。
    pub async fn bounds(&self) -> Result<Bounds> {
        let value = self.operate("getBounds", json!([])).await?;
        Bounds::parse_value(&value)
            .ok_or_else(|| DriverError::Protocol("窗口 bounds 格式无效".into()))
    }

    /// 获取窗口标题。
    ///
    /// 返回当前窗口标题；响应不是字符串时返回 [`DriverError::Protocol`]。
    pub async fn title(&self) -> Result<String> {
        value_string(self.operate("getTitle", json!([])).await?, "title")
    }

    /// 获取窗口显示模式。
    ///
    /// 未知模式或非整数响应返回 [`DriverError::Protocol`]。
    pub async fn mode(&self) -> Result<WindowMode> {
        let value = self.operate("getWindowMode", json!([])).await?;
        let raw = value
            .as_i64()
            .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
            .ok_or_else(|| DriverError::Protocol("窗口模式不是整数".into()))?;
        WindowMode::try_from(raw)
    }

    /// 判断窗口是否拥有焦点。
    pub async fn is_focused(&self) -> Result<bool> {
        value_bool(self.operate("isFocused", json!([])).await?, "focused")
    }

    /// 判断窗口是否处于活动状态。
    ///
    /// 先尝试 `isActived`，仅在方法不存在时回退 `isActive`。
    pub async fn is_active(&self) -> Result<bool> {
        let value = match self.operate("isActived", json!([])).await {
            Ok(value) => value,
            Err(DriverError::Hypium(message)) if is_method_not_found(&message) => {
                self.operate("isActive", json!([])).await?
            }
            Err(error) => return Err(error),
        };
        value_bool(value, "active")
    }

    /// 让窗口获得焦点。
    ///
    /// 修改设备窗口焦点；成功返回 `()`，RPC 或设备拒绝操作时返回对应错误。
    pub async fn focus(&self) -> Result<()> {
        self.operate("focus", json!([])).await.map(|_| ())
    }

    /// 将窗口左上角移动到指定坐标。
    ///
    /// `x`、`y` 为屏幕绝对像素坐标，设备窗口管理器决定允许的位置。
    pub async fn move_to(&self, x: i32, y: i32) -> Result<()> {
        self.operate("moveTo", json!([x, y])).await.map(|_| ())
    }

    /// 调整窗口大小。
    ///
    /// `width`、`height` 为目标像素尺寸且须大于零，非法值返回 [`DriverError::InvalidArgument`]；
    /// `direction` 选择调整的边缘或角点，设备决定窗口支持的调整方式。
    pub async fn resize(&self, width: u32, height: u32, direction: ResizeDirection) -> Result<()> {
        if width == 0 || height == 0 {
            return Err(DriverError::InvalidArgument(
                "窗口宽度和高度必须大于 0".into(),
            ));
        }
        self.operate("resize", json!([width, height, direction.value()]))
            .await
            .map(|_| ())
    }

    /// 切换到分屏模式。
    ///
    /// 设备窗口管理器决定该窗口能否切换，失败返回 Hypium 错误。
    pub async fn split(&self) -> Result<()> {
        self.operate("split", json!([])).await.map(|_| ())
    }

    /// 最大化窗口。
    ///
    /// 修改设备窗口显示模式；成功返回 `()`，RPC 或设备拒绝操作时返回对应错误。
    pub async fn maximize(&self) -> Result<()> {
        self.operate("maximize", json!([])).await.map(|_| ())
    }

    /// 最小化窗口。
    ///
    /// 修改设备窗口显示状态；成功返回 `()`，RPC 或设备拒绝操作时返回对应错误。
    pub async fn minimize(&self) -> Result<()> {
        self.operate("minimize", json!([])).await.map(|_| ())
    }

    /// 恢复窗口之前的显示模式。
    ///
    /// 修改设备窗口显示状态；成功返回 `()`，RPC 或设备拒绝操作时返回对应错误。
    pub async fn resume(&self) -> Result<()> {
        self.operate("resume", json!([])).await.map(|_| ())
    }

    /// 关闭窗口。
    ///
    /// 关闭设备上的窗口，与关闭 Driver 会话不同。
    pub async fn close(&self) -> Result<()> {
        self.operate("close", json!([])).await.map(|_| ())
    }
}

impl Drop for UiWindow {
    /// 把窗口远端引用加入 Driver 批量清理队列，不直接发送 RPC。
    fn drop(&mut self) {
        if let Ok(state) = self.state.lock()
            && let Some(reference) = &state.remote_reference
        {
            self.driver
                .queue_remote_reference(reference.clone(), state.generation);
        }
    }
}

/// 把窗口属性 JSON 值提取为字符串；类型错误返回 Protocol。
fn value_string(value: Value, name: &str) -> Result<String> {
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| DriverError::Protocol(format!("窗口属性 {name} 不是字符串")))
}

/// 把窗口属性 JSON 值提取为布尔值；类型错误返回 Protocol。
fn value_bool(value: Value, name: &str) -> Result<bool> {
    value
        .as_bool()
        .ok_or_else(|| DriverError::Protocol(format!("窗口属性 {name} 不是布尔值")))
}

/// 判断窗口 API 错误是否表示方法不存在或未定义，用于 isActive 回退。
fn is_method_not_found(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("method") && (message.contains("not found") || message.contains("undefined"))
}
