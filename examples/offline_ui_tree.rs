//! 无需设备的 UI 树快照解析、本地查询和 JSON 保存/加载。
//! Parse, query, and round-trip a UI tree snapshot without a device.
//!
//! 直接运行 `cargo run --example offline_ui_tree` 即可在主机侧验证 UI 树 API。
//! Run `cargo run --example offline_ui_tree` to exercise the host-side UI tree API.

use hm_driver_rs::{MatchPattern, Result, Selector, UiNode};
use serde_json::json;

fn main() -> Result<()> {
    let tree = UiNode::from_layout_json(json!({
        "root": {
            "attributes": {"type": "Column", "bundleName": "com.example.app"},
            "children": [
                {
                    "attributes": {
                        "type": "Text",
                        "text": "设置",
                        "enabled": true,
                        "bounds": "[0,0][200,100]"
                    }
                },
                {
                    "attributes": {"type": "Column"},
                    "children": [
                        {
                            "attributes": {
                                "type": "Button",
                                "text": "确定",
                                "enabled": true,
                                "clickable": true,
                                "bounds": "[0,100][200,200]"
                            }
                        }
                    ]
                }
            ]
        }
    }))?;

    let selector = Selector::new()
        .type_name("Text")
        .text(MatchPattern::Contains("设".into()))
        .enabled(true);
    let node = tree.find_by_selector(&selector)?.expect("应匹配设置文本");
    assert_eq!(node.attribute_str("text"), Some("设置"));
    assert_eq!(
        tree.find_all_by_selector(&Selector::new().enabled(true))?
            .len(),
        2
    );

    let (matched, hierarchy) = tree
        .find_hierarchy(|node| node.attribute_str("text") == Some("确定"))
        .expect("应找到确定按钮");
    assert_eq!(hierarchy, vec![1, 0]);
    assert_eq!(matched.node_type().as_deref(), Some("Button"));
    assert_eq!(
        tree.at_type_path("/Column/Button")?
            .and_then(|node| node.attribute_str("text")),
        Some("确定")
    );
    assert_eq!(
        tree.find_relative(|node| node.attribute_str("text") == Some("确定"), "..")?
            .and_then(|node| node.node_type())
            .as_deref(),
        Some("Column")
    );
    assert!(
        tree.find_click_target(|node| node.attribute_str("text") == Some("确定"))
            .and_then(|node| node.bounds())
            .is_some()
    );

    let directory = tempfile::tempdir()?;
    let snapshot = directory.path().join("ui-tree.json");
    tree.save_json(&snapshot)?;
    let reloaded = UiNode::load_json(&snapshot)?;
    assert_eq!(
        reloaded
            .find_by_selector(&selector)?
            .and_then(|node| node.attribute_str("text")),
        Some("设置")
    );

    println!("离线 UI 树示例通过：Selector、路径、相对查询和 JSON 保存/加载均可用");
    Ok(())
}
