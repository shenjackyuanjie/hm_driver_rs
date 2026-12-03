//! UI 树到 XML 的映射与主机 XPath 1.0 查询。
//!
//! 查询按文档顺序生成 [`XPathElement`] 属性和 bounds 快照，使用合法 XML 名称及字符
//! 构造查询树。属性读取直接访问快照，点击等动作按保存的中心坐标注入；
//! 页面变化后通过 [`crate::HmDriver::xpath`] 重新采集和查询。

use crate::driver::HmDriver;
use crate::ui::{UiNode, sanitize_xml_text};
use crate::{Bounds, DriverError, Result};
use regex::Regex;
use std::collections::BTreeMap;
use sxd_document::Package;
use sxd_document::dom::{Document, Element as DomElement};
use sxd_xpath::{Context, Factory, Value};
use tracing::trace;

/// XPath 查询结果的属性和 bounds 快照。
///
/// 属性读取在主机完成，动作使用采集时的 bounds 中心，通过保存的 Driver 注入坐标。
/// 页面变化或会话恢复后，重新调用 [`HmDriver::xpath`] 获取新快照。
/// 缺少可解析 bounds 的节点仍能读取属性，动作返回 [`DriverError::XPathNotFound`]。
///
/// ```no_run
/// use hm_driver_rs::HmDriver;
///
/// # async fn example(driver: &HmDriver) -> hm_driver_rs::Result<()> {
/// let element = driver.xpath("//Text[@text='确定']").await?;
/// assert_eq!(element.text(), Some("确定"));
/// element.click().await
/// # }
/// ```
#[derive(Clone)]
pub struct XPathElement {
    pub(crate) driver: HmDriver,
    pub(crate) attributes: BTreeMap<String, String>,
    pub(crate) bounds: Option<Bounds>,
}

impl std::fmt::Debug for XPathElement {
    /// 输出 XPathElement 的属性和 bounds 调试信息，不访问设备。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("XPathElement")
            .field("attributes", &self.attributes)
            .field("bounds", &self.bounds)
            .finish()
    }
}

impl XPathElement {
    /// 把 UiNode 树映射为 XML 并执行 XPath 1.0，返回按文档顺序排列的快照；语法、求值或非节点集合错误返回 InvalidXPath。
    pub(crate) fn query(driver: HmDriver, root: &UiNode, expression: &str) -> Result<Vec<Self>> {
        trace!(target: "hm_driver_rs::xpath", expression = %expression, "XPath 查询");
        let package = Package::new();
        let document = package.as_document();
        let name_pattern = Regex::new(r"^[A-Za-z_][A-Za-z0-9_.-]*$")
            .map_err(|error| DriverError::InvalidXPath(error.to_string()))?;
        let mut snapshots = Vec::new();
        let root_element = create_node(document, root, &name_pattern, &mut snapshots);
        document.root().append_child(root_element);
        let xpath = Factory::new()
            .build(expression)
            .map_err(|error| DriverError::InvalidXPath(error.to_string()))?
            .ok_or_else(|| DriverError::InvalidXPath("空表达式".into()))?;
        let value = xpath
            .evaluate(&Context::new(), document.root())
            .map_err(|error| DriverError::InvalidXPath(error.to_string()))?;
        let Value::Nodeset(nodes) = value else {
            return Err(DriverError::InvalidXPath("表达式结果不是节点集合".into()));
        };
        let mut result = Vec::new();
        for node in nodes.document_order() {
            let Some(element) = node.element() else {
                continue;
            };
            let Some(index) = element
                .attribute_value("data-hm-driver-index")
                .and_then(|value| value.parse::<usize>().ok())
            else {
                continue;
            };
            let (attributes, bounds) = snapshots
                .get(index)
                .cloned()
                .ok_or_else(|| DriverError::Protocol("XPath 节点索引无效".into()))?;
            result.push(Self {
                driver: driver.clone(),
                attributes,
                bounds,
            });
        }
        Ok(result)
    }

    /// 判断快照是否含可解析的 bounds。
    ///
    /// 这是主机快照检查；查询设备上的当前存在性使用 [`HmDriver::xpath_exists`]。
    pub fn exists(&self) -> bool {
        self.bounds.is_some()
    }

    /// 读取查询时保存的属性。
    pub fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes.get(name).map(String::as_str)
    }

    /// 返回查询时保存的全部属性。
    pub fn attributes(&self) -> &BTreeMap<String, String> {
        &self.attributes
    }

    /// 返回查询时保存的控件边界；缺少有效 bounds 时返回 `None`。
    pub fn bounds(&self) -> Option<Bounds> {
        self.bounds
    }

    /// 返回快照边界中心的绝对像素坐标；缺少有效 bounds 时返回 `None`。
    pub fn center(&self) -> Option<crate::Point> {
        self.bounds.map(Bounds::center)
    }

    /// 返回控件的 `text` 属性值。
    pub fn text(&self) -> Option<&str> {
        self.attribute("text")
    }

    /// 点击该控件的中心位置。
    ///
    /// 使用查询快照中的 bounds 中心；缺少有效 bounds 返回 [`DriverError::XPathNotFound`]，
    /// 坐标注入失败返回对应错误。
    pub async fn click(&self) -> Result<()> {
        trace!(target: "hm_driver_rs::xpath", "XPath 点击");
        self.driver.click(self.required_center()?).await
    }

    /// 双击该控件的中心位置。
    ///
    /// 使用查询快照中的 bounds 中心；缺少有效 bounds 返回 [`DriverError::XPathNotFound`]。
    pub async fn double_click(&self) -> Result<()> {
        trace!(target: "hm_driver_rs::xpath", "XPath 双击");
        self.driver.double_click(self.required_center()?).await
    }

    /// 长按该控件的中心位置。
    ///
    /// 使用查询快照中的 bounds 中心；缺少有效 bounds 返回 [`DriverError::XPathNotFound`]。
    pub async fn long_click(&self) -> Result<()> {
        trace!(target: "hm_driver_rs::xpath", "XPath 长按");
        self.driver.long_click(self.required_center()?).await
    }

    /// 先点击该控件，再输入指定文本。
    ///
    /// 已知 API Level 20 及以上时使用当前焦点输入；已知旧版或版本未知时保留原
    /// [`crate::HmDriver::input_text`] 坐标路径，以维持兼容。缺少有效 bounds 时返回
    /// [`DriverError::XPathNotFound`]；文本含 NUL 或设备输入失败返回对应错误。
    pub async fn input_text(&self, text: &str) -> Result<()> {
        let use_current_cursor = self
            .driver
            .api_level()
            .await?
            .is_some_and(|level| level >= 20);
        self.click().await?;
        if use_current_cursor {
            self.driver.input_text_on_current_cursor(text).await
        } else {
            self.driver.input_text(text).await
        }
    }

    /// 返回快照 bounds 中心；缺少有效 bounds 返回 XPathNotFound。
    fn required_center(&self) -> Result<crate::Point> {
        self.bounds
            .map(Bounds::center)
            .ok_or(DriverError::XPathNotFound)
    }
}

/// 递归把 UiNode 映射为 XML 元素，记录属性、bounds 快照索引并清理 XML 名称和字符。
fn create_node<'d>(
    document: Document<'d>,
    node: &UiNode,
    name_pattern: &Regex,
    snapshots: &mut Vec<(BTreeMap<String, String>, Option<Bounds>)>,
) -> DomElement<'d> {
    let attributes = node.attribute_snapshot();
    let original_type = node.node_type().unwrap_or_else(|| "node".into());
    let tag = if name_pattern.is_match(&original_type) {
        original_type.as_str()
    } else {
        "node"
    };
    let element: DomElement<'d> = document.create_element(tag);
    let index = snapshots.len();
    snapshots.push((attributes.clone(), node.bounds()));
    let index_value = index.to_string();
    element.set_attribute_value("data-hm-driver-index", &index_value);
    for (key, value) in attributes {
        if key != "data-hm-driver-index" && name_pattern.is_match(&key) {
            let value = sanitize_xml_text(&value);
            element.set_attribute_value(key.as_str(), &value);
        }
    }
    if tag == "node"
        && !element
            .attributes()
            .iter()
            .any(|item| item.name().local_part() == "type")
    {
        let original_type = sanitize_xml_text(&original_type);
        element.set_attribute_value("type", &original_type);
    }
    for child in &node.children {
        let child = create_node(document, child, name_pattern, snapshots);
        element.append_child(child);
    }
    element
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hdc::{CommandOutput, HdcRunner};
    use crate::rpc::{ApiDialect, RpcClient};
    use serde_json::{Value as JsonValue, json};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;
    use tokio::sync::Mutex;

    fn unexpected_hdc() -> HdcRunner {
        HdcRunner::with_test_handler(|_| panic!("不应调用 HDC"))
    }

    fn shell_hdc(command: &str) -> HdcRunner {
        let expected = command.to_owned();
        HdcRunner::with_test_handler(move |arguments| {
            let arguments: Vec<_> = arguments
                .iter()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect();
            assert_eq!(arguments, vec!["shell".to_owned(), expected.clone()]);
            Ok(CommandOutput {
                stdout: String::new(),
                stderr: String::new(),
                status: 0,
            })
        })
    }

    async fn scripted_driver(
        api_level: Option<u32>,
        responses: Vec<JsonValue>,
        hdc: HdcRunner,
    ) -> (HmDriver, Arc<Mutex<Vec<(String, JsonValue)>>>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let server_calls = calls.clone();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            for result in responses {
                let request: JsonValue =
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
        let mut driver = HmDriver::with_test_rpc_api_level(rpc, ApiDialect::Modern, api_level);
        driver.with_test_hdc(hdc);
        (driver, calls)
    }

    fn xpath_element(driver: HmDriver) -> XPathElement {
        XPathElement {
            driver,
            attributes: BTreeMap::new(),
            bounds: Some(Bounds {
                left: 10,
                top: 20,
                right: 30,
                bottom: 40,
            }),
        }
    }

    #[tokio::test]
    async fn xpath_input_uses_current_cursor_on_known_api_20() {
        let (driver, calls) = scripted_driver(
            Some(20),
            vec![JsonValue::Null],
            shell_hdc("uitest uiInput text 'hello'"),
        )
        .await;
        xpath_element(driver).input_text("hello").await.unwrap();
        assert_eq!(
            *calls.lock().await,
            vec![("Driver.click".into(), json!([20, 30]))]
        );
    }

    #[tokio::test]
    async fn xpath_input_keeps_coordinate_path_for_old_and_unknown_api() {
        for api_level in [Some(19), None] {
            let (driver, calls) = scripted_driver(
                api_level,
                vec![JsonValue::Null, JsonValue::Null],
                unexpected_hdc(),
            )
            .await;
            xpath_element(driver).input_text("hello").await.unwrap();
            assert_eq!(
                *calls.lock().await,
                vec![
                    ("Driver.click".into(), json!([20, 30])),
                    (
                        "Driver.inputText".into(),
                        json!([{"x": 1, "y": 1}, "hello"]),
                    ),
                ]
            );
        }
    }

    #[test]
    fn xpath_supports_unicode_attributes_relative_paths_and_invalid_tags() {
        let root: UiNode = serde_json::from_value(json!({
            "attributes": {"type": "root invalid", "bounds": "[0,0][100,100]"},
            "children": [{
                "attributes": {"type": "Text", "text": "中文\u{0000}标题", "bounds": "[10,20][30,40]"},
                "children": []
            }]
        })).unwrap();
        // XPath 构造本身不需要连接，测试使用内部占位 Driver 的工作放在 driver 模块。
        let package = Package::new();
        let document = package.as_document();
        let pattern = Regex::new(r"^[A-Za-z_][A-Za-z0-9_.-]*$").unwrap();
        let mut snapshots = Vec::new();
        let root_element = create_node(document, &root, &pattern, &mut snapshots);
        document.root().append_child(root_element);
        let xpath = Factory::new()
            .build("//Text[@text='中文标题']")
            .unwrap()
            .unwrap();
        let value = xpath.evaluate(&Context::new(), document.root()).unwrap();
        let Value::Nodeset(nodes) = value else {
            panic!("XPath 应返回节点集合");
        };
        assert_eq!(nodes.size(), 1);
        assert_eq!(snapshots[1].1.unwrap().center(), crate::Point::new(20, 30));
    }
}
