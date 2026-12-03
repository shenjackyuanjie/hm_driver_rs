//! 设备 hilog 日志抓取、生命周期管理与内容检查。

use super::{HmDriver, app::shell_quote, next_operation_id};
use crate::hdc::{HdcRunner, LongHdcProcess};
use crate::{DriverError, Result};
use regex::Regex;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncBufReadExt;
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
    /// 返回空命令集，默认 shell=true、单条超时 300 秒。
    fn default() -> Self {
        Self {
            commands: Vec::new(),
            shell: true,
            timeout: Duration::from_secs(300),
        }
    }
}

impl CommandSet {
    /// 顺序执行命令集，shell 决定设备 shell 或 connector 模式；任一条失败立即返回。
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
    /// 取出并强制终止日志子进程，不执行拉取或 restore；终止错误被忽略。
    pub(crate) fn terminate_sync(&mut self) {
        if let Some(mut process) = self.process.take() {
            let _ = process.kill_now();
        }
    }
}

/// 驱动持有的日志共享状态。
///
/// 由 HmDriver 长期持有，即使外部 DeviceLogger 句柄全部释放，驱动在 close 时仍能
/// 停止抓取、拉取日志、删除设备临时文件并执行 restore 命令。
#[derive(Default)]
pub(crate) struct LoggerShared {
    pub(crate) state: Mutex<LoggerState>,
    /// 关闭门闩：串行化 start_log 与关闭流程。
    gate: Mutex<LoggerGate>,
}

#[derive(Default)]
struct LoggerGate {
    closed: bool,
}

/// 设备 hilog 日志抓取与检查服务。
///
/// 通过 HmDriver::device_logger 获取。多个句柄共享同一任务状态，句柄本身只是访问凭证：
/// 释放句柄不会停止抓取或清理设备资源，停止和完整清理由 stop_log 或 HmDriver::close 完成。
/// 关闭开始后新的 start_log 返回 DriverError::DriverClosed；进行中的 start_log 会让
/// 关闭流程等待其结束。
///
/// ```no_run
/// use hm_driver_rs::HmDriver;
///
/// # async fn example(driver: &HmDriver) -> hm_driver_rs::Result<()> {
/// let logger = driver.device_logger();
/// logger.start_log("hm-log.txt").await?;
/// logger.stop_log().await
/// # }
/// ```
pub struct DeviceLogger {
    hdc: HdcRunner,
    shared: Arc<LoggerShared>,
}

impl std::fmt::Debug for DeviceLogger {
    /// 输出 DeviceLogger 调试信息，不访问设备或日志文件。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceLogger").finish_non_exhaustive()
    }
}

impl DeviceLogger {
    /// 设置抓取过滤条件。
    ///
    /// regex 为 true 时使用设备端 `grep -E` 的 POSIX ERE 方言，不在主机用 Rust regex
    /// 预校验；表达式有效性最终由设备 grep 判断。regex 为 false 时使用 `grep -F` 按
    /// 字面量匹配，`a.b` 只匹配 `a.b` 本身，不匹配 `acb`。ignore_case 以
    /// `-i` 叠加到两种方言；模式一律放在 `--` 之后，前导连字符不会被解释为选项。
    /// 空字符串按不过滤处理。
    pub async fn set_filter_string(
        &self,
        filter: impl Into<String>,
        ignore_case: bool,
        regex: bool,
    ) -> Result<()> {
        let pattern = filter.into();
        self.shared.state.lock().await.filter = Some(LogFilter {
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
        self.shared.state.lock().await.setup = CommandSet {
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
        self.shared.state.lock().await.restore = CommandSet {
            commands: commands.to_vec(),
            shell,
            timeout,
        };
    }

    /// 开始抓取 hilog 日志并保存到主机路径。
    ///
    /// 会先停止旧任务，再执行 setup、hilog -r，使用唯一设备临时路径启动长期 HDC
    /// 子进程。等待约 1 秒检查早期退出；已保存的本地路径可通过 get_log_file_path 获取。
    /// setup、hilog -r、spawn 或早期退出失败时会尽力执行 restore 和已创建资源的清理。
    ///
    /// HmDriver::close 已开始或已完成后返回 [`DriverError::DriverClosed`]；与 close
    /// 并发时二者串行执行，close 等待本次启动结束后再清理。
    pub async fn start_log(&self, local_path: impl AsRef<Path>) -> Result<()> {
        let local_path = std::path::absolute(local_path.as_ref()).map_err(DriverError::Io)?;
        let gate = self.shared.gate.lock().await;
        if gate.closed {
            return Err(DriverError::DriverClosed);
        }
        let mut state = self.shared.state.lock().await;
        self.stop_locked(&mut state).await?;
        if let Err(error) = self.start_log_locked(&mut state, local_path).await {
            if let Err(cleanup_error) = self.cleanup_failed_start(&mut state).await {
                tracing::warn!(
                    target: "hm_driver_rs::logger",
                    %error,
                    %cleanup_error,
                    "日志启动失败后的清理也未完成"
                );
            }
            return Err(error);
        }
        Ok(())
    }

    /// 在状态锁内执行 setup、hilog -r、创建长期抓取进程并检查早期退出；失败由调用方清理。
    async fn start_log_locked(&self, state: &mut LoggerState, local_path: PathBuf) -> Result<()> {
        state.restore_pending = true;
        state.setup.run(&self.hdc).await?;
        self.hdc.shell("hilog -r").await?;
        match tokio::fs::remove_file(&local_path).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(DriverError::Io(error)),
        }
        state.local_path = Some(local_path);

        let remote_path = format!(
            "/data/local/tmp/hm_driver_hilog_{}.txt",
            next_operation_id()
        );
        let command = hilog_command(&remote_path, state.filter.as_ref());
        let process = self.hdc.spawn_long(["shell", command.as_str()])?;
        state.remote_path = Some(remote_path);
        state.process = Some(process);
        tokio::time::sleep(START_CHECK_DELAY).await;
        let code = state
            .process
            .as_mut()
            .expect("刚启动的日志进程必须存在")
            .try_wait()
            .map_err(DriverError::HdcSpawn)?;
        match code {
            Some(code) => Err(DriverError::HdcCommand {
                code: Some(code),
                message: "hilog 进程提前退出".into(),
            }),
            None => Ok(()),
        }
    }

    /// 在启动失败后停止已创建任务或执行 restore；返回清理错误供调用方保留。
    async fn cleanup_failed_start(&self, state: &mut LoggerState) -> Result<()> {
        if state.process.is_some() || state.remote_path.is_some() {
            self.stop_locked(state).await
        } else if state.restore_pending {
            let result = state.restore.run(&self.hdc).await;
            if result.is_ok() {
                state.restore_pending = false;
            }
            result
        } else {
            Ok(())
        }
    }

    /// 停止抓取并执行完整清理。
    ///
    /// 顺序为终止子进程/进程树、killall hilog、拉取设备日志、删除远端临时文件、
    /// 执行 restore。重复调用安全；某一步失败时仍尽力执行后续清理，并返回首个错误。
    /// 拉取失败时保留远端文件；只有拉取成功才删除。终止失败时跳过拉取和删除，
    /// 保留进程句柄与远端文件以便重试。
    pub async fn stop_log(&self) -> Result<()> {
        let mut state = self.shared.state.lock().await;
        self.stop_locked(&mut state).await
    }

    /// 在状态锁内执行终止、killall、拉取、删除和 restore，尽力完成后续步骤并返回首个错误。
    async fn stop_locked(&self, state: &mut LoggerState) -> Result<()> {
        let had_task = state.process.is_some() || state.remote_path.is_some();
        if !had_task && !state.restore_pending {
            return Ok(());
        }

        let mut first_error = None;
        let mut can_transfer = true;
        if let Some(mut process) = state.process.take()
            && let Err(error) = process.terminate().await
        {
            state.process = Some(process);
            first_error = Some(DriverError::HdcSpawn(error));
            can_transfer = false;
        }

        if had_task {
            if let Err(error) = self.hdc.shell("killall hilog").await
                && first_error.is_none()
            {
                first_error = Some(error);
            }
            if can_transfer && let Some(remote_path) = state.remote_path.clone() {
                let Some(local_path) = state.local_path.clone() else {
                    if first_error.is_none() {
                        first_error = Some(DriverError::Protocol(
                            "日志本地路径缺失，保留远端文件".into(),
                        ));
                    }
                    return finish_stop(&self.hdc, state, first_error).await;
                };
                match self.hdc.receive_file(&remote_path, &local_path).await {
                    Ok(_) => {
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
                    Err(error) => {
                        if first_error.is_none() {
                            first_error = Some(error);
                        }
                    }
                }
            }
        }
        finish_stop(&self.hdc, state, first_error).await
    }

    /// 判断日志抓取子进程是否仍在运行。
    pub async fn is_running(&self) -> Result<bool> {
        let mut state = self.shared.state.lock().await;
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
        self.shared.state.lock().await.local_path.clone()
    }

    /// 检查日志中关键字的实际匹配次数是否等于 expected_times。
    ///
    /// 与 Python 实现一致，expected_times 在代码中是逐行提前精确相等而非文档所称的
    /// 最小次数。每行最多计一次匹配；匹配前会 strip 行首尾空白，非法 UTF-8 按有损
    /// 解码处理，并采用流式读取。regex 使用 Rust regex 方言。检查开始时会停止抓取并在
    /// 同一状态锁内打开当前日志文件，之后在锁外流式读取该句柄，其他句柄随后重新启动
    /// 抓取不会让本次检查读到新文件。路径或文件缺失返回 I/O 错误。空文件在
    /// expected_times=0 时仍返回 false。
    pub async fn check_log(
        &self,
        keyword: &str,
        regex: bool,
        expected_times: usize,
    ) -> Result<bool> {
        self.check_matches(keyword, regex, expected_times, false)
            .await
    }

    /// 检查日志中关键字的匹配次数是否不等于 expected_times。
    ///
    /// 保留 Python 实际语义：匹配次数等于期望值时返回 false，其余情况返回 true；
    /// 空文件返回 true。匹配前会 strip 行首尾空白，非法 UTF-8 按有损解码处理，并采用
    /// 流式读取。regex 使用 Rust regex 方言。检查开始时会停止抓取并在同一状态锁内打开
    /// 当前日志文件，之后在锁外读取该句柄。路径或文件缺失返回 I/O 错误，不会像
    /// Python 那样直接返回 true。
    pub async fn check_not_exist_keyword(
        &self,
        keyword: &str,
        regex: bool,
        expected_times: usize,
    ) -> Result<bool> {
        self.check_matches(keyword, regex, expected_times, true)
            .await
    }

    /// 在同一状态锁内停止抓取并打开当前日志文件。
    ///
    /// 返回的句柄指向停止时刻的日志文件；之后其他句柄重新启动抓取也不会改变本次读取内容。
    async fn stop_and_open_log(&self) -> Result<tokio::fs::File> {
        let mut state = self.shared.state.lock().await;
        self.stop_locked(&mut state).await?;
        let local_path = state.local_path.clone().ok_or_else(|| {
            DriverError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "尚未设置日志文件路径",
            ))
        })?;
        tokio::fs::File::open(&local_path)
            .await
            .map_err(DriverError::Io)
    }

    /// 先停止抓取并打开日志快照，再按字面量或 Rust regex 逐行计数；negate 控制相等或不等语义，I/O 或正则错误返回。
    async fn check_matches(
        &self,
        keyword: &str,
        regex: bool,
        expected_times: usize,
        negate: bool,
    ) -> Result<bool> {
        // 先在同一状态锁内停止抓取并打开快照，再编译正则：正则非法时不留下仍在
        // 运行的抓取任务；停止失败时优先返回清理错误。
        let file = self.stop_and_open_log().await?;
        let pattern = if regex {
            Some(Regex::new(keyword).map_err(|error| {
                DriverError::InvalidArgument(format!("日志检查正则表达式无效：{error}"))
            })?)
        } else {
            None
        };
        let mut reader = tokio::io::BufReader::new(file);
        let mut matches = 0usize;
        loop {
            let mut bytes = Vec::new();
            if reader.read_until(b'\n', &mut bytes).await? == 0 {
                return Ok(negate);
            }
            let line = String::from_utf8_lossy(&bytes);
            let line = line.trim();
            let matched = match &pattern {
                Some(pattern) => pattern.is_match(line),
                None => line.contains(keyword),
            };
            if matched {
                matches += 1;
            }
            if matches == expected_times {
                return Ok(!negate);
            }
        }
    }
}

impl HmDriver {
    /// 获取设备日志抓取与检查服务。
    ///
    /// 多次调用共享同一任务状态；日志状态由 Driver 持有，释放全部句柄不会中断抓取，
    /// 也不会丢失设备临时路径或待执行的 restore。调用 HmDriver::close 时会停止已启动的
    /// 日志任务并完成拉取、删除和 restore 清理。
    pub fn device_logger(&self) -> DeviceLogger {
        self.logger_handle()
    }

    /// 克隆 HDC 执行器和共享日志状态，构造新的 DeviceLogger 访问句柄。
    fn logger_handle(&self) -> DeviceLogger {
        DeviceLogger {
            hdc: self.inner.hdc.clone(),
            shared: self.inner.logger.clone(),
        }
    }

    /// 关闭日志门闩并执行完整清理；重复调用会重试上次失败的清理。
    pub(super) async fn stop_device_logger(&self) -> Result<()> {
        let logger = self.logger_handle();
        let mut gate = logger.shared.gate.lock().await;
        gate.closed = true;
        let mut state = logger.shared.state.lock().await;
        logger.stop_locked(&mut state).await
    }
}

/// 执行待处理的 restore 命令并与已有首个错误合并；restore 失败且无先前错误时返回该错误。
async fn finish_stop(
    hdc: &HdcRunner,
    state: &mut LoggerState,
    mut first_error: Option<DriverError>,
) -> Result<()> {
    if state.restore_pending {
        match state.restore.run(hdc).await {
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

/// 根据可选过滤器构造 hilog 重定向命令，正确引用路径和 grep 模式；不执行设备操作。
fn hilog_command(remote_path: &str, filter: Option<&LogFilter>) -> String {
    let Some(filter) = filter.filter(|filter| !filter.pattern.is_empty()) else {
        return format!("hilog > {}", shell_quote(remote_path));
    };
    format!(
        "hilog | grep{} -- {} > {}",
        grep_flags(filter),
        shell_quote(&filter.pattern),
        shell_quote(remote_path)
    )
}

/// 设备端 grep 参数：regex=false 使用 -F 按字面量匹配，regex=true 使用 -E，
/// 两者都可用 -i 叠加忽略大小写；-- 之后始终按模式处理，前导连字符不当作选项。
fn grep_flags(filter: &LogFilter) -> String {
    let mut flags = String::new();
    if filter.ignore_case {
        flags.push_str(" -i");
    }
    flags.push_str(if filter.regex { " -E" } else { " -F" });
    flags
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::hdc::{
        CommandOutput, HdcRunner, MockProcessSpec, MockTerminateBehavior, ProcessSignal,
    };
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

    type ProcessSpecHandle = (
        MockProcessSpec,
        Arc<AtomicBool>,
        Arc<AtomicUsize>,
        Arc<AtomicUsize>,
        Arc<StdMutex<Vec<ProcessSignal>>>,
        Arc<AtomicUsize>,
    );

    fn process_spec_with_behavior(
        early_exit: bool,
        exit_code: i32,
        behavior: MockTerminateBehavior,
    ) -> ProcessSpecHandle {
        let terminated = Arc::new(AtomicBool::new(false));
        let terminations = Arc::new(AtomicUsize::new(0));
        let kills = Arc::new(AtomicUsize::new(0));
        let signals = Arc::new(StdMutex::new(Vec::new()));
        let waits = Arc::new(AtomicUsize::new(0));
        let spec = MockProcessSpec {
            early_exit,
            exit_code,
            behavior,
            terminated: terminated.clone(),
            terminations: terminations.clone(),
            kills: kills.clone(),
            signals: signals.clone(),
            waits: waits.clone(),
        };
        (spec, terminated, terminations, kills, signals, waits)
    }

    fn process_spec(
        early_exit: bool,
        exit_code: i32,
    ) -> (MockProcessSpec, Arc<AtomicBool>, Arc<AtomicUsize>) {
        let (spec, terminated, terminations, _, _, _) =
            process_spec_with_behavior(early_exit, exit_code, MockTerminateBehavior::ExitOnTerm);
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
        mock_driver_with_process_results(steps, specs.into_iter().map(Ok).collect()).await
    }

    async fn mock_driver_with_process_results(
        steps: Vec<HdcStep>,
        process_results: Vec<Result<MockProcessSpec>>,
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
        let specs = Arc::new(StdMutex::new(VecDeque::from(process_results)));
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
            handler_specs
                .lock()
                .unwrap()
                .pop_front()
                .expect("非预期长期 HDC 进程")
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
        let (spec, _terminated, _) = process_spec(true, 7);
        let (_driver, logger, pending, _calls, _paths) = mock_driver(steps, vec![spec]).await;

        assert!(matches!(
            logger.start_log(&local).await,
            Err(DriverError::HdcCommand { code: Some(7), .. })
        ));
        assert!(!logger.is_running().await.unwrap());
        logger.stop_log().await.unwrap();
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn filter_modes_are_passed_to_hilog_process() {
        for (pattern, ignore_case, regex, expected) in [
            (
                "UiTestKit",
                false,
                false,
                "hilog | grep -F -- 'UiTestKit' > '",
            ),
            ("uitest", true, false, "hilog | grep -i -F -- 'uitest' > '"),
            ("a.b", false, false, "hilog | grep -F -- 'a.b' > '"),
            ("^[0-9]+", false, true, "hilog | grep -E -- '^[0-9]+' > '"),
            (
                "-leading",
                false,
                false,
                "hilog | grep -F -- '-leading' > '",
            ),
            (
                "-leading",
                true,
                false,
                "hilog | grep -i -F -- '-leading' > '",
            ),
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
    async fn filter_regex_uses_device_grep_dialect_without_host_validation() {
        let temp = tempfile::tempdir().unwrap();
        let local = std::path::absolute(temp.path().join("regex.log")).unwrap();
        let mut steps = vec![shell("hilog -r", "")];
        steps.extend(stop_steps(&local));
        let (spec, _terminated, _) = process_spec(false, 0);
        let (_driver, logger, pending, process_calls, _paths) =
            mock_driver(steps, vec![spec]).await;
        logger.set_filter_string("[", false, true).await.unwrap();
        logger.start_log(&local).await.unwrap();
        let command = process_calls.lock().unwrap()[0].last().unwrap().clone();
        assert!(
            command.starts_with("hilog | grep -E -- '[' > '"),
            "{command}"
        );
        logger.stop_log().await.unwrap();
        assert!(pending.lock().unwrap().is_empty());
    }

    #[test]
    fn literal_filters_use_grep_fixed_strings() {
        let literal = LogFilter {
            pattern: "a.b".into(),
            ignore_case: false,
            regex: false,
        };
        // -F 是设备端 grep 的字面量模式，a.b 只会匹配 a.b 而不会匹配 acb。
        assert_eq!(grep_flags(&literal), " -F");
        assert_eq!(
            grep_flags(&LogFilter {
                ignore_case: true,
                ..literal.clone()
            }),
            " -i -F"
        );
        assert_eq!(
            grep_flags(&LogFilter {
                pattern: "^a.c$".into(),
                regex: true,
                ..literal.clone()
            }),
            " -E"
        );
        assert_eq!(
            grep_flags(&LogFilter {
                ignore_case: true,
                regex: true,
                ..literal
            }),
            " -i -E"
        );
    }

    #[cfg(unix)]
    #[test]
    fn device_filter_fixed_strings_treat_dots_literally() {
        use std::io::Write as _;
        use std::process::{Command, Stdio};

        let run = |input: &[u8]| {
            let mut child = Command::new("grep")
                .args(["-F", "-q", "--", "a.b"])
                .stdin(Stdio::piped())
                .spawn()
                .expect("系统 grep");
            {
                let mut stdin = child.stdin.take().expect("grep stdin");
                stdin.write_all(input).unwrap();
            }
            child.wait().expect("grep 退出").success()
        };

        // -F 按字面量匹配：a.b 不匹配 acb，只匹配 a.b 本身。
        assert!(!run(b"acb\n"));
        assert!(run(b"a.b\n"));
    }

    #[tokio::test]
    async fn check_reads_snapshot_opened_before_other_handle_restarts_capture() {
        let temp = tempfile::tempdir().unwrap();
        let local = std::path::absolute(temp.path().join("snapshot.log")).unwrap();
        let mut steps = vec![shell("hilog -r", "")];
        steps.extend(stop_steps(&local));
        steps.push(shell("hilog -r", ""));
        steps.extend(stop_steps(&local));
        let (spec1, _terminated1, _) = process_spec(false, 0);
        let (spec2, _terminated2, _) = process_spec(false, 0);
        let (_driver, logger, pending, _calls, _paths) =
            mock_driver(steps, vec![spec1, spec2]).await;
        logger.start_log(&local).await.unwrap();
        tokio::fs::write(&local, b"hit\nhit\n").await.unwrap();

        // 检查在同一状态锁内停止抓取并打开文件。
        let mut file = logger.stop_and_open_log().await.unwrap();
        // 另一个句柄随后重新启动抓取，写入新内容。
        let other = DeviceLogger {
            hdc: logger.hdc.clone(),
            shared: logger.shared.clone(),
        };
        other.start_log(&local).await.unwrap();
        tokio::fs::write(&local, b"miss\n").await.unwrap();

        let mut text = String::new();
        tokio::io::AsyncReadExt::read_to_string(&mut file, &mut text)
            .await
            .unwrap();
        assert_eq!(text, "hit\nhit\n");
        other.stop_log().await.unwrap();
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn check_methods_use_exact_python_count_semantics() {
        let temp = tempfile::tempdir().unwrap();
        let local = std::path::absolute(temp.path().join("check.log")).unwrap();
        tokio::fs::write(&local, b"  hit  \n\thit\t\nother\n")
            .await
            .unwrap();
        let (_driver, logger, pending, _calls, _paths) = mock_driver(Vec::new(), Vec::new()).await;
        logger.shared.state.lock().await.local_path = Some(local.clone());

        assert!(logger.check_log("hit", false, 2).await.unwrap());
        assert!(logger.check_log("hit", false, 1).await.unwrap());
        assert!(!logger.check_log("hit", false, 3).await.unwrap());
        assert!(
            !logger
                .check_not_exist_keyword("hit", false, 2)
                .await
                .unwrap()
        );
        assert!(
            !logger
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
        assert!(
            logger
                .check_not_exist_keyword("hit", false, 3)
                .await
                .unwrap()
        );
        assert!(logger.check_log("^hit$", true, 1).await.unwrap());
        assert!(pending.lock().unwrap().is_empty());

        tokio::fs::write(&local, b"\xffhit\nhit\xfe\n")
            .await
            .unwrap();
        assert!(logger.check_log("hit", false, 2).await.unwrap());

        tokio::fs::write(&local, b"").await.unwrap();
        assert!(!logger.check_log("hit", false, 0).await.unwrap());
        assert!(
            logger
                .check_not_exist_keyword("hit", false, 0)
                .await
                .unwrap()
        );

        logger.shared.state.lock().await.local_path = Some(temp.path().join("missing.log"));
        assert!(matches!(
            logger.check_log("hit", false, 0).await,
            Err(DriverError::Io(_))
        ));
        logger.shared.state.lock().await.local_path = None;
        assert!(matches!(
            logger.check_not_exist_keyword("hit", false, 1).await,
            Err(DriverError::Io(_))
        ));
    }

    #[tokio::test]
    async fn invalid_regex_stops_capture_before_reporting_error() {
        let temp = tempfile::tempdir().unwrap();
        let local = std::path::absolute(temp.path().join("invalid-regex.log")).unwrap();
        let mut steps = vec![shell("hilog -r", "")];
        steps.extend(stop_steps(&local));
        let (spec, terminated, _) = process_spec(false, 0);
        let (_driver, logger, pending, _calls, _paths) = mock_driver(steps, vec![spec]).await;
        logger.start_log(&local).await.unwrap();
        tokio::fs::write(&local, b"hit\n").await.unwrap();
        assert!(logger.is_running().await.unwrap());

        // 正则非法也要先停止抓取：检查不会留下仍在运行的抓取任务。
        assert!(matches!(
            logger.check_log("[", true, 1).await,
            Err(DriverError::InvalidArgument(_))
        ));
        assert!(!logger.is_running().await.unwrap());
        assert!(terminated.load(Ordering::Acquire));
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn check_log_reports_stop_failure_before_invalid_regex_error() {
        let temp = tempfile::tempdir().unwrap();
        let local = std::path::absolute(temp.path().join("stop-fail-regex.log")).unwrap();
        let mut failed_recv = file_recv("<remote>", &local);
        failed_recv.result = Err(DriverError::HdcCommand {
            code: Some(1),
            message: "receive failed".into(),
        });
        let steps = vec![
            shell("hilog -r", ""),
            shell("killall hilog", ""),
            failed_recv,
        ];
        let (spec, _terminated, _) = process_spec(false, 0);
        let (_driver, logger, pending, _calls, _paths) = mock_driver(steps, vec![spec]).await;
        logger.start_log(&local).await.unwrap();

        // 停止抓取失败时优先返回清理错误，不因正则非法而先报参数错误。
        assert!(matches!(
            logger.check_log("[", true, 1).await,
            Err(DriverError::HdcCommand { .. })
        ));
        assert!(pending.lock().unwrap().is_empty());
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
    async fn receive_failure_keeps_remote_file_for_retry() {
        let temp = tempfile::tempdir().unwrap();
        let local = std::path::absolute(temp.path().join("receive-retry.log")).unwrap();
        let mut failed_recv = file_recv("<remote>", &local);
        failed_recv.result = Err(DriverError::HdcCommand {
            code: Some(1),
            message: "receive failed".into(),
        });
        let steps = vec![
            shell("hilog -r", ""),
            shell("killall hilog", ""),
            failed_recv,
            shell("killall hilog", ""),
            file_recv("<remote>", &local),
            shell("rm -f '<remote>'", ""),
        ];
        let (spec, _terminated, _) = process_spec(false, 0);
        let (_driver, logger, pending, _calls, _paths) = mock_driver(steps, vec![spec]).await;

        logger.start_log(&local).await.unwrap();
        assert!(matches!(
            logger.stop_log().await,
            Err(DriverError::HdcCommand { .. })
        ));
        assert!(logger.shared.state.lock().await.remote_path.is_some());
        logger.stop_log().await.unwrap();
        assert!(logger.shared.state.lock().await.remote_path.is_none());
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn remove_failure_keeps_remote_file_for_retry() {
        let temp = tempfile::tempdir().unwrap();
        let local = std::path::absolute(temp.path().join("remove-retry.log")).unwrap();
        let steps = vec![
            shell("hilog -r", ""),
            shell("killall hilog", ""),
            file_recv("<remote>", &local),
            HdcStep {
                arguments: vec!["shell".into(), "rm -f '<remote>'".into()],
                result: Err(DriverError::HdcCommand {
                    code: Some(1),
                    message: "remove failed".into(),
                }),
            },
            shell("killall hilog", ""),
            file_recv("<remote>", &local),
            shell("rm -f '<remote>'", ""),
        ];
        let (spec, _terminated, _) = process_spec(false, 0);
        let (_driver, logger, pending, _calls, _paths) = mock_driver(steps, vec![spec]).await;

        logger.start_log(&local).await.unwrap();
        assert!(matches!(
            logger.stop_log().await,
            Err(DriverError::HdcCommand { .. })
        ));
        assert!(logger.shared.state.lock().await.remote_path.is_some());
        logger.stop_log().await.unwrap();
        assert!(logger.shared.state.lock().await.remote_path.is_none());
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn terminate_failure_skips_transfer_but_still_kills_and_restores() {
        let temp = tempfile::tempdir().unwrap();
        let local = std::path::absolute(temp.path().join("term-fail.log")).unwrap();
        let steps = vec![
            shell("hilog -r", ""),
            shell("killall hilog", ""),
            shell("hilog -w start", ""),
        ];
        let (spec, _terminated, _terminations, _kills, _signals, _waits) =
            process_spec_with_behavior(false, 0, MockTerminateBehavior::FailTermAndForceKill);
        let (_driver, logger, pending, _calls, _paths) = mock_driver(steps, vec![spec]).await;
        logger
            .set_log_restore_commands(&["hilog -w start".into()], true, Duration::from_secs(1))
            .await;

        logger.start_log(&local).await.unwrap();
        assert!(matches!(
            logger.stop_log().await,
            Err(DriverError::HdcSpawn(_))
        ));
        assert!(logger.shared.state.lock().await.process.is_some());
        assert!(logger.shared.state.lock().await.remote_path.is_some());
        assert!(!logger.shared.state.lock().await.restore_pending);
        assert!(logger.is_running().await.unwrap());
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn killall_failure_is_returned_after_successful_transfer_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        let local = std::path::absolute(temp.path().join("killall-fail.log")).unwrap();
        let steps = vec![
            shell("hilog -r", ""),
            HdcStep {
                arguments: vec!["shell".into(), "killall hilog".into()],
                result: Err(DriverError::HdcCommand {
                    code: Some(1),
                    message: "killall failed".into(),
                }),
            },
            file_recv("<remote>", &local),
            shell("rm -f '<remote>'", ""),
        ];
        let (spec, _terminated, _) = process_spec(false, 0);
        let (_driver, logger, pending, _calls, _paths) = mock_driver(steps, vec![spec]).await;

        logger.start_log(&local).await.unwrap();
        assert!(matches!(
            logger.stop_log().await,
            Err(DriverError::HdcCommand { .. })
        ));
        assert!(logger.shared.state.lock().await.remote_path.is_none());
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn setup_failure_runs_restore_without_starting_hilog() {
        let temp = tempfile::tempdir().unwrap();
        let local = std::path::absolute(temp.path().join("setup-fail.log")).unwrap();
        let steps = vec![
            HdcStep {
                arguments: vec!["shell".into(), "hilog -b D".into()],
                result: Err(DriverError::HdcCommand {
                    code: Some(1),
                    message: "setup failed".into(),
                }),
            },
            shell("hilog -w start", ""),
        ];
        let (_driver, logger, pending, _calls, _paths) = mock_driver(steps, Vec::new()).await;
        logger
            .set_log_setup_commands(&["hilog -b D".into()], true, Duration::from_secs(1))
            .await;
        logger
            .set_log_restore_commands(&["hilog -w start".into()], true, Duration::from_secs(1))
            .await;

        assert!(matches!(
            logger.start_log(&local).await,
            Err(DriverError::HdcCommand { .. })
        ));
        assert!(logger.shared.state.lock().await.process.is_none());
        assert!(logger.shared.state.lock().await.remote_path.is_none());
        assert!(!logger.shared.state.lock().await.restore_pending);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn hilog_reset_failure_runs_restore() {
        let temp = tempfile::tempdir().unwrap();
        let local = std::path::absolute(temp.path().join("reset-fail.log")).unwrap();
        let steps = vec![
            HdcStep {
                arguments: vec!["shell".into(), "hilog -r".into()],
                result: Err(DriverError::HdcCommand {
                    code: Some(1),
                    message: "reset failed".into(),
                }),
            },
            shell("hilog -w start", ""),
        ];
        let (_driver, logger, pending, _calls, _paths) = mock_driver(steps, Vec::new()).await;
        logger
            .set_log_restore_commands(&["hilog -w start".into()], true, Duration::from_secs(1))
            .await;

        assert!(matches!(
            logger.start_log(&local).await,
            Err(DriverError::HdcCommand { .. })
        ));
        assert!(logger.shared.state.lock().await.process.is_none());
        assert!(logger.shared.state.lock().await.remote_path.is_none());
        assert!(!logger.shared.state.lock().await.restore_pending);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn spawn_failure_runs_restore_and_leaves_no_remote_path() {
        let temp = tempfile::tempdir().unwrap();
        let local = std::path::absolute(temp.path().join("spawn-fail.log")).unwrap();
        let steps = vec![shell("hilog -r", ""), shell("hilog -w start", "")];
        let (_driver, logger, pending, _calls, _paths) = mock_driver_with_process_results(
            steps,
            vec![Err(DriverError::HdcSpawn(std::io::Error::other(
                "spawn failed",
            )))],
        )
        .await;
        logger
            .set_log_restore_commands(&["hilog -w start".into()], true, Duration::from_secs(1))
            .await;

        assert!(matches!(
            logger.start_log(&local).await,
            Err(DriverError::HdcSpawn(_))
        ));
        assert!(logger.shared.state.lock().await.process.is_none());
        assert!(logger.shared.state.lock().await.remote_path.is_none());
        assert!(!logger.shared.state.lock().await.restore_pending);
        assert_eq!(logger.get_log_file_path().await, Some(local));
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
    async fn dropping_all_logger_handles_keeps_capture_for_close_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        let local = std::path::absolute(temp.path().join("drop.log")).unwrap();
        let mut steps = vec![shell("hilog -r", "")];
        steps.extend(stop_steps(&local));
        steps.push(shell("hilog -w start", ""));
        let (spec, terminated, terminations) = process_spec(false, 0);
        let (driver, handle, pending, _calls, _paths) = mock_driver(steps, vec![spec]).await;
        handle
            .set_log_restore_commands(&["hilog -w start".into()], true, Duration::from_secs(1))
            .await;

        handle.start_log(&local).await.unwrap();
        drop(handle);

        // 句柄释放后抓取仍在运行，设备临时路径与 restore 由 Driver 保留。
        assert!(driver.device_logger().is_running().await.unwrap());
        assert_eq!(terminations.load(Ordering::Relaxed), 0);

        driver.close().await.unwrap();
        assert!(terminated.load(Ordering::Acquire));
        assert!(pending.lock().unwrap().is_empty());
        let logger = driver.device_logger();
        assert!(!logger.is_running().await.unwrap());
        assert_eq!(logger.get_log_file_path().await, Some(local.clone()));
        assert!(matches!(
            logger.start_log(&local).await,
            Err(DriverError::DriverClosed)
        ));
    }

    #[tokio::test]
    async fn cannot_start_capture_after_close_and_repeat_close_is_safe() {
        let temp = tempfile::tempdir().unwrap();
        let local = std::path::absolute(temp.path().join("closed.log")).unwrap();
        let (driver, logger, pending, _calls, _paths) = mock_driver(Vec::new(), Vec::new()).await;

        driver.close().await.unwrap();
        assert!(matches!(
            logger.start_log(&local).await,
            Err(DriverError::DriverClosed)
        ));
        driver.close().await.unwrap();
        assert!(pending.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn close_waits_for_inflight_start_before_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        let local = std::path::absolute(temp.path().join("wait.log")).unwrap();
        let mut steps = vec![shell("hilog -r", "")];
        steps.extend(stop_steps(&local));
        let (spec, terminated, _) = process_spec(false, 0);
        let (driver, logger, pending, _calls, _paths) = mock_driver(steps, vec![spec]).await;
        logger.start_log(&local).await.unwrap();
        // 模拟另一个 start_log 正持有门闩执行：close 必须先等待它结束。
        let gate = logger.shared.gate.lock().await;
        let closing = driver.clone();
        let task = tokio::spawn(async move { closing.close().await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!task.is_finished());
        assert!(!terminated.load(Ordering::Acquire));
        drop(gate);
        task.await.unwrap().unwrap();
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
