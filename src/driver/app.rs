//! 应用安装、启停与信息查询。
//!
//! 通过 HDC 安装/卸载应用，使用设备 `aa` / `bm` 命令管理应用和解析 Ability 元数据。
//! 前台查询保留多窗口任务，URL 按浏览器或默认路由启动。公开入口集中在 [`HmDriver`]。

use super::HmDriver;
use crate::types::{AbilityInfo, AppIdentifier, OpenUrlMode, validate_ability};
use crate::{DriverError, Result};
use regex::Regex;
use serde_json::Value;
use std::path::Path;
use tracing::{debug, info, trace};
use url::Url;

impl HmDriver {
    /// 通过 `hdc install` 安装主机上的应用包文件。
    ///
    /// 安装由 HDC 处理，使用 [`crate::HdcConfig::transfer_timeout`]；安装或传输失败返回 HDC 错误。
    pub async fn install_app(&self, package: impl AsRef<Path>) -> Result<()> {
        self.install_app_with_options(package, &[]).await
    }

    /// 通过 `hdc install` 安装主机上的应用包文件，并传递额外选项。
    ///
    /// 每个选项作为独立 HDC 参数，顺序为 `install`、选项、包路径；不会经过主机 shell。
    /// 安装由 HDC 处理，使用 [`crate::HdcConfig::transfer_timeout`]；安装或传输失败返回 HDC 错误。
    /// 本层 DEBUG 日志只记录操作类别与选项数量，不写出原始包路径。
    pub async fn install_app_with_options(
        &self,
        package: impl AsRef<Path>,
        options: &[String],
    ) -> Result<()> {
        // 公开层日志只记录操作类别与选项数量，不写出原始包路径。
        debug!(target: "hm_driver_rs::app", options = options.len(), "安装应用");
        self.inner
            .hdc
            .install(package.as_ref(), options)
            .await
            .map(|_| ())
    }

    /// 卸载指定包名的应用。
    ///
    /// 删除设备上的应用及其数据；成功返回 `()`，HDC 卸载失败返回 [`DriverError::HdcCommand`]。
    pub async fn uninstall_app(&self, bundle: &AppIdentifier) -> Result<()> {
        debug!(target: "hm_driver_rs::app", bundle = %bundle.as_str(), "卸载应用");
        self.inner.hdc.uninstall(bundle.as_str()).await.map(|_| ())
    }

    /// 启动应用。
    ///
    /// 如果不指定 ability，会自动查找应用的 main ability。
    ///
    /// Ability 名称规则见 [`validate_ability`]；显式名称非法返回 [`DriverError::InvalidIdentifier`]，
    /// 自动解析未找到主 Ability 返回 [`DriverError::Protocol`]。
    pub async fn start_app(&self, bundle: &AppIdentifier, ability: Option<&str>) -> Result<()> {
        self.start_app_with_params(bundle, ability, &[]).await
    }

    /// 启动应用并传递额外 `aa start` 参数。
    ///
    /// 每个参数作为独立设备 shell 参数引用，不会经过主机 shell。Ability 名称规则见
    /// [`validate_ability`]；自动解析未找到主 Ability 返回 [`DriverError::Protocol`]。
    pub async fn start_app_with_params(
        &self,
        bundle: &AppIdentifier,
        ability: Option<&str>,
        params: &[String],
    ) -> Result<()> {
        info!(target: "hm_driver_rs::app", bundle = %bundle.as_str(), ability = ?ability, params = params.len(), "启动应用");
        let ability = match ability {
            Some(value) => {
                validate_ability(value)?;
                value.to_owned()
            }
            None => self
                .main_ability(bundle)
                .await?
                .ok_or_else(|| DriverError::Protocol("应用没有 main ability".into()))?,
        };
        let mut command = format!("aa start -a {ability} -b {}", bundle.as_str());
        for param in params {
            command.push(' ');
            command.push_str(&shell_quote(param));
        }
        self.inner.hdc.shell(command).await.map(|_| ())
    }

    /// 使用系统浏览器或默认方式打开 URL。
    ///
    /// 要求带 scheme 的可解析 URL，非法值返回 [`DriverError::InvalidUrl`]。
    /// `SystemBrowser` 使用浏览器 action/entity，`Default` 使用系统默认路由。
    pub async fn open_url(&self, value: &str, mode: OpenUrlMode) -> Result<()> {
        debug!(target: "hm_driver_rs::app", url = %value, ?mode, "打开 URL");
        let url = Url::parse(value).map_err(|error| DriverError::InvalidUrl(error.to_string()))?;
        if url.scheme().is_empty() {
            return Err(DriverError::InvalidUrl("URL 缺少 scheme".into()));
        }
        let url = shell_quote(url.as_str());
        let command = match mode {
            OpenUrlMode::SystemBrowser => {
                format!("aa start -A ohos.want.action.viewData -e entity.system.browsable -U {url}")
            }
            OpenUrlMode::Default => format!("aa start -U {url}"),
        };
        self.inner.hdc.shell(command).await.map(|_| ())
    }

    /// 强制停止指定应用的进程。
    ///
    /// 不卸载应用或删除数据；成功返回 `()`，设备命令失败返回 [`DriverError::HdcCommand`]。
    pub async fn stop_app(&self, bundle: &AppIdentifier) -> Result<()> {
        debug!(target: "hm_driver_rs::app", bundle = %bundle.as_str(), "停止应用");
        self.inner
            .hdc
            .shell(format!("aa force-stop {}", bundle.as_str()))
            .await
            .map(|_| ())
    }

    /// 清除指定应用的用户缓存和数据。
    ///
    /// 保留已安装的应用包；成功返回 `()`，设备命令失败返回 [`DriverError::HdcCommand`]。
    pub async fn clear_app(&self, bundle: &AppIdentifier) -> Result<()> {
        debug!(target: "hm_driver_rs::app", bundle = %bundle.as_str(), "清除应用数据");
        self.inner
            .hdc
            .shell(format!("bm clean -n {} -c", bundle.as_str()))
            .await?;
        self.inner
            .hdc
            .shell(format!("bm clean -n {} -d", bundle.as_str()))
            .await
            .map(|_| ())
    }

    /// 查询应用的详细信息，返回 `bm dump` 的 JSON 输出。
    ///
    /// 截取输出中的 JSON 对象；缺少对象返回 [`DriverError::Protocol`]，JSON 格式错误返回 [`DriverError::Json`]。
    pub async fn app_info(&self, bundle: &AppIdentifier) -> Result<Value> {
        let output = self.inner.hdc.shell(app_info_command(bundle)).await?;
        parse_app_info_output(&output.stdout)
    }

    /// 判断指定包名的应用是否已安装。
    ///
    /// 查询路径保留退出码、stdout 与 stderr：退出码为 0 且 stdout 可解析为 JSON 对象时
    /// 返回 `true`；输出明确表示应用缺失（`not exist`、`not installed` 等）时返回
    /// `false`。若设备只报告参数或信息查询错误，则用 `bm dump -a` 的完整包名列表复核。
    /// 其他明确的 HDC 错误（`Error: device offline`、`failed to ...`、
    /// `Permission denied` / `Access denied` 等，包括退出码为 0 但回显错误文本的
    /// 情况）返回 [`DriverError::HdcCommand`] 并保留诊断文本；只有无法识别的成功输出
    /// 返回 [`DriverError::Protocol`]。
    /// 超时、进程启动失败等其他错误原样返回。
    pub async fn has_app(&self, bundle: &AppIdentifier) -> Result<bool> {
        let output = self
            .inner
            .hdc
            .shell_probe(&app_info_command(bundle))
            .await?;
        if output.succeeded() && parse_app_info_output(&output.stdout).is_ok() {
            return Ok(true);
        }
        let text = format!("{}\n{}", output.stdout, output.stderr);
        if is_explicit_missing_app_error(&text) {
            return Ok(false);
        }
        // API 26 对未安装包也会返回这条模糊的参数错误，不能直接当成未安装。
        if text.trim().eq_ignore_ascii_case(
            "error: failed to get information and the parameters may be wrong.",
        ) {
            let listing = self.inner.hdc.shell_probe("bm dump -a").await?;
            if listing.succeeded()
                && listing.stderr.trim().is_empty()
                && let Some(found) = bundle_in_listing(&listing.stdout, bundle)
            {
                return Ok(found);
            }
            // 保留原始查询错误，不把设备的包列表写到错误日志中。
            return Err(output.command_error());
        }
        if output.succeeded() && !crate::hdc::contains_clear_hdc_failure(&text) {
            return Err(DriverError::Protocol(
                "应用存在性查询输出不是可识别的 JSON 对象".into(),
            ));
        }
        Err(output.command_error())
    }

    /// 解析应用的 Ability 列表。
    ///
    /// 保留模块信息与原始元数据，未解析到 Ability 时返回空列表。
    pub async fn app_abilities(&self, bundle: &AppIdentifier) -> Result<Vec<AbilityInfo>> {
        Ok(parse_ability_infos(&self.app_info(bundle).await?))
    }

    /// 查询应用的 main ability 详情。
    ///
    /// 优先选启动器 Ability，再按主模块和模块 mainAbility 排序；无候选返回 `None`。
    pub async fn main_ability_info(&self, bundle: &AppIdentifier) -> Result<Option<AbilityInfo>> {
        let value = self.app_info(bundle).await?;
        Ok(select_main_ability(parse_ability_infos(&value)))
    }

    /// 查询应用的 main ability 名称。
    ///
    /// 先按 [`main_ability_info`](Self::main_ability_info) 的优先级选择，再回退元数据中的
    /// `mainAbility` 字段；无名称返回 `None`。
    pub async fn main_ability(&self, bundle: &AppIdentifier) -> Result<Option<String>> {
        let value = self.app_info(bundle).await?;
        let abilities = parse_ability_infos(&value);
        Ok(select_main_ability(abilities)
            .map(|ability| ability.name)
            .or_else(|| find_string_key(&value, "mainAbility")))
    }

    /// 获取所有前台任务的应用和 Ability。
    ///
    /// 分屏、自由窗口等场景可能同时存在多个前台任务；同一应用的多个任务也会
    /// 分别保留在返回结果中。
    ///
    /// 元组为 `(包名, Ability 名称)`；无前台任务返回空列表。
    pub async fn foreground_apps(&self) -> Result<Vec<(AppIdentifier, String)>> {
        trace!(target: "hm_driver_rs::app", "获取前台应用列表");
        let output = self.inner.hdc.shell("aa dump -l").await?;
        parse_foreground_apps(&output.stdout)
    }

    /// 判断指定应用是否处于任一前台任务中。
    ///
    /// 返回是否存在匹配的前台任务；查询失败返回错误，而不是 `false`。
    pub async fn is_app_foreground(&self, bundle: &AppIdentifier) -> Result<bool> {
        Ok(self
            .foreground_apps()
            .await?
            .into_iter()
            .any(|(current, _)| current == *bundle))
    }

    /// 获取第一个前台任务的 `(包名, Ability 名称)`；无前台任务返回 `None`。
    ///
    /// 分屏或自由窗口时使用 [`foreground_apps`](Self::foreground_apps) 读取全部任务。
    pub async fn current_app(&self) -> Result<Option<(AppIdentifier, String)>> {
        Ok(self.foreground_apps().await?.into_iter().next())
    }
}

/// 从 mission dump 中提取 FOREGROUND 任务的包名和 Ability，保留同屏多任务；非法包名返回 InvalidIdentifier。
fn parse_foreground_apps(output: &str) -> Result<Vec<(AppIdentifier, String)>> {
    let bundle_re = Regex::new(r"bundle name \[([A-Za-z0-9_.]+)\]")
        .map_err(|error| DriverError::Protocol(error.to_string()))?;
    let ability_re = Regex::new(r"main name \[([A-Za-z0-9_.]+)\]")
        .map_err(|error| DriverError::Protocol(error.to_string()))?;
    let mut apps = Vec::new();
    for block in output.split("Mission ID #") {
        if !block.contains("state #FOREGROUND") {
            continue;
        }
        let bundle = bundle_re.captures(block).and_then(|capture| capture.get(1));
        let ability = ability_re
            .captures(block)
            .and_then(|capture| capture.get(1));
        if let (Some(bundle), Some(ability)) = (bundle, ability) {
            apps.push((
                AppIdentifier::new(bundle.as_str())?,
                ability.as_str().to_owned(),
            ));
        }
    }
    Ok(apps)
}

/// 为已校验 bundle 生成 bm dump -n 命令，不执行设备操作。
fn app_info_command(bundle: &AppIdentifier) -> String {
    format!("bm dump -n {}", bundle.as_str())
}

/// 截取输出中的 JSON 对象并解析；缺失或不完整返回 Protocol，JSON 错误返回 Json。
fn parse_app_info_output(output: &str) -> Result<Value> {
    let Some(start) = output.find('{') else {
        return Err(DriverError::Protocol("应用信息不包含 JSON 对象".into()));
    };
    let Some(end) = output.rfind('}') else {
        return Err(DriverError::Protocol("应用信息 JSON 不完整".into()));
    };
    serde_json::from_str(&output[start..=end]).map_err(DriverError::Json)
}

/// 只接受单个用户的非空包列表；存在数字开头的分段，不能按 Ability 名称校验。
fn bundle_in_listing(output: &str, bundle: &AppIdentifier) -> Option<bool> {
    let mut lines = output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    lines
        .next()?
        .strip_prefix("ID: ")?
        .strip_suffix(':')?
        .parse::<u32>()
        .ok()?;
    let mut found = None;
    for name in lines {
        if !name
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'.' | b'_' | b'-'))
        {
            return None;
        }
        found = Some(found.unwrap_or(false) || name == bundle.as_str());
    }
    found
}

/// 判断输出是否明确表示应用或 bundle 不存在，返回 bool，不把权限错误判为缺失。
fn is_explicit_missing_app_error(output: &str) -> bool {
    output.lines().any(|line| {
        let line = line.trim();
        let lower = line.to_ascii_lowercase();
        let bundle_context = lower.contains("bundle");
        let app_context = lower.contains("app") || lower.contains("application");
        let candidate = lower
            .strip_prefix("stderr:")
            .or_else(|| lower.strip_prefix("stdout:"))
            .unwrap_or(&lower)
            .trim();
        matches!(
            candidate,
            "not found" | "does not exist" | "not installed" | "不存在" | "未安装"
        ) || (bundle_context
            && (lower.contains("not found")
                || lower.contains("does not exist")
                || lower.contains("not exist")
                || lower.contains("not installed")
                || lower.contains("cannot find")
                || lower.contains("could not find")))
            || (app_context && (lower.contains("not found") || lower.contains("not installed")))
            || lower.contains("no such bundle")
            || ((line.contains("不存在") || line.contains("未安装"))
                && (lower.contains("bundle")
                    || lower.contains("bm dump")
                    || lower.contains("error")
                    || lower.contains("fail")
                    || lower.contains("stderr:")
                    || lower.contains("stdout:")))
    })
}

/// 单引号包裹 shell 参数，并对参数内的单引号做转义。
pub(super) fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// 从 `bm dump` 的 JSON 值中递归提取所有 Ability 信息。
pub(super) fn parse_ability_infos(value: &Value) -> Vec<AbilityInfo> {
    let mut result = Vec::new();
    collect_ability_infos(value, None, &mut result);
    result
}

/// 从 ability 列表中按优先级（launcher > mainEntry > module mainAbility）筛选最佳项。
pub(super) fn select_main_ability(mut abilities: Vec<AbilityInfo>) -> Option<AbilityInfo> {
    abilities.sort_by_key(|ability| {
        let mut score = 0_u8;
        if ability.module_main_ability.as_deref() == Some(ability.name.as_str()) {
            score += 1;
        }
        if ability.main_module.as_deref() == Some(ability.module_name.as_str()) {
            score += 1;
        }
        (
            std::cmp::Reverse(ability.is_launcher),
            std::cmp::Reverse(score),
        )
    });
    abilities.into_iter().next()
}

/// 递归遍历 bm dump JSON 并收集 Ability 信息，继承 mainEntry 模块上下文。
fn collect_ability_infos(
    value: &Value,
    inherited_main_module: Option<&str>,
    result: &mut Vec<AbilityInfo>,
) {
    let Value::Object(object) = value else {
        if let Value::Array(values) = value {
            for value in values {
                collect_ability_infos(value, inherited_main_module, result);
            }
        }
        return;
    };
    let main_module = object
        .get("mainEntry")
        .and_then(Value::as_str)
        .or(inherited_main_module);
    if let Some(modules) = object.get("hapModuleInfos").and_then(Value::as_array) {
        collect_modules(modules, main_module, result);
    }
    for (key, child) in object {
        if key != "hapModuleInfos" {
            collect_ability_infos(child, main_module, result);
        }
    }
}

/// 遍历 hapModuleInfos 并把 Ability 元数据追加到 result，跳过缺少名称或列表的模块。
fn collect_modules(modules: &[Value], main_module: Option<&str>, result: &mut Vec<AbilityInfo>) {
    for module in modules {
        let module_main_ability = module
            .get("mainAbility")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let module_name = module
            .get("moduleName")
            .or_else(|| module.get("name"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let Some(abilities) = module.get("abilityInfos").and_then(Value::as_array) else {
            continue;
        };
        for raw in abilities {
            let Some(name) = raw.get("name").and_then(Value::as_str) else {
                continue;
            };
            let ability_module = raw
                .get("moduleName")
                .and_then(Value::as_str)
                .unwrap_or(module_name);
            result.push(AbilityInfo {
                name: name.to_owned(),
                module_name: ability_module.to_owned(),
                module_main_ability: module_main_ability.clone(),
                main_module: main_module.map(str::to_owned),
                is_launcher: is_launcher_ability(raw),
                raw: raw.clone(),
            });
        }
    }
}

/// 判断 Ability skills 是否包含 action.system.home，返回 bool。
fn is_launcher_ability(value: &Value) -> bool {
    value
        .get("skills")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|skill| skill.get("actions").and_then(Value::as_array))
        .flatten()
        .filter_map(Value::as_str)
        .any(|action| action == "action.system.home")
}

/// 深度优先在 JSON 对象或数组中查找首个字符串键值，未找到返回 None。
fn find_string_key(value: &Value, key: &str) -> Option<String> {
    match value {
        Value::Object(object) => {
            if let Some(value) = object.get(key).and_then(Value::as_str) {
                return Some(value.to_owned());
            }
            object
                .values()
                .find_map(|value| find_string_key(value, key))
        }
        Value::Array(values) => values.iter().find_map(|value| find_string_key(value, key)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 前台任务会保留同屏的多个应用() {
        let output = "Mission ID #1\n  bundle name [com.example.left]\n  main name [EntryAbility]\n  state #FOREGROUND\nMission ID #2\n  bundle name [com.example.right]\n  main name [MainAbility]\n  state #FOREGROUND\nMission ID #3\n  bundle name [com.example.background]\n  main name [MainAbility]\n  state #BACKGROUND\n";
        let apps = parse_foreground_apps(output).unwrap();
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].0.as_str(), "com.example.left");
        assert_eq!(apps[0].1, "EntryAbility");
        assert_eq!(apps[1].0.as_str(), "com.example.right");
    }
}
