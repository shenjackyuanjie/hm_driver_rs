//! 系统辅助能力：剪贴板、显示模式、时间时区、字体与网络模拟。
//!
//! 通过 HDC 探测并调用设备 `testhelper` / `netcopilot`，验证参数与命令回显。
//! 字体操作管理临时文件，网络场景以设备 ID 显式启停/删除；工具、API Level、单位及
//! 状态恢复流程在对应 [`HmDriver`] 方法中说明。

use super::app::shell_quote;
use super::{HmDriver, RemoteFileGuard, next_operation_id};
use crate::types::{BuiltinNetworkScenario, NetworkScenario, NetworkScenarioInfo, ViewMode};
use crate::{DriverError, Result};
use serde_json::json;
use std::collections::BTreeSet;
use std::path::Path;

/// 当前 Driver 托管网络模拟会话的本地状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ManagedNetworkState {
    /// 没有由托管接口启动的场景。
    #[default]
    Idle,
    /// 托管接口启动的场景；`custom` 为真时停止后需要删除配置。
    Active {
        /// 当前激活的场景 ID。
        scenario_id: u32,
        /// 是否为自定义场景配置。
        custom: bool,
    },
    /// 已向设备发送变更命令但未确认结果（调用被取消、超时或输出异常）。
    ///
    /// 设备可能已经启动该场景；后续 stop 或新的托管 start 会先尝试停止并按需删除配置。
    Unconfirmed {
        /// 命令涉及的场景 ID。
        scenario_id: u32,
        /// 是否为自定义场景配置。
        custom: bool,
    },
    /// 已确认停止、只剩删除自定义配置的中间阶段。
    ///
    /// 停止命令成功后进入该阶段；删除配置失败时保留在这里，重试只需再次删除，
    /// 不再重复发送停止命令。只有删除成功才回到空闲状态。
    Stopped {
        /// 待删除的自定义场景 ID。
        scenario_id: u32,
    },
}

impl HmDriver {
    /// 设置系统界面为深色或浅色模式。
    ///
    /// 该能力依赖设备端 `testhelper`。
    ///
    /// 工具缺失返回 [`DriverError::Unsupported`]，输出无法识别返回 [`DriverError::Protocol`]。
    pub async fn set_view_mode(&self, mode: ViewMode) -> Result<()> {
        let output = self
            .run_testhelper(
                &format!("set-viewmode {}", shell_quote(mode.as_str())),
                "设置界面显示模式",
            )
            .await?;
        let lower = output.to_ascii_lowercase();
        if !has_failure_word(&lower)
            && (has_success_word(&lower) || lower.contains("already set to"))
        {
            Ok(())
        } else {
            Err(unexpected_tool_output("设置界面显示模式", &output))
        }
    }

    /// 将系统时间设置为 `YYYY-MM-DD HH:MM:SS`。
    ///
    /// 该能力依赖设备端 `testhelper`，官方要求系统版本不低于 7.0.0。
    ///
    /// 去除两端空白并校验实际日期/时间，非法格式或日期返回 [`DriverError::InvalidArgument`]。
    /// 运行时以 `testhelper` 探测和执行结果确认能力。
    pub async fn set_system_time(&self, value: &str) -> Result<()> {
        let value = value.trim();
        if !is_valid_system_time(value) {
            return Err(DriverError::InvalidArgument(
                "系统时间必须是有效的 YYYY-MM-DD HH:MM:SS".into(),
            ));
        }
        let output = self
            .run_testhelper(&format!("set-time {}", shell_quote(value)), "设置系统时间")
            .await?;
        require_successfully("设置系统时间", &output)
    }

    /// 读取系统时间，返回 `YYYY-MM-DD HH:MM:SS`。
    ///
    /// 该能力依赖设备端 `testhelper`，官方要求系统版本不低于 7.0.0。
    ///
    /// 运行时探测 `testhelper`；响应不含可解析日期/时间时返回 [`DriverError::Protocol`]。
    pub async fn system_time(&self) -> Result<String> {
        let output = self.run_testhelper("get-time", "读取系统时间").await?;
        let value = prefixed_value(&output, "Current system time:")
            .ok_or_else(|| unexpected_tool_output("读取系统时间", &output))?;
        if is_valid_system_time(value) {
            Ok(value.to_owned())
        } else {
            Err(unexpected_tool_output("读取系统时间", &output))
        }
    }

    /// 设置 IANA 时区，例如 `Asia/Shanghai` 或 `Etc/UTC`。
    ///
    /// 该能力依赖设备端 `testhelper`，官方要求系统版本不低于 7.0.0。
    ///
    /// 去除两端空白，空值或控制字符返回 [`DriverError::InvalidArgument`]，时区标识由设备工具解析。
    ///
    /// 工具缺失返回 [`DriverError::Unsupported`]，设备命令失败返回 HDC 错误，
    /// 回显格式无法识别返回 [`DriverError::Protocol`]。
    pub async fn set_timezone(&self, timezone: &str) -> Result<()> {
        let timezone = validated_text_argument(timezone, "时区")?;
        let output = self
            .run_testhelper(
                &format!("set-timezone {}", shell_quote(timezone)),
                "设置系统时区",
            )
            .await?;
        require_successfully("设置系统时区", &output)
    }

    /// 读取当前 IANA 时区标识。
    ///
    /// 该能力依赖设备端 `testhelper`，官方要求系统版本不低于 7.0.0。
    ///
    /// 返回去除首尾空白的时区标识；输出无法识别返回 [`DriverError::Protocol`]。
    ///
    /// 工具缺失返回 [`DriverError::Unsupported`]，设备命令失败返回 HDC 错误，
    /// 回显格式无法识别返回 [`DriverError::Protocol`]。
    pub async fn timezone(&self) -> Result<String> {
        let output = self.run_testhelper("get-timezone", "读取系统时区").await?;
        prefixed_value(&output, "Current timezone:")
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| unexpected_tool_output("读取系统时区", &output))
    }

    /// 将文本写入系统剪贴板。
    ///
    /// 该能力依赖设备端 `testhelper`，官方要求系统版本不低于 7.0.0。
    ///
    /// 允许空字符串和多行文本，NUL 字符返回 [`DriverError::InvalidArgument`]。
    ///
    /// 工具缺失返回 [`DriverError::Unsupported`]，设备命令失败返回 HDC 错误，
    /// 回显格式无法识别返回 [`DriverError::Protocol`]。
    pub async fn write_clipboard(&self, value: &str) -> Result<()> {
        if value.contains('\0') {
            return Err(DriverError::InvalidArgument(
                "剪贴板文本不能包含 NUL 字符".into(),
            ));
        }
        let output = self
            .run_testhelper(
                &format!("set-pastedata {}", shell_quote(value)),
                "写入系统剪贴板",
            )
            .await?;
        require_successfully("写入系统剪贴板", &output)
    }

    /// 读取系统剪贴板文本；剪贴板为空时返回空字符串。
    ///
    /// 该能力依赖设备端 `testhelper`，官方要求系统版本不低于 7.0.0。
    ///
    /// 保留正文中的首尾空白和换行，仅去除工具前缀和一组输出末尾换行。
    /// 输出格式无法识别返回 [`DriverError::Protocol`]。
    ///
    /// 工具缺失返回 [`DriverError::Unsupported`]，设备命令失败返回 HDC 错误，
    /// 回显格式无法识别返回 [`DriverError::Protocol`]。
    pub async fn read_clipboard(&self) -> Result<String> {
        self.ensure_testhelper("读取系统剪贴板").await?;
        let output = self
            .inner
            .hdc
            .shell_with_stdout_prefix("testhelper get-pastedata", "Pasteboard text:")
            .await?;
        clipboard_value(&output.stdout)
            .map(str::to_owned)
            .ok_or_else(|| unexpected_tool_output("读取系统剪贴板", &output.stdout))
    }

    /// 清空系统剪贴板。
    ///
    /// 该能力依赖设备端 `testhelper`，官方要求系统版本不低于 7.0.0。
    ///
    /// 工具缺失返回 [`DriverError::Unsupported`]，设备命令失败返回 HDC 错误，
    /// 回显格式无法识别返回 [`DriverError::Protocol`]。
    pub async fn clear_clipboard(&self) -> Result<()> {
        let output = self
            .run_testhelper("clear-pastedata", "清空系统剪贴板")
            .await?;
        require_successfully("清空系统剪贴板", &output)
    }

    /// 读取本地字体文件声明的字体名称。
    ///
    /// 文件会临时推送到设备，操作完成后会尽力清理。该能力依赖设备端 `testhelper`。
    ///
    /// 工具缺失返回 [`DriverError::Unsupported`]，设备命令失败返回 HDC 错误，
    /// 回显格式无法识别返回 [`DriverError::Protocol`]。
    pub async fn font_name(&self, local: impl AsRef<Path>) -> Result<String> {
        let local = local.as_ref();
        let remote = remote_font_path(local);
        let guard = RemoteFileGuard::new(self.inner.hdc.clone(), remote.clone());
        let result = async {
            self.inner.hdc.send_file(local, &remote).await?;
            let output = self
                .run_testhelper(
                    &format!("get-fontname {}", shell_quote(&remote)),
                    "读取字体名称",
                )
                .await?;
            prefixed_value(&output, "Font name:")
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| unexpected_tool_output("读取字体名称", &output))
        }
        .await;
        guard.cleanup().await;
        result
    }

    /// 安装本地字体文件。
    ///
    /// 文件会临时推送到设备，操作完成后会尽力清理。重复安装同一字体视为成功。
    ///
    /// 使用设备端 `testhelper`，缺少工具返回 [`DriverError::Unsupported`]；传输/安装错误直接返回。
    pub async fn install_font(&self, local: impl AsRef<Path>) -> Result<()> {
        let local = local.as_ref();
        let remote = remote_font_path(local);
        let guard = RemoteFileGuard::new(self.inner.hdc.clone(), remote.clone());
        let result = async {
            self.inner.hdc.send_file(local, &remote).await?;
            match self
                .run_testhelper(
                    &format!("install-font {}", shell_quote(&remote)),
                    "安装字体",
                )
                .await
            {
                Ok(output) => {
                    let lower = output.to_ascii_lowercase();
                    if lower.contains("already installed")
                        || !has_failure_word(&lower)
                            && lower.contains("font installed successfully")
                    {
                        Ok(())
                    } else {
                        Err(unexpected_tool_output("安装字体", &output))
                    }
                }
                Err(DriverError::HdcCommand { message, .. })
                    if message.to_ascii_lowercase().contains("already installed") =>
                {
                    Ok(())
                }
                Err(error) => Err(error),
            }
        }
        .await;
        guard.cleanup().await;
        result
    }

    /// 按字体名称卸载字体。
    ///
    /// `font_name` 是字体内部名称（可用 [`font_name`](Self::font_name) 读取），不是文件路径；
    /// 名称去除两端空白，空值或控制字符返回 [`DriverError::InvalidArgument`]，依赖 `testhelper`。
    ///
    /// 工具缺失返回 [`DriverError::Unsupported`]，设备命令失败返回 HDC 错误，
    /// 回显格式无法识别返回 [`DriverError::Protocol`]。
    pub async fn uninstall_font(&self, font_name: &str) -> Result<()> {
        let font_name = validated_text_argument(font_name, "字体名称")?;
        let output = self
            .run_testhelper(
                &format!("uninstall-font {}", shell_quote(font_name)),
                "卸载字体",
            )
            .await?;
        let lower = output.to_ascii_lowercase();
        if !has_failure_word(&lower) && lower.contains("font uninstalled successfully") {
            Ok(())
        } else {
            Err(unexpected_tool_output("卸载字体", &output))
        }
    }

    /// 启用设备端网络模拟工具。
    ///
    /// 需要 API Level 20 及设备端 `netcopilot`，能力不足返回 [`DriverError::Unsupported`]。
    /// 系统设置和场景状态持续保留，由调用方显式停止场景及禁用模拟。
    pub async fn enable_network_simulation(&self) -> Result<()> {
        let output = self.run_netcopilot("-e 1", "启用网络模拟").await?;
        require_network_success("启用网络模拟", &output)
    }

    /// 禁用设备端网络模拟工具。
    ///
    /// API Level 和设备工具要求同 [`enable_network_simulation`](Self::enable_network_simulation)。
    pub async fn disable_network_simulation(&self) -> Result<()> {
        let output = self.run_netcopilot("-e 0", "禁用网络模拟").await?;
        require_network_success("禁用网络模拟", &output)
    }

    /// 列出设备端可用的网络模拟场景。
    ///
    /// 返回场景 ID 与名称；API Level 和工具要求同 [`enable_network_simulation`](Self::enable_network_simulation)。
    pub async fn network_scenarios(&self) -> Result<Vec<NetworkScenarioInfo>> {
        let output = self.run_netcopilot("-p", "查询网络模拟场景").await?;
        parse_network_scenarios(&output)
    }

    /// 启动已有网络模拟场景。
    ///
    /// `scenario_id` 须大于零，非法值返回 [`DriverError::InvalidArgument`]。先启用模拟再启动；
    /// 切换场景时由调用方先停止原场景。API Level/工具要求见 [`enable_network_simulation`](Self::enable_network_simulation)。
    pub async fn start_network_scenario(&self, scenario_id: u32) -> Result<()> {
        validate_scenario_id(scenario_id)?;
        self.enable_network_simulation().await?;
        let output = self
            .run_netcopilot(&format!("-s {scenario_id}"), "启动网络模拟场景")
            .await?;
        require_network_success("启动网络模拟场景", &output)
    }

    /// 启动官方内置网络模拟场景。
    ///
    /// 使用枚举指定的场景 ID，启用流程同 [`start_network_scenario`](Self::start_network_scenario)。
    pub async fn start_builtin_network_scenario(
        &self,
        scenario: BuiltinNetworkScenario,
    ) -> Result<()> {
        self.start_network_scenario(scenario.id()).await
    }

    /// 新建并启动自定义网络模拟场景，返回设备分配的场景 ID。
    ///
    /// 停止后如不再使用，应显式调用 [`delete_network_scenario`](Self::delete_network_scenario)
    /// 删除该自定义场景。
    ///
    /// 名称和丢包率按 [`NetworkScenario`] 校验；比较创建前后的场景 ID 定位新场景，
    /// 调用方应串行修改场景列表。启动失败时尝试删除新配置并返回原错误。
    /// API Level/工具要求见 [`enable_network_simulation`](Self::enable_network_simulation)。
    pub async fn start_custom_network_scenario(&self, scenario: &NetworkScenario) -> Result<u32> {
        let scenario_id = self.create_custom_network_scenario(scenario).await?;
        if let Err(error) = self.start_network_scenario(scenario_id).await {
            let _ = self.delete_network_scenario(scenario_id).await;
            return Err(error);
        }
        Ok(scenario_id)
    }

    /// 创建自定义场景配置并返回设备分配的场景 ID。
    async fn create_custom_network_scenario(&self, scenario: &NetworkScenario) -> Result<u32> {
        scenario.validate()?;
        self.enable_network_simulation().await?;
        let before: BTreeSet<_> = self
            .network_scenarios()
            .await?
            .into_iter()
            .map(|item| item.id)
            .collect();
        let payload = serde_json::to_string(&json!({
            "scenarioName": &scenario.name,
            "uplinkBandwidth": scenario.uplink_bandwidth,
            "downlinkBandwidth": scenario.downlink_bandwidth,
            "uplinkLatency": scenario.uplink_latency,
            "downlinkLatency": scenario.downlink_latency,
            "uplinkDropRate": scenario.uplink_drop_rate,
            "downlinkDropRate": scenario.downlink_drop_rate,
        }))?;
        let output = self
            .run_netcopilot(
                &format!("-a {}", shell_quote(&payload)),
                "创建自定义网络模拟场景",
            )
            .await?;
        require_network_success("创建自定义网络模拟场景", &output)?;

        let added: BTreeSet<_> = self
            .network_scenarios()
            .await?
            .into_iter()
            .map(|item| item.id)
            .filter(|id| !before.contains(id))
            .collect();
        if added.len() != 1 {
            return Err(DriverError::Protocol(format!(
                "创建自定义网络模拟场景后新增 ID 数量不是 1（实际为 {}）",
                added.len()
            )));
        }
        Ok(*added.first().expect("已检查新增场景数量"))
    }

    /// 停止指定网络模拟场景。
    ///
    /// ID 须大于零；先启用模拟再停止指定 ID，保留场景配置。API Level/工具要求见
    /// [`enable_network_simulation`](Self::enable_network_simulation)。
    pub async fn stop_network_scenario(&self, scenario_id: u32) -> Result<()> {
        validate_scenario_id(scenario_id)?;
        self.enable_network_simulation().await?;
        let output = self
            .run_netcopilot(&format!("-c {scenario_id}"), "停止网络模拟场景")
            .await?;
        require_network_success("停止网络模拟场景", &output)
    }

    /// 删除指定自定义网络模拟场景。
    ///
    /// ID 须大于零，内置或自定义的实际删除能力由设备工具判断；操作只删除配置。
    /// API Level/工具要求见 [`enable_network_simulation`](Self::enable_network_simulation)。
    pub async fn delete_network_scenario(&self, scenario_id: u32) -> Result<()> {
        validate_scenario_id(scenario_id)?;
        let output = self
            .run_netcopilot(&format!("-d {scenario_id}"), "删除网络模拟场景")
            .await?;
        require_network_success("删除网络模拟场景", &output)
    }

    /// 托管启动已有网络模拟场景。
    ///
    /// 启动前会停止当前托管场景，并自动启用网络模拟。发送启动命令前会先把本地状态
    /// 记为待确认；命令被取消、超时或输出无法识别时保留该状态，后续 stop 或新的
    /// 托管 start 会先尝试停止并按需删除，不会静默返回成功。设备明确拒绝启动命令
    /// 或启动前的准备（API Level、工具、启用）失败时不保留待确认状态。
    /// 显式场景 API 与托管接口混用可能使本地状态与设备状态不一致；托管会话期间应
    /// 统一使用托管接口。
    pub async fn start_network_simulation_by_id(&self, scenario_id: u32) -> Result<()> {
        validate_scenario_id(scenario_id)?;
        let mut state = self.inner.network_session.lock().await;
        self.stop_managed_network_locked(&mut state).await?;
        // 准备阶段的失败没有发送启动命令，设备场景状态未变。
        self.enable_network_simulation().await?;
        *state = ManagedNetworkState::Unconfirmed {
            scenario_id,
            custom: false,
        };
        match self.apply_network_start(scenario_id).await {
            Ok(()) => {
                *state = ManagedNetworkState::Active {
                    scenario_id,
                    custom: false,
                };
                Ok(())
            }
            Err(error) => {
                reconcile_failed_start(&mut state, scenario_id, false, &error);
                Err(error)
            }
        }
    }

    /// 托管创建并启动自定义网络模拟场景。
    ///
    /// 启动前会停止当前托管场景。自定义场景停止时会自动删除配置；创建失败时不保留
    /// 旧的激活状态。启动命令发送后会先记为待确认，取消、超时或输出无法识别时保留，
    /// 由后续 stop 或新的托管 start 停止并删除配置。
    ///
    /// 设备明确拒绝启动（有明确退出码，或 0 退出但回显失败标记）时会立即尝试删除刚创建
    /// 的配置：删除成功回到空闲状态并返回原错误，删除失败保留「已停止、待删除」阶段并
    /// 返回删除错误，重试只再做删除。结果未知（信号终止、超时等）不做破坏性删除。
    /// 显式场景 API 与托管接口不应混用。
    pub async fn start_network_simulation(&self, scenario: NetworkScenario) -> Result<()> {
        scenario.validate()?;
        let mut state = self.inner.network_session.lock().await;
        self.stop_managed_network_locked(&mut state).await?;
        let scenario_id = self.create_custom_network_scenario(&scenario).await?;
        *state = ManagedNetworkState::Unconfirmed {
            scenario_id,
            custom: true,
        };
        match self.apply_network_start(scenario_id).await {
            Ok(()) => {
                *state = ManagedNetworkState::Active {
                    scenario_id,
                    custom: true,
                };
                Ok(())
            }
            Err(error) => {
                // 设备明确拒绝时删除刚创建的配置；删除失败保留状态以便 stop 重试。
                match self
                    .cleanup_failed_custom_start(&mut state, scenario_id, &error)
                    .await
                {
                    Ok(()) => Err(error),
                    Err(cleanup_error) => Err(cleanup_error),
                }
            }
        }
    }

    /// 启动命令明确失败后清理刚创建的自定义场景配置。
    ///
    /// 只有明确拒绝（[`DriverError::HdcCommand`] 且带退出码）时才删除配置：设备没有
    /// 启动该场景，本地直接记为「已停止、待删除」，删除成功回到空闲状态，删除失败保留
    /// 该阶段并返回删除错误，重试只需再次删除。结果未知的失败保留待确认状态，不做破坏性
    /// 删除，由后续 stop 或新的托管 start 停止并按需删除。
    async fn cleanup_failed_custom_start(
        &self,
        state: &mut ManagedNetworkState,
        scenario_id: u32,
        error: &DriverError,
    ) -> Result<()> {
        if !is_confirmed_rejection(error) {
            reconcile_failed_start(state, scenario_id, true, error);
            return Ok(());
        }
        self.delete_stopped_custom_scenario(state, scenario_id)
            .await
    }

    /// 停止当前托管网络模拟场景。
    ///
    /// 没有激活场景时返回 `true`。待确认的场景同样会尝试停止并按需删除配置，
    /// 避免取消或超时后遗留设备端状态。自定义场景停止成功后先记为「已停止、待删除」再
    /// 删除配置：只有删除成功才回到空闲状态，删除失败保留场景 ID 并返回错误，再次调用
    /// 只重试删除，不再要求先成功发送停止命令。停止失败时保留当前状态，以便调用方重试。
    pub async fn stop_network_simulation(&self) -> Result<bool> {
        let mut state = self.inner.network_session.lock().await;
        self.stop_managed_network_locked(&mut state).await
    }

    /// 发送启动命令；准备工作已由调用方完成。
    async fn apply_network_start(&self, scenario_id: u32) -> Result<()> {
        let output = self
            .inner
            .hdc
            .shell(format!("netcopilot -s {scenario_id}"))
            .await
            .map(|output| output.stdout)?;
        require_network_success("启动网络模拟场景", &output)
    }

    /// 在持有网络状态锁时停止当前托管场景并按需删除自定义配置；空闲返回 true，失败保留可重试状态并返回错误。
    async fn stop_managed_network_locked(&self, state: &mut ManagedNetworkState) -> Result<bool> {
        let (scenario_id, custom) = match *state {
            ManagedNetworkState::Idle => return Ok(true),
            // 已确认停止：重试只补做删除，不再依赖停止命令。
            ManagedNetworkState::Stopped { scenario_id } => {
                self.delete_stopped_custom_scenario(state, scenario_id)
                    .await?;
                return Ok(true);
            }
            ManagedNetworkState::Active {
                scenario_id,
                custom,
            }
            | ManagedNetworkState::Unconfirmed {
                scenario_id,
                custom,
            } => (scenario_id, custom),
        };
        self.stop_network_scenario(scenario_id).await?;
        if custom {
            // 停止已确认，之后只剩删除配置；删除失败时保留 ID 供下次重试。
            self.delete_stopped_custom_scenario(state, scenario_id)
                .await?;
        } else {
            *state = ManagedNetworkState::Idle;
        }
        Ok(true)
    }

    /// 删除已停止场景的自定义配置。
    ///
    /// 进入时先记入「已停止、待删除」阶段：删除成功回到空闲状态，删除失败保留该阶段
    /// 并返回删除错误，调用方再次 stop 时只重试删除。
    async fn delete_stopped_custom_scenario(
        &self,
        state: &mut ManagedNetworkState,
        scenario_id: u32,
    ) -> Result<()> {
        *state = ManagedNetworkState::Stopped { scenario_id };
        self.delete_network_scenario(scenario_id).await?;
        *state = ManagedNetworkState::Idle;
        Ok(())
    }

    /// 检查设备是否提供 testhelper；缺失返回 Unsupported，capability 用于错误说明。
    pub(super) async fn ensure_testhelper(&self, capability: &str) -> Result<()> {
        self.ensure_device_command("testhelper", capability).await
    }

    /// 检查 testhelper 后执行带参数的设备命令并返回 stdout；能力不足或命令失败原样返回。
    async fn run_testhelper(&self, arguments: &str, capability: &str) -> Result<String> {
        self.ensure_testhelper(capability).await?;
        self.inner
            .hdc
            .shell(format!("testhelper {arguments}"))
            .await
            .map(|output| output.stdout)
    }

    /// 检查 API Level 20 和 netcopilot 后执行命令并返回 stdout；能力不足或 HDC 失败返回对应错误。
    async fn run_netcopilot(&self, arguments: &str, capability: &str) -> Result<String> {
        self.require_api_level(20, capability).await?;
        self.ensure_device_command("netcopilot", capability).await?;
        self.inner
            .hdc
            .shell(format!("netcopilot {arguments}"))
            .await
            .map(|output| output.stdout)
    }

    /// 用 command -v 检查设备命令是否存在；缺失返回 Unsupported，检查命令失败返回 HDC 错误。
    async fn ensure_device_command(&self, command: &str, capability: &str) -> Result<()> {
        let output = self
            .inner
            .hdc
            .shell(format!("command -v {command} || true"))
            .await?;
        if output.stdout.trim().is_empty() {
            Err(DriverError::Unsupported(format!(
                "设备未提供 {command}，无法{capability}"
            )))
        } else {
            Ok(())
        }
    }
}

/// 去除文本首尾空白并拒绝空值或控制字符；name 用于错误消息，非法返回 InvalidArgument。
fn validated_text_argument<'a>(value: &'a str, name: &str) -> Result<&'a str> {
    if value.trim().is_empty() || value.chars().any(char::is_control) {
        return Err(DriverError::InvalidArgument(format!(
            "{name}不能为空或包含控制字符"
        )));
    }
    Ok(value.trim())
}

/// 要求输出含成功词且不含失败词，否则返回 Protocol；不执行设备操作。
fn require_successfully(operation: &str, output: &str) -> Result<()> {
    let lower = output.to_ascii_lowercase();
    if !has_failure_word(&lower) && has_success_word(&lower) {
        Ok(())
    } else {
        Err(unexpected_tool_output(operation, output))
    }
}

/// 按网络工具回显规则判断成功，失败或无法识别返回 Protocol。
fn require_network_success(operation: &str, output: &str) -> Result<()> {
    let lower = output.to_ascii_lowercase();
    if !has_failure_word(&lower) && has_success_word(&lower) {
        Ok(())
    } else {
        Err(unexpected_tool_output(operation, output))
    }
}

/// 判断输出是否包含独立 success/successfully 单词，返回 bool。
fn has_success_word(output: &str) -> bool {
    output
        .split(|character: char| !character.is_ascii_alphabetic())
        .any(|word| matches!(word, "success" | "successfully"))
}

/// 判断输出是否包含 fail、failed、failure、error 等失败单词，返回 bool。
fn has_failure_word(output: &str) -> bool {
    output
        .split(|character: char| !character.is_ascii_alphabetic())
        .any(|word| {
            matches!(
                word,
                "fail" | "failed" | "failure" | "error" | "unsuccessful" | "unsuccessfully"
            )
        })
}

/// 为无法识别的设备输出构造 Protocol 错误，操作名和去除首尾空白后的输出写入诊断。
fn unexpected_tool_output(operation: &str, output: &str) -> DriverError {
    let output = output.trim();
    let output = if output.is_empty() { "<empty>" } else { output };
    DriverError::Protocol(format!("{operation}返回无法识别的设备输出：{output}"))
}

/// 去掉输出末尾换行后剥离指定前缀并 trim 结果；前缀不匹配返回 None。
fn prefixed_value<'a>(output: &'a str, prefix: &str) -> Option<&'a str> {
    output
        .trim_end_matches(&['\r', '\n'][..])
        .strip_prefix(prefix)
        .map(str::trim)
}

/// 解析 Pasteboard text: 前缀并仅移除一组行尾；保留正文空白，格式不符返回 None。
fn clipboard_value(output: &str) -> Option<&str> {
    let output = output
        .strip_suffix("\r\n")
        .or_else(|| output.strip_suffix('\n'))
        .unwrap_or(output);
    output
        .strip_prefix("Pasteboard text:")
        .map(|value| value.strip_prefix(' ').unwrap_or(value))
}

/// 校验 YYYY-MM-DD HH:MM:SS 格式及真实日历日期，返回 bool，不依赖设备。
fn is_valid_system_time(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 19
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b' '
        || bytes[13] != b':'
        || bytes[16] != b':'
        || bytes
            .iter()
            .enumerate()
            .any(|(index, byte)| !matches!(index, 4 | 7 | 10 | 13 | 16) && !byte.is_ascii_digit())
    {
        return false;
    }
    let number = |start: usize, end: usize| {
        std::str::from_utf8(&bytes[start..end])
            .ok()
            .and_then(|part| part.parse::<u32>().ok())
    };
    let (Some(year), Some(month), Some(day), Some(hour), Some(minute), Some(second)) = (
        number(0, 4),
        number(5, 7),
        number(8, 10),
        number(11, 13),
        number(14, 16),
        number(17, 19),
    ) else {
        return false;
    };
    if year == 0 || !(1..=12).contains(&month) || hour > 23 || minute > 59 || second > 59 {
        return false;
    }
    let leap = year % 400 == 0 || year % 4 == 0 && year % 100 != 0;
    let max_day = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    (1..=max_day).contains(&day)
}

/// 根据本地扩展名生成唯一设备临时字体路径，仅保留安全字母数字扩展名。
fn remote_font_path(local: &Path) -> String {
    let extension = local
        .extension()
        .and_then(|value| value.to_str())
        .filter(|value| {
            !value.is_empty()
                && value.len() <= 8
                && value
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric())
        })
        .map(|value| format!(".{value}"))
        .unwrap_or_default();
    format!(
        "/data/local/tmp/hm_driver_font_{}{}",
        next_operation_id(),
        extension
    )
}

/// 设备是否明确拒绝启动命令。
///
/// 只有 [`DriverError::HdcCommand`] 带退出码时才算确认拒绝：非零退出码表示设备返回
/// 失败，退出码 0 但命中失败标记同样说明设备回显了错误。超时、信号终止（退出码未知）
/// 和输出无法识别都不在此列。
fn is_confirmed_rejection(error: &DriverError) -> bool {
    matches!(error, DriverError::HdcCommand { code: Some(_), .. })
}

/// 启动命令失败后的托管状态：设备明确拒绝时确认未启动，其余情况保留待确认状态。
fn reconcile_failed_start(
    state: &mut ManagedNetworkState,
    scenario_id: u32,
    custom: bool,
    error: &DriverError,
) {
    *state = if is_confirmed_rejection(error) {
        ManagedNetworkState::Idle
    } else {
        // 超时、信号终止、进程启动失败或输出无法识别：结果未知，保留待确认供后续清理。
        ManagedNetworkState::Unconfirmed {
            scenario_id,
            custom,
        }
    };
}

/// 校验网络场景 ID 大于 0；零值返回 InvalidArgument。
fn validate_scenario_id(scenario_id: u32) -> Result<()> {
    if scenario_id == 0 {
        Err(DriverError::InvalidArgument(
            "网络模拟场景 ID 必须大于 0".into(),
        ))
    } else {
        Ok(())
    }
}

/// 解析 netcopilot 场景表为 ID/名称列表；空输出返回空列表，非法行返回 Protocol。
fn parse_network_scenarios(output: &str) -> Result<Vec<NetworkScenarioInfo>> {
    let mut scenarios = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        let digit_count = line.bytes().take_while(u8::is_ascii_digit).count();
        if digit_count == 0 {
            continue;
        }
        let id = line[..digit_count]
            .parse::<u32>()
            .ok()
            .filter(|id| *id > 0)
            .ok_or_else(|| unexpected_tool_output("查询网络模拟场景", output))?;
        let remainder = &line[digit_count..];
        if !remainder.starts_with(char::is_whitespace) && !remainder.starts_with('|') {
            return Err(unexpected_tool_output("查询网络模拟场景", output));
        }
        let name = remainder
            .trim_start()
            .strip_prefix('|')
            .unwrap_or(remainder)
            .trim();
        if name.is_empty() {
            return Err(unexpected_tool_output("查询网络模拟场景", output));
        } else {
            scenarios.push(NetworkScenarioInfo {
                id,
                name: name.to_owned(),
            });
        }
    }
    if scenarios.is_empty() && !output.trim().is_empty() {
        return Err(unexpected_tool_output("查询网络模拟场景", output));
    }
    Ok(scenarios)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn validates_calendar_time_without_extra_dependency() {
        assert!(is_valid_system_time("2024-02-29 23:59:59"));
        assert!(is_valid_system_time("2026-10-05 12:34:56"));
        assert!(!is_valid_system_time("2023-02-29 12:00:00"));
        assert!(!is_valid_system_time("2026-13-01 00:00:00"));
        assert!(!is_valid_system_time("2026-10-05T12:34:56"));
    }

    #[test]
    fn parses_clipboard_and_prefixed_values() {
        assert_eq!(clipboard_value("Pasteboard text: hello\r\n"), Some("hello"));
        assert_eq!(clipboard_value("Pasteboard text:\r\n"), Some(""));
        assert_eq!(
            prefixed_value("Current timezone: Asia/Shanghai\n", "Current timezone:"),
            Some("Asia/Shanghai")
        );
    }

    #[test]
    fn parses_network_scenario_table() {
        assert_eq!(
            parse_network_scenarios("1 | Elevator\n6  Subway\nignored\n").unwrap(),
            vec![
                NetworkScenarioInfo {
                    id: 1,
                    name: "Elevator".into(),
                },
                NetworkScenarioInfo {
                    id: 6,
                    name: "Subway".into(),
                },
            ]
        );
    }

    #[test]
    fn recognizes_network_command_results() {
        assert!(require_network_success("test", "Success").is_ok());
        assert!(require_network_success("test", "operation successfully completed").is_ok());
        assert!(require_network_success("test", "Failed").is_err());
        assert!(require_network_success("test", "unknown").is_err());
        assert!(require_network_success("test", "unsuccessful").is_err());
        assert!(require_network_success("test", "Error: Success").is_err());
        assert!(require_successfully("test", "not successfully: failed").is_err());
    }

    #[test]
    fn generates_safe_remote_font_path() {
        let path = remote_font_path(Path::new("C:/fonts/a font.ttf"));
        assert!(path.starts_with("/data/local/tmp/hm_driver_font_"));
        assert!(path.ends_with(".ttf"));
        assert!(!path.contains(' '));
        assert_ne!(path, remote_font_path(Path::new("C:/fonts/a font.ttf")));
        assert!(!remote_font_path(Path::new("font.a'b")).contains('\''));
    }

    #[test]
    fn preserves_clipboard_spaces_and_embedded_newlines() {
        assert_eq!(
            clipboard_value("Pasteboard text:   首行\n末行  \n\r\n"),
            Some("  首行\n末行  \n")
        );
        assert!(clipboard_value("unknown").is_none());
        for value in ["", " \t", "Asia/Shanghai\n", "name\0", "name\t"] {
            assert!(validated_text_argument(value, "参数").is_err());
        }
        assert_eq!(
            validated_text_argument(" Asia/Shanghai ", "时区").unwrap(),
            "Asia/Shanghai"
        );
    }

    #[test]
    fn rejects_invalid_scenario_tables_and_ids() {
        assert!(parse_network_scenarios("").unwrap().is_empty());
        for output in [
            "unknown",
            "Failed",
            "0 | Invalid",
            "4294967296 | Overflow",
            "1000 |",
            "1000name",
        ] {
            assert!(parse_network_scenarios(output).is_err(), "{output}");
        }
        assert!(validate_scenario_id(0).is_err());
        assert!(validate_scenario_id(u32::MAX).is_ok());
    }

    struct Step {
        arguments: Vec<String>,
        result: Result<String>,
    }

    fn shell(command: &str, output: &str) -> Step {
        Step {
            arguments: vec!["shell".into(), command.into()],
            result: Ok(output.into()),
        }
    }

    fn helper(arguments: &str, output: &str) -> Vec<Step> {
        vec![
            shell("command -v testhelper || true", "/system/bin/testhelper\n"),
            shell(&format!("testhelper {arguments}"), output),
        ]
    }

    fn network(arguments: &str, output: &str) -> Vec<Step> {
        vec![
            shell("command -v netcopilot || true", "/system/bin/netcopilot\n"),
            shell(&format!("netcopilot {arguments}"), output),
        ]
    }

    async fn mock_driver(
        steps: Vec<Step>,
        api_level: Option<u32>,
    ) -> (
        HmDriver,
        std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<Step>>>,
    ) {
        mock_driver_with_delay(steps, api_level, Vec::new()).await
    }

    /// 构造 mock Driver；hang_commands 中的设备命令会挂起直到调用方取消。
    async fn mock_driver_with_delay(
        steps: Vec<Step>,
        api_level: Option<u32>,
        hang_commands: Vec<String>,
    ) -> (
        HmDriver,
        std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<Step>>>,
    ) {
        use crate::hdc::{CommandOutput, HdcRunner};
        use crate::rpc::{ApiDialect, RpcClient};
        use std::sync::{Arc, Mutex};
        use std::time::Duration;
        let pending = Arc::new(Mutex::new(std::collections::VecDeque::from(steps)));
        let handler_pending = pending.clone();
        let font_path = Arc::new(Mutex::new(String::new()));
        let handler_font_path = font_path.clone();
        let hang_commands = Arc::new(hang_commands);
        let hdc =
            HdcRunner::with_test_async_handler(move |raw_arguments: Vec<std::ffi::OsString>| {
                let handler_pending = handler_pending.clone();
                let font_path = handler_font_path.clone();
                let hang_commands = hang_commands.clone();
                Box::pin(async move {
                    let mut arguments: Vec<_> = raw_arguments
                        .iter()
                        .map(|argument| argument.to_string_lossy().into_owned())
                        .collect();
                    {
                        let mut font_path = font_path.lock().unwrap();
                        if arguments.first().is_some_and(|arg| arg == "file") {
                            assert_eq!(arguments.len(), 4);
                            assert!(arguments[3].starts_with("/data/local/tmp/hm_driver_font_"));
                            assert!(arguments[3].ends_with(".ttf"));
                            *font_path = arguments[3].clone();
                        }
                        if !font_path.is_empty() {
                            for argument in &mut arguments {
                                *argument = argument.replace(font_path.as_str(), "<font>");
                            }
                        }
                    }
                    let expected = handler_pending
                        .lock()
                        .unwrap()
                        .pop_front()
                        .expect("非预期 HDC 调用");
                    assert_eq!(arguments, expected.arguments);
                    if hang_commands
                        .iter()
                        .any(|command| command == &expected.arguments[1])
                    {
                        // 保持挂起，让调用方通过超时取消本次 HDC 调用。
                        std::future::pending::<()>().await;
                    }
                    expected.result.map(|stdout| CommandOutput {
                        stdout,
                        stderr: String::new(),
                        status: 0,
                    })
                })
            });
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let rpc = RpcClient::connect(
            listener.local_addr().unwrap().port(),
            Duration::from_secs(1),
            Duration::from_secs(1),
            4096,
        )
        .await
        .unwrap();
        let mut driver = HmDriver::with_test_rpc_api_level(rpc, ApiDialect::Modern, api_level);
        Arc::get_mut(&mut driver.inner).unwrap().hdc = hdc;
        (driver, pending)
    }

    async fn managed_state(driver: &HmDriver) -> ManagedNetworkState {
        *driver.inner.network_session.lock().await
    }

    fn custom_payload(scenario: &NetworkScenario) -> String {
        serde_json::to_string(&json!({
            "scenarioName": scenario.name,
            "uplinkBandwidth": scenario.uplink_bandwidth,
            "downlinkBandwidth": scenario.downlink_bandwidth,
            "uplinkLatency": scenario.uplink_latency,
            "downlinkLatency": scenario.downlink_latency,
            "uplinkDropRate": scenario.uplink_drop_rate,
            "downlinkDropRate": scenario.downlink_drop_rate,
        }))
        .unwrap()
    }

    fn custom_start_steps(scenario: &NetworkScenario, start_output: &str) -> Vec<Step> {
        let mut steps = network("-e 1", "Success");
        steps.extend(network("-p", "1 | Elevator\n"));
        steps.extend(network(
            &format!("-a {}", shell_quote(&custom_payload(scenario))),
            "Success",
        ));
        steps.extend(network("-p", "1 | Elevator\n1000 | Custom\n"));
        steps.push(shell("netcopilot -s 1000", start_output));
        steps
    }

    fn by_id_start_steps(scenario_id: u32, output: &str) -> Vec<Step> {
        let mut steps = network("-e 1", "Success");
        steps.push(shell(&format!("netcopilot -s {scenario_id}"), output));
        steps
    }

    /// 启动命令返回 HDC 命令错误；code 为 None 表示结果未知（信号终止等）。
    fn rejected_start_step(scenario_id: u32, code: Option<i32>) -> Step {
        Step {
            arguments: vec!["shell".into(), format!("netcopilot -s {scenario_id}")],
            result: Err(DriverError::HdcCommand {
                code,
                message: "start rejected".into(),
            }),
        }
    }

    #[tokio::test]
    async fn system_commands_use_official_arguments_and_parse_values() {
        let mut steps = helper("set-viewmode 'dark'", "View mode set successfully");
        steps.extend(helper("set-viewmode 'light'", "already set to light"));
        steps.extend(helper(
            "set-time '2026-10-07 12:34:56'",
            "Time set successfully",
        ));
        steps.extend(helper(
            "get-time",
            "Current system time: 2026-10-07 12:34:56\r\n",
        ));
        steps.extend(helper(
            "set-timezone 'Asia/Shanghai'",
            "Timezone set successfully",
        ));
        steps.extend(helper("get-timezone", "Current timezone: Asia/Shanghai\n"));
        steps.extend(helper(
            "set-pastedata 'a'\\''; echo unsafe\n正文  '",
            "Pasteboard set successfully",
        ));
        steps.extend(helper(
            "get-pastedata",
            "Pasteboard text: a'; echo unsafe\n正文  \n",
        ));
        steps.extend(helper("clear-pastedata", "Pasteboard cleared successfully"));
        steps.extend(helper("get-pastedata", "Pasteboard text:\n"));
        steps.extend(helper("hide-keyboard", "No active keyboard"));
        let (driver, pending) = mock_driver(steps, Some(26)).await;
        driver.set_view_mode(ViewMode::Dark).await.unwrap();
        driver.set_view_mode(ViewMode::Light).await.unwrap();
        driver.set_system_time("2026-10-07 12:34:56").await.unwrap();
        assert_eq!(driver.system_time().await.unwrap(), "2026-10-07 12:34:56");
        driver.set_timezone("Asia/Shanghai").await.unwrap();
        assert_eq!(driver.timezone().await.unwrap(), "Asia/Shanghai");
        driver
            .write_clipboard("a'; echo unsafe\n正文  ")
            .await
            .unwrap();
        assert_eq!(
            driver.read_clipboard().await.unwrap(),
            "a'; echo unsafe\n正文  "
        );
        driver.clear_clipboard().await.unwrap();
        assert_eq!(driver.read_clipboard().await.unwrap(), "");
        driver.hide_keyboard().await.unwrap();
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn rejects_invalid_arguments_before_running_hdc() {
        let (driver, pending) = mock_driver(Vec::new(), Some(26)).await;
        assert!(matches!(
            driver.set_system_time("2026-02-30 00:00:00").await,
            Err(DriverError::InvalidArgument(_))
        ));
        assert!(matches!(
            driver.set_timezone("Asia/Shanghai\n").await,
            Err(DriverError::InvalidArgument(_))
        ));
        assert!(matches!(
            driver.write_clipboard("a\0b").await,
            Err(DriverError::InvalidArgument(_))
        ));
        assert!(matches!(
            driver.uninstall_font("\t").await,
            Err(DriverError::InvalidArgument(_))
        ));
        assert!(matches!(
            driver.start_network_scenario(0).await,
            Err(DriverError::InvalidArgument(_))
        ));
        assert!(matches!(
            driver.stop_network_scenario(0).await,
            Err(DriverError::InvalidArgument(_))
        ));
        assert!(matches!(
            driver.delete_network_scenario(0).await,
            Err(DriverError::InvalidArgument(_))
        ));
        let mut scenario = NetworkScenario::new("test", 0, 0, 0, 0, 0.0, 1.0).unwrap();
        scenario.uplink_drop_rate = f64::NAN;
        assert!(matches!(
            driver.start_custom_network_scenario(&scenario).await,
            Err(DriverError::InvalidArgument(_))
        ));
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn missing_tools_and_old_api_return_unsupported_without_side_effects() {
        let (driver, pending) = mock_driver(
            vec![
                shell("command -v testhelper || true", ""),
                shell("command -v netcopilot || true", ""),
            ],
            Some(26),
        )
        .await;
        assert!(matches!(
            driver.clear_clipboard().await,
            Err(DriverError::Unsupported(_))
        ));
        assert!(matches!(
            driver.enable_network_simulation().await,
            Err(DriverError::Unsupported(_))
        ));
        assert!(pending.lock().unwrap().is_empty());
        let (driver, _) = mock_driver(Vec::new(), Some(19)).await;
        assert!(matches!(
            driver.enable_network_simulation().await,
            Err(DriverError::Unsupported(_))
        ));
        let (driver, pending) = mock_driver(network("-e 1", "Success"), None).await;
        driver.enable_network_simulation().await.unwrap();
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn command_failures_and_unrecognized_output_are_not_success() {
        let mut steps = helper("clear-pastedata", "unknown");
        steps.extend(helper("get-time", "Current system time: invalid"));
        steps.extend(helper("get-pastedata", "unrecognized format"));
        steps.extend(network("-p", "Failed to read scenarios"));
        steps.push(Step {
            arguments: vec!["shell".into(), "command -v testhelper || true".into()],
            result: Err(DriverError::HdcCommand {
                code: Some(1),
                message: "device offline".into(),
            }),
        });
        let (driver, pending) = mock_driver(steps, Some(26)).await;
        assert!(matches!(
            driver.clear_clipboard().await,
            Err(DriverError::Protocol(_))
        ));
        assert!(matches!(
            driver.system_time().await,
            Err(DriverError::Protocol(_))
        ));
        assert!(matches!(
            driver.read_clipboard().await,
            Err(DriverError::Protocol(_))
        ));
        assert!(matches!(
            driver.network_scenarios().await,
            Err(DriverError::Protocol(_))
        ));
        assert!(matches!(
            driver.clear_clipboard().await,
            Err(DriverError::HdcCommand { .. })
        ));
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn network_commands_create_start_stop_and_delete_explicitly() {
        let scenario =
            NetworkScenario::new("测试'; echo unsafe", 100_000, 500_000, 200, 300, 0.05, 0.01)
                .unwrap();
        let payload = json!({"scenarioName":scenario.name, "uplinkBandwidth":100_000, "downlinkBandwidth":500_000, "uplinkLatency":200, "downlinkLatency":300, "uplinkDropRate":0.05, "downlinkDropRate":0.01});
        let mut steps = network("-e 1", "Success");
        steps.extend(network("-s 6", "Success"));
        steps.extend(network("-e 1", "Success"));
        steps.extend(network("-p", "1 | Elevator\n6 | Subway\n"));
        steps.extend(network(
            &format!("-a {}", shell_quote(&payload.to_string())),
            "Success",
        ));
        steps.extend(network("-p", "1 | Elevator\n6 | Subway\n1000 | Custom\n"));
        steps.extend(network("-e 1", "Success"));
        steps.extend(network("-s 1000", "Success"));
        steps.extend(network("-e 1", "Success"));
        steps.extend(network("-c 1000", "Success"));
        steps.extend(network("-d 1000", "Success"));
        steps.extend(network("-e 0", "Success"));
        let (driver, pending) = mock_driver(steps, Some(26)).await;
        driver
            .start_builtin_network_scenario(BuiltinNetworkScenario::Subway)
            .await
            .unwrap();
        assert_eq!(
            driver
                .start_custom_network_scenario(&scenario)
                .await
                .unwrap(),
            1000
        );
        driver.stop_network_scenario(1000).await.unwrap();
        driver.delete_network_scenario(1000).await.unwrap();
        driver.disable_network_simulation().await.unwrap();
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn custom_network_start_failure_deletes_the_new_scenario() {
        let scenario = NetworkScenario::new("test", 0, 0, 0, 0, 0.0, 0.0).unwrap();
        let payload = json!({"scenarioName":"test", "uplinkBandwidth":0, "downlinkBandwidth":0, "uplinkLatency":0, "downlinkLatency":0, "uplinkDropRate":0.0, "downlinkDropRate":0.0});
        let mut steps = network("-e 1", "Success");
        steps.extend(network("-p", "1 | Elevator\n"));
        steps.extend(network(
            &format!("-a {}", shell_quote(&payload.to_string())),
            "Success",
        ));
        steps.extend(network("-p", "1 | Elevator\n1000 | test\n"));
        steps.extend(network("-e 1", "Success"));
        steps.extend(network("-s 1000", "Failed"));
        steps.extend(network("-d 1000", "Success"));
        let (driver, pending) = mock_driver(steps, Some(26)).await;
        assert!(matches!(
            driver.start_custom_network_scenario(&scenario).await,
            Err(DriverError::Protocol(_))
        ));
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn managed_network_by_id_enables_starts_and_stops() {
        let mut steps = by_id_start_steps(6, "Success");
        steps.extend(network("-e 1", "Success"));
        steps.extend(network("-c 6", "Success"));
        let (driver, pending) = mock_driver(steps, Some(26)).await;

        driver.start_network_simulation_by_id(6).await.unwrap();
        assert_eq!(
            managed_state(&driver).await,
            ManagedNetworkState::Active {
                scenario_id: 6,
                custom: false,
            }
        );
        assert!(driver.stop_network_simulation().await.unwrap());
        assert_eq!(managed_state(&driver).await, ManagedNetworkState::Idle);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn managed_network_stop_without_active_scenario_is_noop() {
        let (driver, pending) = mock_driver(Vec::new(), Some(26)).await;
        assert!(driver.stop_network_simulation().await.unwrap());
        assert_eq!(managed_state(&driver).await, ManagedNetworkState::Idle);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn managed_network_custom_stop_deletes_configuration() {
        let scenario = NetworkScenario::new("managed", 100, 200, 10, 20, 0.01, 0.02).unwrap();
        let mut steps = custom_start_steps(&scenario, "Success");
        steps.extend(network("-e 1", "Success"));
        steps.extend(network("-c 1000", "Success"));
        steps.extend(network("-d 1000", "Success"));
        let (driver, pending) = mock_driver(steps, Some(26)).await;

        driver.start_network_simulation(scenario).await.unwrap();
        assert_eq!(
            managed_state(&driver).await,
            ManagedNetworkState::Active {
                scenario_id: 1000,
                custom: true,
            }
        );
        assert!(driver.stop_network_simulation().await.unwrap());
        assert_eq!(managed_state(&driver).await, ManagedNetworkState::Idle);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn managed_network_switch_stops_previous_before_starting_next() {
        let mut steps = by_id_start_steps(6, "Success");
        steps.extend(network("-e 1", "Success"));
        steps.extend(network("-c 6", "Success"));
        steps.extend(by_id_start_steps(1, "Success"));
        let (driver, pending) = mock_driver(steps, Some(26)).await;

        driver.start_network_simulation_by_id(6).await.unwrap();
        driver.start_network_simulation_by_id(1).await.unwrap();
        assert_eq!(
            managed_state(&driver).await,
            ManagedNetworkState::Active {
                scenario_id: 1,
                custom: false,
            }
        );
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn managed_network_prepare_failure_returns_idle() {
        // 启用模拟失败发生在发送启动命令之前，设备场景状态未变。
        let (driver, pending) = mock_driver(network("-e 1", "Failed"), Some(26)).await;
        assert!(matches!(
            driver.start_network_simulation_by_id(6).await,
            Err(DriverError::Protocol(_))
        ));
        assert_eq!(managed_state(&driver).await, ManagedNetworkState::Idle);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn managed_network_unconfirmed_start_is_cleaned_by_stop() {
        // 启动命令已发送但输出无法确认：保留待确认状态，后续 stop 必须停止场景。
        let mut steps = by_id_start_steps(6, "Failed");
        steps.extend(network("-e 1", "Success"));
        steps.extend(network("-c 6", "Success"));
        let (driver, pending) = mock_driver(steps, Some(26)).await;
        assert!(matches!(
            driver.start_network_simulation_by_id(6).await,
            Err(DriverError::Protocol(_))
        ));
        assert_eq!(
            managed_state(&driver).await,
            ManagedNetworkState::Unconfirmed {
                scenario_id: 6,
                custom: false,
            }
        );
        assert!(driver.stop_network_simulation().await.unwrap());
        assert_eq!(managed_state(&driver).await, ManagedNetworkState::Idle);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn managed_network_rejected_start_command_returns_idle() {
        // 设备明确拒绝启动命令（非零退出码）时场景没有启动。
        let mut steps = network("-e 1", "Success");
        steps.push(Step {
            arguments: vec!["shell".into(), "netcopilot -s 6".into()],
            result: Err(DriverError::HdcCommand {
                code: Some(1),
                message: "start rejected".into(),
            }),
        });
        let (driver, pending) = mock_driver(steps, Some(26)).await;
        assert!(matches!(
            driver.start_network_simulation_by_id(6).await,
            Err(DriverError::HdcCommand { .. })
        ));
        assert_eq!(managed_state(&driver).await, ManagedNetworkState::Idle);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn managed_network_start_timeout_keeps_unconfirmed_and_stop_cleans() {
        let mut steps = by_id_start_steps(6, "Success");
        steps.extend(network("-e 1", "Success"));
        steps.extend(network("-c 6", "Success"));
        let (driver, pending) =
            mock_driver_with_delay(steps, Some(26), vec!["netcopilot -s 6".into()]).await;

        let start = tokio::time::timeout(
            Duration::from_millis(50),
            driver.start_network_simulation_by_id(6),
        )
        .await;
        assert!(start.is_err(), "挂起的启动命令应被取消");
        assert_eq!(
            managed_state(&driver).await,
            ManagedNetworkState::Unconfirmed {
                scenario_id: 6,
                custom: false,
            }
        );
        assert!(driver.stop_network_simulation().await.unwrap());
        assert_eq!(managed_state(&driver).await, ManagedNetworkState::Idle);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn managed_network_new_start_cleans_unconfirmed_previous() {
        let mut steps = by_id_start_steps(6, "Success");
        steps.extend(network("-e 1", "Success"));
        steps.extend(network("-c 6", "Success"));
        steps.extend(by_id_start_steps(1, "Success"));
        let (driver, pending) =
            mock_driver_with_delay(steps, Some(26), vec!["netcopilot -s 6".into()]).await;

        let start = tokio::time::timeout(
            Duration::from_millis(50),
            driver.start_network_simulation_by_id(6),
        )
        .await;
        assert!(start.is_err(), "挂起的启动命令应被取消");
        // 新的托管启动会先停止未确认的上一个场景，再启动新场景。
        driver.start_network_simulation_by_id(1).await.unwrap();
        assert_eq!(
            managed_state(&driver).await,
            ManagedNetworkState::Active {
                scenario_id: 1,
                custom: false,
            }
        );
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn managed_network_custom_unrecognized_start_keeps_unconfirmed() {
        let scenario = NetworkScenario::new("managed", 0, 0, 0, 0, 0.0, 0.0).unwrap();
        let mut steps = custom_start_steps(&scenario, "Failed");
        steps.extend(network("-e 1", "Success"));
        steps.extend(network("-c 1000", "Success"));
        steps.extend(network("-d 1000", "Success"));
        let (driver, pending) = mock_driver(steps, Some(26)).await;

        assert!(matches!(
            driver.start_network_simulation(scenario).await,
            Err(DriverError::Protocol(_))
        ));
        assert_eq!(
            managed_state(&driver).await,
            ManagedNetworkState::Unconfirmed {
                scenario_id: 1000,
                custom: true,
            }
        );
        assert!(driver.stop_network_simulation().await.unwrap());
        assert_eq!(managed_state(&driver).await, ManagedNetworkState::Idle);
        assert!(pending.lock().unwrap().is_empty());
    }

    /// 构造「创建自定义场景成功、启动命令失败」的公共步骤。
    fn custom_start_failure_steps(scenario: &NetworkScenario, code: Option<i32>) -> Vec<Step> {
        let mut steps = network("-e 1", "Success");
        steps.extend(network("-p", "1 | Elevator\n"));
        steps.extend(network(
            &format!("-a {}", shell_quote(&custom_payload(scenario))),
            "Success",
        ));
        steps.extend(network("-p", "1 | Elevator\n1000 | managed\n"));
        steps.push(rejected_start_step(1000, code));
        steps
    }

    #[tokio::test]
    async fn managed_network_custom_rejected_start_deletes_configuration() {
        // 设备明确拒绝启动（非零退出码）时立即删除刚创建的配置并回到空闲状态。
        let scenario = NetworkScenario::new("managed", 100, 200, 10, 20, 0.01, 0.02).unwrap();
        let mut steps = custom_start_failure_steps(&scenario, Some(1));
        steps.extend(network("-d 1000", "Success"));
        let (driver, pending) = mock_driver(steps, Some(26)).await;

        assert!(matches!(
            driver.start_network_simulation(scenario).await,
            Err(DriverError::HdcCommand { code: Some(1), .. })
        ));
        assert_eq!(managed_state(&driver).await, ManagedNetworkState::Idle);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn managed_network_custom_rejected_start_delete_failure_keeps_stopped() {
        // 删除配置失败：设备已确认没有启动该场景，保留「已停止、待删除」，
        // 重试只再删除，不再发送停止命令。
        let scenario = NetworkScenario::new("managed", 100, 200, 10, 20, 0.01, 0.02).unwrap();
        let mut steps = custom_start_failure_steps(&scenario, Some(1));
        steps.extend(network("-d 1000", "Failed"));
        steps.extend(network("-d 1000", "Success"));
        let (driver, pending) = mock_driver(steps, Some(26)).await;

        assert!(matches!(
            driver.start_network_simulation(scenario).await,
            Err(DriverError::Protocol(_))
        ));
        assert_eq!(
            managed_state(&driver).await,
            ManagedNetworkState::Stopped { scenario_id: 1000 }
        );
        assert!(driver.stop_network_simulation().await.unwrap());
        assert_eq!(managed_state(&driver).await, ManagedNetworkState::Idle);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn managed_network_custom_signalled_start_keeps_unconfirmed() {
        // 退出码未知（信号终止等）时不做破坏性删除，保留待确认状态由后续 stop 清理。
        let scenario = NetworkScenario::new("managed", 100, 200, 10, 20, 0.01, 0.02).unwrap();
        let mut steps = custom_start_failure_steps(&scenario, None);
        steps.extend(network("-e 1", "Success"));
        steps.extend(network("-c 1000", "Success"));
        steps.extend(network("-d 1000", "Success"));
        let (driver, pending) = mock_driver(steps, Some(26)).await;

        assert!(matches!(
            driver.start_network_simulation(scenario).await,
            Err(DriverError::HdcCommand { code: None, .. })
        ));
        assert_eq!(
            managed_state(&driver).await,
            ManagedNetworkState::Unconfirmed {
                scenario_id: 1000,
                custom: true,
            }
        );
        assert!(driver.stop_network_simulation().await.unwrap());
        assert_eq!(managed_state(&driver).await, ManagedNetworkState::Idle);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn managed_network_by_id_signalled_start_keeps_unconfirmed() {
        // 按 ID 启动同样区分退出码未知：保留待确认状态而非直接回到空闲。
        let mut steps = network("-e 1", "Success");
        steps.push(rejected_start_step(6, None));
        steps.extend(network("-e 1", "Success"));
        steps.extend(network("-c 6", "Success"));
        let (driver, pending) = mock_driver(steps, Some(26)).await;

        assert!(matches!(
            driver.start_network_simulation_by_id(6).await,
            Err(DriverError::HdcCommand { code: None, .. })
        ));
        assert_eq!(
            managed_state(&driver).await,
            ManagedNetworkState::Unconfirmed {
                scenario_id: 6,
                custom: false,
            }
        );
        assert!(driver.stop_network_simulation().await.unwrap());
        assert_eq!(managed_state(&driver).await, ManagedNetworkState::Idle);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn managed_network_custom_start_timeout_deletes_configuration() {
        let scenario = NetworkScenario::new("managed", 100, 200, 10, 20, 0.01, 0.02).unwrap();
        let mut steps = custom_start_steps(&scenario, "Success");
        steps.extend(network("-e 1", "Success"));
        steps.extend(network("-c 1000", "Success"));
        steps.extend(network("-d 1000", "Success"));
        let (driver, pending) =
            mock_driver_with_delay(steps, Some(26), vec!["netcopilot -s 1000".into()]).await;

        let start = tokio::time::timeout(
            Duration::from_millis(50),
            driver.start_network_simulation(scenario),
        )
        .await;
        assert!(start.is_err(), "挂起的启动命令应被取消");
        assert_eq!(
            managed_state(&driver).await,
            ManagedNetworkState::Unconfirmed {
                scenario_id: 1000,
                custom: true,
            }
        );
        assert!(driver.stop_network_simulation().await.unwrap());
        assert_eq!(managed_state(&driver).await, ManagedNetworkState::Idle);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn managed_network_stop_failure_keeps_active_state() {
        let mut steps = by_id_start_steps(6, "Success");
        steps.extend(network("-e 1", "Success"));
        steps.extend(network("-c 6", "Failed"));
        let (driver, pending) = mock_driver(steps, Some(26)).await;

        driver.start_network_simulation_by_id(6).await.unwrap();
        assert!(matches!(
            driver.stop_network_simulation().await,
            Err(DriverError::Protocol(_))
        ));
        assert_eq!(
            managed_state(&driver).await,
            ManagedNetworkState::Active {
                scenario_id: 6,
                custom: false,
            }
        );
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn managed_network_delete_failure_keeps_stopped_and_retries_delete_only() {
        // 首次删除失败：保留「已停止、待删除」，重试只再删除，不再发送停止命令。
        let scenario = NetworkScenario::new("managed", 0, 0, 0, 0, 0.0, 0.0).unwrap();
        let mut steps = custom_start_steps(&scenario, "Success");
        steps.extend(network("-e 1", "Success"));
        steps.extend(network("-c 1000", "Success"));
        steps.extend(network("-d 1000", "Failed"));
        steps.extend(network("-d 1000", "Success"));
        let (driver, pending) = mock_driver(steps, Some(26)).await;

        driver.start_network_simulation(scenario).await.unwrap();
        assert!(matches!(
            driver.stop_network_simulation().await,
            Err(DriverError::Protocol(_))
        ));
        assert_eq!(
            managed_state(&driver).await,
            ManagedNetworkState::Stopped { scenario_id: 1000 }
        );
        assert!(driver.stop_network_simulation().await.unwrap());
        assert_eq!(managed_state(&driver).await, ManagedNetworkState::Idle);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn managed_network_repeated_delete_failure_keeps_scenario_id() {
        // 连续删除失败不会丢失场景 ID，也不会回退到需要先停止的状态。
        let scenario = NetworkScenario::new("managed", 0, 0, 0, 0, 0.0, 0.0).unwrap();
        let mut steps = custom_start_steps(&scenario, "Success");
        steps.extend(network("-e 1", "Success"));
        steps.extend(network("-c 1000", "Success"));
        steps.extend(network("-d 1000", "Failed"));
        steps.extend(network("-d 1000", "Failed"));
        steps.extend(network("-d 1000", "Success"));
        let (driver, pending) = mock_driver(steps, Some(26)).await;

        driver.start_network_simulation(scenario).await.unwrap();
        for _ in 0..2 {
            assert!(matches!(
                driver.stop_network_simulation().await,
                Err(DriverError::Protocol(_))
            ));
            assert_eq!(
                managed_state(&driver).await,
                ManagedNetworkState::Stopped { scenario_id: 1000 }
            );
        }
        assert!(driver.stop_network_simulation().await.unwrap());
        assert_eq!(managed_state(&driver).await, ManagedNetworkState::Idle);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn managed_network_custom_stop_failure_retries_stop_then_delete() {
        // 停止命令失败：保留激活状态，重试时重新停止并删除。
        let scenario = NetworkScenario::new("managed", 0, 0, 0, 0, 0.0, 0.0).unwrap();
        let mut steps = custom_start_steps(&scenario, "Success");
        steps.extend(network("-e 1", "Success"));
        steps.extend(network("-c 1000", "Failed"));
        steps.extend(network("-e 1", "Success"));
        steps.extend(network("-c 1000", "Success"));
        steps.extend(network("-d 1000", "Success"));
        let (driver, pending) = mock_driver(steps, Some(26)).await;

        driver.start_network_simulation(scenario).await.unwrap();
        assert!(matches!(
            driver.stop_network_simulation().await,
            Err(DriverError::Protocol(_))
        ));
        assert_eq!(
            managed_state(&driver).await,
            ManagedNetworkState::Active {
                scenario_id: 1000,
                custom: true,
            }
        );
        assert!(driver.stop_network_simulation().await.unwrap());
        assert_eq!(managed_state(&driver).await, ManagedNetworkState::Idle);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn managed_network_unconfirmed_custom_delete_failure_keeps_stopped() {
        // 待确认的自定义场景：停止成功后删除失败，同样保留待删除阶段供重试。
        let scenario = NetworkScenario::new("managed", 0, 0, 0, 0, 0.0, 0.0).unwrap();
        let mut steps = custom_start_steps(&scenario, "Failed");
        steps.extend(network("-e 1", "Success"));
        steps.extend(network("-c 1000", "Success"));
        steps.extend(network("-d 1000", "Failed"));
        steps.extend(network("-d 1000", "Success"));
        let (driver, pending) = mock_driver(steps, Some(26)).await;

        assert!(matches!(
            driver.start_network_simulation(scenario).await,
            Err(DriverError::Protocol(_))
        ));
        assert_eq!(
            managed_state(&driver).await,
            ManagedNetworkState::Unconfirmed {
                scenario_id: 1000,
                custom: true,
            }
        );
        assert!(matches!(
            driver.stop_network_simulation().await,
            Err(DriverError::Protocol(_))
        ));
        assert_eq!(
            managed_state(&driver).await,
            ManagedNetworkState::Stopped { scenario_id: 1000 }
        );
        assert!(driver.stop_network_simulation().await.unwrap());
        assert_eq!(managed_state(&driver).await, ManagedNetworkState::Idle);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn managed_network_switch_stop_failure_keeps_previous_active() {
        let mut steps = by_id_start_steps(6, "Success");
        steps.extend(network("-e 1", "Success"));
        steps.extend(network("-c 6", "Failed"));
        let (driver, pending) = mock_driver(steps, Some(26)).await;

        driver.start_network_simulation_by_id(6).await.unwrap();
        assert!(matches!(
            driver.start_network_simulation_by_id(1).await,
            Err(DriverError::Protocol(_))
        ));
        assert_eq!(
            managed_state(&driver).await,
            ManagedNetworkState::Active {
                scenario_id: 6,
                custom: false,
            }
        );
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn managed_network_switch_start_failure_clears_previous_active() {
        let mut steps = by_id_start_steps(6, "Success");
        steps.extend(network("-e 1", "Success"));
        steps.extend(network("-c 6", "Success"));
        steps.extend(network("-e 1", "Failed"));
        let (driver, pending) = mock_driver(steps, Some(26)).await;

        driver.start_network_simulation_by_id(6).await.unwrap();
        assert!(matches!(
            driver.start_network_simulation_by_id(1).await,
            Err(DriverError::Protocol(_))
        ));
        assert_eq!(managed_state(&driver).await, ManagedNetworkState::Idle);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn managed_network_operations_serialize_on_state_mutex() {
        let steps = by_id_start_steps(1, "Success");
        let (driver, pending) = mock_driver(steps, Some(26)).await;
        let initial_steps = pending.lock().unwrap().len();
        let task_driver = driver.clone();
        let guard = driver.inner.network_session.lock().await;
        let task = tokio::spawn(async move { task_driver.start_network_simulation_by_id(1).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(pending.lock().unwrap().len(), initial_steps);
        drop(guard);
        task.await.unwrap().unwrap();
        assert_eq!(
            managed_state(&driver).await,
            ManagedNetworkState::Active {
                scenario_id: 1,
                custom: false,
            }
        );
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn font_commands_clean_temporary_files_on_success_and_failure() {
        let mut steps = Vec::new();
        for (command, output) in [
            ("get-fontname", "Font name: Example\n"),
            ("install-font", "Error: Font already installed"),
            ("get-fontname", "unknown"),
        ] {
            steps.push(Step {
                arguments: vec![
                    "file".into(),
                    "send".into(),
                    "font.ttf".into(),
                    "<font>".into(),
                ],
                result: Ok("File transferred".into()),
            });
            let mut commands = helper(&format!("{command} '<font>'"), output);
            if command == "install-font" {
                commands[1].result = Err(DriverError::HdcCommand {
                    code: Some(1),
                    message: output.into(),
                });
            }
            steps.extend(commands);
            steps.push(shell("rm -f <font>", ""));
        }
        steps.extend(helper(
            "uninstall-font 'Example'",
            "Font uninstalled successfully",
        ));
        let (driver, pending) = mock_driver(steps, Some(26)).await;
        assert_eq!(driver.font_name("font.ttf").await.unwrap(), "Example");
        driver.install_font("font.ttf").await.unwrap();
        assert!(matches!(
            driver.font_name("font.ttf").await,
            Err(DriverError::Protocol(_))
        ));
        driver.uninstall_font("Example").await.unwrap();
        assert!(pending.lock().unwrap().is_empty());
    }
}
