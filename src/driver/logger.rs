//! 设备 hilog 日志抓取、生命周期管理与内容检查。

use super::{HmDriver, app::shell_quote, next_operation_id};
use crate::hdc::{HdcRunner, LongHdcProcess};
use crate::{DriverError, Result};
use regex::Regex;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

#[cfg(not(test))]
const START_CHECK_DELAY: Duration = Duration::from_secs(1);
#[cfg(test)]
const START_CHECK_DELAY: Duration = Duration::from_millis(10);

#[derive(Clone, Debug)]
struct LogFilter {
    pattern: String,
    ignore_case: bool,
    regex: bool,
}

#[derive(Clone, Debug)]
struct CommandSet {
    commands: Vec<String>,
    shell: bool,
    timeout: Duration,
}

impl Default for CommandSet {
    fn default() -> Self {
        Self {
            commands: Vec::new(),
            shell: true,
            timeout: Duration::from_secs(300),
        }
    }
}

impl CommandSet {
    async fn run(&self, hdc: &HdcRunner) -> Result<()> {
        for command in &self.commands {
            let output = if self.shell {
                hdc.shell_timeout(command, self.timeout).await
            } else {
                hdc.connector_timeout(command, self.timeout).await
            };
            output?;
        }
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct LoggerState {
    filter: Option<LogFilter>,
    setup: CommandSet,
    restore: CommandSet,
    process: Option<LongHdcProcess>,
    local_path: Option<PathBuf>,
    remote_path: Option<String>,
    restore_pending: bool,
}

impl LoggerState {
    pub(crate) fn terminate_sync(&mut self) {
        if let Some(mut process) = self.process.take() {
            let _ = process.terminate();
        }
    }
}

/// 设备 hilog 日志抓取与检查服务。
///
/// 通过 HmDriver::device_logger 获取。多个服务句柄共享同一任务状态；最后一个句柄
/// 释放时会同步终止本地 HDC 子进程。异步拉取、远端文件删除和 restore 命令由
/// stop_log 或 HmDriver::close 保证。
pub struct DeviceLogger {
    hdc: HdcRunner,
    state: Arc<Mutex<LoggerState>>,
}

impl std::fmt::Debug for DeviceLogger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceLogger").finish_non_exhaustive()
    }
}

impl DeviceLogger {
    /// 设置抓取过滤条件。
    ///
    /// regex 为 true 时立即使 grep -E 语义校验表达式；非法表达式返回
    /// DriverError::InvalidArgument。空字符串按不过滤处理。
    pub async fn set_filter_string(
        &self,
        filter: impl Into<String>,
        ignore_case: bool,
        regex: bool,
    ) -> Result<()> {
        let pattern = filter.into();
        if regex {
            Regex::new(&pattern).map_err(|error| {
                DriverError::InvalidArgument(format!("日志过滤正则表达式无效：{error}"))
            })?;
        }
        self.state.lock().await.filter = Some(LogFilter {
            pattern,
            ignore_case,
            regex,
        });
        Ok(())
    }

    /// 设置开始抓取前执行的命令。
    ///
    /// shell=true 表示设备端 shell 命令；false 表示直接 HDC connector 命令，
    /// 命令字符串会按空白拆分。timeout 为单条命令超时时间。
    pub async fn set_log_setup_commands(
        &self,
        commands: &[String],
        shell: bool,
        timeout: Duration,
    ) {
        self.state.lock().await.setup = CommandSet {
            commands: commands.to_vec(),
            shell,
            timeout,
        };
    }

    /// 设置停止抓取后执行的恢复命令，参数语义同 set_log_setup_commands。
    pub async fn set_log_restore_commands(
        &self,
        commands: &[String],
        shell: bool,
        timeout: Duration,
    ) {
        self.state.lock().await.restore = CommandSet {
            commands: commands.to_vec(),
            shell,
            timeout,
        };
    }

    /// 开始抓取 hilog 日志并保存到主机路径。
    ///
    /// 会先停止旧任务，再执行 setup、hilog -r，使用唯一设备临时路径启动长期 HDC
    /// 子进程。等待约 1 秒检查早期退出；已保存的本地路径可通过 get_log_file_path 获取。
    pub async fn start_log(&self, local_path: impl AsRef<Path>) -> Result<()> {
        let local_path = std::path::absolute(local_path.as_ref()).map_err(DriverError::Io)?;
        let mut state = self.state.lock().await;
        self.stop_locked(&mut state).await?;
        state.setup.run(&self.hdc).await?;
        self.hdc.shell("hilog -r").await?;
        match tokio::fs::remove_file(&local_path).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(DriverError::Io(error)),
        }
        state.local_path = Some(local_path);
        state.restore_pending = true;

        let remote_path = format!(
            "/data/local/tmp/hm_driver_hilog_{}.txt",
            next_operation_id()
        );
        let command = hilog_command(&remote_path, state.filter.as_ref());
        let mut process = self.hdc.spawn_long(["shell", command.as_str()])?;
        state.remote_path = Some(remote_path);
        tokio::time::sleep(START_CHECK_DELAY).await;
        match process.try_wait().map_err(DriverError::HdcSpawn)? {
            Some(code) => {
                let _ = process.terminate();
                Err(DriverError::HdcCommand {
                    code: Some(code),
                    message: "hilog 进程提前退出".into(),
                })
            }
            None => {
                state.process = Some(process);
                Ok(())
            }
        }
    }

    /// 停止抓取并执行完整清理。
    ///
    /// 顺序为终止子进程/进程树、killall hilog、拉取设备日志、删除远端临时文件、
    /// 执行 restore。重复调用安全；某一步失败时仍尽力执行后续清理，并返回首个错误。
    pub async fn stop_log(&self) -> Result<()> {
        let mut state = self.state.lock().await;
        self.stop_locked(&mut state).await
    }

    async fn stop_locked(&self, state: &mut LoggerState) -> Result<()> {
        let had_task = state.process.is_some() || state.remote_path.is_some();
        if !had_task && !state.restore_pending {
            return Ok(());
        }
        if let Some(mut process) = state.process.take()
            && let Err(error) = process.terminate()
        {
            state.process = Some(process);
            return Err(DriverError::HdcSpawn(error));
        }

        let mut first_error = None;
        if had_task {
            if let Err(error) = self.hdc.shell("killall hilog").await {
                first_error = Some(error);
            }
            if let Some(remote_path) = state.remote_path.clone() {
                if let Some(local_path) = state.local_path.clone()
                    && let Err(error) = self.hdc.receive_file(&remote_path, &local_path).await
                    && first_error.is_none()
                {
                    first_error = Some(error);
                }
                match self
                    .hdc
                    .shell(format!("rm -f {}", shell_quote(&remote_path)))
                    .await
                {
                    Ok(_) => state.remote_path = None,
                    Err(error) => {
                        if first_error.is_none() {
                            first_error = Some(error);
                        }
                    }
                }
            }
        }
        if state.restore_pending {
            match state.restore.run(&self.hdc).await {
                Ok(()) => state.restore_pending = false,
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// 判断日志抓取子进程是否仍在运行。
    pub async fn is_running(&self) -> Result<bool> {
        let mut state = self.state.lock().await;
        let Some(process) = state.process.as_mut() else {
            return Ok(false);
        };
        match process.try_wait().map_err(DriverError::HdcSpawn)? {
            Some(_) => {
                state.process = None;
                Ok(false)
            }
            None => Ok(true),
        }
    }

    /// 返回最近一次 start_log 使用的主机路径。
    pub async fn get_log_file_path(&self) -> Option<PathBuf> {
        self.state.lock().await.local_path.clone()
    }

    /// 检查日志中关键字的实际匹配次数是否等于 expected_times。
    ///
    /// 与 Python 实现一致，expected_times 在代码中是精确相等而非文档所称的最小次数。
    /// 每行最多计一次匹配。调用前会停止抓取；路径或文件缺失返回 I/O 错误。
    pub async fn check_log(
        &self,
        keyword: &str,
        regex: bool,
        expected_times: usize,
    ) -> Result<bool> {
        self.stop_log().await?;
        let matches = self.count_matches(keyword, regex).await?;
        Ok(matches == expected_times)
    }

    /// 检查日志中关键字的匹配次数是否不等于 expected_times。
    ///
    /// 保留 Python 实际语义：匹配次数等于期望值时返回 false，其余情况返回 true。
    /// 路径或文件缺失返回 I/O 错误，不会像 Python 那样直接返回 true。
    pub async fn check_not_exist_keyword(
        &self,
        keyword: &str,
        regex: bool,
        expected_times: usize,
    ) -> Result<bool> {
        self.stop_log().await?;
        let matches = self.count_matches(keyword, regex).await?;
        Ok(matches != expected_times)
    }

    async fn count_matches(&self, keyword: &str, regex: bool) -> Result<usize> {
        let pattern = if regex {
            Some(Regex::new(keyword).map_err(|error| {
                DriverError::InvalidArgument(format!("日志检查正则表达式无效：{error}"))
            })?)
        } else {
            None
        };
        let local_path = self.get_log_file_path().await.ok_or_else(|| {
            DriverError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "尚未设置日志文件路径",
            ))
        })?;
        let content = tokio::fs::read_to_string(&local_path)
            .await
            .map_err(DriverError::Io)?;
        Ok(content
            .lines()
            .filter(|line| match &pattern {
                Some(pattern) => pattern.is_match(line),
                None => line.contains(keyword),
            })
            .count())
    }
}

impl Drop for DeviceLogger {
    fn drop(&mut self) {
        if Arc::strong_count(&self.state) == 1
            && let Ok(mut state) = self.state.try_lock()
        {
            state.terminate_sync();
        }
    }
}

impl HmDriver {
    /// 获取设备日志抓取与检查服务。
    ///
    /// 多次调用共享同一任务状态。调用 HmDriver::close 时会停止已启动的日志任务。
    pub fn device_logger(&self) -> DeviceLogger {
        let mut slot = self
            .inner
            .logger
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(state) = slot.upgrade() {
            return DeviceLogger {
                hdc: self.inner.hdc.clone(),
                state,
            };
        }
        let state = Arc::new(Mutex::new(LoggerState::default()));
        *slot = Arc::downgrade(&state);
        DeviceLogger {
            hdc: self.inner.hdc.clone(),
            state,
        }
    }

    pub(super) async fn stop_device_logger(&self) -> Result<()> {
        let state = self
            .inner
            .logger
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .upgrade();
        match state {
            Some(state) => {
                DeviceLogger {
                    hdc: self.inner.hdc.clone(),
                    state,
                }
                .stop_log()
                .await
            }
            None => Ok(()),
        }
    }
}

fn hilog_command(remote_path: &str, filter: Option<&LogFilter>) -> String {
    let Some(filter) = filter.filter(|filter| !filter.pattern.is_empty()) else {
        return format!("hilog > {}", shell_quote(remote_path));
    };
    let mut flags = String::new();
    if filter.ignore_case {
        flags.push_str(" -i");
    }
    if filter.regex {
        flags.push_str(" -E");
    }
    format!(
        "hilog | grep{} {} > {}",
        flags,
        shell_quote(&filter.pattern),
        shell_quote(remote_path)
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::hdc::{CommandOutput, HdcRunner, MockProcessSpec};
    use crate::rpc::{ApiDialect, RpcClient};
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex as StdMutex};
    use tokio::net::TcpListener;

    struct HdcStep {
        arguments: Vec<String>,
        result: Result<String>,
    }

    fn shell(command: &str, output: &str) -> HdcStep {
        HdcStep {
            arguments: vec!["shell".into(), command.into()],
            result: Ok(output.into()),
        }
    }

    fn file_recv(remote: &str, local: &Path) -> HdcStep {
        HdcStep {
            arguments: vec![
                "file".into(),
                "recv".into(),
                remote.into(),
                local.to_string_lossy().into_owned(),
            ],
            result: Ok(String::new()),
        }
    }

    fn stop_steps(local: &Path) -> Vec<HdcStep> {
        vec![
            shell("killall hilog", ""),
            file_recv("<remote>", local),
            shell("rm -f '<remote>'", ""),
        ]
    }

    fn process_spec(
        early_exit: bool,
        exit_code: i32,
    ) -> (MockProcessSpec, Arc<AtomicBool>, Arc<AtomicUsize>) {
        let terminated = Arc::new(AtomicBool::new(false));
        let terminations = Arc::new(AtomicUsize::new(0));
        let spec = MockProcessSpec {
            early_exit,
            exit_code,
            terminated: terminated.clone(),
            terminations: terminations.clone(),
        };
        (spec, terminated, terminations)
    }

    fn remote_from_command(command: &str) -> Option<String> {
        let (_, rest) = command.split_once(" > '")?;
        rest.strip_suffix('\'').map(str::to_owned)
    }

    async fn mock_driver(
        steps: Vec<HdcStep>,
        specs: Vec<MockProcessSpec>,
    ) -> (
        HmDriver,
        DeviceLogger,
        Arc<StdMutex<VecDeque<HdcStep>>>,
        Arc<StdMutex<Vec<Vec<String>>>>,
        Arc<StdMutex<Vec<String>>>,
    ) {
        let pending = Arc::new(StdMutex::new(VecDeque::from(steps)));
        let handler_pending = pending.clone();
        let process_calls = Arc::new(StdMutex::new(Vec::new()));
        let handler_calls = process_calls.clone();
        let remote_paths = Arc::new(StdMutex::new(Vec::new()));
        let handler_remote_paths = remote_paths.clone();
        let process_handler_remote_paths = remote_paths.clone();
        let specs = Arc::new(StdMutex::new(VecDeque::from(specs)));
        let handler_specs = specs.clone();
        let hdc = HdcRunner::with_test_handler(move |arguments| {
            let remote_paths = handler_remote_paths.lock().unwrap();
            let arguments: Vec<_> = arguments
                .iter()
                .map(|argument| argument.to_string_lossy().into_owned())
                .map(|argument| {
                    let mut normalized = argument;
                    for remote in remote_paths.iter() {
                        normalized = normalized.replace(remote, "<remote>");
                    }
                    normalized
                })
                .collect();
            let expected = handler_pending
                .lock()
                .unwrap()
                .pop_front()
                .expect("非预期 HDC 调用");
            assert_eq!(arguments, expected.arguments);
            expected.result.map(|stdout| CommandOutput {
                stdout,
                stderr: String::new(),
                status: 0,
            })
        })
        .with_test_process_handler(move |arguments| {
            let arguments: Vec<_> = arguments
                .iter()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect();
            if let Some(command) = arguments.last()
                && let Some(remote) = remote_from_command(command)
            {
                process_handler_remote_paths.lock().unwrap().push(remote);
            }
            handler_calls.lock().unwrap().push(arguments);
            Ok(handler_specs
                .lock()
                .unwrap()
                .pop_front()
                .expect("非预期长期 HDC 进程"))
        });
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let rpc = RpcClient::connect(
            listener.local_addr().unwrap().port(),
            Duration::from_secs(1),
            Duration::from_secs(1),
            4096,
        )
        .await
        .unwrap();
        let mut driver = HmDriver::with_test_rpc_api_level(rpc, ApiDialect::Modern, Some(9));
        driver.with_test_hdc(hdc);
        let logger = driver.device_logger();
        (driver, logger, pending, process_calls, remote_paths)
    }

    #[tokio::test]
    async fn start_stop_runs_setup_hilog_restore_and_cleans_remote_file() {
        let temp = tempfile::tempdir().unwrap();
        let local = std::path::absolute(temp.path().join("hilog.log")).unwrap();
        let mut steps = vec![
            HdcStep {
                arguments: vec!["hilog".into(), "-b".into(), "D".into()],
                result: Ok(String::new()),
            },
            shell("hilog -r", ""),
        ];
        steps.extend(stop_steps(&local));
        steps.push(shell("hilog -w start", ""));
        let (spec, terminated, terminations) = process_spec(false, 0);
        let (_driver, logger, pending, process_calls, remote_paths) =
            mock_driver(steps, vec![spec]).await;

        logger
            .set_log_setup_commands(&["hilog -b D".into()], false, Duration::from_secs(3))
            .await;
        logger
            .set_log_restore_commands(&["hilog -w start".into()], true, Duration::from_secs(4))
            .await;
        logger.start_log(&local).await.unwrap();
        assert!(logger.is_running().await.unwrap());
        assert_eq!(logger.get_log_file_path().await, Some(local.clone()));
        let remote = remote_paths.lock().unwrap()[0].clone();
        assert!(remote.starts_with("/data/local/tmp/hm_driver_hilog_"));
        assert_eq!(
            process_calls.lock().unwrap()[0].last().unwrap(),
            &format!("hilog > '{remote}'")
        );

        logger.stop_log().await.unwrap();
        assert!(!logger.is_running().await.unwrap());
        assert!(terminated.load(Ordering::Acquire));
        assert_eq!(terminations.load(Ordering::Relaxed), 1);
        assert!(pending.lock().unwrap().is_empty());

        logger.stop_log().await.unwrap();
        assert_eq!(terminations.load(Ordering::Relaxed), 1);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn start_log_stops_previous_task_and_uses_unique_remote_paths() {
        let temp = tempfile::tempdir().unwrap();
        let local1 = std::path::absolute(temp.path().join("one.log")).unwrap();
        let local2 = std::path::absolute(temp.path().join("two.log")).unwrap();
        let mut steps = vec![shell("hilog -r", "")];
        steps.extend(stop_steps(&local1));
        steps.push(shell("hilog -r", ""));
        steps.extend(stop_steps(&local2));
        let (spec1, terminated1, _) = process_spec(false, 0);
        let (spec2, terminated2, _) = process_spec(false, 0);
        let (_driver, logger, pending, process_calls, remote_paths) =
            mock_driver(steps, vec![spec1, spec2]).await;

        logger.start_log(&local1).await.unwrap();
        logger.start_log(&local2).await.unwrap();
        logger.stop_log().await.unwrap();

        assert!(terminated1.load(Ordering::Acquire));
        assert!(terminated2.load(Ordering::Acquire));
        assert_eq!(process_calls.lock().unwrap().len(), 2);
        let remote_paths = remote_paths.lock().unwrap();
        assert_eq!(remote_paths.len(), 2);
        assert_ne!(remote_paths[0], remote_paths[1]);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn early_exit_is_reported_and_cleanup_remains_available() {
        let temp = tempfile::tempdir().unwrap();
        let local = std::path::absolute(temp.path().join("early.log")).unwrap();
        let mut steps = vec![shell("hilog -r", "")];
        steps.extend(stop_steps(&local));
        let (spec, terminated, _) = process_spec(true, 7);
        let (_driver, logger, pending, _calls, _paths) = mock_driver(steps, vec![spec]).await;

        assert!(matches!(
            logger.start_log(&local).await,
            Err(DriverError::HdcCommand { code: Some(7), .. })
        ));
        assert!(!logger.is_running().await.unwrap());
        logger.stop_log().await.unwrap();
        assert!(terminated.load(Ordering::Acquire));
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn filter_modes_are_passed_to_hilog_process() {
        for (pattern, ignore_case, regex, expected) in [
            ("UiTestKit", false, false, "hilog | grep 'UiTestKit' > '"),
            ("uitest", true, false, "hilog | grep -i 'uitest' > '"),
            ("^[0-9]+", false, true, "hilog | grep -E '^[0-9]+' > '"),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let local = std::path::absolute(temp.path().join("filter.log")).unwrap();
            let mut steps = vec![shell("hilog -r", "")];
            steps.extend(stop_steps(&local));
            let (spec, _terminated, _) = process_spec(false, 0);
            let (_driver, logger, pending, process_calls, _paths) =
                mock_driver(steps, vec![spec]).await;
            logger
                .set_filter_string(pattern, ignore_case, regex)
                .await
                .unwrap();
            logger.start_log(&local).await.unwrap();
            let command = process_calls.lock().unwrap()[0].last().unwrap().clone();
            assert!(command.starts_with(expected), "{command}");
            logger.stop_log().await.unwrap();
            assert!(pending.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn invalid_filter_regex_is_rejected_before_hdc() {
        let (_driver, logger, pending, _calls, _paths) = mock_driver(Vec::new(), Vec::new()).await;
        assert!(matches!(
            logger.set_filter_string("[", false, true).await,
            Err(DriverError::InvalidArgument(_))
        ));
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn check_methods_use_exact_python_count_semantics() {
        let temp = tempfile::tempdir().unwrap();
        let local = std::path::absolute(temp.path().join("check.log")).unwrap();
        tokio::fs::write(&local, "hit\nhit hit\nother\n")
            .await
            .unwrap();
        let (_driver, logger, pending, _calls, _paths) = mock_driver(Vec::new(), Vec::new()).await;
        logger.state.lock().await.local_path = Some(local.clone());

        assert!(logger.check_log("hit", false, 2).await.unwrap());
        assert!(!logger.check_log("hit", false, 1).await.unwrap());
        assert!(
            !logger
                .check_not_exist_keyword("hit", false, 2)
                .await
                .unwrap()
        );
        assert!(
            logger
                .check_not_exist_keyword("hit", false, 1)
                .await
                .unwrap()
        );
        assert!(
            logger
                .check_not_exist_keyword("hit", false, 0)
                .await
                .unwrap()
        );
        assert!(logger.check_log("^hit$", true, 1).await.unwrap());
        assert!(pending.lock().unwrap().is_empty());

        logger.state.lock().await.local_path = Some(temp.path().join("missing.log"));
        assert!(matches!(
            logger.check_log("hit", false, 0).await,
            Err(DriverError::Io(_))
        ));
        logger.state.lock().await.local_path = None;
        assert!(matches!(
            logger.check_not_exist_keyword("hit", false, 1).await,
            Err(DriverError::Io(_))
        ));
    }

    #[tokio::test]
    async fn stop_failure_keeps_restore_pending_for_retry() {
        let temp = tempfile::tempdir().unwrap();
        let local = std::path::absolute(temp.path().join("retry.log")).unwrap();
        let mut steps = vec![shell("hilog -r", "")];
        steps.extend(stop_steps(&local));
        steps.push(HdcStep {
            arguments: vec!["shell".into(), "hilog -w start".into()],
            result: Err(DriverError::HdcCommand {
                code: Some(1),
                message: "restore failed".into(),
            }),
        });
        steps.push(shell("hilog -w start", ""));
        let (spec, _terminated, _) = process_spec(false, 0);
        let (_driver, logger, pending, _calls, _paths) = mock_driver(steps, vec![spec]).await;
        logger
            .set_log_restore_commands(&["hilog -w start".into()], true, Duration::from_secs(1))
            .await;

        logger.start_log(&local).await.unwrap();
        assert!(matches!(
            logger.stop_log().await,
            Err(DriverError::HdcCommand { .. })
        ));
        assert!(!logger.is_running().await.unwrap());
        assert_eq!(logger.get_log_file_path().await, Some(local));
        logger.stop_log().await.unwrap();
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn close_stops_active_logger() {
        let temp = tempfile::tempdir().unwrap();
        let local = std::path::absolute(temp.path().join("close.log")).unwrap();
        let mut steps = vec![shell("hilog -r", "")];
        steps.extend(stop_steps(&local));
        let (spec, terminated, _) = process_spec(false, 0);
        let (driver, logger, pending, _calls, _paths) = mock_driver(steps, vec![spec]).await;

        logger.start_log(&local).await.unwrap();
        driver.close().await.unwrap();
        assert!(terminated.load(Ordering::Acquire));
        assert!(!logger.is_running().await.unwrap());
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn dropping_last_logger_handle_terminates_local_process() {
        let temp = tempfile::tempdir().unwrap();
        let local = std::path::absolute(temp.path().join("drop.log")).unwrap();
        let (spec, terminated, _) = process_spec(false, 0);
        let (_driver, logger, pending, _calls, _paths) =
            mock_driver(vec![shell("hilog -r", "")], vec![spec]).await;

        logger.start_log(&local).await.unwrap();
        drop(logger);
        assert!(terminated.load(Ordering::Acquire));
        assert!(pending.lock().unwrap().is_empty());
    }

    #[cfg(feature = "blocking")]
    #[test]
    fn blocking_logger_api_compiles() {
        use crate::blocking::{BlockingDeviceLogger, HmDriver};

        fn compile_methods(driver: &HmDriver, logger: &BlockingDeviceLogger) {
            let _ = driver.device_logger();
            let _ = logger.set_filter_string("x", false, false);
            let _ = logger.set_log_setup_commands(&[], true, Duration::from_secs(1));
            let _ = logger.set_log_restore_commands(&[], true, Duration::from_secs(1));
            let _ = logger.start_log(Path::new("log.txt"));
            let _ = logger.stop_log();
            let _ = logger.is_running();
            let _ = logger.get_log_file_path();
            let _ = logger.check_log("x", false, 1);
            let _ = logger.check_not_exist_keyword("x", false, 1);
        }
        let _ = compile_methods;
    }
}
