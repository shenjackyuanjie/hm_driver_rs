//! 文件推拉、设备 shell、端口转发与截图。
//!
//! HDC 以主机参数数组执行命令，`raw_shell` 的命令内容由设备 shell 解释。
//! 截图使用唯一临时路径，经文件传输返回 JPEG/PNG；自定义转发由调用方显式移除，
//! 驱动自己的会话转发由生命周期管理。

use super::app::shell_quote;
use super::{HmDriver, RemoteFileGuard, next_operation_id};
use crate::hdc::{CommandOutput, contains_clear_hdc_failure};
use crate::types::{ForwardEntry, ScreenshotMethod};
use crate::{DriverError, Result};
use std::path::Path;
use tempfile::tempdir;
use tracing::{debug, trace};

/// 诊断信息中表示目标路径不存在的行尾后缀；只匹配诊断原因，不扫描回显路径中的词。
const MISSING_PATH_SUFFIXES: [&str; 4] = [
    ": No such file or directory",
    ": no such file or directory",
    ": 不存在",
    ": 没有那个文件或目录",
];

/// 独立成行的中文缺失原因。
const MISSING_REASON_LINES: [&str; 2] = ["不存在", "没有那个文件或目录"];

/// 判断 stderr 是否存在明确的「目标不存在」诊断行。
///
/// 只读取 stderr：stdout 中的回显路径、提示文本不参与判断，避免缺失原因与普通输出
/// 拼接后漏判或误判。判定只看诊断原因本身：独立中文原因行或以不存在原因后缀结尾的
/// 诊断行。回显路径里出现的同名单词（例如路径含 `Permission denied`）不参与判断，
/// 因此不会遮盖真正的缺失后缀；权限拒绝行本身以权限原因结尾，不算缺失。
fn is_explicit_missing_file_error(stderr: &str) -> bool {
    stderr.lines().any(|line| {
        let line = line.trim();
        if line.is_empty() {
            return false;
        }
        MISSING_REASON_LINES.contains(&line)
            || MISSING_PATH_SUFFIXES
                .iter()
                .any(|suffix| line.ends_with(suffix))
    })
}

impl HmDriver {
    /// 将本地文件发送到设备端。
    ///
    /// `local` 是主机路径，`remote` 是设备路径，使用文件传输超时；失败返回 HDC 错误。
    /// 本层 DEBUG 日志只记录操作类别，不写出原始路径。
    pub async fn push_file(&self, local: impl AsRef<Path>, remote: &str) -> Result<()> {
        debug!(target: "hm_driver_rs::files", "推送文件");
        self.inner
            .hdc
            .send_file(local.as_ref(), remote)
            .await
            .map(|_| ())
    }

    /// 从设备端拉取文件到本地。
    ///
    /// `remote` 是设备路径，`local` 是主机目标路径，使用文件传输超时；失败返回 HDC 错误。
    /// 本层 DEBUG 日志只记录操作类别，不写出原始路径。
    pub async fn pull_file(&self, remote: &str, local: impl AsRef<Path>) -> Result<()> {
        debug!(target: "hm_driver_rs::files", "拉取文件");
        self.inner
            .hdc
            .receive_file(remote, local.as_ref())
            .await
            .map(|_| ())
    }

    /// 判断设备端路径是否存在。
    ///
    /// 空路径返回 `false`；路径以单个引用参数传给设备 `ls -d --`，以连字符开头的路径
    /// 不会被解释为选项，也不会列出目录内容。命令成功时通常返回 `true`；stderr 中存在
    /// 明确缺失原因时返回 `false`：独立中文原因行（`不存在`、`没有那个文件或目录`）
    /// 或以 `: No such file or directory` 等后缀结尾的诊断行。
    ///
    /// 部分 HDC 将设备 stderr 合入 stdout 并返回零退出码。此时只接受完整匹配当前路径的
    /// `ls: <路径>: <原因>` 诊断，不扫描普通输出中的缺失词；其他 ls 失败不会判为存在。
    /// 退出码为 0 但 stderr 是明确的 HDC 错误（设备离线、连接失败、权限拒绝等）时同样
    /// 返回 [`DriverError::HdcCommand`]，不会当作路径存在；非零退出码且 stderr 没有
    /// 缺失原因时也返回 [`DriverError::HdcCommand`]；超时、进程启动失败等其他错误原样返回。
    pub async fn has_file(&self, path: &str) -> Result<bool> {
        let path = path.trim();
        if path.is_empty() {
            return Ok(false);
        }
        let command = format!("ls -d -- {}", shell_quote(path));
        let output = self.inner.hdc.shell_probe(&command).await?;
        if is_explicit_missing_file_error(&output.stderr) {
            return Ok(false);
        }
        if output.stderr.trim().is_empty() {
            let stdout = output.stdout.trim();
            // HDC 可能合并输出流。只识别当前操作数的完整诊断，不扫描文件名中的缺失词。
            if let Some(suffix) = stdout
                .strip_prefix("ls: ")
                .and_then(|s| s.strip_prefix(path))
                && suffix.starts_with(": ")
            {
                return if MISSING_PATH_SUFFIXES.contains(&suffix) {
                    Ok(false)
                } else {
                    Err(output.command_error())
                };
            }
            if stdout != path && contains_clear_hdc_failure(stdout) {
                return Err(output.command_error());
            }
        }
        if output.succeeded() && !contains_clear_hdc_failure(&output.stderr) {
            return Ok(true);
        }
        Err(output.command_error())
    }

    /// 显式执行设备端 shell。字符串不会交给主机 shell。
    ///
    /// 字符串作为一项参数传给 `hdc shell`，其 shell 语法在设备端解释。
    /// 使用普通命令超时，返回脱敏的标准输出/错误输出；失败返回 HDC 错误。
    pub async fn raw_shell(&self, command: &str) -> Result<CommandOutput> {
        trace!(target: "hm_driver_rs::files", command, "原始 Shell 命令");
        self.inner.hdc.shell(command).await
    }

    /// 列出设备端所有已建立的端口转发规则。
    ///
    /// 读取当前 HDC `fport ls` 列表，包含驱动、自定义及其他调用方建立的规则。
    pub async fn list_forwards(&self) -> Result<Vec<ForwardEntry>> {
        self.inner.hdc.list_forwards().await
    }

    /// 建立一个自定义端口转发，与驱动自身使用的 RPC 转发互不影响。
    ///
    /// `local_port` 映射为 `tcp:端口`，`remote` 使用 HDC 端点格式，如 `tcp:端口` 或
    /// `localabstract:名称`。这类转发由调用方用 [`remove_forward`](Self::remove_forward) 清理。
    pub async fn forward(&self, local_port: u16, remote: &str) -> Result<()> {
        self.inner.hdc.forward(local_port, remote).await
    }

    /// 移除一个自定义端口转发。
    ///
    /// 删除前后核对指定规则，已不存在时返回成功；规则持续存在时返回 [`DriverError::Forward`]。
    pub async fn remove_forward(&self, local_port: u16, remote: &str) -> Result<()> {
        self.inner.hdc.remove_forward(local_port, remote).await
    }

    /// 截取当前屏幕（自动选择可用方式），返回 JPEG/PNG 字节。
    pub async fn screenshot(&self) -> Result<Vec<u8>> {
        debug!(target: "hm_driver_rs::files", "截取屏幕");
        self.screenshot_with_method(ScreenshotMethod::Auto).await
    }

    /// 使用指定的截图方式截取当前屏幕。
    ///
    /// `SnapshotDisplay` 返回 JPEG，`ScreenCap` 返回 PNG；`Auto` 优先尝试前者，
    /// 失败后回退后者。使用主机/设备临时文件，结束后执行清理；采集或拉取失败返回错误。
    pub async fn screenshot_with_method(&self, method: ScreenshotMethod) -> Result<Vec<u8>> {
        let directory = tempdir()?;
        let local = directory.path().join("screen.bin");
        let operation_id = next_operation_id();
        let snapshot_remote = format!("/data/local/tmp/hm_driver_{operation_id}.jpeg");
        let screen_cap_remote = format!("/data/local/tmp/hm_driver_{operation_id}.png");
        match method {
            ScreenshotMethod::Auto => {
                let first = self
                    .capture_screenshot(&snapshot_remote, &local, ScreenshotMethod::SnapshotDisplay)
                    .await;
                match first {
                    Ok(bytes) => Ok(bytes),
                    Err(_) => {
                        self.capture_screenshot(
                            &screen_cap_remote,
                            &local,
                            ScreenshotMethod::ScreenCap,
                        )
                        .await
                    }
                }
            }
            ScreenshotMethod::SnapshotDisplay => {
                self.capture_screenshot(&snapshot_remote, &local, ScreenshotMethod::SnapshotDisplay)
                    .await
            }
            ScreenshotMethod::ScreenCap => {
                self.capture_screenshot(&screen_cap_remote, &local, ScreenshotMethod::ScreenCap)
                    .await
            }
        }
    }

    /// 截取屏幕并直接保存到本地文件（自动选择截图方式）。
    ///
    /// 主机路径已有文件会被覆盖；图像字节格式由截图方式决定，与文件扩展名无关。
    pub async fn screenshot_to(&self, path: impl AsRef<Path>) -> Result<()> {
        tokio::fs::write(path, self.screenshot().await?).await?;
        Ok(())
    }

    /// 使用指定的截图方式截取屏幕并保存到本地文件。
    ///
    /// 主机文件会被覆盖；扩展名不转换图像格式，字节格式见
    /// [`screenshot_with_method`](Self::screenshot_with_method)。写入失败返回 [`DriverError::Io`]。
    pub async fn screenshot_to_with_method(
        &self,
        path: impl AsRef<Path>,
        method: ScreenshotMethod,
    ) -> Result<()> {
        tokio::fs::write(path, self.screenshot_with_method(method).await?).await?;
        Ok(())
    }

    /// 按指定截图方法在设备生成 remote 文件、拉取到 local 并读取字节，最后清理远端文件；Auto 或采集、传输错误返回对应错误。
    async fn capture_screenshot(
        &self,
        remote: &str,
        local: &Path,
        method: ScreenshotMethod,
    ) -> Result<Vec<u8>> {
        trace!(target: "hm_driver_rs::files", remote, ?method, "捕获截图");
        let remote_guard = RemoteFileGuard::new(self.inner.hdc.clone(), remote.to_owned());
        let command = match method {
            ScreenshotMethod::SnapshotDisplay => format!("snapshot_display -f {remote}"),
            ScreenshotMethod::ScreenCap => format!("uitest screenCap -p {remote}"),
            ScreenshotMethod::Auto => {
                return Err(DriverError::Protocol(
                    "内部截图方法不能再次使用 Auto".into(),
                ));
            }
        };
        let result = async {
            self.inner.hdc.shell(command).await?;
            self.inner.hdc.receive_file(remote, local).await?;
            tokio::fs::read(local).await.map_err(DriverError::Io)
        }
        .await;
        remote_guard.cleanup().await;
        result
    }
}
