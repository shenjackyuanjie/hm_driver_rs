//! 同步阻塞门面：连接、等待、点击和条件轮询。
//! Use the synchronous blocking facade to connect, wait, click, and poll a condition.
//!
//! 设备由 `HM_DRIVER_DEVICE` 选择；未设置时自动选择唯一在线设备。
//! `HM_DRIVER_DEVICE` selects the device; when unset, the only online device is selected automatically.
//!
//! 目标文本由 `HM_DRIVER_TARGET_TEXT` 指定，默认 `确定`。
//! `HM_DRIVER_TARGET_TEXT` sets the target text and defaults to `确定`.
//!
//! 等待超时由 `HM_DRIVER_TIMEOUT_SECS` 指定，单位为秒，默认 `10`。
//! `HM_DRIVER_TIMEOUT_SECS` sets the wait timeout in seconds and defaults to `10`.
//!
//! 该示例必须在普通同步线程运行，不应放入 Tokio 异步上下文。
//! Run this example from a normal synchronous thread, not inside a Tokio runtime.
//!
//! 本示例需要已连接 HDC 的 HarmonyOS 设备，并会点击匹配的控件。
//! It requires an HDC-connected HarmonyOS device and clicks the matched control.

#[cfg(feature = "blocking")]
mod blocking_demo {
    use hm_driver_rs::blocking::HmDriver;
    use hm_driver_rs::{DeviceSelector, DeviceSerial, Result, Selector};
    use std::time::Duration;

    pub fn run() -> Result<()> {
        let selector = Selector::new()
            .text(env_or_default("HM_DRIVER_TARGET_TEXT", "确定"))
            .enabled(true);
        let timeout = timeout_from_env();
        let driver = HmDriver::builder().device(device_from_env()).connect()?;

        let operation = (|| -> Result<()> {
            println!("已连接，Agent 版本：{}", driver.agent_profile().version);
            let button = driver.wait_for(&selector, timeout)?;
            println!("点击控件：{} / {}", button.type_name()?, button.text()?);
            button.click()?;

            let disappeared = driver.wait_until_with_interval(
                Duration::from_secs(2),
                Duration::from_millis(100),
                || Ok(!driver.exists(&selector)?),
            )?;
            println!("控件已在等待窗口内消失：{disappeared}");
            Ok(())
        })();

        let cleanup = driver.close();
        operation?;
        cleanup
    }

    fn device_from_env() -> DeviceSelector {
        match std::env::var("HM_DRIVER_DEVICE") {
            Ok(value) if !value.is_empty() => DeviceSelector::Serial(DeviceSerial::new(value)),
            _ => DeviceSelector::Auto,
        }
    }

    fn env_or_default(name: &str, default: &str) -> String {
        std::env::var(name).unwrap_or_else(|_| default.to_owned())
    }

    fn timeout_from_env() -> Duration {
        let seconds = std::env::var("HM_DRIVER_TIMEOUT_SECS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|value| *value > 0)
            .unwrap_or(10);
        Duration::from_secs(seconds)
    }
}

#[cfg(feature = "blocking")]
fn main() -> hm_driver_rs::Result<()> {
    blocking_demo::run()
}

#[cfg(not(feature = "blocking"))]
fn main() {
    eprintln!("该示例需要 blocking feature：cargo run --example blocking");
}
