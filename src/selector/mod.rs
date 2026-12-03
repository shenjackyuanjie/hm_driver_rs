//! 控件选择器与文本匹配规则。
//!
//! [`Selector`] 按顺序串联官方 On/By 条件，支持字符串、状态、窗口与远端关系条件。
//! [`MatchPattern`] 同时支持远端参数编码和主机字符串匹配；本地 UI 快照查询复用
//! 属性规则，关系条件交给 Agent 解析。定位后返回 [`Element`] 句柄。

mod element;

pub use element::{Element, ElementInfo};

use crate::driver::HmDriver;
use crate::rpc::ApiDialect;
use crate::{DriverError, Result};
use regex::RegexBuilder;
use serde_json::{Value, json};
use tracing::trace;

/// 字符串属性的匹配方式。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MatchPattern {
    /// 精确匹配。
    Equals(String),
    /// 包含匹配。
    Contains(String),
    /// 前缀匹配。
    StartsWith(String),
    /// 后缀匹配。
    EndsWith(String),
    /// 正则表达式匹配。
    Regex(String),
    /// 忽略 ASCII/Unicode 大小写的正则表达式匹配。
    RegexCaseInsensitive(String),
}

impl MatchPattern {
    /// 把 MatchPattern 编码为远端 On/By API 的 [value, mode] 数组，不执行查询。
    fn argument(&self) -> Value {
        let (value, mode) = match self {
            Self::Equals(value) => (value, 0),
            Self::Contains(value) => (value, 1),
            Self::StartsWith(value) => (value, 2),
            Self::EndsWith(value) => (value, 3),
            Self::Regex(value) => (value, 4),
            Self::RegexCaseInsensitive(value) => (value, 5),
        };
        json!([value, mode])
    }

    /// 在主机端按当前匹配模式检查文本。
    ///
    /// 使用变体内的字符串作为匹配值；非法正则返回 [`DriverError::InvalidArgument`]。
    pub fn matches(&self, actual: &str) -> Result<bool> {
        let expected = match self {
            Self::Equals(value)
            | Self::Contains(value)
            | Self::StartsWith(value)
            | Self::EndsWith(value)
            | Self::Regex(value)
            | Self::RegexCaseInsensitive(value) => value,
        };
        self.matches_with(actual, expected)
    }

    /// 按当前模式用 expected 匹配 actual；正则非法返回 InvalidArgument，其他模式直接返回 bool。
    pub(crate) fn matches_with(&self, actual: &str, expected: &str) -> Result<bool> {
        match self {
            Self::Equals(_) => Ok(actual == expected),
            Self::Contains(_) => Ok(actual.contains(expected)),
            Self::StartsWith(_) => Ok(actual.starts_with(expected)),
            Self::EndsWith(_) => Ok(actual.ends_with(expected)),
            Self::Regex(_) => RegexBuilder::new(expected)
                .build()
                .map(|regex| regex.is_match(actual))
                .map_err(|error| DriverError::InvalidArgument(format!("正则表达式无效：{error}"))),
            Self::RegexCaseInsensitive(_) => RegexBuilder::new(expected)
                .case_insensitive(true)
                .build()
                .map(|regex| regex.is_match(actual))
                .map_err(|error| DriverError::InvalidArgument(format!("正则表达式无效：{error}"))),
        }
    }
}

impl From<&str> for MatchPattern {
    /// 把借用字符串转为 Equals 精确匹配模式，不发生设备请求。
    fn from(value: &str) -> Self {
        Self::Equals(value.to_owned())
    }
}

impl From<String> for MatchPattern {
    /// 把拥有字符串转为 Equals 精确匹配模式，不发生设备请求。
    fn from(value: String) -> Self {
        Self::Equals(value)
    }
}

#[derive(Clone, Debug)]
enum SelectorCondition {
    String {
        name: &'static str,
        pattern: MatchPattern,
    },
    Boolean {
        name: &'static str,
        value: bool,
    },
    Before(Box<Selector>),
    After(Box<Selector>),
    Within(Box<Selector>),
    InWindow(String),
}

/// 可串联多个官方 On/By 条件的控件选择器。
///
/// 条件以 AND 组合，重复属性条件也会追加；`&str` 和 `String` 自动转为精确匹配。
/// 默认选择匹配列表的第 `0` 项，全部查询忽略索引。构造只保存条件，定位时执行查询。
/// 所有条件方法都消费并返回 `Self`，不会发送设备请求；非法正则等错误在查询或
/// 主机匹配时返回。
///
/// ```
/// use hm_driver_rs::{MatchPattern, Selector};
/// let selector = Selector::new()
///     .type_name("Button")
///     .text(MatchPattern::Contains("确定".into()))
///     .enabled(true)
///     .index(1);
/// assert!(MatchPattern::Regex("^确".into()).matches("确定")?);
/// # Ok::<(), hm_driver_rs::DriverError>(())
/// ```
#[derive(Clone, Debug, Default)]
pub struct Selector {
    conditions: Vec<SelectorCondition>,
    index: usize,
}

impl Selector {
    /// 创建一个空的控件选择器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 按控件的 `id` 属性匹配。
    pub fn id(self, pattern: impl Into<MatchPattern>) -> Self {
        self.string("id", pattern.into())
    }

    /// 按控件的 `key` 属性匹配。
    pub fn key(self, pattern: impl Into<MatchPattern>) -> Self {
        self.string("key", pattern.into())
    }

    /// 按控件的文本内容匹配。
    pub fn text(self, pattern: impl Into<MatchPattern>) -> Self {
        self.string("text", pattern.into())
    }

    /// 按控件的原始文本内容匹配。
    ///
    /// 远端通过 `On.originalText` 定位，支持情况由设备 Agent 返回；本地按 `originalText` 属性匹配。
    pub fn original_text(self, pattern: impl Into<MatchPattern>) -> Self {
        self.string("originalText", pattern.into())
    }

    /// 按控件的类型名称匹配。
    pub fn type_name(self, pattern: impl Into<MatchPattern>) -> Self {
        self.string("type", pattern.into())
    }

    /// 按控件的描述内容匹配。
    pub fn description(self, pattern: impl Into<MatchPattern>) -> Self {
        self.string("description", pattern.into())
    }

    /// 按控件的提示文本匹配。
    pub fn hint(self, pattern: impl Into<MatchPattern>) -> Self {
        self.string("hint", pattern.into())
    }

    /// 按控件的选中状态匹配。
    pub fn selected(self, value: bool) -> Self {
        self.boolean("selected", value)
    }

    /// 按控件的勾选状态匹配。
    pub fn checked(self, value: bool) -> Self {
        self.boolean("checked", value)
    }

    /// 按控件的启用状态匹配。
    pub fn enabled(self, value: bool) -> Self {
        self.boolean("enabled", value)
    }

    /// 按控件的焦点状态匹配。
    pub fn focused(self, value: bool) -> Self {
        self.boolean("focused", value)
    }

    /// 按控件是否可勾选匹配。
    pub fn checkable(self, value: bool) -> Self {
        self.boolean("checkable", value)
    }

    /// 按控件是否可点击匹配。
    pub fn clickable(self, value: bool) -> Self {
        self.boolean("clickable", value)
    }

    /// 按控件是否可长按匹配。
    pub fn long_clickable(self, value: bool) -> Self {
        self.boolean("longClickable", value)
    }

    /// 按控件是否可滚动匹配。
    pub fn scrollable(self, value: bool) -> Self {
        self.boolean("scrollable", value)
    }

    /// 限定目标控件位于另一个控件之前。
    ///
    /// 关系由远端 Agent 解析，本地 [`crate::UiNode`] 查询此条件返回 [`DriverError::Unsupported`]。
    pub fn before(mut self, selector: Selector) -> Self {
        self.conditions
            .push(SelectorCondition::Before(Box::new(selector)));
        self
    }

    /// 限定目标控件位于另一个控件之后。
    ///
    /// 关系由远端 Agent 解析，本地 [`crate::UiNode`] 查询此条件返回 [`DriverError::Unsupported`]。
    pub fn after(mut self, selector: Selector) -> Self {
        self.conditions
            .push(SelectorCondition::After(Box::new(selector)));
        self
    }

    /// 限定目标控件位于另一个控件内部。
    ///
    /// 关系由远端 Agent 解析，本地 [`crate::UiNode`] 查询此条件返回 [`DriverError::Unsupported`]。
    pub fn within(mut self, selector: Selector) -> Self {
        self.conditions
            .push(SelectorCondition::Within(Box::new(selector)));
        self
    }

    /// 限定目标控件位于指定应用窗口。
    ///
    /// `bundle` 是应用包名；本地快照按节点 `bundleName`（缺省时回退 `bundle`）属性匹配。
    pub fn in_window(mut self, bundle: &crate::AppIdentifier) -> Self {
        self.conditions
            .push(SelectorCondition::InWindow(bundle.as_str().to_owned()));
        self
    }

    /// 设置目标在整个匹配结果列表中的索引（从 `0` 开始）。
    ///
    /// 影响单个查找和存在性判断；远端和本地的 `find_all` / `count` 保留全部匹配。
    pub fn index(mut self, index: usize) -> Self {
        self.index = index;
        self
    }

    /// 追加字符串属性条件并返回 Selector；name 为属性名，pattern 为匹配规则，不执行查询。
    fn string(mut self, name: &'static str, pattern: MatchPattern) -> Self {
        self.conditions
            .push(SelectorCondition::String { name, pattern });
        self
    }

    /// 追加布尔属性条件并返回 Selector；不执行查询。
    fn boolean(mut self, name: &'static str, value: bool) -> Self {
        self.conditions
            .push(SelectorCondition::Boolean { name, value });
        self
    }

    /// 按方言顺序调用 On/By 构建远端选择器并返回最终引用；中间引用排队清理，RPC 或协议错误返回。
    pub(crate) async fn build_remote(&self, driver: &HmDriver) -> Result<String> {
        trace!(target: "hm_driver_rs::selector", conditions = self.conditions.len(), "构建远端选择器");
        let dialect = driver.dialect().await?;
        let prefix = dialect.selector();
        let mut current = format!("{prefix}#seed");
        let generation = driver.generation();
        for condition in &self.conditions {
            let (method, args, dependency) = match condition {
                SelectorCondition::String { name, pattern } => {
                    (mapped_attribute(dialect, name), pattern.argument(), None)
                }
                SelectorCondition::Boolean { name, value } => (*name, json!([value]), None),
                SelectorCondition::Before(selector) => {
                    let other = Box::pin(selector.build_remote(driver)).await?;
                    ("isBefore", json!([other]), Some(other))
                }
                SelectorCondition::After(selector) => {
                    let other = Box::pin(selector.build_remote(driver)).await?;
                    ("isAfter", json!([other]), Some(other))
                }
                SelectorCondition::Within(selector) => {
                    let other = Box::pin(selector.build_remote(driver)).await?;
                    ("within", json!([other]), Some(other))
                }
                SelectorCondition::InWindow(bundle) => ("inWindow", json!([bundle]), None),
            };
            let result = driver
                .call_api_raw(&format!("{prefix}.{method}"), Some(&current), args)
                .await;
            driver.queue_remote_reference(current, generation);
            if let Some(dependency) = dependency {
                driver.queue_remote_reference(dependency, generation);
            }
            current = result?
                .as_str()
                .ok_or_else(|| DriverError::Protocol("Selector API 未返回远端引用".into()))?
                .to_owned();
        }
        Ok(current)
    }

    /// 返回选择器配置的匹配索引，不执行查询。
    pub(crate) fn selected_index(&self) -> usize {
        self.index
    }

    /// 在主机 UiNode 快照上按条件匹配并返回 bool；非法正则或不支持的关系条件返回错误。
    pub(crate) fn matches_node(&self, node: &crate::UiNode) -> Result<bool> {
        for condition in &self.conditions {
            let matched = match condition {
                SelectorCondition::String { name, pattern } => match node.attribute(name) {
                    Some(value) => pattern.matches(&value)?,
                    None => false,
                },
                SelectorCondition::Boolean { name, value } => {
                    node.attribute(name)
                        .and_then(|actual| actual.parse::<bool>().ok())
                        == Some(*value)
                }
                SelectorCondition::InWindow(bundle) => node
                    .attribute("bundleName")
                    .or_else(|| node.attribute("bundle"))
                    .is_some_and(|actual| actual == *bundle),
                SelectorCondition::Before(_)
                | SelectorCondition::After(_)
                | SelectorCondition::Within(_) => {
                    return Err(DriverError::Unsupported(
                        "UI 树本地 Selector 查询暂不支持 before/after/within；请使用远端 find"
                            .into(),
                    ));
                }
            };
            if !matched {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// 按 API 方言映射属性名；旧版 id/key 统一为 key，其他名称原样返回。
fn mapped_attribute(dialect: ApiDialect, name: &'static str) -> &'static str {
    match (dialect, name) {
        (ApiDialect::Legacy, "id" | "key") => "key",
        _ => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;
    use tokio::sync::Mutex as TokioMutex;

    #[test]
    fn legacy_maps_id_and_key_to_key() {
        assert_eq!(mapped_attribute(ApiDialect::Legacy, "id"), "key");
        assert_eq!(mapped_attribute(ApiDialect::Legacy, "key"), "key");
        assert_eq!(mapped_attribute(ApiDialect::Modern, "id"), "id");
    }

    #[test]
    fn selector_preserves_condition_order() {
        let selector = Selector::new()
            .id("title")
            .text(MatchPattern::Contains("设置".into()))
            .enabled(true)
            .index(2);
        assert_eq!(selector.conditions.len(), 3);
        assert_eq!(selector.selected_index(), 2);
    }

    #[test]
    fn regular_expression_patterns_match_locally() {
        assert!(
            MatchPattern::Regex(r"设置\d+".into())
                .matches("设置123")
                .unwrap()
        );
        assert!(
            MatchPattern::RegexCaseInsensitive("^hello$".into())
                .matches("HeLLo")
                .unwrap()
        );
        assert_eq!(
            MatchPattern::Regex("设置.*".into()).argument(),
            json!(["设置.*", 4])
        );
        assert_eq!(
            MatchPattern::RegexCaseInsensitive("hello".into()).argument(),
            json!(["hello", 5])
        );
    }

    #[tokio::test]
    async fn remote_selector_chains_from_previous_result() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let calls = Arc::new(TokioMutex::new(Vec::new()));
        let server_calls = calls.clone();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            for index in 1..=7 {
                let line = lines.next_line().await.unwrap().unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                server_calls.lock().await.push((
                    request["params"]["api"].as_str().unwrap().to_owned(),
                    request["params"]["this"].as_str().unwrap().to_owned(),
                ));
                let response = json!({
                    "request_id": request["request_id"],
                    "result": format!("On#{index}"),
                    "exception": null
                });
                writer
                    .write_all(serde_json::to_string(&response).unwrap().as_bytes())
                    .await
                    .unwrap();
                writer.write_all(b"\n").await.unwrap();
            }
        });
        let rpc = crate::rpc::RpcClient::connect(
            port,
            Duration::from_secs(1),
            Duration::from_secs(1),
            1024,
        )
        .await
        .unwrap();
        let driver = HmDriver::with_test_rpc(rpc, ApiDialect::Modern);
        let selector = Selector::new()
            .id("title")
            .text("设置")
            .original_text("原文")
            .enabled(true)
            .within(Selector::new().type_name("List"))
            .in_window(&crate::AppIdentifier::new("com.example.app").unwrap());
        assert_eq!(selector.build_remote(&driver).await.unwrap(), "On#7");
        assert_eq!(driver.queued_reference_count(), 6);
        assert_eq!(
            *calls.lock().await,
            vec![
                ("On.id".into(), "On#seed".into()),
                ("On.text".into(), "On#1".into()),
                ("On.originalText".into(), "On#2".into()),
                ("On.enabled".into(), "On#3".into()),
                ("On.type".into(), "On#seed".into()),
                ("On.within".into(), "On#4".into()),
                ("On.inWindow".into(), "On#6".into()),
            ]
        );
    }

    #[tokio::test]
    async fn element_scroll_operations_use_component_api() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let calls = Arc::new(TokioMutex::new(Vec::new()));
        let server_calls = calls.clone();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = stream.into_split();
            let mut lines = BufReader::new(reader).lines();
            for _ in 0..6 {
                let request: Value =
                    serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                let api = request["params"]["api"].as_str().unwrap().to_owned();
                server_calls
                    .lock()
                    .await
                    .push((api.clone(), request["params"]["args"].clone()));
                let result = match api.as_str() {
                    "On.type" => json!("On#container"),
                    "Driver.findComponents" => json!(["Component#container"]),
                    "On.text" => json!("On#target"),
                    "Component.scrollSearch" => json!("Component#target"),
                    _ => Value::Null,
                };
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
        let rpc = crate::rpc::RpcClient::connect(
            port,
            Duration::from_secs(1),
            Duration::from_secs(1),
            1024,
        )
        .await
        .unwrap();
        let driver = HmDriver::with_test_rpc(rpc, ApiDialect::Modern);
        let container = driver
            .find(&Selector::new().type_name("List"))
            .await
            .unwrap()
            .unwrap();
        container.scroll_to_top().await.unwrap();
        container.scroll_to_bottom_with_speed(1_000).await.unwrap();
        let target = container
            .scroll_search_with_options(&Selector::new().text("设置"), false, Some(20))
            .await
            .unwrap();
        assert!(target.is_some());
        let calls = calls.lock().await;
        assert_eq!(calls[2], ("Component.scrollToTop".into(), json!([600])));
        assert_eq!(calls[3], ("Component.scrollToBottom".into(), json!([1000])));
        assert_eq!(
            calls[5],
            (
                "Component.scrollSearch".into(),
                json!(["On#target", false, 20]),
            )
        );
    }
}
