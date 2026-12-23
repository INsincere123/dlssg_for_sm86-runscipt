//! 每次连续运行只触发一次；不复用会同时结束游戏的手动停止操作。
use super::{ExecutableTargets, LaunchKind, RunPlan, SessionSpec, launcher_targets};
use launcher_core::error::{Error, Result};
use launcher_core::ops::{ProcessEntry, ProcessProbe};
use launcher_core::path::PathContext;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

type Instance = (u32, SystemTime);

pub(super) struct Timer {
    delay: Duration,
    running: Option<(Instance, Instant)>,
    fired: bool,
}

impl Timer {
    pub(super) fn new(delay: Duration) -> Self {
        Self {
            delay,
            running: None,
            fired: false,
        }
    }

    fn due(&mut self, game: Option<Instance>, now: Instant, log: &mut dyn FnMut(&str)) -> bool {
        let Some(game) = game else {
            if self.running.take().is_some() && !self.fired {
                log("取消自动关闭官方启动器倒计时");
            }
            return false;
        };
        if self.running.is_none_or(|(previous, _)| previous != game) {
            self.running = Some((game, now));
            self.fired = false;
            log(&format!(
                "游戏 PID {} 已确认，{} 秒后自动关闭官方启动器",
                game.0,
                self.delay.as_secs()
            ));
            return false;
        }
        if !self.fired
            && self
                .running
                .is_some_and(|(_, start)| now.duration_since(start) >= self.delay)
        {
            self.fired = true;
            return true;
        }
        false
    }

    pub(super) fn poll(
        &mut self,
        plan: &RunPlan,
        spec: &SessionSpec,
        entries: &[ProcessEntry],
        cancelled: &dyn Fn() -> Result<bool>,
        log: &mut dyn FnMut(&str),
    ) {
        let Some(render) = spec.game_targets.as_ref() else {
            return;
        };
        let game = if cancelled().unwrap_or(true) {
            None
        } else {
            instance(render, entries).ok().flatten()
        };
        if !self.due(game, Instant::now(), log) {
            return;
        }
        let Some(game) = game else { return };
        let result = (|| {
            let paths = close_paths(plan)?;
            if paths.is_empty() {
                return Err(Error::invalid("没有可核验的官方启动器路径"));
            }
            let targets = ExecutableTargets::new(&paths)?;
            let snapshot = launcher_win::WinProcessProbe.list()?;
            close_matching(
                render,
                game,
                &targets,
                &snapshot,
                cancelled,
                |pid| {
                    // 前一个启动器实例退出可能耗时，逐个确认游戏仍是同一进程。
                    if launcher_win::WinProcessProbe.started_at(game.0)? != game.1 {
                        return Err(Error::invalid("游戏进程已变化"));
                    }
                    launcher_win::terminate_verified(pid, &targets, Duration::from_secs(1))
                },
                log,
            )
        })();
        if let Err(error) = result {
            log(&format!("跳过自动关闭官方启动器：{error}"));
        }
    }
}

fn instance(render: &ExecutableTargets, entries: &[ProcessEntry]) -> Result<Option<Instance>> {
    Ok(match render.matching(entries)?.as_slice() {
        [entry] => entry.started_at.map(|time| (entry.pid, time)),
        _ => None,
    })
}

pub(crate) fn validate_target(path: &Path, render: Option<&Path>) -> Result<()> {
    if !path.is_absolute()
        || !path.is_file()
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return Err(Error::invalid("请选择有效的启动器 EXE 文件。"));
    }
    let real = path.canonicalize().map_err(Error::io_plain)?;
    for candidate in [path, real.as_path()] {
        let name = candidate
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase();
        if matches!(
            name.as_str(),
            "steam"
                | "steamservice"
                | "steamwebhelper"
                | "steamerrorreporter"
                | "epicgameslauncher"
                | "epicwebhelper"
                | "epicgamesservice"
                | "dlssglauncher"
        ) || name.contains("updater")
            || name.ends_with("update")
        {
            return Err(Error::invalid(
                "关闭目标不能是平台客户端、更新程序或本启动器。",
            ));
        }
    }
    if let Some(render) = render {
        let targets = ExecutableTargets::new(&[render.to_owned()])?;
        let context = PathContext::current()?;
        if targets.matches(&context, path)? || targets.matches(&context, &real)? {
            return Err(Error::invalid("关闭目标不能是游戏渲染 EXE。"));
        }
    }
    Ok(())
}

/// 指定的目标失效时不回退。默认只跟随本轮已解析的独立 EXE，不从平台或游戏本体推测。
pub(super) fn close_paths(plan: &RunPlan) -> Result<Vec<PathBuf>> {
    let render = &plan.render_executable;
    if let Some(path) = &plan.close_executable {
        validate_target(path, Some(render))?;
        return Ok(vec![path.clone()]);
    }
    if !matches!(
        plan.launch_kind,
        LaunchKind::Official | LaunchKind::Override
    ) {
        return Ok(Vec::new());
    }
    let entry = &plan.launch_executable;
    validate_target(entry, Some(render))?;
    let builtin = launcher_core::builtin::known_games().iter().find(|game| {
        game.id == plan.game_id
            && entry
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(game.launcher_file))
    });
    let Some(game) = builtin else {
        return Ok(vec![entry.clone()]);
    };
    // 用实际入口所在目录重新发现常驻进程，避免覆盖入口后误用原安装目录。
    let mut paths = launcher_targets("Direct", render, Some(entry), Some(game.launcher_process));
    paths.retain(|path| validate_target(path, Some(render)).is_ok());
    Ok(paths)
}

fn close_matching(
    render: &ExecutableTargets,
    expected: Instance,
    targets: &ExecutableTargets,
    entries: &[ProcessEntry],
    cancelled: &dyn Fn() -> Result<bool>,
    mut terminate: impl FnMut(u32) -> Result<()>,
    log: &mut dyn FnMut(&str),
) -> Result<()> {
    if instance(render, entries)? != Some(expected) {
        return Err(Error::invalid("游戏已退出或进程已变化"));
    }
    let matches = targets.matching(entries)?;
    if matches.is_empty() {
        log("官方启动器未运行，无需关闭");
    }
    for process in matches {
        if cancelled()? {
            return Err(Error::invalid("会话已中止"));
        }
        if process.pid == expected.0 {
            return Err(Error::invalid("目标与游戏进程重合"));
        }
        match terminate(process.pid) {
            Ok(()) => log(&format!("官方启动器 PID {} 已退出", process.pid)),
            Err(error) => log(&format!(
                "自动关闭官方启动器 PID {} 失败：{error}",
                process.pid
            )),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_after_forty_seconds_gets_a_full_delay_and_fires_once() {
        let mut timer = Timer::new(Duration::from_secs(60));
        let start = Instant::now();
        let mut tick = |sec, pid: Option<u32>| {
            timer.due(
                pid.map(|id| (id, SystemTime::UNIX_EPOCH)),
                start + Duration::from_secs(sec),
                &mut |_| {},
            )
        };
        assert!(!tick(0, None));
        assert!(!tick(10, Some(1)));
        assert!(!tick(50, None));
        assert!(!tick(52, Some(2)));
        assert!(!tick(70, Some(2)));
        assert!(!tick(111, Some(2)));
        assert!(tick(112, Some(2)));
        assert!(!tick(113, Some(2)));
        assert!(!tick(114, Some(3)));
        assert!(tick(174, Some(3)));
    }

    #[test]
    fn recheck_only_closes_verified_launcher_while_original_game_runs() {
        let game = Path::new(r"D:\game\Client.exe");
        let launcher = Path::new(r"D:\vendor\NTEGame.exe");
        let render = ExecutableTargets::new(&[game.to_owned()]).unwrap();
        let targets = ExecutableTargets::new(&[launcher.to_owned()]).unwrap();
        let entry = |pid, path: &Path| ProcessEntry {
            pid,
            name: path.file_stem().unwrap().to_str().unwrap().into(),
            executable: Some(path.to_owned()),
            started_at: Some(SystemTime::UNIX_EPOCH),
        };
        let mut entries = vec![
            entry(1, game),
            entry(2, launcher),
            entry(3, Path::new(r"D:\other\NTEGame.exe")),
        ];
        let mut killed = Vec::new();
        let mut check = |snapshot: &[ProcessEntry], cancelled| {
            close_matching(
                &render,
                (1, SystemTime::UNIX_EPOCH),
                &targets,
                snapshot,
                &|| Ok(cancelled),
                |pid| {
                    killed.push(pid);
                    Ok(())
                },
                &mut |_| {},
            )
        };
        check(&entries, false).unwrap();
        assert!(check(&entries, true).is_err());
        assert!(check(&entries[1..], false).is_err());
        entries[0].started_at = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1));
        assert!(check(&entries, false).is_err());
        entries[0] = entry(1, game);
        entries[1].executable = None;
        assert!(check(&entries, false).is_err());
        assert_eq!(killed, [2]);
    }
}
