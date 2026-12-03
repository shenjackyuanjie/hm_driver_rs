//! Selector 远端查询、UI 树快照、本地查询和 XPath。
//! Query controls with a remote Selector, inspect a UI tree snapshot, and run XPath.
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
//! `HM_DRIVER_UI_TREE_PATH` 指定主机侧 UI 树快照的保存路径。
//! `HM_DRIVER_UI_TREE_PATH` sets the host path for the saved UI tree snapshot.
//!
//! 本示例需要已连接 HDC 的 HarmonyOS 设备，并会向主机写入 UI 树快照。
//! This example requires an HDC-connected HarmonyOS device and writes a snapshot to the host.

use hm_driver_rs::{
    DeviceSelector, DeviceSerial, HmDriver, MatchPattern, Result, Selector, UiNode,
};
use std::path::PathBuf;
use std::time::Duration;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let target = env_or_default("HM_DRIVER_TARGET_TEXT", "确定");
    let selector = Selector::new()
        .text(MatchPattern::Contains(target.clone()))
        .enabled(true);
    let output = PathBuf::from(env_or_default("HM_DRIVER_UI_TREE_PATH", "ui-tree.json"));
    let timeout = timeout_from_env();
    let driver = HmDriver::builder()
        .device(device_from_env())
        .connect()
        .await?;

    let operation = async {
        let matches = driver.find_all(&selector).await?;
        println!("远端 Selector 匹配数：{}", matches.len());
        if let Some(element) = matches.first() {
            println!(
                "首个远端控件：{} / {}，bounds={:?}",
                element.type_name().await?,
                element.text().await?,
                element.bounds().await?
            );
        }

        let tree = driver
            .wait_for_ui_tree(timeout, |root| {
                root.find(|node| {
                    node.attribute_str("text")
                        .is_some_and(|text| text.contains(&target))
                })
                .is_some()
            })
            .await?;
        let local_matches = tree.find_all_by_selector(&selector)?;
        println!("本地 Selector 匹配数：{}", local_matches.len());

        if let Some((node, hierarchy)) = tree.find_hierarchy(|node| {
            node.attribute_str("text")
                .is_some_and(|text| text.contains(&target))
        }) {
            println!(
                "首个文本节点：type={:?}，hierarchy={hierarchy:?}",
                node.node_type()
            );
        }
        if let Some(click_target) = tree.find_click_target(|node| {
            node.attribute_str("text")
                .is_some_and(|text| text.contains(&target))
        }) {
            println!("可点击目标 bounds：{:?}", click_target.bounds());
        }

        tree.save_json(&output)?;
        let reloaded = UiNode::load_json(&output)?;
        println!(
            "UI 树已保存并重新加载：{}（{} 个直接子节点）",
            output.display(),
            reloaded.children.len()
        );

        if let Some(node) = driver.xpath_optional("//*").await? {
            println!(
                "XPath 首个节点：type={:?}，text={:?}",
                node.attribute("type"),
                node.text()
            );
        }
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

fn timeout_from_env() -> Duration {
    let seconds = std::env::var("HM_DRIVER_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(10);
    Duration::from_secs(seconds)
}
