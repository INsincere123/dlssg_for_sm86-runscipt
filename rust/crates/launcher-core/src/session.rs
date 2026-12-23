//! 会话状态机（Phase 1 步 14）。
//!
//! 对应现有实现：
//! - `Wait-ForGameProcess`（`LauncherSession.ps1:15-60`）：轮询游戏进程，记录启动器是否出现过；
//!   启动器出现后又连续 `closed_grace`（默认 3 秒）看不到启动器和游戏 → 放弃启动；
//!   超过 `startup_timeout`（默认 120 秒）没看到游戏 → 放弃。
//! - 三条**不可统一**的退出策略（PARITY C9）：
//!   鸣潮 = 热重启窗口（默认 10 秒）；异环 = 首次退出；Steam/Direct = 等全部目标进程退出。
//!
//! 状态机是纯函数式的：调用方提供"当前有哪些进程在跑"，它给出下一步或最终结果。
//! 这样测试不需要真的等 10 分钟，也不会碰真实进程。

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::error::{Error, Result};
use crate::ops::{ProcessEntry, ProcessProbe};
use crate::path::PathContext;

const PROCESS_PATH_RECHECK_WINDOW: Duration = Duration::from_secs(5);
pub const WUTHERING_RESTART_GRACE_SECONDS: u64 = 10;

/// 可验证的进程目标。进程名仅用于标记路径不可读的候选。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecutableTargets {
    paths: Vec<String>,
    names: Vec<String>,
}

impl ExecutableTargets {
    pub fn has_name(&self, name: &str) -> bool {
        matches_name(&self.names, name)
    }

    pub fn new(paths: &[PathBuf]) -> Result<Self> {
        let context = PathContext::current()?;
        let mut targets = Self {
            paths: Vec::new(),
            names: Vec::new(),
        };
        for path in paths {
            if !path.is_absolute() {
                return Err(Error::invalid(format!(
                    "进程目标必须是绝对路径：{}",
                    path.display()
                )));
            }
            let name = path
                .file_stem()
                .and_then(|name| name.to_str())
                .ok_or_else(|| Error::invalid(format!("无法定位进程文件名：{}", path.display())))?;
            targets.names.push(name.to_owned());
            targets.paths.push(normalize_process_path(&context, path)?);
            if let Ok(canonical) = path.canonicalize() {
                targets
                    .paths
                    .push(normalize_process_path(&context, &canonical)?);
            }
        }
        Ok(targets)
    }

    /// 返回已核验进程；任一同名进程无法核验时，调用方应保留现场。
    pub fn matching<'a>(&self, entries: &'a [ProcessEntry]) -> Result<Vec<&'a ProcessEntry>> {
        let context = PathContext::current()?;
        let mut matching = Vec::new();
        for entry in entries.iter().filter(|entry| self.has_name(&entry.name)) {
            let executable =
                entry
                    .executable
                    .as_ref()
                    .ok_or_else(|| Error::ProcessPathUnavailable {
                        name: entry.name.clone(),
                        pid: entry.pid,
                    })?;
            if self.matches(&context, executable)? {
                matching.push(entry);
            }
        }
        Ok(matching)
    }

    pub fn matches(&self, context: &PathContext, executable: &Path) -> Result<bool> {
        if !executable.is_absolute() {
            return Err(Error::invalid(format!(
                "无法核验进程路径：{}",
                executable.display()
            )));
        }
        let normalized = normalize_process_path(context, executable)?;
        if self.paths.contains(&normalized) {
            return Ok(true);
        }
        if let Ok(canonical) = executable.canonicalize() {
            return Ok(self
                .paths
                .contains(&normalize_process_path(context, &canonical)?));
        }
        Ok(false)
    }

    /// 已确认有目标存活时可继续等。只有准备判定无目标时，未知进程才阻止会话推进。
    pub fn running_count(&self, entries: &[ProcessEntry]) -> Result<usize> {
        let context = PathContext::current()?;
        let mut count = 0;
        let mut unresolved = None;
        for entry in entries.iter().filter(|entry| self.has_name(&entry.name)) {
            let Some(path) = entry.executable.as_deref() else {
                unresolved.get_or_insert(entry);
                continue;
            };
            if self.matches(&context, path)? {
                count += 1;
            }
        }
        if count == 0 {
            if let Some(entry) = unresolved {
                return Err(Error::ProcessPathUnavailable {
                    name: entry.name.clone(),
                    pid: entry.pid,
                });
            }
        }
        Ok(count)
    }
}

fn normalize_process_path(context: &PathContext, path: &Path) -> Result<String> {
    let normalized = context.normalize_path(path)?;
    Ok(if let Some(unc) = normalized.strip_prefix(r"\\?\unc\") {
        format!(r"\\{unc}")
    } else {
        normalized
            .strip_prefix(r"\\?\")
            .unwrap_or(&normalized)
            .to_owned()
    })
}

/// 退出策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionPolicy {
    /// 游戏退出后继续等 `grace`；期间重新出现就继续等下一次退出。
    HotRestart { grace: Duration },
    /// 首次退出即结束。
    FirstExit,
    /// 等全部目标进程都退出（按名字集合判定）。
    WaitAllTargets,
}

impl SessionPolicy {
    /// 鸣潮的默认热重启窗口。
    pub fn wuthering() -> Self {
        SessionPolicy::HotRestart {
            grace: Duration::from_secs(WUTHERING_RESTART_GRACE_SECONDS),
        }
    }

    pub fn neverness() -> Self {
        SessionPolicy::FirstExit
    }

    pub fn steam_or_direct() -> Self {
        SessionPolicy::WaitAllTargets
    }

    pub fn label(self) -> &'static str {
        match self {
            SessionPolicy::HotRestart { .. } => "HotRestart",
            SessionPolicy::FirstExit => "FirstExit",
            SessionPolicy::WaitAllTargets => "WaitAllTargets",
        }
    }
}

/// 启动阶段等待的参数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartupTuning {
    /// 等游戏出现的最长时间。
    pub startup_timeout: Duration,
    /// 启动器消失后确认"确实关了"的宽限。
    pub closed_grace: Duration,
}

impl Default for StartupTuning {
    fn default() -> Self {
        Self {
            startup_timeout: Duration::ZERO,
            closed_grace: Duration::from_secs(3),
        }
    }
}

/// 会话配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSpec {
    /// 参与判定的游戏进程名（不含 `.exe`，大小写不敏感）。
    pub game_processes: Vec<String>,
    /// 启动器进程名；游戏出现前用它们判断"启动器是否还开着"。
    pub launcher_processes: Vec<String>,
    /// 启动器的完整 EXE 路径（可选）。给了就要求进程路径一致才认（N-2）。
    pub launcher_executable: Option<String>,
    /// 产品会话用完整路径识别渲染进程。
    pub game_targets: Option<ExecutableTargets>,
    pub policy: SessionPolicy,
    pub tuning: StartupTuning,
    pub poll_interval: Duration,
}

impl SessionSpec {
    pub fn new(policy: SessionPolicy) -> Self {
        Self {
            game_processes: Vec::new(),
            launcher_processes: Vec::new(),
            launcher_executable: None,
            game_targets: None,
            policy,
            tuning: StartupTuning::default(),
            poll_interval: Duration::from_secs(1),
        }
    }

    pub fn with_game(mut self, name: impl Into<String>) -> Self {
        self.game_processes.push(name.into());
        self
    }

    pub fn with_game_executable(mut self, path: &Path) -> Result<Self> {
        self.game_targets = Some(ExecutableTargets::new(&[path.to_path_buf()])?);
        Ok(self)
    }

    pub fn with_launcher(mut self, name: impl Into<String>) -> Self {
        self.launcher_processes.push(name.into());
        self
    }

    pub fn with_launcher_executable(mut self, path: impl Into<String>) -> Self {
        self.launcher_executable = Some(path.into());
        self
    }
}

/// 每轮观测到的运行集合。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RunningSet {
    /// 目标进程数量（可能匹配多个同名进程）。
    pub game_count: usize,
    pub launcher_running: bool,
}

/// 会话结束原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionOutcome {
    /// 游戏正常退出（`restarts` 是热重启窗口里重新出现的次数）。
    GameExited { restarts: u32 },
    /// 启动器先关了、游戏一直没出现：按现有实现放弃启动并走恢复。
    LauncherClosedBeforeGame,
    /// 超过启动超时。
    StartupTimedOut,
    /// 用户取消，已确认没有正在运行的渲染进程。
    Cancelled,
}

/// 状态机内部状态。
#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    WaitingForGame {
        launcher_observed: bool,
        closed_since: Option<SystemTime>,
    },
    Running,
    RestartGrace {
        since: SystemTime,
    },
}

/// 会话状态机。
#[derive(Debug, Clone)]
pub struct SessionMachine {
    spec: SessionSpec,
    state: State,
    started_at: SystemTime,
    restarts: u32,
    finished: Option<SessionOutcome>,
}

impl SessionMachine {
    pub fn new(spec: SessionSpec, now: SystemTime) -> Self {
        Self {
            spec,
            state: State::WaitingForGame {
                launcher_observed: false,
                closed_since: None,
            },
            started_at: now,
            restarts: 0,
            finished: None,
        }
    }

    /// 恢复前已核验新进程。直接从运行态继续，即使下一次采样时它已经退出。
    pub fn resume_hot_restart(spec: SessionSpec, now: SystemTime, previous: u32) -> Self {
        Self {
            state: State::Running,
            restarts: previous + 1,
            ..Self::new(spec, now)
        }
    }

    pub fn outcome(&self) -> Option<&SessionOutcome> {
        self.finished.as_ref()
    }

    pub fn is_finished(&self) -> bool {
        self.finished.is_some()
    }

    pub fn restarts(&self) -> u32 {
        self.restarts
    }

    /// 喂一轮观测结果。
    pub fn update(&mut self, running: RunningSet, now: SystemTime) -> Option<SessionOutcome> {
        if let Some(outcome) = &self.finished {
            return Some(outcome.clone());
        }
        let outcome = self.step(running, now);
        if let Some(outcome) = &outcome {
            self.finished = Some(outcome.clone());
        }
        outcome
    }

    fn step(&mut self, running: RunningSet, now: SystemTime) -> Option<SessionOutcome> {
        match self.state.clone() {
            State::WaitingForGame {
                mut launcher_observed,
                mut closed_since,
            } => {
                if running.game_count > 0 {
                    self.state = State::Running;
                    return None;
                }
                if running.launcher_running {
                    launcher_observed = true;
                    closed_since = None;
                } else if launcher_observed {
                    // 启动器先关、游戏还没出现：**不结束会话**，继续等游戏。
                    // 二游的官方启动器把游戏拉起后自己退出是常见行为，
                    // 只有"启动器关了且游戏也退出"才算会话结束。
                    let _ = closed_since.get_or_insert(now);
                }
                // 无期限等待：常驻程序不会因为"游戏暂时没出现"就放弃会话。
                if !self.spec.tuning.startup_timeout.is_zero()
                    && now.duration_since(self.started_at).unwrap_or_default()
                        >= self.spec.tuning.startup_timeout
                {
                    return Some(SessionOutcome::StartupTimedOut);
                }
                self.state = State::WaitingForGame {
                    launcher_observed,
                    closed_since,
                };
                None
            }
            State::Running => {
                if running.game_count > 0 {
                    return None;
                }
                match self.spec.policy {
                    SessionPolicy::FirstExit => Some(SessionOutcome::GameExited {
                        restarts: self.restarts,
                    }),
                    SessionPolicy::WaitAllTargets => Some(SessionOutcome::GameExited {
                        restarts: self.restarts,
                    }),
                    SessionPolicy::HotRestart { .. } => {
                        self.state = State::RestartGrace { since: now };
                        None
                    }
                }
            }
            State::RestartGrace { since } => {
                if running.game_count > 0 {
                    self.restarts += 1;
                    self.state = State::Running;
                    return None;
                }
                let SessionPolicy::HotRestart { grace } = self.spec.policy else {
                    // 只有热重启策略会进入这个状态；其他策略直接结束。
                    return Some(SessionOutcome::GameExited {
                        restarts: self.restarts,
                    });
                };
                if now.duration_since(since).unwrap_or_default() >= grace {
                    return Some(SessionOutcome::GameExited {
                        restarts: self.restarts,
                    });
                }
                None
            }
        }
    }
}

/// 把状态机接到真实的进程快照上。
pub fn run_session(
    machine: &mut SessionMachine,
    spec: &SessionSpec,
    probe: &dyn ProcessProbe,
    clock: &dyn crate::ops::Clock,
    sleep: &dyn Fn(Duration),
) -> Result<SessionOutcome> {
    run_session_until(machine, spec, probe, clock, sleep, &|| Ok(false))
}

/// 会话轮询可接收取消信号。只有已核验游戏未运行时才响应取消。
pub fn run_session_until(
    machine: &mut SessionMachine,
    spec: &SessionSpec,
    probe: &dyn ProcessProbe,
    clock: &dyn crate::ops::Clock,
    sleep: &dyn Fn(Duration),
    cancelled: &dyn Fn() -> Result<bool>,
) -> Result<SessionOutcome> {
    run_session_with_events(machine, spec, probe, clock, sleep, cancelled, |_| {})
}

/// 仅在热重启状态切换时通知，避免每次轮询都写日志。
#[derive(Debug, PartialEq, Eq)]
pub enum RestartEvent {
    Waiting(Duration),
    Resumed(u32),
    Expired,
}

pub fn run_session_with_events(
    machine: &mut SessionMachine,
    spec: &SessionSpec,
    probe: &dyn ProcessProbe,
    clock: &dyn crate::ops::Clock,
    sleep: &dyn Fn(Duration),
    cancelled: &dyn Fn() -> Result<bool>,
    mut notify: impl FnMut(RestartEvent),
) -> Result<SessionOutcome> {
    run_session_observed(machine, spec, probe, clock, sleep, cancelled, |_, event| {
        if let Some(event) = event {
            notify(event);
        }
    })
}

/// 共用本轮已核验的快照，避免为附加动作增加轮询线程。
pub fn run_session_observed(
    machine: &mut SessionMachine,
    spec: &SessionSpec,
    probe: &dyn ProcessProbe,
    clock: &dyn crate::ops::Clock,
    sleep: &dyn Fn(Duration),
    cancelled: &dyn Fn() -> Result<bool>,
    mut notify: impl FnMut(&[ProcessEntry], Option<RestartEvent>),
) -> Result<SessionOutcome> {
    let mut path_recheck_remaining = PROCESS_PATH_RECHECK_WINDOW;
    loop {
        let processes = probe.list()?;
        let running = match observe(&processes, spec) {
            Err(Error::ProcessPathUnavailable { .. })
                if !path_recheck_remaining.is_zero() && !spec.poll_interval.is_zero() =>
            {
                // 进程可能正在退出，等下一份快照确认后再推进会话状态。
                let delay = spec.poll_interval.min(path_recheck_remaining);
                path_recheck_remaining -= delay;
                sleep(delay);
                continue;
            }
            result => result?,
        };
        path_recheck_remaining = PROCESS_PATH_RECHECK_WINDOW;
        if running.game_count == 0 && cancelled()? {
            machine.finished = Some(SessionOutcome::Cancelled);
            return Ok(SessionOutcome::Cancelled);
        }
        let now = clock.now();
        let waiting = matches!(machine.state, State::RestartGrace { .. });
        let outcome = machine.update(running, now);
        let event = if let SessionPolicy::HotRestart { grace } = spec.policy {
            match (waiting, &machine.state) {
                (false, State::RestartGrace { .. }) => Some(RestartEvent::Waiting(grace)),
                (true, State::Running) => Some(RestartEvent::Resumed(machine.restarts())),
                (true, _) if outcome.is_some() => Some(RestartEvent::Expired),
                _ => None,
            }
        } else {
            None
        };
        notify(&processes, event);
        if let Some(outcome) = outcome {
            return Ok(outcome);
        }
        if spec.poll_interval.is_zero() {
            return Err(Error::invalid("轮询间隔不能为 0。"));
        }
        sleep(spec.poll_interval);
    }
}

/// 按配置把进程列表折算成运行集合。
pub fn observe(processes: &[ProcessEntry], spec: &SessionSpec) -> Result<RunningSet> {
    let game_count = if let Some(targets) = &spec.game_targets {
        targets.running_count(processes)?
    } else {
        processes
            .iter()
            .filter(|entry| matches_name(&spec.game_processes, &entry.name))
            .count()
    };
    let launcher_running = processes
        .iter()
        .any(|entry| matches_name(&spec.launcher_processes, &entry.name));
    Ok(RunningSet {
        game_count,
        launcher_running,
    })
}

/// 官方启动器是否已经在运行（N-2：复用已运行的启动器，不再拉起）。
///
/// 给了 `launcher_executable` 时按**完整路径**核对；路径拿不到（权限不足）时返回 `false`，
/// 不做猜测——宁可当作没运行，也不能因为同名进程误判成"已运行"而拒绝启动。
pub fn launcher_already_running(probe: &dyn ProcessProbe, spec: &SessionSpec) -> Result<bool> {
    if spec.launcher_processes.is_empty() {
        return Ok(false);
    }
    let processes = probe.list()?;
    let context = match &spec.launcher_executable {
        Some(_) => Some(crate::path::PathContext::current()?),
        None => None,
    };
    let wanted_path = match (&spec.launcher_executable, &context) {
        (Some(path), Some(context)) => Some(context.normalize(path)?),
        _ => None,
    };
    for entry in &processes {
        if !matches_name(&spec.launcher_processes, &entry.name) {
            continue;
        }
        match (&wanted_path, &entry.executable) {
            (Some(wanted), Some(actual)) => {
                let actual = context
                    .as_ref()
                    .expect("有 wanted_path 就一定有上下文")
                    .normalize(&actual.to_string_lossy())?;
                if &actual == wanted {
                    return Ok(true);
                }
            }
            (Some(_), None) => {}
            (None, _) => return Ok(true),
        }
    }
    Ok(false)
}

fn matches_name(names: &[String], candidate: &str) -> bool {
    names
        .iter()
        .any(|name| name.eq_ignore_ascii_case(candidate))
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }

    fn running(game: usize, launcher: bool) -> RunningSet {
        RunningSet {
            game_count: game,
            launcher_running: launcher,
        }
    }

    #[test]
    fn default_tuning_matches_the_existing_implementation() {
        let tuning = StartupTuning::default();
        // 默认无期限等待：GUI 常驻时不会因为"游戏暂时没出现"结束会话。
        assert_eq!(tuning.startup_timeout, Duration::ZERO);
        assert_eq!(tuning.closed_grace, Duration::from_secs(3));
        assert_eq!(SessionPolicy::wuthering().label(), "HotRestart");
        assert_eq!(SessionPolicy::neverness().label(), "FirstExit");
        assert_eq!(SessionPolicy::steam_or_direct().label(), "WaitAllTargets");
    }

    #[test]
    fn first_exit_finishes_immediately() {
        let mut machine = SessionMachine::new(SessionSpec::new(SessionPolicy::FirstExit), at(0));
        assert!(machine.update(running(1, true), at(1)).is_none());
        // FirstExit 在观测到退出当轮就结束，不做额外宽限
        assert_eq!(
            machine.update(running(0, true), at(2)),
            Some(SessionOutcome::GameExited { restarts: 0 })
        );
    }

    #[test]
    fn hot_restart_keeps_waiting_inside_the_window() {
        let mut machine = SessionMachine::new(
            SessionSpec::new(SessionPolicy::HotRestart {
                grace: Duration::from_secs(10),
            }),
            at(0),
        );
        machine.update(running(1, false), at(1));
        // 第一次退出 → 进入宽限
        assert!(machine.update(running(0, false), at(5)).is_none());
        // 宽限内重启 → 回到运行态
        assert!(machine.update(running(1, false), at(8)).is_none());
        assert_eq!(machine.restarts(), 1);
        // 再次退出 → 重新计时
        assert!(machine.update(running(0, false), at(20)).is_none());
        // 宽限还没到
        assert!(machine.update(running(0, false), at(29)).is_none());
        // 到点结束，并记录重启次数
        assert_eq!(
            machine.update(running(0, false), at(30)),
            Some(SessionOutcome::GameExited { restarts: 1 })
        );
        assert!(machine.is_finished());
    }

    #[test]
    fn launcher_closed_before_game_keeps_waiting() {
        // 启动器把游戏拉起后自己退出是常见行为：不能因此结束会话。
        let mut machine =
            SessionMachine::new(SessionSpec::new(SessionPolicy::WaitAllTargets), at(0));
        assert!(machine.update(running(0, true), at(1)).is_none());
        assert!(machine.update(running(0, false), at(2)).is_none());
        assert!(machine.update(running(0, false), at(4)).is_none());
        assert!(machine.update(running(0, false), at(5)).is_none());
        // 游戏之后出现并退出，才算结束
        assert!(machine.update(running(1, false), at(6)).is_none());
        assert!(machine.update(running(0, false), at(8)).is_some());
    }

    #[test]
    fn startup_timeout_only_applies_when_configured() {
        // 默认无期限：从未见过游戏也一直等（常驻程序语义）
        let mut forever = SessionMachine::new(SessionSpec::new(SessionPolicy::FirstExit), at(0));
        assert!(forever.update(running(0, false), at(600)).is_none());

        // 显式配置超时后仍然生效
        let mut spec = SessionSpec::new(SessionPolicy::FirstExit);
        spec.tuning.startup_timeout = Duration::from_secs(30);
        let mut machine = SessionMachine::new(spec, at(0));
        assert!(machine.update(running(0, false), at(10)).is_none());
        assert_eq!(
            machine.update(running(0, false), at(40)),
            Some(SessionOutcome::StartupTimedOut)
        );
    }

    #[test]
    fn game_appearing_after_launcher_observes_normally() {
        let mut machine = SessionMachine::new(SessionSpec::new(SessionPolicy::FirstExit), at(0));
        machine.update(running(0, true), at(1));
        assert!(machine.update(running(2, true), at(2)).is_none());
        assert_eq!(
            machine.update(running(0, true), at(3)),
            Some(SessionOutcome::GameExited { restarts: 0 })
        );
    }

    #[test]
    fn observe_matches_names_case_insensitively() {
        let spec = SessionSpec::new(SessionPolicy::FirstExit)
            .with_game("b1-Win64-Shipping")
            .with_launcher("NTELauncher");
        let processes = vec![
            ProcessEntry {
                pid: 1,
                name: "B1-WIN64-SHIPPING".to_owned(),
                executable: None,
                started_at: None,
            },
            ProcessEntry {
                pid: 2,
                name: "ntelauncher".to_owned(),
                executable: None,
                started_at: None,
            },
            ProcessEntry {
                pid: 3,
                name: "explorer".to_owned(),
                executable: None,
                started_at: None,
            },
        ];
        let set = observe(&processes, &spec).unwrap();
        assert_eq!(set.game_count, 1);
        assert!(set.launcher_running);
    }

    use std::cell::{Cell, RefCell};

    struct Snapshots(RefCell<std::vec::IntoIter<Vec<ProcessEntry>>>);
    impl ProcessProbe for Snapshots {
        fn list(&self) -> Result<Vec<ProcessEntry>> {
            Ok(self.0.borrow_mut().next().expect("复查超出预期次数"))
        }
        fn current(&self) -> Result<ProcessEntry> {
            unreachable!()
        }
        fn started_at(&self, _pid: u32) -> Result<SystemTime> {
            unreachable!()
        }
    }

    #[test]
    fn late_restart_logs_only_transitions_and_keeps_monitoring() {
        struct Clock(Cell<u64>);
        impl crate::ops::Clock for Clock {
            fn now(&self) -> SystemTime {
                at(self.0.get())
            }
        }
        let clock = Clock(Cell::new(0));
        let grace = Duration::from_secs(2);
        let spec = SessionSpec::new(SessionPolicy::HotRestart { grace }).with_game("Client");
        let mut machine = SessionMachine::resume_hot_restart(spec.clone(), at(0), 2);
        let client = ProcessEntry {
            pid: 100,
            name: "Client".into(),
            executable: None,
            started_at: None,
        };
        // 复查发现的进程在下轮采样前退出，随后另一个进程恰好在截止时出现。
        let probe = Snapshots(RefCell::new(
            vec![vec![], vec![], vec![client], vec![], vec![], vec![]].into_iter(),
        ));
        let mut events = Vec::new();
        let result = run_session_with_events(
            &mut machine,
            &spec,
            &probe,
            &clock,
            &|delay| clock.0.set(clock.0.get() + delay.as_secs()),
            &|| Ok(false),
            |event| events.push(event),
        )
        .unwrap();
        assert_eq!(result, SessionOutcome::GameExited { restarts: 4 });
        assert_eq!(
            events,
            [
                RestartEvent::Waiting(grace),
                RestartEvent::Resumed(4),
                RestartEvent::Waiting(grace),
                RestartEvent::Expired
            ]
        );
    }

    #[test]
    fn session_rechecks_a_missing_process_path_before_reporting_exit_or_failure() {
        let spec = SessionSpec::new(SessionPolicy::FirstExit)
            .with_game_executable(Path::new(r"D:\game\HTGame.exe"))
            .unwrap();
        let unresolved = vec![ProcessEntry {
            pid: 10360,
            name: "HTGame".to_owned(),
            executable: None,
            started_at: None,
        }];
        let run = |last_snapshot| {
            let mut snapshots = vec![unresolved.clone(); 5];
            snapshots.push(last_snapshot);
            let probe = Snapshots(RefCell::new(snapshots.into_iter()));
            let mut machine = SessionMachine::new(spec.clone(), at(0));
            assert_eq!(machine.update(running(1, true), at(0)), None);
            let sleeps = Cell::new(0);
            let result = run_session(
                &mut machine,
                &spec,
                &probe,
                &crate::testing::FixedClock::at_epoch_seconds(1),
                &|duration| {
                    assert_eq!(duration, spec.poll_interval);
                    sleeps.set(sleeps.get() + 1);
                },
            );
            assert_eq!(sleeps.get(), 5);
            result
        };
        assert_eq!(
            run(Vec::new()).unwrap(),
            SessionOutcome::GameExited { restarts: 0 }
        );
        assert!(matches!(
            run(unresolved.clone()),
            Err(Error::ProcessPathUnavailable { pid: 10360, .. })
        ));
    }

    #[test]
    fn known_live_target_keeps_the_session_waiting_with_an_unresolved_namesake() {
        let path = PathBuf::from(r"D:\game\HTGame.exe");
        let spec = SessionSpec::new(SessionPolicy::FirstExit)
            .with_game_executable(&path)
            .unwrap();
        let entries = [
            ProcessEntry {
                pid: 1,
                name: "HTGame".into(),
                executable: None,
                started_at: None,
            },
            ProcessEntry {
                pid: 2,
                name: "HTGame".into(),
                executable: Some(path),
                started_at: None,
            },
        ];
        assert_eq!(observe(&entries, &spec).unwrap().game_count, 1);
        assert!(matches!(
            observe(&entries[..1], &spec),
            Err(Error::ProcessPathUnavailable { pid: 1, .. })
        ));
        assert!(spec.game_targets.unwrap().matching(&entries).is_err());
    }

    #[test]
    fn launcher_already_running_uses_path_when_available() {
        let spec = SessionSpec::new(SessionPolicy::FirstExit)
            .with_game("game")
            .with_launcher("launcher")
            .with_launcher_executable(r"D:\Launcher\launcher.exe");
        let matching = crate::testing::FakeProcessProbe::empty().with_entry(ProcessEntry {
            pid: 10,
            name: "launcher".to_owned(),
            executable: Some(PathBuf::from(r"d:\launcher\LAUNCHER.exe")),
            started_at: None,
        });
        assert!(launcher_already_running(&matching, &spec).expect("查询"));

        let different = crate::testing::FakeProcessProbe::empty().with_entry(ProcessEntry {
            pid: 11,
            name: "launcher".to_owned(),
            executable: Some(PathBuf::from(r"E:\Other\launcher.exe")),
            started_at: None,
        });
        assert!(!launcher_already_running(&different, &spec).expect("查询"));

        // 路径拿不到时不能猜"已运行"
        let unknown_path = crate::testing::FakeProcessProbe::empty().with_entry(ProcessEntry {
            pid: 12,
            name: "launcher".to_owned(),
            executable: None,
            started_at: None,
        });
        assert!(!launcher_already_running(&unknown_path, &spec).expect("查询"));
    }

    #[test]
    fn launcher_already_running_falls_back_to_name_without_path_rule() {
        let spec = SessionSpec::new(SessionPolicy::FirstExit)
            .with_game("game")
            .with_launcher("NTELauncher");
        let probe = crate::testing::FakeProcessProbe::empty().with_entry(ProcessEntry {
            pid: 13,
            name: "ntelauncher".to_owned(),
            executable: None,
            started_at: None,
        });
        assert!(launcher_already_running(&probe, &spec).expect("查询"));

        let empty = SessionSpec::new(SessionPolicy::FirstExit).with_game("game");
        assert!(!launcher_already_running(&probe, &empty).expect("无启动器名时恒为 false"));
    }

    #[test]
    fn zero_poll_interval_is_rejected() {
        struct Empty;
        impl ProcessProbe for Empty {
            fn list(&self) -> Result<Vec<ProcessEntry>> {
                Ok(Vec::new())
            }
            fn current(&self) -> Result<ProcessEntry> {
                Err(Error::invalid("n/a"))
            }
            fn started_at(&self, _pid: u32) -> Result<SystemTime> {
                Err(Error::invalid("n/a"))
            }
        }
        let mut spec = SessionSpec::new(SessionPolicy::FirstExit);
        spec.poll_interval = Duration::ZERO;
        let mut machine = SessionMachine::new(spec.clone(), at(0));
        let probe = Empty;
        let clock = crate::testing::FixedClock::at_epoch_seconds(0);
        let error = run_session(&mut machine, &spec, &probe, &clock, &|_| {}).expect_err("应拒绝");
        assert!(error.to_string().contains("轮询间隔"), "实际：{error}");
    }
}
