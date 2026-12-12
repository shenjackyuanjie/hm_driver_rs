//! 官方 Agent 分支解析与动态库物化。
//!
//! 根据设备架构和 UITest 四段版本选择 [`AgentProfile`]，由 [`AgentSource`] 指定
//! 内嵌资源或外部目录。连接前核验大小及 SHA-256，内嵌资源按哈希写入主机缓存。
//! 分支来源和本地验证状态由 [`crate::AgentCatalog`] 统一记录。

use crate::catalog::AgentCatalog;
use crate::{DriverError, Result};
#[cfg(feature = "embedded-agents")]
use directories::ProjectDirs;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use tokio::fs;
use tracing::{debug, info, trace, warn};

/// Agent 与主机通信时使用的 HDC 转发类型。
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HarmonyTransport {
    /// TCP 转发，连接设备上指定端口的 Agent。
    Tcp {
        /// 设备端 Agent 监听的 TCP 端口号。
        remote_port: u16,
    },
    /// 本地抽象套接字转发。
    LocalAbstract {
        /// 抽象套接字名称。
        socket_name: String,
    },
}

/// Agent 分支的验证状态。
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CompatibilityStatus {
    /// 本地验证通过的官方 Agent。
    LocallyVerified,
    /// 仅官方参考，未经本地验证。
    OfficialReferenceOnly,
}

/// 官方 Agent catalog 中的一条记录。
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct AgentProfile {
    /// Agent 在 catalog 中的相对路径。
    pub path: String,
    /// Agent 文件名。
    pub file_name: String,
    /// Agent 文件大小（字节）。
    pub size: u64,
    /// Agent 文件的 SHA-256 哈希值。
    pub sha256: String,
    /// 目标设备架构。
    pub architecture: String,
    /// Agent 版本号。
    pub version: String,
    /// Agent 使用的 HDC 传输方式。
    pub transport: HarmonyTransport,
    /// 用途说明（如配套的工具链版本）。
    pub condition: String,
    /// 兼容性验证状态。
    pub compatibility: CompatibilityStatus,
}

/// Agent 二进制的来源。
///
/// 连接时按照 [`AgentProfile`] 校验文件名对应的大小和 SHA-256；
/// `Directory` 在关闭 `embedded-agents` 时仍可使用。
#[derive(Clone, Debug, Default)]
pub enum AgentSource {
    /// 使用编译进 crate 的官方 Agent；需要 `embedded-agents` feature，连接时写入主机缓存。
    /// 关闭此 feature 后选择该来源，连接返回 [`DriverError::Unsupported`]。
    #[default]
    Embedded,
    /// 从指定目录读取与 catalog 同名的官方 Agent。
    Directory(PathBuf),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct UitestVersion([u32; 4]);

impl FromStr for UitestVersion {
    type Err = DriverError;

    /// 解析四段数字 UITest 版本并去除首尾空白；段数、字符或整数溢出返回 InvalidUitestVersion。
    fn from_str(value: &str) -> Result<Self> {
        let value = value.trim();
        let parts: Vec<_> = value.split('.').collect();
        if parts.len() != 4
            || parts
                .iter()
                .any(|part| part.is_empty() || !part.chars().all(|ch| ch.is_ascii_digit()))
        {
            return Err(DriverError::InvalidUitestVersion);
        }
        let mut parsed = [0; 4];
        for (index, part) in parts.into_iter().enumerate() {
            parsed[index] = part
                .parse()
                .map_err(|_| DriverError::InvalidUitestVersion)?;
        }
        Ok(Self(parsed))
    }
}

/// 根据设备架构与 uitest 版本预测将使用的 Agent，无需实际连接设备。
pub struct AgentResolver {
    catalog: AgentCatalog,
}

impl AgentResolver {
    /// 加载官方 Agent catalog 并构造一个新的解析器。
    ///
    /// 清单解析或来源一致性检查失败时返回 JSON 或 catalog 错误。
    pub fn new() -> Result<Self> {
        Ok(Self {
            catalog: AgentCatalog::load()?,
        })
    }

    /// 根据设备架构与 uitest 版本解析出匹配的 Agent 信息。
    ///
    /// `architecture` 会被标准化为 `x86_64` 或 `arm64`；
    /// `version` 需符合 `X.Y.Z.W` 四段式版本号格式。
    ///
    /// 该方法只解析配置，不读取或部署二进制。未知架构返回
    /// [`DriverError::UnsupportedArchitecture`]，非法版本返回 [`DriverError::InvalidUitestVersion`]。
    /// `x86_64` 使用 `1.1.12`；ARM64 根据四段版本边界选择 `1.1.3`、`1.1.5`、`1.1.12` 或 `1.2.5`。
    ///
    /// ```
    /// use hm_driver_rs::AgentResolver;
    /// let profile = AgentResolver::new()?.resolve("aarch64", "6.0.2.2")?;
    /// assert_eq!(profile.version, "1.2.5");
    /// # Ok::<(), hm_driver_rs::DriverError>(())
    /// ```
    pub fn resolve(&self, architecture: &str, version: &str) -> Result<AgentProfile> {
        let architecture = normalize_architecture(architecture)?;
        let version = version.parse::<UitestVersion>()?;
        if architecture == "x86_64" {
            let profile = self.catalog.profile("1.1.12", "x86_64")?;
            debug!(target: "hm_driver_rs::agent", agent = %profile.file_name, arch = %architecture, "Agent 解析结果");
            return Ok(profile);
        }
        let agent_version = if version > UitestVersion([6, 0, 2, 1]) {
            "1.2.5"
        } else if version > UitestVersion([5, 1, 1, 3]) {
            "1.1.12"
        } else if version > UitestVersion([5, 1, 1, 2]) {
            "1.1.5"
        } else {
            "1.1.3"
        };
        let profile = self.catalog.profile(agent_version, "arm64")?;
        debug!(target: "hm_driver_rs::agent", agent = %profile.file_name, arch = %architecture, "Agent 解析结果");
        Ok(profile)
    }
}

/// 把设备架构字符串标准化为 x86_64 或 arm64；无法识别返回 UnsupportedArchitecture。
fn normalize_architecture(value: &str) -> Result<&'static str> {
    let value = value.trim().to_ascii_lowercase();
    if value.contains("x86_64") {
        Ok("x86_64")
    } else if value.contains("arm64") || value.contains("aarch64") || value.contains("armeabi") {
        Ok("arm64")
    } else {
        Err(DriverError::UnsupportedArchitecture(value))
    }
}

/// 按 AgentSource 校验目录 Agent 或物化内嵌 Agent，返回可用主机路径；文件、校验或 feature 错误直接返回。
pub(crate) async fn materialize_agent(
    source: &AgentSource,
    profile: &AgentProfile,
) -> Result<PathBuf> {
    info!(target: "hm_driver_rs::agent", agent = %profile.file_name, "物化 Agent");
    match source {
        AgentSource::Directory(directory) => {
            let path = directory.join(&profile.file_name);
            debug!(target: "hm_driver_rs::agent", path = %path.display(), "检查目录中的 Agent");
            verify_file(&path, profile).await?;
            debug!(target: "hm_driver_rs::agent", path = %path.display(), "Agent 就绪");
            Ok(path)
        }
        AgentSource::Embedded => {
            debug!(target: "hm_driver_rs::agent", agent = %profile.file_name, "物化内嵌 Agent");
            materialize_embedded(profile).await
        }
    }
}

/// 校验内嵌字节并写入按 SHA-256 命名的本机缓存，返回缓存路径；未启用 feature、缓存目录或 I/O 错误返回对应错误。
async fn materialize_embedded(profile: &AgentProfile) -> Result<PathBuf> {
    #[cfg(not(feature = "embedded-agents"))]
    {
        let _ = profile;
        Err(DriverError::Unsupported(
            "编译时未启用 embedded-agents feature".into(),
        ))
    }
    #[cfg(feature = "embedded-agents")]
    {
        let bytes = embedded_bytes(&profile.file_name).ok_or_else(|| {
            DriverError::InvalidAgentCatalog(format!("未知的内嵌 Agent：{}", profile.file_name))
        })?;
        verify_bytes(bytes, profile)?;
        let project_dirs = ProjectDirs::from("dev", "hm-driver-rs", "hm_driver_rs")
            .ok_or_else(|| DriverError::AgentVerification("无法解析本机缓存目录".into()))?;
        let directory = project_dirs
            .cache_dir()
            .join("agents")
            .join(&profile.sha256);
        fs::create_dir_all(&directory).await?;
        let destination = directory.join(&profile.file_name);
        if verify_file(&destination, profile).await.is_ok() {
            return Ok(destination);
        }
        let temporary = directory.join(format!(".{}.tmp", profile.file_name));
        fs::write(&temporary, bytes).await?;
        verify_file(&temporary, profile).await?;
        if fs::rename(&temporary, &destination).await.is_err() {
            // Windows 不允许 rename 覆盖已有文件；仅移除本 crate 的私有缓存目标。
            if fs::try_exists(&destination).await.unwrap_or(false) {
                fs::remove_file(&destination).await?;
            }
            fs::rename(&temporary, &destination).await?;
        }
        verify_file(&destination, profile).await?;
        Ok(destination)
    }
}

/// 异步读取 path 并验证大小与 SHA-256；文件不存在返回 AgentNotFound，读取失败返回 Io，校验失败返回 AgentVerification。
async fn verify_file(path: &Path, profile: &AgentProfile) -> Result<()> {
    if !fs::try_exists(path).await.unwrap_or(false) {
        warn!(target: "hm_driver_rs::agent", path = %path.display(), "Agent 文件不存在");
        return Err(DriverError::AgentNotFound(path.to_owned()));
    }
    let bytes = fs::read(path).await?;
    let result = verify_bytes(&bytes, profile);
    if result.is_ok() {
        trace!(target: "hm_driver_rs::agent", path = %path.display(), "Agent 文件验证通过");
    }
    result
}

/// 按 AgentProfile 校验字节长度和 SHA-256；不匹配返回 AgentVerification。
fn verify_bytes(bytes: &[u8], profile: &AgentProfile) -> Result<()> {
    if bytes.len() as u64 != profile.size {
        warn!(target: "hm_driver_rs::agent", expected = profile.size, actual = bytes.len(), "Agent 大小不匹配");
        return Err(DriverError::AgentVerification(
            "Agent 文件大小不匹配".into(),
        ));
    }
    let digest = Sha256::digest(bytes);
    let mut actual = String::with_capacity(64);
    for byte in digest {
        let _ = write!(actual, "{byte:02x}");
    }
    if actual != profile.sha256 {
        warn!(target: "hm_driver_rs::agent", agent = %profile.file_name, "Agent SHA-256 不匹配");
        return Err(DriverError::AgentVerification(
            "Agent SHA-256 不匹配".into(),
        ));
    }
    trace!(target: "hm_driver_rs::agent", agent = %profile.file_name, "Agent 验证通过");
    Ok(())
}

/// 按文件名返回编译期内嵌 Agent 字节；未知文件名返回 None。
#[cfg(feature = "embedded-agents")]
fn embedded_bytes(file_name: &str) -> Option<&'static [u8]> {
    match file_name {
        "uitest_agent_v1.1.3.so" => Some(include_bytes!("../assets/agents/uitest_agent_v1.1.3.so")),
        "uitest_agent_v1.1.5.so" => Some(include_bytes!("../assets/agents/uitest_agent_v1.1.5.so")),
        "uitest_agent_v1.1.12.so" => {
            Some(include_bytes!("../assets/agents/uitest_agent_v1.1.12.so"))
        }
        "uitest_agent_v1.1.12.x86_64_so" => Some(include_bytes!(
            "../assets/agents/uitest_agent_v1.1.12.x86_64_so"
        )),
        "uitest_agent_v1.2.5.so" => Some(include_bytes!("../assets/agents/uitest_agent_v1.2.5.so")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolver_preserves_strict_boundaries() {
        let resolver = AgentResolver::new().unwrap();
        assert_eq!(
            resolver.resolve("arm64-v8a", "6.0.2.2").unwrap().version,
            "1.2.5"
        );
        assert_eq!(
            resolver.resolve("arm64-v8a", "6.0.2.1").unwrap().version,
            "1.1.12"
        );
        assert_eq!(
            resolver.resolve("arm64-v8a", "5.1.1.4").unwrap().version,
            "1.1.12"
        );
        assert_eq!(
            resolver.resolve("arm64-v8a", "5.1.1.3").unwrap().version,
            "1.1.5"
        );
        assert_eq!(
            resolver.resolve("arm64-v8a", "5.1.1.2").unwrap().version,
            "1.1.3"
        );
    }

    #[test]
    fn only_arm64_v125_is_locally_verified() {
        for profile in AgentCatalog::load().unwrap().agents {
            assert_eq!(
                profile.compatibility == CompatibilityStatus::LocallyVerified,
                profile.architecture == "arm64" && profile.version == "1.2.5"
            );
        }
    }

    #[test]
    fn x86_64_has_priority_and_invalid_versions_fail() {
        let resolver = AgentResolver::new().unwrap();
        assert_eq!(
            resolver.resolve("x86_64", "9.9.9.9").unwrap().version,
            "1.1.12"
        );
        assert!(matches!(
            resolver.resolve("arm64", "6.0.2"),
            Err(DriverError::InvalidUitestVersion)
        ));
        assert!(matches!(
            resolver.resolve("mips", "6.0.2.2"),
            Err(DriverError::UnsupportedArchitecture(_))
        ));
    }

    #[tokio::test]
    #[cfg(feature = "embedded-agents")]
    async fn embedded_agents_match_catalog() {
        let catalog = AgentCatalog::load().unwrap();
        for profile in catalog.agents {
            verify_bytes(embedded_bytes(&profile.file_name).unwrap(), &profile).unwrap();
        }
    }
}
