//! DeviceLogger 的同步阻塞门面。

use super::block_on;
use crate::{DeviceLogger, Result};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// DeviceLogger 的同步阻塞封装。
///
/// 生命周期、进程清理和错误语义见 [`crate::DeviceLogger`]。
pub struct BlockingDeviceLogger {
    pub(crate) inner: DeviceLogger,
}

impl BlockingDeviceLogger {
    /// 设置抓取过滤条件。
    ///
    /// regex 为 false 时设备端使用 `grep -F` 字面量匹配，为 true 时使用 `grep -E`；
    /// 方言、忽略大小写与前导连字符模式的细节见 [crate::DeviceLogger::set_filter_string]。
    pub fn set_filter_string(
        &self,
        filter: impl Into<String>,
        ignore_case: bool,
        regex: bool,
    ) -> Result<()> {
        block_on(self.inner.set_filter_string(filter, ignore_case, regex))?
    }

    /// 设置开始抓取前执行的命令。
    ///
    /// 参数、返回值和设备副作用见 [`crate::DeviceLogger::set_log_setup_commands`]。
    pub fn set_log_setup_commands(
        &self,
        commands: &[String],
        shell: bool,
        timeout: Duration,
    ) -> Result<()> {
        block_on(self.inner.set_log_setup_commands(commands, shell, timeout))
    }

    /// 设置停止抓取后执行的恢复命令。
    ///
    /// 参数、返回值和设备副作用见 [`crate::DeviceLogger::set_log_restore_commands`]。
    pub fn set_log_restore_commands(
        &self,
        commands: &[String],
        shell: bool,
        timeout: Duration,
    ) -> Result<()> {
        block_on(
            self.inner
                .set_log_restore_commands(commands, shell, timeout),
        )
    }

    /// 开始抓取 hilog 日志。
    ///
    /// 会停止旧任务并创建设备临时资源；完整语义见 [`crate::DeviceLogger::start_log`]。
    pub fn start_log(&self, local_path: impl AsRef<Path>) -> Result<()> {
        block_on(self.inner.start_log(local_path))?
    }

    /// 停止抓取并执行完整清理。
    ///
    /// 会终止进程、拉取并删除远端日志；错误与重试语义见 [`crate::DeviceLogger::stop_log`]。
    pub fn stop_log(&self) -> Result<()> {
        block_on(self.inner.stop_log())?
    }

    /// 判断日志抓取子进程是否仍在运行。
    ///
    /// 返回当前共享任务状态；错误语义见 [`crate::DeviceLogger::is_running`]。
    pub fn is_running(&self) -> Result<bool> {
        block_on(self.inner.is_running())?
    }

    /// 返回最近一次 start_log 使用的主机路径。
    ///
    /// 未启动过时返回 `None`；错误语义见 [`crate::DeviceLogger::get_log_file_path`]。
    pub fn get_log_file_path(&self) -> Result<Option<PathBuf>> {
        block_on(self.inner.get_log_file_path())
    }

    /// 检查日志中关键字的实际匹配次数是否等于 expected_times。
    ///
    /// 检查会先停止抓取并在同一状态锁内打开日志文件，之后读取该快照，语义见
    /// [crate::DeviceLogger::check_log]。
    pub fn check_log(&self, keyword: &str, regex: bool, expected_times: usize) -> Result<bool> {
        block_on(self.inner.check_log(keyword, regex, expected_times))?
    }

    /// 检查日志中关键字的匹配次数是否不等于 expected_times。
    ///
    /// 检查会停止抓取并读取日志快照；完整语义见 [`crate::DeviceLogger::check_not_exist_keyword`]。
    pub fn check_not_exist_keyword(
        &self,
        keyword: &str,
        regex: bool,
        expected_times: usize,
    ) -> Result<bool> {
        block_on(
            self.inner
                .check_not_exist_keyword(keyword, regex, expected_times),
        )?
    }
}
