//! 设备信息、坐标输入、方向滑动、自定义手势、按键和截图。
//! Read device information, perform touch and key input, and capture a screenshot.
//!
//! 设备由 `HM_DRIVER_DEVICE` 选择；未设置时自动选择唯一在线设备。
//! `HM_DRIVER_DEVICE` selects the device; when unset, the only online device is selected automatically.
//!
//! `HM_DRIVER_SCREENSHOT_PATH` 指定主机截图路径，默认 `screenshot.bin`。
//! `HM_DRIVER_SCREENSHOT_PATH` sets the host screenshot path and defaults to `screenshot.bin`.
//!
//! 示例会改变屏幕和前台界面，只应在允许操作的测试设备上运行。
//! This example changes the screen and foreground app; run it only on an authorized test device.

use hm_driver_rs::{
    DeviceSelector, DeviceSerial, Gesture, GesturePath, HmDriver, KeyCode, Position, Result,
    SwipeArea, SwipeDirection,
};
use std::time::Duration;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let driver = HmDriver::builder()
        .device(device_from_env())
        .connect()
        .await?;

    let operation = async {
        let info = driver.device_info().await?;
        println!(
            "设备：{} / {}，API Level：{:?}，ABI：{}",
            info.product_name, info.model, info.api_version, info.cpu_abi
        );

        driver.screen_on().await?;
        driver
            .click_position(Position::normalized(0.5, 0.5)?)
            .await?;
        driver
            .swipe_direction(SwipeDirection::Up, SwipeArea::FullScreen, 0.2, 2_000)
            .await?;

        let path = GesturePath::new(Position::normalized(0.2, 0.5)?, Duration::from_millis(100))?
            .move_to(Position::normalized(0.8, 0.5)?, Duration::from_millis(300))?;
        driver.perform_gesture(&Gesture::new(path)).await?;
        driver.press_key_code(KeyCode::Back).await?;

        let screenshot_path = env_or_default("HM_DRIVER_SCREENSHOT_PATH", "screenshot.bin");
        driver.screenshot_to(&screenshot_path).await?;
        println!("截图已写入 {screenshot_path}（格式由截图方法决定）");
        Ok::<(), hm_driver_rs::DriverError>(())
    }
    .await;

    let cleanup = driver.close().await;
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
