//! HDC 进程封装：配置、进程执行核心与设备/传输/端口转发命令。
//!
//! [`HdcConfig`] 定义路径、服务地址及分类超时，内部执行器通过参数数组启动进程，
//! 完成超时控制、失败标记检查和设备标识脱敏，返回 [`CommandOutput`]。
//! 子模块分别负责命令构造和输出解析，Driver 复用已绑定目标设备的执行器。

mod commands;
mod parse;

use crate::types::DeviceSerial;
use crate::{DriverError, Result};
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Child;
use tokio::process::Command;
use tokio::time::timeout;
use tracing::{debug, warn};

/// HDC 进程配置。
///
/// 路径优先级：显式设置 → `HDC_PATH` → `PATH`；发现或连接时固定为绝对路径。
/// 服务地址优先使用显式设置，否则读取成对的 `HDC_SERVER_HOST` / `HDC_SERVER_PORT`。
/// 只设置一个服务环境变量时交由 HDC 自身解释，全部未设置时使用默认服务。
///
/// 配置本身只保存设置；路径解析、环境变量读取和 HDC 进程创建发生在设备发现或连接时。
/// Builder 方法消费并返回 `Self`，不会执行 I/O。
///
/// ```
/// use hm_driver_rs::HdcConfig;
///
/// let config = HdcConfig::default()
///     .with_path("hdc")
///     .with_server("127.0.0.1", 8710);
/// assert_eq!(config.path().unwrap().to_string_lossy(), "hdc");
/// assert_eq!(config.server(), Some(("127.0.0.1", 8710)));
/// ```
#[derive(Clone, Debug)]
pub struct HdcConfig {
    pub(crate) path: Option<PathBuf>,
    pub(crate) server: Option<(String, u16)>,
    /// 单次普通 HDC 命令的超时时间，默认 10 秒。
    pub command_timeout: Duration,
    /// 单次文件传输及应用安装/卸载的超时时间，默认 60 秒。
    pub transfer_timeout: Duration,
    /// singleness daemon 启动命令及启动检查的超时时间，默认 10 秒。
    pub agent_timeout: Duration,
}

impl Default for HdcConfig {
    /// 返回 HdcConfig 默认值：普通命令 10 秒、传输 60 秒、Agent 10 秒，不设置路径或服务地址。
    fn default() -> Self {
        Self {
            path: None,
            server: None,
            command_timeout: Duration::from_secs(10),
            transfer_timeout: Duration::from_secs(60),
            agent_timeout: Duration::from_secs(10),
        }
    }
}

impl HdcConfig {
    /// 设置 HDC 可执行文件路径。
    ///
    /// 返回更新后的配置；此处不检查路径存在性，也不启动进程。
    pub fn with_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.path = Some(path.into());
        self
    }

    /// 设置 HDC server 地址。
    ///
    /// 返回更新后的配置；此处不执行网络连接。发现或连接时验证地址和端口，
    /// 主机名须非空，端口须大于零，非法值返回 [`DriverError::InvalidIdentifier`]。
    pub fn with_server(mut self, host: impl Into<String>, port: u16) -> Self {
        self.server = Some((host.into(), port));
        self
    }

    /// 读取显式配置的 HDC 路径；未设置时为 `None`。
    ///
    /// 环境变量和 `PATH` 在设备发现/连接时解析，不写回本配置。
    pub fn path(&self) -> Option<&std::path::Path> {
        self.path.as_deref()
    }

    /// 读取显式配置的 HDC 服务地址；未设置时为 `None`。
    ///
    /// `HDC_SERVER_HOST` / `HDC_SERVER_PORT` 在设备发现/连接时解析。
    pub fn server(&self) -> Option<(&str, u16)> {
        self.server
            .as_ref()
            .map(|(host, port)| (host.as_str(), *port))
    }
}

/// HDC 命令的成功输出。
///
/// 标准输出和错误输出按 UTF-8 有损解码，并将当前设备序列号替换为脱敏值。
/// 非零退出码或识别到 HDC 失败标记时，命令入口返回 [`DriverError::HdcCommand`]。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandOutput {
    /// 命令的标准输出。
    pub stdout: String,
    /// 命令的错误输出。
    pub stderr: String,
    /// 命令的退出状态码。
    pub status: i32,
}

/// 探测类命令的原始结果。
///
/// 与 [`CommandOutput`] 的区别是不按退出码或失败文本提前转成错误：调用方自行决定
/// 「命令失败」「输出含失败词」还是「内容有效」，用于存在性查询等需要完整诊断的场景。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProbeOutput {
    /// 进程退出码；Windows 与信号终止时可能为 `None`。
    pub(crate) code: Option<i32>,
    /// 命令的标准输出。
    pub(crate) stdout: String,
    /// 命令的错误输出。
    pub(crate) stderr: String,
}

impl ProbeOutput {
    /// 退出码是否为 0。
    pub(crate) fn succeeded(&self) -> bool {
        self.code == Some(0)
    }

    /// 按本次退出码构造 HDC 命令错误，诊断文本保留 stdout 与 stderr。
    pub(crate) fn command_error(&self) -> DriverError {
        DriverError::HdcCommand {
            code: self.code,
            message: command_failure_message(&self.stdout, &self.stderr),
        }
    }
}

/// 分类前的执行结果。
struct ExecutedOutput {
    output: CommandOutput,
    success: bool,
    code: Option<i32>,
}

#[derive(Clone)]
pub(crate) struct HdcRunner {
    inner: Arc<HdcRunnerInner>,
}

struct HdcRunnerInner {
    executable: PathBuf,
    server: Option<(String, u16)>,
    serial: Option<DeviceSerial>,
    config: HdcConfig,
    #[cfg(test)]
    handler: Option<Arc<TestHandler>>,
    #[cfg(test)]
    async_handler: Option<Arc<AsyncTestHandler>>,
    #[cfg(test)]
    process_handler: Option<Arc<TestProcessHandler>>,
}

#[cfg(test)]
type TestHandler = dyn Fn(&[std::ffi::OsString]) -> Result<CommandOutput> + Send + Sync;

#[cfg(test)]
type AsyncTestHandler = dyn Fn(
        Vec<OsString>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<CommandOutput>> + Send>>
    + Send
    + Sync;

#[cfg(test)]
type TestProcessHandler = dyn Fn(&[OsString]) -> Result<MockProcessSpec> + Send + Sync;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProcessSignal {
    Term,
    Kill,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MockTerminateBehavior {
    ExitOnTerm,
    TimeoutOnTerm,
    FailTerm,
    FailTermAndForceKill,
}

#[cfg(test)]
pub(crate) struct MockProcessSpec {
    pub(crate) early_exit: bool,
    pub(crate) exit_code: i32,
    pub(crate) behavior: MockTerminateBehavior,
    pub(crate) terminated: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) terminations: Arc<std::sync::atomic::AtomicUsize>,
    pub(crate) kills: Arc<std::sync::atomic::AtomicUsize>,
    pub(crate) signals: Arc<std::sync::Mutex<Vec<ProcessSignal>>>,
    pub(crate) waits: Arc<std::sync::atomic::AtomicUsize>,
}

pub(crate) trait LongProcessBackend: Send {
    /// 非阻塞查询子进程退出码；尚未退出返回 None，底层错误原样返回。
    fn try_wait(&mut self) -> std::io::Result<Option<i32>>;
    /// 向子进程或进程组发送指定信号；返回 I/O 结果，平台语义由实现决定。
    fn signal(&mut self, signal: ProcessSignal) -> std::io::Result<()>;
    /// 请求底层立即强制终止子进程；返回 I/O 结果。
    fn force_kill(&mut self) -> std::io::Result<()>;
    /// 返回等待子进程退出的 Future，输出退出码或 I/O 错误。
    fn wait(
        &mut self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<i32>> + Send + '_>>;
    /// 进程组内是否仍有存活成员；不支持进程组语义的平台返回 false。
    fn group_alive(&mut self) -> std::io::Result<bool>;
}

pub(crate) struct LongHdcProcess {
    inner: Box<dyn LongProcessBackend>,
    killed: bool,
}

impl LongHdcProcess {
    /// 非阻塞查询组长退出码，并在组长退出且进程组消失时标记已清理；错误返回 I/O。
    pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<i32>> {
        let status = self.inner.try_wait()?;
        // 组长退出不等于进程组消失：组内仍有存活成员时不能标记为已清理。
        if status.is_some() && !self.inner.group_alive()? {
            self.killed = true;
        }
        Ok(status)
    }

    /// 以默认 10 秒上限终止进程组，先 TERM 后按需 KILL；返回 I/O 结果。
    pub(crate) async fn terminate(&mut self) -> std::io::Result<()> {
        self.terminate_with_timeout(Duration::from_secs(10)).await
    }

    /// 在 timeout_limit 内逐级终止进程组，超时升级 KILL 并在必要时直接 force_kill；保留清理状态供重试。
    pub(crate) async fn terminate_with_timeout(
        &mut self,
        timeout_limit: Duration,
    ) -> std::io::Result<()> {
        if self.killed {
            return Ok(());
        }
        // 组长已退出但进程组仍有成员时不能直接返回成功，需要继续清理。
        if self.inner.try_wait()?.is_some() && !self.inner.group_alive()? {
            self.killed = true;
            return Ok(());
        }
        if let Err(error) = self.inner.signal(ProcessSignal::Term) {
            return self.fallback_after_error(error);
        }
        match self.wait_group_gone(timeout_limit).await {
            Ok(true) => {
                self.killed = true;
                return Ok(());
            }
            Ok(false) => {}
            Err(error) => return self.fallback_after_error(error),
        }
        if let Err(error) = self.inner.signal(ProcessSignal::Kill) {
            return self.fallback_after_error(error);
        }
        match self.wait_group_gone(timeout_limit).await {
            Ok(true) => {
                self.killed = true;
                Ok(())
            }
            Ok(false) => match self.inner.force_kill() {
                Ok(()) => {
                    self.killed = true;
                    Ok(())
                }
                Err(error) => Err(std::io::Error::new(
                    error.kind(),
                    format!("终止进程超时且直接强制终止失败：{error}"),
                )),
            },
            Err(error) => self.fallback_after_error(error),
        }
    }

    /// 等待组长退出；组长退出后继续等待进程组消失，直到超时。
    ///
    /// 返回 true 表示组长已退出且进程组不再有存活成员，false 表示等待超时。
    async fn wait_group_gone(&mut self, timeout_limit: Duration) -> std::io::Result<bool> {
        let deadline = tokio::time::Instant::now() + timeout_limit;
        match timeout(timeout_limit, self.inner.wait()).await {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => return Err(error),
            Err(_) => return Ok(false),
        }
        while self.inner.group_alive()? {
            if tokio::time::Instant::now() >= deadline {
                return Ok(false);
            }
            tokio::time::sleep(GROUP_POLL_INTERVAL).await;
        }
        Ok(true)
    }

    /// 在信号或等待失败时尝试 force_kill；成功标记已清理，失败返回原始错误。
    fn fallback_after_error(&mut self, original: std::io::Error) -> std::io::Result<()> {
        match self.inner.force_kill() {
            Ok(()) => {
                self.killed = true;
                Ok(())
            }
            Err(_) => Err(original),
        }
    }

    /// 立即发送 KILL，失败时回退 force_kill；已清理时幂等成功。
    pub(crate) fn kill_now(&mut self) -> std::io::Result<()> {
        if self.killed {
            return Ok(());
        }
        match self.inner.signal(ProcessSignal::Kill) {
            Ok(()) => {
                self.killed = true;
                Ok(())
            }
            Err(_) => {
                self.inner.force_kill()?;
                self.killed = true;
                Ok(())
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn mock(spec: MockProcessSpec) -> Self {
        Self {
            inner: Box::new(MockLongProcess {
                early_exit: spec.early_exit,
                exit_code: spec.exit_code,
                behavior: spec.behavior,
                terminated: spec.terminated,
                terminations: spec.terminations,
                kills: spec.kills,
                signals: spec.signals,
                waits: spec.waits,
            }),
            killed: false,
        }
    }
}

impl Drop for LongHdcProcess {
    /// 在仍未清理时同步执行 kill_now，避免遗留 HDC 子进程。
    fn drop(&mut self) {
        if !self.killed {
            let _ = self.kill_now();
        }
    }
}

// Windows 的 test 构建只使用 Mock 后端，真实进程组测试仅在 unix 下存在。
#[cfg_attr(all(test, not(unix)), allow(dead_code))]
struct TokioLongProcess {
    child: Child,
    pid: u32,
}

impl LongProcessBackend for TokioLongProcess {
    /// 调用 Tokio 子进程 try_wait 并把状态码转为 i32，信号终止时使用 -1。
    fn try_wait(&mut self) -> std::io::Result<Option<i32>> {
        self.child
            .try_wait()
            .map(|status| status.map(|status| status.code().unwrap_or(-1)))
    }

    /// 按平台发送 TERM/KILL 或结束 Windows 进程树；组已消失时视为成功，失败返回 I/O。
    fn signal(&mut self, signal: ProcessSignal) -> std::io::Result<()> {
        #[cfg(windows)]
        {
            // Windows 用 taskkill /T 结束整棵进程树；组长已退出时无需再处理。
            if self.child.try_wait()?.is_some() {
                return Ok(());
            }
            let pid = self.pid;
            let _ = signal;
            let status = std::process::Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .status()?;
            if status.success() {
                Ok(())
            } else {
                Err(std::io::Error::other("taskkill 进程树失败"))
            }
        }
        #[cfg(unix)]
        {
            // 组长退出后进程组仍可能留有后代，必须继续向整个进程组发信号；
            // 只有组内已无存活成员时才提前返回成功。
            let pid = self.pid;
            if !process_group_alive(pid) {
                return Ok(());
            }
            let signal_name = match signal {
                ProcessSignal::Term => "TERM",
                ProcessSignal::Kill => "KILL",
            };
            let status = std::process::Command::new("kill")
                .arg(format!("-{signal_name}"))
                .arg("--")
                .arg(format!("-{pid}"))
                .status()?;
            // 检查组消失时组的最后一名成员可能已经退出，此时发送失败等同清理完成。
            if status.success() || !process_group_alive(pid) {
                Ok(())
            } else {
                Err(std::io::Error::other(format!(
                    "向进程组发送 {signal_name} 失败"
                )))
            }
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = signal;
            self.child.start_kill()
        }
    }

    /// 调用 Tokio start_kill 请求强制终止子进程，返回 I/O 结果。
    fn force_kill(&mut self) -> std::io::Result<()> {
        self.child.start_kill()
    }

    /// 返回等待 Tokio 子进程的 Future 并输出退出码，信号终止时使用 -1。
    fn wait(
        &mut self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<i32>> + Send + '_>>
    {
        Box::pin(async move {
            let status = self.child.wait().await?;
            Ok(status.code().unwrap_or(-1))
        })
    }

    /// Unix 查询进程组是否存活，其他平台返回 false；查询失败返回 I/O。
    fn group_alive(&mut self) -> std::io::Result<bool> {
        #[cfg(unix)]
        {
            Ok(process_group_alive(self.pid))
        }
        #[cfg(not(unix))]
        {
            // Windows 使用 taskkill /T /F 结束整棵进程树，无需单独检查组。
            Ok(false)
        }
    }
}

/// 判断指定进程组是否仍有存活成员。
#[cfg(unix)]
fn process_group_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .arg("-0")
        .arg("--")
        .arg(format!("-{pid}"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(test)]
struct MockLongProcess {
    early_exit: bool,
    exit_code: i32,
    behavior: MockTerminateBehavior,
    terminated: Arc<std::sync::atomic::AtomicBool>,
    terminations: Arc<std::sync::atomic::AtomicUsize>,
    kills: Arc<std::sync::atomic::AtomicUsize>,
    signals: Arc<std::sync::Mutex<Vec<ProcessSignal>>>,
    waits: Arc<std::sync::atomic::AtomicUsize>,
}

#[cfg(test)]
impl LongProcessBackend for MockLongProcess {
    fn try_wait(&mut self) -> std::io::Result<Option<i32>> {
        if self.early_exit || self.terminated.load(std::sync::atomic::Ordering::Acquire) {
            Ok(Some(self.exit_code))
        } else {
            Ok(None)
        }
    }

    fn signal(&mut self, signal: ProcessSignal) -> std::io::Result<()> {
        self.signals.lock().unwrap().push(match signal {
            ProcessSignal::Term => ProcessSignal::Term,
            ProcessSignal::Kill => ProcessSignal::Kill,
        });
        match signal {
            ProcessSignal::Term => {
                self.terminations
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                match self.behavior {
                    MockTerminateBehavior::FailTerm
                    | MockTerminateBehavior::FailTermAndForceKill => {
                        Err(std::io::Error::other("mock TERM failed"))
                    }
                    MockTerminateBehavior::ExitOnTerm => {
                        self.terminated
                            .store(true, std::sync::atomic::Ordering::Release);
                        Ok(())
                    }
                    MockTerminateBehavior::TimeoutOnTerm => Ok(()),
                }
            }
            ProcessSignal::Kill => {
                self.kills
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.terminated
                    .store(true, std::sync::atomic::Ordering::Release);
                Ok(())
            }
        }
    }

    fn force_kill(&mut self) -> std::io::Result<()> {
        if self.behavior == MockTerminateBehavior::FailTermAndForceKill {
            return Err(std::io::Error::other("mock force kill failed"));
        }
        self.kills
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.terminated
            .store(true, std::sync::atomic::Ordering::Release);
        Ok(())
    }

    fn wait(
        &mut self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<i32>> + Send + '_>>
    {
        self.waits
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if self.terminated.load(std::sync::atomic::Ordering::Acquire) {
            Box::pin(async { Ok(self.exit_code) })
        } else {
            Box::pin(std::future::pending())
        }
    }

    fn group_alive(&mut self) -> std::io::Result<bool> {
        Ok(!self.early_exit && !self.terminated.load(std::sync::atomic::Ordering::Acquire))
    }
}

impl HdcRunner {
    #[cfg(test)]
    pub(crate) fn with_test_handler(
        handler: impl Fn(&[std::ffi::OsString]) -> Result<CommandOutput> + Send + Sync + 'static,
    ) -> Self {
        let mut runner = Self::new(
            HdcConfig::default()
                .with_path(std::env::current_exe().expect("测试程序路径"))
                .with_server("127.0.0.1", 8710),
        )
        .expect("测试 HDC runner");
        Arc::get_mut(&mut runner.inner).unwrap().handler = Some(Arc::new(handler));
        runner
    }

    /// 使用异步测试处理器，可让某条命令挂起后再被调用方取消。
    #[cfg(test)]
    pub(crate) fn with_test_async_handler(
        handler: impl Fn(
            Vec<OsString>,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<CommandOutput>> + Send>,
        > + Send
        + Sync
        + 'static,
    ) -> Self {
        let mut runner = Self::new(
            HdcConfig::default()
                .with_path(std::env::current_exe().expect("测试程序路径"))
                .with_server("127.0.0.1", 8710),
        )
        .expect("测试 HDC runner");
        Arc::get_mut(&mut runner.inner).unwrap().async_handler = Some(Arc::new(handler));
        runner
    }

    /// 解析 HDC 路径和服务地址并构造执行器；不启动进程，配置错误返回 HdcNotFound、InvalidHdcPath、Io 或 InvalidIdentifier。
    pub fn new(config: HdcConfig) -> Result<Self> {
        let executable = parse::resolve_hdc_path(config.path.as_deref())?;
        let server = match config.server.clone() {
            Some(server) => Some(parse::validate_server(server)?),
            None => parse::server_from_environment()?,
        };
        Ok(Self {
            inner: Arc::new(HdcRunnerInner {
                executable,
                server,
                serial: None,
                config,
                #[cfg(test)]
                handler: None,
                #[cfg(test)]
                async_handler: None,
                #[cfg(test)]
                process_handler: None,
            }),
        })
    }

    pub fn with_serial(&self, serial: DeviceSerial) -> Self {
        Self {
            inner: Arc::new(HdcRunnerInner {
                executable: self.inner.executable.clone(),
                server: self.inner.server.clone(),
                serial: Some(serial),
                config: self.inner.config.clone(),
                #[cfg(test)]
                handler: self.inner.handler.clone(),
                #[cfg(test)]
                async_handler: self.inner.async_handler.clone(),
                #[cfg(test)]
                process_handler: self.inner.process_handler.clone(),
            }),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_test_process_handler(
        mut self,
        handler: impl Fn(&[OsString]) -> Result<MockProcessSpec> + Send + Sync + 'static,
    ) -> Self {
        Arc::get_mut(&mut self.inner).unwrap().process_handler = Some(Arc::new(handler));
        self
    }

    /// 返回配置的 Agent 启动与检查超时，不执行 I/O。
    pub fn agent_timeout(&self) -> Duration {
        self.inner.config.agent_timeout
    }

    /// 按参数启动长期 HDC 进程并绑定服务器和设备；返回进程句柄，启动失败返回 HdcSpawn。
    pub(crate) fn spawn_long<I, S>(&self, arguments: I) -> Result<LongHdcProcess>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let arguments: Vec<OsString> = arguments
            .into_iter()
            .map(|argument| argument.as_ref().to_owned())
            .collect();
        #[cfg(test)]
        {
            let Some(handler) = &self.inner.process_handler else {
                return Err(DriverError::Unsupported(
                    "测试未配置长期 HDC 进程后端".into(),
                ));
            };
            let mut full_arguments = Vec::new();
            if let Some((host, port)) = &self.inner.server {
                full_arguments.push(OsString::from("-s"));
                full_arguments.push(OsString::from(format!("{host}:{port}")));
            }
            if let Some(serial) = &self.inner.serial {
                full_arguments.push(OsString::from("-t"));
                full_arguments.push(OsString::from(serial.expose_secret()));
            }
            full_arguments.extend(arguments);
            let spec = handler(&full_arguments)?;
            Ok(LongHdcProcess::mock(spec))
        }
        #[cfg(not(test))]
        {
            let mut command = Command::new(&self.inner.executable);
            command.kill_on_drop(true);
            command.stdin(Stdio::null());
            command.stdout(Stdio::null()).stderr(Stdio::null());
            if let Some((host, port)) = &self.inner.server {
                command.arg("-s").arg(format!("{host}:{port}"));
            }
            if let Some(serial) = &self.inner.serial {
                command.arg("-t").arg(serial.expose_secret());
            }
            command.args(&arguments);
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt as _;
                command.as_std_mut().process_group(0);
            }
            debug!(
                target: "hm_driver_rs::hdc",
                command = %describe_command(&self.inner.executable, &arguments, self.inner.serial.as_ref()),
                "启动长期 HDC 进程"
            );
            let child = command.spawn().map_err(DriverError::HdcSpawn)?;
            let pid = child.id().expect("已启动进程必须有 PID");
            Ok(LongHdcProcess {
                inner: Box::new(TokioLongProcess { child, pid }),
                killed: false,
            })
        }
    }

    /// 使用 duration 执行一次性 HDC 命令并按默认策略分类输出；返回脱敏 CommandOutput 或错误。
    async fn run<I, S>(&self, arguments: I, duration: Duration) -> Result<CommandOutput>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        self.run_with_stdout_prefix(arguments, duration, None).await
    }

    /// 执行命令并允许 data_prefix 后的 stdout 作为纯数据，不扫描其中的失败标记；其他错误仍返回。
    async fn run_with_stdout_prefix<I, S>(
        &self,
        arguments: I,
        duration: Duration,
        data_prefix: Option<&str>,
    ) -> Result<CommandOutput>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        self.run_with_policy(arguments, duration, data_prefix, true)
            .await
    }

    /// 执行命令后按 detect_markers、data_prefix、退出码和诊断分类结果；失败返回 HdcCommand。
    async fn run_with_policy<I, S>(
        &self,
        arguments: I,
        duration: Duration,
        data_prefix: Option<&str>,
        detect_markers: bool,
    ) -> Result<CommandOutput>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        let executed = self.execute(arguments, duration).await?;
        classify_output(
            executed.output,
            data_prefix,
            detect_markers,
            executed.success,
            executed.code,
        )
    }

    /// 执行命令并保留分类前的诊断信息：退出码、成功标志与已脱敏输出。
    async fn execute<I, S>(&self, arguments: I, duration: Duration) -> Result<ExecutedOutput>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        let arguments: Vec<OsString> = arguments
            .into_iter()
            .map(|argument| argument.as_ref().to_owned())
            .collect();
        #[cfg(test)]
        if let Some(handler) = &self.inner.async_handler {
            let output = handler(arguments).await?;
            let status = output.status;
            return Ok(ExecutedOutput {
                output,
                success: status == 0,
                code: Some(status),
            });
        }
        #[cfg(test)]
        if let Some(handler) = &self.inner.handler {
            let output = handler(&arguments)?;
            let status = output.status;
            return Ok(ExecutedOutput {
                output,
                success: status == 0,
                code: Some(status),
            });
        }
        let mut command = Command::new(&self.inner.executable);
        command.kill_on_drop(true);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        if let Some((host, port)) = &self.inner.server {
            command.arg("-s").arg(format!("{host}:{port}"));
        }
        if let Some(serial) = &self.inner.serial {
            command.arg("-t").arg(serial.expose_secret());
        }
        command.args(&arguments);
        debug!(
            target: "hm_driver_rs::hdc",
            command = %describe_command(&self.inner.executable, &arguments, self.inner.serial.as_ref()),
            "执行 HDC 命令"
        );
        let child = command.spawn().map_err(DriverError::HdcSpawn)?;
        let result = match timeout(duration, child.wait_with_output()).await {
            Ok(Ok(output)) => output,
            Ok(Err(error)) => return Err(DriverError::HdcSpawn(error)),
            Err(_) => {
                warn!(target: "hm_driver_rs::hdc", ?duration, "HDC 命令超时");
                return Err(DriverError::HdcTimeout { timeout: duration });
            }
        };
        let output = CommandOutput {
            stdout: self.redact(String::from_utf8_lossy(&result.stdout).into_owned()),
            stderr: self.redact(String::from_utf8_lossy(&result.stderr).into_owned()),
            status: result.status.code().unwrap_or_default(),
        };
        Ok(ExecutedOutput {
            output,
            success: result.status.success(),
            code: result.status.code(),
        })
    }

    /// 把输出中的当前设备序列号替换为 `<redacted>`，未绑定设备时原样返回。
    fn redact(&self, value: String) -> String {
        redact_serial(self.inner.serial.as_ref(), &value)
    }
}

/// 把文本中出现的设备序列号原文替换为脱敏占位符；未绑定序列号时原样返回。
pub(crate) fn redact_serial(serial: Option<&DeviceSerial>, value: &str) -> String {
    match serial {
        Some(serial) => value.replace(serial.expose_secret(), "<redacted>"),
        None => value.to_owned(),
    }
}

/// 按执行策略判定命令结果。
///
/// detect_markers 为 true 时，stdout（除已知数据前缀外）与 stderr 中的失败标记同样视为失败；
/// 查询类命令只尊重退出码，避免把回显内容中的 failed to install、app not found 等文本当作失败。
fn classify_output(
    output: CommandOutput,
    data_prefix: Option<&str>,
    detect_markers: bool,
    success: bool,
    code: Option<i32>,
) -> Result<CommandOutput> {
    let failed_marker = detect_markers
        && (contains_stdout_failure_marker(&output.stdout, data_prefix)
            || contains_failure_marker(&output.stderr));
    if !success || failed_marker {
        return Err(DriverError::HdcCommand {
            code,
            message: command_failure_message(&output.stdout, &output.stderr),
        });
    }
    Ok(output)
}

/// 生成可写入日志的命令行描述：设备序列号、-t 后的参数与文件路径一律脱敏。
///
/// 复用 DeviceSerial 的脱敏思路：命令行参数里出现序列号原文时替换为占位符，
/// 同时掩盖以 -t / --target 传入的目标标识，不依赖序列号是否已绑定。
/// 文件传输与安装的路径操作数替换为 `<path>`，日志不会写出主机或设备路径。
fn describe_command(
    executable: &std::path::Path,
    arguments: &[OsString],
    serial: Option<&DeviceSerial>,
) -> String {
    let mut parts = vec![executable.display().to_string()];
    let mut redact_next = false;
    for (index, argument) in arguments.iter().enumerate() {
        if redact_next {
            parts.push("<redacted>".into());
            redact_next = false;
            continue;
        }
        let text = argument.to_string_lossy().into_owned();
        if text == "-t" || text == "--target" {
            parts.push(text);
            redact_next = true;
            continue;
        }
        if is_path_operand(arguments, index) {
            parts.push("<path>".into());
            continue;
        }
        // 参数内部出现序列号原文时同样脱敏，例如透传给设备 shell 的命令文本。
        parts.push(redact_serial(serial, &text));
    }
    parts.join(" ")
}

/// 判断某个 HDC 参数是否为文件传输或安装的路径操作数。
///
/// 只识别驱动自己构造的命令形状：`file send|recv <local> <remote>` 与
/// `install [选项...] <包路径>`。其他子命令原样输出，避免误伤普通参数。
fn is_path_operand(arguments: &[OsString], index: usize) -> bool {
    match arguments.first().and_then(|argument| argument.to_str()) {
        Some("file") => {
            matches!(
                arguments.get(1).and_then(|argument| argument.to_str()),
                Some("send") | Some("recv")
            ) && index >= 2
        }
        Some("install") => index > 0 && index + 1 == arguments.len(),
        _ => false,
    }
}

/// 组长退出后轮询进程组是否消失的间隔。
const GROUP_POLL_INTERVAL: Duration = Duration::from_millis(20);

const MAX_ERROR_OUTPUT_CHARS: usize = 4_096;

/// 判断 stdout 是否含 HDC 失败标记；data_prefix 匹配后的用户数据不参与判断。
fn contains_stdout_failure_marker(value: &str, data_prefix: Option<&str>) -> bool {
    // 有明确数据前缀的回显之后是用户内容，不能将其中的 Error: 等文本当作命令失败。
    // HDC 非零退出码与 stderr 错误仍由运行器独立检查。
    !data_prefix.is_some_and(|prefix| value.starts_with(prefix)) && contains_failure_marker(value)
}

/// 按行识别 Error:、[Fail]、msg:error: 和 failed to install 等明确失败标记。
fn contains_failure_marker(value: &str) -> bool {
    value.lines().any(|line| {
        let line = line.trim_start().to_ascii_lowercase();
        line.starts_with("error:")
            || line.starts_with("[fail]")
            || line.contains("msg:error:")
            || line.contains("failed to install")
    })
}

/// 判断输出是否为一条明确的命令失败诊断（即使退出码为 0）。
///
/// 探测类查询可能在退出码为 0 时仍拿到设备侧错误：HDC 失败标记、设备离线、连接失败
/// 与权限拒绝。命中时调用方应保留 [`DriverError::HdcCommand`]，而不是把诊断当成有效
/// 结果或「目标不存在」。只应传入诊断文本（stderr 或纯错误回显），不要传入回显数据，
/// 路径类文本可能恰好包含同名单词。
pub(crate) fn contains_clear_hdc_failure(value: &str) -> bool {
    contains_failure_marker(value)
        || value.lines().any(|line| {
            let lower = line.trim().to_ascii_lowercase();
            lower.starts_with("failed:")
                || lower.contains("failed to ")
                || lower.contains("connect failed")
                || lower.contains("device offline")
                || lower.contains("no devices")
                || matches!(lower.as_str(), "permission denied" | "access denied")
                || lower.ends_with(": permission denied")
                || lower.ends_with(": access denied")
        })
}

/// 组合 stderr 与 stdout 诊断并限制最多 4096 字符，超出时追加截断标记；无输出返回默认消息。
fn command_failure_message(stdout: &str, stderr: &str) -> String {
    let mut sections = Vec::new();
    if !stderr.trim().is_empty() {
        sections.push(format!("stderr: {}", stderr.trim()));
    }
    if !stdout.trim().is_empty() {
        sections.push(format!("stdout: {}", stdout.trim()));
    }
    if sections.is_empty() {
        return "HDC 未返回错误文本".into();
    }
    let message = sections.join("; ");
    if message.chars().count() <= MAX_ERROR_OUTPUT_CHARS {
        message
    } else {
        let mut truncated: String = message.chars().take(MAX_ERROR_OUTPUT_CHARS).collect();
        truncated.push_str("...[truncated]");
        truncated
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_markers_match_prefixes_and_embedded_errors() {
        assert!(contains_failure_marker("Error: device offline"));
        assert!(contains_failure_marker("notice\n  [Fail] command"));
        assert!(!contains_failure_marker("payload contains error: as data"));
        assert!(contains_failure_marker(
            "[Info]App install path:x.app msg:error: failed to install bundle. code:9568448 error: verify app signature failed."
        ));
    }

    #[test]
    fn command_log_never_contains_device_serial() {
        let serial = DeviceSerial::new("SERIAL-9F2C");
        let arguments: Vec<OsString> = [
            "-s",
            "127.0.0.1:8710",
            "-t",
            "SERIAL-9F2C",
            "shell",
            "echo SERIAL-9F2C",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        let text = describe_command(std::path::Path::new("hdc"), &arguments, Some(&serial));
        assert!(!text.contains("SERIAL-9F2C"), "{text}");
        assert!(text.contains("-t <redacted>"), "{text}");
        assert!(text.contains("shell"), "{text}");

        let unbound: Vec<OsString> = ["-t", "UNBOUND", "shell", "param get x"]
            .into_iter()
            .map(OsString::from)
            .collect();
        let text = describe_command(std::path::Path::new("hdc"), &unbound, None);
        assert!(text.contains("-t <redacted>"), "{text}");
        assert!(!text.contains("UNBOUND"), "{text}");
    }

    #[test]
    fn command_log_hides_device_serial_and_transfer_paths() {
        let serial = DeviceSerial::new("SERIAL-9F2C");
        let arguments: Vec<OsString> = [
            "file",
            "send",
            "C:/Users/alice/SERIAL-9F2C/app.hap",
            "/data/local/tmp/SERIAL-9F2C/app.hap",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        let text = describe_command(std::path::Path::new("hdc"), &arguments, Some(&serial));
        assert_eq!(text, "hdc file send <path> <path>");

        let arguments: Vec<OsString> = ["install", "-r", "C:/Users/alice/test app.hap"]
            .into_iter()
            .map(OsString::from)
            .collect();
        let text = describe_command(std::path::Path::new("hdc"), &arguments, Some(&serial));
        assert_eq!(text, "hdc install -r <path>");

        // 其他子命令保留参数原文，只做序列号脱敏。
        let arguments: Vec<OsString> = ["shell", "echo SERIAL-9F2C"]
            .into_iter()
            .map(OsString::from)
            .collect();
        let text = describe_command(std::path::Path::new("hdc"), &arguments, Some(&serial));
        assert_eq!(text, "hdc shell echo <redacted>");
    }

    #[test]
    fn framed_text_does_not_treat_clipboard_content_as_command_errors() {
        let output = "Pasteboard text: first line\nError: copied log\n[Fail] copied log\n";
        assert!(contains_stdout_failure_marker(output, None));
        assert!(!contains_stdout_failure_marker(
            output,
            Some("Pasteboard text:")
        ));
        assert!(contains_stdout_failure_marker(
            "Error: testhelper unavailable",
            Some("Pasteboard text:")
        ));
        assert!(contains_failure_marker("Error: device offline"));
    }

    #[test]
    fn failure_output_is_preserved_and_bounded() {
        assert_eq!(
            command_failure_message("bad stdout", "bad stderr"),
            "stderr: bad stderr; stdout: bad stdout"
        );
        let message = command_failure_message(&"x".repeat(5_000), "");
        assert!(message.ends_with("...[truncated]"));
        assert!(message.chars().count() < 4_200);
    }

    /// 等待指定进程组消失，用于真实子进程测试。
    #[cfg(unix)]
    async fn wait_for_group_gone(pid: u32, limit: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + limit;
        while process_group_alive(pid) {
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(GROUP_POLL_INTERVAL).await;
        }
        true
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn real_process_group_is_terminated_after_leader_exits() {
        use std::os::unix::process::CommandExt as _;
        let mut command = tokio::process::Command::new("sh");
        // 组长与后代都忽略 TERM：只有对进程组升级到 KILL 才能清理。
        command
            .arg("-c")
            .arg("trap '' TERM; (trap '' TERM; sleep 30) & exit 0");
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command.as_std_mut().process_group(0);
        let child = command.spawn().expect("启动测试进程组");
        let pid = child.id().expect("测试进程必须有 PID");
        let mut process = LongHdcProcess {
            inner: Box::new(TokioLongProcess { child, pid }),
            killed: false,
        };

        let exited = tokio::time::timeout(Duration::from_secs(5), async {
            while process.try_wait().expect("查询测试组长状态").is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(exited.is_ok(), "测试组长应在时限内退出");
        assert!(process_group_alive(pid), "忽略 TERM 的后代应仍留在进程组中");
        assert!(!process.killed, "组长退出但进程组仍存活时不得标记为已清理");

        process
            .terminate_with_timeout(Duration::from_millis(200))
            .await
            .unwrap();
        assert!(
            wait_for_group_gone(pid, Duration::from_secs(5)).await,
            "终止后进程组应完全消失"
        );
        assert!(process.killed);
    }

    #[tokio::test]
    async fn long_process_escalates_term_to_kill_after_timeout() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex as StdMutex};

        let terminated = Arc::new(AtomicBool::new(false));
        let terminations = Arc::new(AtomicUsize::new(0));
        let kills = Arc::new(AtomicUsize::new(0));
        let signals = Arc::new(StdMutex::new(Vec::new()));
        let waits = Arc::new(AtomicUsize::new(0));
        let mut process = LongHdcProcess::mock(MockProcessSpec {
            early_exit: false,
            exit_code: 0,
            behavior: MockTerminateBehavior::TimeoutOnTerm,
            terminated: terminated.clone(),
            terminations: terminations.clone(),
            kills: kills.clone(),
            signals: signals.clone(),
            waits: waits.clone(),
        });

        process
            .terminate_with_timeout(Duration::from_millis(5))
            .await
            .unwrap();
        assert_eq!(
            *signals.lock().unwrap(),
            vec![ProcessSignal::Term, ProcessSignal::Kill]
        );
        assert_eq!(terminations.load(Ordering::Relaxed), 1);
        assert_eq!(kills.load(Ordering::Relaxed), 1);
        assert_eq!(waits.load(Ordering::Relaxed), 2);
        drop(process);
        assert_eq!(kills.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn long_process_term_failure_falls_back_to_force_kill() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex as StdMutex};

        let terminated = Arc::new(AtomicBool::new(false));
        let terminations = Arc::new(AtomicUsize::new(0));
        let kills = Arc::new(AtomicUsize::new(0));
        let signals = Arc::new(StdMutex::new(Vec::new()));
        let waits = Arc::new(AtomicUsize::new(0));
        let mut process = LongHdcProcess::mock(MockProcessSpec {
            early_exit: false,
            exit_code: 0,
            behavior: MockTerminateBehavior::FailTerm,
            terminated: terminated.clone(),
            terminations: terminations.clone(),
            kills: kills.clone(),
            signals: signals.clone(),
            waits: waits.clone(),
        });

        process
            .terminate_with_timeout(Duration::from_millis(5))
            .await
            .unwrap();
        assert_eq!(*signals.lock().unwrap(), vec![ProcessSignal::Term]);
        assert_eq!(terminations.load(Ordering::Relaxed), 1);
        assert_eq!(kills.load(Ordering::Relaxed), 1);
        assert_eq!(waits.load(Ordering::Relaxed), 0);
        assert!(terminated.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn cancelled_termination_is_followed_by_immediate_kill_on_drop() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex as StdMutex};

        let terminated = Arc::new(AtomicBool::new(false));
        let terminations = Arc::new(AtomicUsize::new(0));
        let kills = Arc::new(AtomicUsize::new(0));
        let signals = Arc::new(StdMutex::new(Vec::new()));
        let waits = Arc::new(AtomicUsize::new(0));
        let mut process = LongHdcProcess::mock(MockProcessSpec {
            early_exit: false,
            exit_code: 0,
            behavior: MockTerminateBehavior::TimeoutOnTerm,
            terminated: terminated.clone(),
            terminations: terminations.clone(),
            kills: kills.clone(),
            signals: signals.clone(),
            waits: waits.clone(),
        });

        {
            let termination = process.terminate_with_timeout(Duration::from_secs(60));
            tokio::pin!(termination);
            tokio::select! {
                _ = &mut termination => panic!("mock TERM 不应完成"),
                _ = tokio::time::sleep(Duration::from_millis(10)) => {}
            }
            assert_eq!(*signals.lock().unwrap(), vec![ProcessSignal::Term]);
        }
        drop(process);
        assert_eq!(
            *signals.lock().unwrap(),
            vec![ProcessSignal::Term, ProcessSignal::Kill]
        );
        assert_eq!(kills.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn long_process_drop_and_kill_now_issue_one_kill() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex as StdMutex};

        let terminated = Arc::new(AtomicBool::new(false));
        let terminations = Arc::new(AtomicUsize::new(0));
        let kills = Arc::new(AtomicUsize::new(0));
        let signals = Arc::new(StdMutex::new(Vec::new()));
        let waits = Arc::new(AtomicUsize::new(0));
        let make_spec = || MockProcessSpec {
            early_exit: false,
            exit_code: 0,
            behavior: MockTerminateBehavior::ExitOnTerm,
            terminated: terminated.clone(),
            terminations: terminations.clone(),
            kills: kills.clone(),
            signals: signals.clone(),
            waits: waits.clone(),
        };

        let mut process = LongHdcProcess::mock(make_spec());
        process.kill_now().unwrap();
        drop(process);
        assert_eq!(kills.load(Ordering::Relaxed), 1);
        assert_eq!(*signals.lock().unwrap(), vec![ProcessSignal::Kill]);

        drop(LongHdcProcess::mock(make_spec()));
        assert_eq!(kills.load(Ordering::Relaxed), 2);
        assert_eq!(
            *signals.lock().unwrap(),
            vec![ProcessSignal::Kill, ProcessSignal::Kill]
        );
    }
}
