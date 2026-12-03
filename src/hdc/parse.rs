//! HDC 可执行文件、服务地址与命令输出解析。
//!
//! 按显式配置、环境变量及 PATH 解析并固定可执行文件，验证服务地址和端口。
//! 解析设备状态与 TCP/抽象套接字转发端点，保留未知状态和端点供调用方检查；
//! 执行与超时管理由上层 HDC 执行器负责。

use crate::types::{DeviceDescriptor, DeviceSerial, DeviceStatus, ForwardEndpoint, ForwardEntry};
use crate::{DriverError, Result};
use std::env;
use std::path::{Path, PathBuf};
use tracing::trace;

/// 按显式路径、HDC_PATH、PATH 顺序解析 hdc 可执行文件并返回绝对路径；找不到返回 HdcNotFound。
pub(super) fn resolve_hdc_path(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return canonical_hdc(path);
    }
    if let Some(path) = env::var_os("HDC_PATH") {
        return canonical_hdc(Path::new(&path));
    }
    let path_value = env::var_os("PATH").ok_or(DriverError::HdcNotFound)?;
    let candidates: &[&str] = if cfg!(windows) {
        &["hdc.exe", "hdc"]
    } else {
        &["hdc"]
    };
    for directory in env::split_paths(&path_value) {
        for candidate in candidates {
            let path = directory.join(candidate);
            if path.is_file() {
                return canonical_hdc(&path);
            }
        }
    }
    Err(DriverError::HdcNotFound)
}

/// 校验 path 是文件并规范化绝对路径；非文件返回 InvalidHdcPath，规范化失败返回 Io。
fn canonical_hdc(path: &Path) -> Result<PathBuf> {
    if !path.is_file() {
        return Err(DriverError::InvalidHdcPath(path.to_owned()));
    }
    path.canonicalize().map_err(DriverError::Io)
}

/// 读取成对 HDC_SERVER_HOST/PORT 并验证；未设置或只设置一个变量时返回 None，非法端口或地址返回 InvalidIdentifier。
pub(super) fn server_from_environment() -> Result<Option<(String, u16)>> {
    match (
        env::var("HDC_SERVER_HOST").ok(),
        env::var("HDC_SERVER_PORT").ok(),
    ) {
        (None, None) => Ok(None),
        (Some(host), Some(port)) => {
            let port = port
                .parse()
                .map_err(|_| DriverError::InvalidIdentifier("HDC server 端口".into()))?;
            validate_server((host, port)).map(Some)
        }
        // HDC CLI 支持只设置其中一个变量，此时保留环境并由 CLI 自行解释。
        _ => Ok(None),
    }
}

/// 校验主机名非空、端口非零且仅含允许字符；返回原地址，非法值返回 InvalidIdentifier。
pub(super) fn validate_server((host, port): (String, u16)) -> Result<(String, u16)> {
    if host.is_empty()
        || port == 0
        || !host
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | ':' | '[' | ']'))
    {
        return Err(DriverError::InvalidIdentifier("HDC server 地址".into()));
    }
    Ok((host, port))
}

/// 解析 hdc list targets -v 输出为设备摘要，保留未知状态；空行和表头忽略，当前实现不因单行异常报错。
pub(super) fn parse_devices(output: &str) -> Result<Vec<DeviceDescriptor>> {
    trace!(target: "hm_driver_rs::hdc::parse", "解析设备列表");
    let mut devices = Vec::new();
    for line in output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        if line.to_ascii_lowercase().contains("empty") {
            continue;
        }
        let parts: Vec<_> = line.split_whitespace().collect();
        let Some(serial) = parts.first() else {
            continue;
        };
        if serial.eq_ignore_ascii_case("serial") || serial.starts_with('[') {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        let status = if lower.contains("offline") {
            DeviceStatus::Offline
        } else if lower.contains("unauthorized") {
            DeviceStatus::Unauthorized
        } else if lower.contains("connected") || lower.contains("online") || parts.len() == 1 {
            DeviceStatus::Online
        } else {
            DeviceStatus::Unknown(parts.get(1).copied().unwrap_or("unknown").to_owned())
        };
        let details = parts
            .iter()
            .skip(1)
            .filter(|value| !value.contains(':') && !value.contains('='))
            .take(4)
            .map(|value| (*value).to_owned())
            .collect();
        devices.push(DeviceDescriptor {
            serial: DeviceSerial::new((*serial).to_owned()),
            status,
            details,
        });
    }
    Ok(devices)
}

/// 从 fport ls 输出提取成对端点并解析为 ForwardEntry；正则构建或端点格式错误返回 Protocol。
pub(super) fn parse_forwards(output: &str) -> Result<Vec<ForwardEntry>> {
    trace!(target: "hm_driver_rs::hdc::parse", "解析端口转发列表");
    let endpoint =
        regex::Regex::new(r"^(?:tcp|localabstract|localreserved|localfilesystem|dev|jdwp):\S+$")
            .map_err(|error| DriverError::Protocol(error.to_string()))?;
    let mut result = Vec::new();
    for line in output.lines() {
        let endpoints: Vec<_> = line
            .split_whitespace()
            .filter(|value| endpoint.is_match(value))
            .collect();
        if endpoints.len() >= 2 {
            result.push(ForwardEntry {
                local: parse_forward_endpoint(endpoints[0])?,
                remote: parse_forward_endpoint(endpoints[1])?,
            });
        }
    }
    Ok(result)
}

/// 把 tcp/localabstract 端点转为 ForwardEndpoint；TCP 端口或抽象名非法返回 Protocol，其他类型保留为 Other。
pub(super) fn parse_forward_endpoint(value: &str) -> Result<ForwardEndpoint> {
    trace!(target: "hm_driver_rs::hdc::parse", value, "解析转发端点");
    if let Some(port) = value.strip_prefix("tcp:") {
        return port
            .parse::<u16>()
            .map(ForwardEndpoint::Tcp)
            .map_err(|_| DriverError::Protocol("HDC forward TCP 端口无效".into()));
    }
    if let Some(name) = value.strip_prefix("localabstract:") {
        if name.is_empty() {
            return Err(DriverError::Protocol(
                "HDC forward localabstract 名称为空".into(),
            ));
        }
        return Ok(ForwardEndpoint::LocalAbstract(name.to_owned()));
    }
    Ok(ForwardEndpoint::Other(value.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_verbose_device_states_without_exposing_serials() {
        let devices = parse_devices("device-alpha Connected\ndevice-beta Offline\n").unwrap();
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].status, DeviceStatus::Online);
        assert_eq!(devices[1].status, DeviceStatus::Offline);
        assert!(!format!("{:?}", devices).contains("device-alpha"));
    }

    #[test]
    fn empty_output_has_no_devices() {
        assert!(parse_devices("[Empty]\n").unwrap().is_empty());
    }

    #[test]
    fn parses_tcp_and_local_abstract_forwards() {
        let forwards = parse_forwards(
            "tcp:10001 tcp:8012\n<redacted> tcp:10002 localabstract:uitest_socket\n<redacted> tcp:10003 localfilesystem:/data/service.sock [Forward]\n",
        )
        .unwrap();
        assert_eq!(forwards.len(), 3);
        assert_eq!(forwards[0].local, ForwardEndpoint::Tcp(10001));
        assert_eq!(forwards[0].remote, ForwardEndpoint::Tcp(8012));
        assert_eq!(
            forwards[1].remote,
            ForwardEndpoint::LocalAbstract("uitest_socket".into())
        );
        assert_eq!(
            forwards[2].remote,
            ForwardEndpoint::Other("localfilesystem:/data/service.sock".into())
        );
    }
}
