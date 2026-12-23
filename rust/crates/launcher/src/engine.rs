//! 引擎流程规划（M8-01 第一步）：把"这个游戏要部署到哪、启动什么"算清楚。
//!
//! 只做定位与前置检查，不做任何写操作——`--dry-run` 直接输出这份计划，
//! 真实执行时才按同样的路径去调用 `resources` / `diagnostic` / `engine_config` / `spawn`。
//!
//! 路径约定（对齐现有 PowerShell 实现）：
//!
//! | 用途 | 路径 |
//! |---|---|
//! | 资源根 | `<渲染目录>\dlssg_sm86` |
//! | Engine.ini 原件 | `<项目目录>\Saved\Config\Windows\Engine.ini` |
//! | 明文配置源 | `<启动器根>\配置\<gameId>\Engine.ini` |
//! | 运行时副本 | `%TEMP%\dlssg_sm86-<gameId>-<pid>.ini` |
//! | 备份 | `<配置目录>\Engine.ini.dlssg_sm86-<gameId>-<pid>.bak` |
//! | 部署记录 | `<启动器根>\.state\<gameId>\active.json` |

use std::path::{Path, PathBuf};

use launcher_core::error::{Error, Result};
use launcher_core::journal::{DeploymentProcesses, Journal};
use launcher_core::preferences::GameProfile;
use launcher_core::resources::{Deployment, ProxyChoice};
use launcher_core::session::{
    ExecutableTargets, RestartEvent, SessionMachine, SessionOutcome, SessionPolicy, SessionSpec,
};

/// 一次运行需要的全部路径与信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaunchKind {
    Manual,
    Direct,
    Platform,
    Official,
    Override,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchEntry {
    kind: LaunchKind,
    executable: PathBuf,
    arguments: Vec<String>,
    uri: Option<String>,
}

impl LaunchEntry {
    pub fn description(&self) -> String {
        if self.kind == LaunchKind::Manual {
            return "部署后等待手动启动".to_owned();
        }
        self.uri
            .clone()
            .unwrap_or_else(|| self.executable.display().to_string())
    }

    fn executable(kind: LaunchKind, path: PathBuf, arguments: Vec<String>) -> Self {
        Self {
            kind,
            executable: path,
            arguments,
            uri: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunPlan {
    pub game_id: String,
    pub game_name: String,
    /// 游戏根目录（用户填的那个）。
    pub game_directory: PathBuf,
    /// 负载根：正式包里是 `<根>\bin`，旧布局就是启动器根。
    pub resource_root: PathBuf,
    /// 实际渲染 EXE。
    pub render_executable: PathBuf,
    /// 实际启动的 EXE（官方启动器；未配置时等于渲染程序）。
    pub launch_executable: PathBuf,
    launch_kind: LaunchKind,
    official_launchers: Vec<PathBuf>,
    close_delay: Option<std::time::Duration>,
    close_executable: Option<PathBuf>,
    /// 发现尚未恢复的部署记录。
    pub adopted: bool,
    /// 渲染目录（资源与代理链接都落在这里）。
    pub render_directory: PathBuf,
    /// 项目目录（`Saved\Config` 所在的那一层）。
    pub project_directory: PathBuf,
    /// 游戏的 `Engine.ini` 原件。
    pub engine_path: PathBuf,
    /// 明文配置源。
    pub engine_source: PathBuf,
    /// 诊断 INI（`dlssg_sm86.ini`）的运行时副本。
    pub runtime_path: PathBuf,
    /// `Engine.ini` 的只读副本，与诊断 INI 分开。
    pub engine_runtime_path: PathBuf,
    pub backup_path: PathBuf,
    /// 部署记录位置。
    pub journal_path: PathBuf,
    pub proxy_index: u8,
    pub proxy_relative: String,
    pub launch_mode: String,
    pub app_id: Option<String>,
    /// 该游戏的 12 键设置（生成诊断 INI 用）。
    pub settings: launcher_core::settings::Settings,
    /// 启动参数（Steam 为 `-applaunch <AppID>`，Epic 为空）。
    pub launch_arguments: Vec<String>,
    /// 平台启动 URI（Epic）：由系统交给 Epic 启动器，不经过 EXE。
    pub launch_uri: Option<String>,
    /// 档案里声明的会话策略文本。
    pub session_policy: Option<String>,
    pub keep_deployment_on_exit: bool,
    pub deploy_only: bool,
    pub launch_only: bool,
}

/// 平台相关的输入（真实路径来自注册表/环境变量，测试里注入假值）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformPaths {
    /// 启动器根目录（配置源、`logs`、`.state` 都相对它）。
    pub launcher_root: PathBuf,
    /// `%TEMP%`。
    pub temp_directory: PathBuf,
    /// 当前进程号（用于临时文件名）。
    pub pid: u32,
}

/// Recognize this repository by layout, without cwd or a compiled absolute path.
fn repository_root_of(launcher_root: &Path) -> Option<PathBuf> {
    let matches = |root: &Path| {
        root.join("rust/Cargo.toml").is_file()
            && root
                .join("启动脚本/scripts/common/LauncherResources.ps1")
                .is_file()
            && root.join("dlssg_sm86.ini").is_file()
    };
    if matches(launcher_root) {
        return Some(launcher_root.to_path_buf());
    }
    // rust/target/{debug,release}, including target/<triple>/{debug,release}.
    if !matches!(launcher_root.file_name()?.to_str()?, "debug" | "release") {
        return None;
    }
    for target in launcher_root.ancestors().skip(1).take(2) {
        if target.file_name().and_then(|n| n.to_str()) != Some("target") {
            continue;
        }
        let rust = target.parent()?;
        if rust.file_name().and_then(|n| n.to_str()) != Some("rust") {
            return None;
        }
        let root = rust.parent()?;
        return matches(root).then(|| root.to_path_buf());
    }
    None
}

/// Prefer the portable bin layout, then local resources, then a recognized repository build.
/// A present but incomplete local payload is reported as missing rather than mixed with another version.
pub fn resource_root_of(launcher_root: &Path) -> PathBuf {
    let bin = launcher_root.join("bin");
    if bin.is_dir() {
        return bin;
    }
    if launcher_root.join("dlssg_sm86.ini").exists()
        || launcher_root.join("version.dll").exists()
        || launcher_root.join("dlssg_sm86").exists()
    {
        return launcher_root.to_path_buf();
    }
    repository_root_of(launcher_root).unwrap_or_else(|| launcher_root.to_path_buf())
}

/// Built-in configuration sources follow the same recognized repository; user paths stay relative to the runtime root.
pub fn configuration_root_of(launcher_root: &Path) -> PathBuf {
    if launcher_root.join("配置").is_dir() {
        return launcher_root.to_path_buf();
    }
    repository_root_of(launcher_root)
        .map(|root| root.join("启动脚本"))
        .unwrap_or_else(|| launcher_root.to_path_buf())
}

/// 按记录中代理链接的目标反推原负载根，兼容只保存代理文件名的旧记录。
fn journal_resource_root(
    journal: &launcher_core::journal::Journal,
    proxy: ProxyChoice,
) -> Option<PathBuf> {
    use launcher_core::journal::OperationKind;

    let relative = proxy.relative();
    let links = journal
        .operations
        .iter()
        .filter(|operation| operation.kind == OperationKind::Link)
        .map(|operation| (&operation.path, &operation.target))
        .chain(journal.reused.iter().map(|link| (&link.path, &link.target)));
    links
        .filter_map(|(path, target)| {
            let name = Path::new(path).file_name()?.to_str()?;
            if !name.eq_ignore_ascii_case(proxy.name()) {
                return None;
            }
            let target = Path::new(target);
            let root = target.ancestors().nth(relative.components().count())?;
            let expected = root.join(&relative);
            expected
                .to_str()?
                .replace('/', "\\")
                .eq_ignore_ascii_case(&target.to_str()?.replace('/', "\\"))
                .then(|| root.to_path_buf())
        })
        .next()
}

/// 由偏好条目算出运行计划；任何前置条件不满足就报错，不做猜测。
pub fn plan(profile: &GameProfile, paths: &PlatformPaths) -> Result<RunPlan> {
    if profile.launch_only && profile.deploy_only {
        return Err(Error::invalid("仅启动与仅部署不能同时开启"));
    }
    if profile.directory.as_os_str().is_empty() {
        return Err(Error::invalid(format!(
            "游戏「{}」还没有填写目录。",
            profile.name
        )));
    }
    if !profile.directory.is_dir() {
        return Err(Error::invalid(format!(
            "游戏目录不存在：{}",
            profile.directory.display()
        )));
    }
    let relative = profile.render_executable.as_deref().ok_or_else(|| {
        Error::invalid(format!(
            "游戏「{}」还没有确定渲染程序，请在「配置 → 路径」选择。",
            profile.name
        ))
    })?;
    let context = launcher_core::path::PathContext::current()?;
    let render_executable = launcher_core::direct::resolve_executable(
        &context,
        &profile.directory,
        relative,
        "渲染程序",
    )?;
    if !render_executable.is_file() {
        return Err(Error::invalid(format!(
            "渲染程序不存在：{}",
            render_executable.display()
        )));
    }
    let render_directory = render_executable
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| Error::invalid("渲染程序没有父目录。"))?;

    // 项目目录：`<…>\Binaries\Win64\X.exe` → 上两级是项目目录；否则用渲染目录。
    let project_directory = project_of(&render_directory);

    // 明文配置源：档案里给了就用它（相对启动器根或绝对），否则退回约定路径。
    // Engine.ini 部署是可选项：没有声明配置目录（游戏不改配置）或关掉开关时，完全不动游戏配置，
    // 也就不需要配置源——早先在这里无条件要求配置源，导致"不加配置就没法启动"。
    let engine_directory = profile
        .config_dir
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let deploy_engine = !profile.launch_only
        && profile.deploy_engine_ini
        && engine_directory.is_some()
        && launcher_core::quality::EngineHost::confirmed(&profile.engine_host).is_some();
    let engine_source = match profile.config_source.as_deref() {
        Some(value) if !value.trim().is_empty() => {
            let candidate = PathBuf::from(value.trim());
            if candidate.is_absolute() {
                candidate
            } else {
                paths.launcher_root.join(candidate)
            }
        }
        _ => default_engine_source(paths, profile),
    };
    if deploy_engine && !engine_source.is_file() {
        return Err(Error::invalid(format!(
            "缺少明文配置源：{}\n把一份 Engine.ini 放到这个路径，或在「配置 → 画质」里用 05-自定义 指定一个已有文件；\
             如果这个游戏不需要改配置，把它的 config_dir 留空即可。",
            engine_source.display()
        )));
    }

    let launch = resolve_launch_entry(profile, &render_executable);
    let official_launchers = official_process_paths(profile, &render_executable);
    let proxy = ProxyChoice::from_index(&profile.proxy_index.to_string())?;
    let stem = format!("dlssg_sm86-{}-{}", profile.id, paths.pid);
    // 负载根：正式包里 DLL/INI 在 `<根>\bin`（`bin` 不存在时退回根，旧布局照旧）。
    let resource_root = resource_root_of(&paths.launcher_root);
    // 代理 DLL 的**目标**必须存在：否则部署出悬空链接，任何导入该 DLL 的模块
    // （包括反作弊自己的 ACE-Base64.dll）都会以 126（模块找不到）加载失败。
    let proxy_target = resource_root.join(proxy.relative());
    if !profile.launch_only && !proxy_target.is_file() {
        return Err(Error::invalid(format!(
            "代理 DLL 目标不存在：{}\n\
             运行根里需要 dlssg_sm86.ini、version.dll 与 alternatives\\（正式包放在 bin\\ 子目录，旧布局放根目录）。",
            proxy_target.display()
        )));
    }

    let journal_relative = launcher_core::journal_store::state_relative_path(&profile.id);
    let mut journal_path = paths.launcher_root.join(&journal_relative);
    let mut adopted = false;
    for root in launcher_core::journal_store::state_roots(&paths.launcher_root) {
        let candidate = root.join(&journal_relative);
        match std::fs::symlink_metadata(&candidate) {
            Ok(_) => {
                journal_path = candidate;
                adopted = true;
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(Error::io(&candidate, error)),
        }
    }

    let engine_path = match (&profile.config_dir, deploy_engine) {
        (Some(directory), true) => PathBuf::from(directory.trim()).join("Engine.ini"),
        _ => PathBuf::new(),
    };
    // 保留部署可能跨重启，运行时副本放在状态目录；原件备份与原件同卷，以便原子移动。
    let state_directory = paths
        .launcher_root
        .join(&journal_relative)
        .with_file_name("");
    let runtime_directory = if profile.keep_deployment_on_exit {
        &state_directory
    } else {
        &paths.temp_directory
    };
    let backup_path = if deploy_engine {
        engine_path.with_file_name(format!("Engine.ini.{stem}.bak"))
    } else {
        PathBuf::new()
    };
    Ok(RunPlan {
        game_id: profile.id.clone(),
        game_name: profile.name.clone(),
        game_directory: profile.directory.clone(),
        resource_root: resource_root.clone(),
        adopted,
        launch_kind: launch.kind,
        official_launchers,
        close_executable: profile.launcher_close.executable.clone(),
        close_delay: (profile.launcher_close.enabled
            && launcher_core::preferences::LauncherClose::RANGE
                .contains(&profile.launcher_close.seconds))
        .then(|| std::time::Duration::from_secs(profile.launcher_close.seconds)),
        launch_executable: launch.executable,
        render_executable: render_executable.clone(),
        render_directory: render_directory.clone(),
        project_directory: project_directory.clone(),
        engine_path,
        engine_source,
        runtime_path: runtime_directory.join(format!("{stem}.ini")),
        engine_runtime_path: if deploy_engine {
            runtime_directory.join(format!("{stem}-engine.ini"))
        } else {
            PathBuf::new()
        },
        backup_path,
        journal_path,
        proxy_index: profile.proxy_index,
        proxy_relative: proxy.relative().to_string_lossy().into_owned(),
        launch_mode: profile.launch_mode.clone(),
        app_id: profile.app_id.clone(),
        settings: profile.settings.clone().unwrap_or_default(),
        launch_arguments: launch.arguments,
        launch_uri: launch.uri,
        session_policy: profile.session_policy.clone(),
        keep_deployment_on_exit: profile.keep_deployment_on_exit,
        deploy_only: profile.deploy_only,
        launch_only: profile.launch_only,
    })
}

/// 部署前统一预检：一次列出**所有**缺失项，避免逐个步骤才暴露。
///
/// 只做存在性判断，不做修复；返回空表示可以部署。
pub fn preflight(plan: &RunPlan) -> Vec<String> {
    if plan.launch_only {
        return Vec::new();
    }
    let mut missing = Vec::new();
    if !plan.render_executable.is_file() {
        missing.push(format!(
            "渲染程序不存在：{}",
            plan.render_executable.display()
        ));
    }
    let proxy_target = plan.resource_root.join(&plan.proxy_relative);
    if !proxy_target.is_file() {
        missing.push(format!("代理 DLL 目标不存在：{}", proxy_target.display()));
    }
    for relative in launcher_core::resources::CORE_REQUIRED {
        let path = plan.resource_root.join(relative);
        if !path.is_file() {
            missing.push(format!("资源缺失：{}", path.display()));
        }
    }
    // Off 不要求超分资源。非 Off 使用与界面相同的缺失检查。
    if plan.settings.requires_super_resolution_resources() {
        for path in launcher_core::resources::missing_super_resolution_files(&plan.resource_root) {
            missing.push(format!(
                "缺少超分资源：{}。补齐资源，或把 SuperResolution.Mode 设为 Off。",
                path.display()
            ));
        }
    }
    if let Some(custom) = &plan.settings.custom_ini {
        if let Err(error) = launcher_core::settings::Settings::from_effective_ini(custom) {
            missing.push(format!("自定义组件配置无效：{error}"));
        }
    }
    if plan.settings.requires_ray_reconstruction_resources() {
        for path in launcher_core::resources::missing_ray_reconstruction_files(&plan.resource_root)
        {
            missing.push(format!(
                "缺少光线重建资源：{}。补齐资源，或把 RayReconstruction.Mode 设为 Off。",
                path.display()
            ));
        }
    }
    if !plan.engine_path.as_os_str().is_empty() {
        let directory = plan.engine_path.parent().unwrap_or(Path::new(""));
        if let Err(error) = launcher_core::engine_config::validate_config_directory(directory) {
            missing.push(error.to_string());
        }
        if !plan.engine_source.is_file() {
            missing.push(format!(
                "明文配置源不存在：{}",
                plan.engine_source.display()
            ));
        }
    }
    missing
}
/// 资源视图（`Deployment` 需要借用生命周期；真实执行接线时会用到）。
#[allow(dead_code)]
pub fn deployment<'a>(plan: &'a RunPlan, proxy: ProxyChoice) -> Deployment<'a> {
    Deployment::new(&plan.resource_root, &plan.render_directory, proxy)
}

/// 「结束并恢复」的结果（写成报告给界面读）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StopSummary {
    pub game_id: String,
    /// 已结束的进程号。
    pub killed: Vec<u32>,
    /// 结束失败的进程号（权限不足时会出现）。
    pub failed: Vec<u32>,
    /// 引擎卡住时被本命令结束。
    pub engine_stopped: bool,
    /// 是否完成了恢复。
    pub restored: bool,
    pub message: String,
}

impl StopSummary {
    pub fn to_json(&self) -> String {
        #[derive(serde::Serialize)]
        struct Report<'a> {
            code: &'a str,
            game: &'a str,
            killed: usize,
            failed: usize,
            restored: bool,
            engine_stopped: bool,
            message: &'a str,
        }
        let report = Report {
            code: "stopped",
            game: &self.game_id,
            killed: self.killed.len(),
            failed: self.failed.len(),
            restored: self.restored,
            engine_stopped: self.engine_stopped,
            message: &self.message,
        };
        let mut text = serde_json::to_string_pretty(&report)
            .unwrap_or_else(|_| "{\"code\":\"stopped\"}".to_owned());
        text.push('\n');
        text
    }
}

/// 渲染 EXE 的绝对路径（档案里存的是相对游戏目录的路径）。
pub fn render_path(profile: &GameProfile) -> Option<PathBuf> {
    let relative = profile.render_executable.as_deref()?.trim();
    if relative.is_empty() {
        return None;
    }
    let candidate = PathBuf::from(relative);
    Some(if candidate.is_absolute() {
        candidate
    } else {
        profile.directory.join(candidate)
    })
}

/// 官方启动器的绝对路径（没配置就返回 `None`）。
pub fn launcher_path(profile: &GameProfile) -> Option<PathBuf> {
    let declared = profile.launch_executable.as_deref()?.trim();
    if declared.is_empty() {
        return None;
    }
    let candidate = PathBuf::from(declared);
    Some(if candidate.is_absolute() {
        candidate
    } else {
        profile.directory.join(candidate)
    })
}

fn builtin_launcher(profile: &GameProfile) -> Option<PathBuf> {
    use launcher_core::builtin;
    let game = builtin::known_games()
        .iter()
        .find(|game| game.id == profile.id)?;
    builtin::launcher_path(game, None, &profile.directory).or_else(|| {
        let entries = launcher_win::registry::uninstall_entries();
        let mut candidates = entries
            .iter()
            .filter(|entry| builtin::entry_matches(game, entry))
            .filter_map(|entry| builtin::launcher_path(game, Some(entry), &profile.directory))
            .collect::<Vec<_>>();
        candidates.sort();
        candidates.dedup();
        (candidates.len() == 1).then(|| candidates.remove(0))
    })
}

fn official_path(profile: &GameProfile, render: &Path) -> Option<PathBuf> {
    launcher_path(profile)
        .filter(|path| path != render && path.is_file())
        .or_else(|| builtin_launcher(profile))
}

pub fn resolve_launch_entry(profile: &GameProfile, render: &Path) -> LaunchEntry {
    use LaunchKind::*;
    let choose = |kind, path, args| LaunchEntry::executable(kind, path, args);
    let manual = || choose(Manual, PathBuf::new(), Vec::new());
    if let Some(path) = profile
        .launch_override
        .as_deref()
        .map(PathBuf::from)
        .filter(|path| {
            path.is_absolute()
                && path.is_file()
                && path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        })
    {
        return choose(Override, path, Vec::new());
    }
    let steam = profile.launch_mode.eq_ignore_ascii_case("Steam");
    let epic = profile.launch_mode.eq_ignore_ascii_case("Epic");
    if steam {
        let path = launcher_path(profile)
            .filter(|path| path.is_file())
            .or_else(|| {
                launcher_win::registry::steam_install_directory()
                    .map(|directory| directory.join("Steam.exe"))
                    .filter(|path| path.is_file())
            });
        let args = profile
            .app_id
            .as_deref()
            .and_then(|id| launcher_core::steam::launch_arguments(id).ok());
        return match (path, args) {
            (Some(path), Some(args)) => choose(Platform, path, args),
            _ => manual(),
        };
    }
    if epic {
        return match profile
            .epic_app_name
            .as_deref()
            .and_then(|name| launcher_core::platform::epic_launch_uri(name).ok())
        {
            Some(uri) => LaunchEntry {
                uri: Some(uri),
                ..choose(Platform, PathBuf::new(), Vec::new())
            },
            None => manual(),
        };
    }
    if let Some(path) = official_path(profile, render) {
        return choose(
            Official,
            path,
            profile.launch_arguments.clone().unwrap_or_default(),
        );
    }
    if profile.launch_executable.is_some() && launcher_path(profile).as_deref() != Some(render)
        || matches!(profile.id.as_str(), "wuthering" | "nte")
    {
        return manual();
    }
    choose(
        Direct,
        render.to_path_buf(),
        profile.launch_arguments.clone().unwrap_or_default(),
    )
}

fn official_process_paths(profile: &GameProfile, render: &Path) -> Vec<PathBuf> {
    if profile.launch_mode.eq_ignore_ascii_case("Steam")
        || profile.launch_mode.eq_ignore_ascii_case("Epic")
    {
        return Vec::new();
    }
    let path = official_path(profile, render).or_else(|| launcher_path(profile));
    let name = profile.launcher_process_name.as_deref().or_else(|| {
        launcher_core::builtin::known_games()
            .iter()
            .find(|game| game.id == profile.id)
            .map(|game| game.launcher_process)
    });
    launcher_targets(&profile.launch_mode, render, path.as_deref(), name)
}

/// WuWa's bootstrap exits after handing off to its versioned launcher UI.
/// Inspect only immediate numeric version directories beside the recorded bootstrap.
fn wuthering_launcher_children(launcher: &Path) -> Vec<PathBuf> {
    if !launcher
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("launcher.exe"))
    {
        return Vec::new();
    }
    let Some(parent) = launcher.parent() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let components: Vec<_> = name.split('.').collect();
        if components.len() != 4
            || !components
                .iter()
                .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        if !entry
            .file_type()
            .is_ok_and(|t| t.is_dir() && !t.is_symlink())
        {
            continue;
        }
        for executable in ["launcher_main.exe", "launcher.exe", "launcher_updater.exe"] {
            let path = entry.path().join(executable);
            if path.is_file() {
                paths.push(path);
            }
        }
    }
    paths.sort();
    paths
}

/// 官方启动器与渲染程序分开核验，平台客户端从来不是游戏的结束目标。
fn launcher_targets(
    mode: &str,
    render: &Path,
    launcher: Option<&Path>,
    launcher_name: Option<&str>,
) -> Vec<PathBuf> {
    if mode.eq_ignore_ascii_case("Steam") || mode.eq_ignore_ascii_case("Epic") {
        return Vec::new();
    }
    let Some(launcher) = launcher.filter(|launcher| *launcher != render) else {
        return Vec::new();
    };
    let mut paths = vec![launcher.to_path_buf()];
    if launcher_name.is_some_and(|name| name.eq_ignore_ascii_case("launcher.exe")) {
        paths.extend(wuthering_launcher_children(launcher));
    }

    if launcher
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("NTELauncher.exe"))
        && launcher_name.is_some_and(|name| name.eq_ignore_ascii_case("NTEGame.exe"))
    {
        paths.push(launcher.with_file_name("NTELauncher").join("NTEGame.exe"));
    }
    paths
}

fn profile_processes(profile: &GameProfile) -> Result<DeploymentProcesses> {
    let render =
        render_path(profile).ok_or_else(|| Error::invalid("没有配置渲染程序完整路径。"))?;
    let launchers = official_process_paths(profile, &render);
    Ok(DeploymentProcesses { render, launchers })
}

fn recorded_processes(
    journal: &Journal,
    profile: Option<&GameProfile>,
) -> Result<DeploymentProcesses> {
    journal.validate()?;
    let paths = match &journal.processes {
        Some(paths) => paths.clone(),
        None => profile_processes(profile.ok_or_else(|| {
            Error::unavailable(
                "旧部署记录缺少渲染 EXE，无法核验进程。请保留记录并使用原配置或原启动入口恢复。",
            )
        })?)?,
    };
    verify_recorded_render(journal, &paths)?;
    Ok(paths)
}

fn verify_recorded_render(journal: &Journal, paths: &DeploymentProcesses) -> Result<()> {
    let context = launcher_core::path::PathContext::current()?;
    let directory = paths
        .render
        .parent()
        .ok_or_else(|| Error::invalid("渲染 EXE 没有父目录。"))?;
    if context.normalize_path(directory)? != context.normalize(&journal.render)? {
        return Err(Error::invalid("渲染 EXE 不在记录的渲染目录，已保留部署。"));
    }
    Ok(())
}

fn ensure_processes_stopped(paths: &DeploymentProcesses, automatic: bool) -> Result<()> {
    use launcher_core::ops::ProcessProbe;
    let entries = launcher_win::WinProcessProbe.list()?;
    let mut targets = vec![paths.render.clone()];
    if !automatic {
        targets.extend(paths.launchers.iter().cloned());
    }
    if let Some(process) = ExecutableTargets::new(&targets)?
        .matching(&entries)?
        .first()
    {
        return Err(Error::invalid(format!(
            "目标进程仍在运行（{}，PID {}），部署已保留。",
            process.name, process.pid
        )));
    }
    Ok(())
}

pub fn recorded_or_profile_render(
    profile: Option<&GameProfile>,
    journal: Option<&Journal>,
) -> Option<PathBuf> {
    journal
        .and_then(|journal| journal.processes.as_ref())
        .map(|processes| processes.render.clone())
        .or_else(|| profile.and_then(render_path))
}

/// 界面只把确认匹配完整渲染路径的目标视为运行中。
pub fn is_game_running(
    profile: Option<&GameProfile>,
    journal: Option<&Journal>,
    entries: &[launcher_core::ops::ProcessEntry],
) -> bool {
    recorded_or_profile_render(profile, journal)
        .and_then(|render| ExecutableTargets::new(&[render]).ok())
        .is_some_and(|targets| targets.running_count(entries).is_ok_and(|count| count != 0))
}

/// 结束已核验的渲染进程及官方启动器，并请求原会话正常恢复。
pub fn stop(
    launcher_root: &Path,
    profile: &GameProfile,
    kill_wait: std::time::Duration,
) -> Result<StopSummary> {
    use launcher_core::{journal_store, ops::ProcessProbe};
    use launcher_win::activate::SessionCancellation;

    let existing = if profile.launch_only {
        SessionCancellation::request(&game_key(&profile.id))?;
        None
    } else {
        journal_store::load_for_game(launcher_root, &profile.id)?
    };
    let mut paths = match &existing {
        Some((path, journal)) => {
            validate_record(launcher_root, path, journal)?;
            recorded_processes(journal, Some(profile))?
        }
        None => profile_processes(profile)?,
    };

    // Enrich older WuWa records using their own recorded bootstrap, never today's profile path.
    if profile.id == "wuthering" {
        let extra: Vec<_> = paths
            .launchers
            .iter()
            .flat_map(|p| wuthering_launcher_children(p))
            .collect();
        paths.launchers.extend(extra);
        paths.launchers.sort();
        paths.launchers.dedup();
    }
    let mut executables = paths.launchers.clone();
    executables.push(paths.render.clone());
    let targets = ExecutableTargets::new(&executables)?;
    let entries = launcher_win::WinProcessProbe.list()?;
    let mut summary = StopSummary {
        game_id: profile.id.clone(),
        ..StopSummary::default()
    };
    for process in targets.matching(&entries)? {
        launcher_win::terminate_verified(process.pid, &targets, kill_wait)?;
        summary.killed.push(process.pid);
    }
    ensure_processes_stopped(&paths, false)?;

    if let Some((path, journal)) = existing {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let result = loop {
            let Some(current) = journal_store::load(&path)? else {
                break "引擎已完成恢复".to_owned();
            };
            if current.session != journal.session {
                return Err(Error::invalid("部署会话已变化，停止等待并保留新记录。"));
            }
            // 引擎可能刚决定保留部署。取消事件随引擎关闭后，在此接手恢复同一条记录。
            if !SessionCancellation::request(&current.session)? {
                break match restore_record(launcher_root, path.clone(), current, &paths) {
                    Ok(result) => result,
                    Err(_) if journal_store::load(&path)?.is_none() => "引擎已完成恢复".to_owned(),
                    Err(error) => return Err(error),
                };
            }
            if std::time::Instant::now() >= deadline {
                return Err(Error::unavailable(
                    "已请求结束会话，但引擎尚未完成恢复。请保留部署记录并查看日志。",
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        };
        summary.message = format!("已结束 {} 个进程；{result}", summary.killed.len());
        summary.restored = true;
    } else if profile.launch_only {
        summary.message = format!("仅启动会话已结束，已结束 {} 个进程", summary.killed.len());
    } else {
        summary.message = format!("已结束 {} 个进程；没有未完成的部署", summary.killed.len());
    }

    Ok(summary)
}

/// `--engine restore`：按已有部署记录手动恢复。
///
/// 要求游戏已退出（与 PowerShell 版一致）；记录不存在时直接报错而不是静默成功。
pub fn restore_existing(
    launcher_root: &Path,
    game_id: &str,
    dry_run: bool,
    profile: Option<&GameProfile>,
) -> Result<String> {
    use launcher_core::journal_store;

    let (path, journal) = journal_store::load_for_game(launcher_root, game_id)?
        .ok_or_else(|| Error::invalid(format!("没有找到部署记录：{game_id}（无需恢复）")))?;
    if dry_run {
        let mut steps = vec![format!("恢复计划：{}", path.display())];
        steps.extend(recovery_preview(launcher_root, &path, &journal)?);
        return Ok(steps.join("\n"));
    }
    let processes = recorded_processes(&journal, profile)?;
    restore_record(launcher_root, path, journal, &processes)
}

fn recovery_payload(root: &Path, journal: &Journal) -> Result<(ProxyChoice, PathBuf)> {
    let proxy = ProxyChoice::recorded(journal.proxy_name.as_deref())?;
    let payload = journal_resource_root(journal, proxy).unwrap_or_else(|| resource_root_of(root));
    // 允许旧布局、bin 与仓库开发布局，不能只凭一条待校验链接指定任意负载根。
    let context = launcher_core::path::PathContext::current()?;
    let key = context.normalize_path(&payload)?;
    for candidate in [root.to_owned(), root.join("bin")]
        .into_iter()
        .chain(repository_root_of(root))
    {
        if context.normalize_path(&candidate)? == key {
            return Ok((proxy, candidate));
        }
    }
    Err(Error::invalid(
        "记录中的代理目标不属于当前启动器的资源目录，已保留部署。",
    ))
}

fn validate_record(root: &Path, path: &Path, journal: &Journal) -> Result<()> {
    let (proxy, payload) = recovery_payload(root, journal)?;
    let deployment = Deployment::new(&payload, Path::new(&journal.render), proxy);
    launcher_core::restore::validate_recovery(journal, path, &deployment.recovery_links())
}

fn recovery_preview(root: &Path, path: &Path, journal: &Journal) -> Result<Vec<String>> {
    let (proxy, payload) = recovery_payload(root, journal)?;
    let deployment = Deployment::new(&payload, Path::new(&journal.render), proxy);
    let mut outcome = launcher_core::restore::preview_recovery(
        journal,
        path,
        &deployment.recovery_links(),
        false,
    )?;
    outcome.plan.extend(outcome.warnings);
    Ok(outcome.plan)
}

fn restore_record(
    launcher_root: &Path,
    path: PathBuf,
    journal: Journal,
    processes: &DeploymentProcesses,
) -> Result<String> {
    use launcher_core::journal_store;

    let render = std::path::PathBuf::from(&journal.render);
    let (proxy, resource_root) = recovery_payload(launcher_root, &journal)?;
    let state = journal_store::DeploymentSession::resume(
        &launcher_win::WinMutexOps,
        path.clone(),
        journal,
    )?;
    let deployment = Deployment::new(&resource_root, &render, proxy);
    let outcome = restore_deployment(state, &deployment, false, |auto| {
        ensure_processes_stopped(processes, auto)
    })?;
    Ok(format!(
        "恢复完成：{} 步，记录已删除（{}）{}",
        outcome.restored.len(),
        path.display(),
        outcome
            .warnings
            .iter()
            .map(|warning| format!("\n{warning}"))
            .collect::<String>()
    ))
}

/// 恢复已记录操作，持锁核对残留，最后删除实际记录。
fn restore_deployment(
    mut state: launcher_core::journal_store::DeploymentSession<'_>,
    deployment: &Deployment<'_>,
    automatic: bool,
    gate: impl FnOnce(bool) -> Result<()>,
) -> Result<launcher_core::restore::RestoreOutcome> {
    use launcher_core::{resources, restore};

    let ops = launcher_win::WinSymlinkOps;
    let allowed_links = deployment.recovery_links();
    let outcome = restore::restore_with_gate(
        &mut state,
        &ops,
        &restore::RestoreOptions {
            automatic,
            ..restore::RestoreOptions::default()
        },
        gate,
        &allowed_links,
    )?;
    let journal = state.journal();
    resources::assert_resources_removed(
        deployment,
        (!journal.runtime.is_empty()).then(|| Path::new(&journal.runtime)),
        (!journal.backup.is_empty()).then(|| Path::new(&journal.backup)),
        &ops,
    )?;
    state.finish()?;
    Ok(outcome)
}

fn rollback_error(
    state: launcher_core::journal_store::DeploymentSession<'_>,
    deployment: &Deployment<'_>,
    processes: &DeploymentProcesses,
    stage: &str,
    error: Error,
) -> Error {
    let record = state.path().to_path_buf();
    match restore_deployment(state, deployment, true, |auto| {
        ensure_processes_stopped(processes, auto)
    }) {
        Ok(_) => Error::invalid(format!("{stage}失败：{error}\n部署已回滚，残留检查通过。")),
        Err(rollback) => Error::invalid(format!(
            "{stage}失败：{error}\n部署回滚失败：{rollback}\n请保留部署记录并重试恢复：{}",
            record.display()
        )),
    }
}
/// 默认明文配置源：`<根>\配置\<id>\Engine.ini`，没有就试 `<根>\配置\<游戏名>\Engine.ini`
/// （便携包里配置目录按中文名放，与 `启动脚本\配置\异环` 同名）。都不存在时返回按 id 的路径，
/// 让报错信息指向约定位置。
fn default_engine_source(paths: &PlatformPaths, profile: &GameProfile) -> PathBuf {
    let root = configuration_root_of(&paths.launcher_root).join("配置");
    let by_id = root.join(&profile.id).join("Engine.ini");
    if by_id.is_file() {
        return by_id;
    }
    let by_name = root.join(&profile.name).join("Engine.ini");
    if by_name.is_file() {
        return by_name;
    }
    by_id
}

/// `<…>\Binaries\Win64` 的上两级是项目目录；否则返回渲染目录本身。
fn project_of(render_directory: &Path) -> PathBuf {
    let name = render_directory
        .file_name()
        .map(|value| value.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let parent_name = render_directory
        .parent()
        .and_then(Path::file_name)
        .map(|value| value.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if name == "win64" && parent_name == "binaries" {
        if let Some(project) = render_directory.parent().and_then(Path::parent) {
            return project.to_path_buf();
        }
    }
    render_directory.to_path_buf()
}

/// 会话结束判定：由游戏 id 决定策略（三款策略不得统一，见 PARITY N-1/R8）。
#[allow(dead_code)]
pub fn session_policy(game_id: &str) -> launcher_core::session::SessionPolicy {
    policy_from_profile(game_id, None)
}

/// 档案里的策略优先（`first-exit` / `wait-all` / `hot-restart:<秒>`），
/// 否则按游戏 id 推断——二游的差异应该写在档案里，不该靠 id 猜。
pub fn policy_from_profile(
    game_id: &str,
    declared: Option<&str>,
) -> launcher_core::session::SessionPolicy {
    use launcher_core::session::SessionPolicy;
    if let Some(text) = declared {
        let trimmed = text.trim().to_ascii_lowercase();
        if trimmed == "first-exit" {
            return SessionPolicy::FirstExit;
        }
        if trimmed == "wait-all" {
            return SessionPolicy::WaitAllTargets;
        }
        if let Some(seconds) = trimmed.strip_prefix("hot-restart:") {
            if let Ok(value) = seconds.trim().parse::<u64>() {
                return SessionPolicy::HotRestart {
                    grace: std::time::Duration::from_secs(value),
                };
            }
        }
    }
    match game_id {
        "wuthering" => SessionPolicy::wuthering(),
        "nte" => SessionPolicy::FirstExit,
        _ => SessionPolicy::WaitAllTargets,
    }
}

/// 进程名：去掉 `.exe` 后缀（与 `ProcessProbe` 的约定一致）。
pub fn process_name(executable: &Path) -> String {
    executable
        .file_stem()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| executable.to_string_lossy().into_owned())
}

/// 由计划构造会话规格，按完整渲染程序路径监控。
pub fn session_spec(plan: &RunPlan) -> Result<launcher_core::session::SessionSpec> {
    let mut spec = launcher_core::session::SessionSpec::new(policy_from_profile(
        &plan.game_id,
        plan.session_policy.as_deref(),
    ))
    .with_game_executable(&plan.render_executable)?;
    if !plan.deploy_only
        && (!matches!(plan.game_id.as_str(), "wuthering" | "nte")
            || plan.launch_mode.eq_ignore_ascii_case("Steam")
            || plan.launch_mode.eq_ignore_ascii_case("Epic"))
    {
        spec.tuning.startup_timeout = std::time::Duration::from_secs(120);
    }
    Ok(spec)
}
/// 一次执行的可选项。
#[derive(Debug, Clone, Copy, Default)]
pub struct RunOptions {
    /// 只走规划与既有状态检查，不写任何东西。
    pub dry_run: bool,
    /// 部署完成后直接恢复，不启动游戏（测试与自检用）。
    pub skip_launch: bool,
}

/// 执行结果（写成报告 JSON）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunSummary {
    pub game_id: String,
    pub proxy: String,
    pub resources: usize,
    pub diagnostic: bool,
    pub engine_copy: bool,
    pub launched: bool,
    pub restored: bool,
    pub retained: bool,
    pub render: PathBuf,
    pub engine: PathBuf,
    pub launch: PathBuf,
    /// 平台启动 URI（Epic）；空表示直接起 EXE 或 `-applaunch`。
    pub uri: Option<String>,
    pub steps: Vec<String>,
}

impl RunSummary {
    /// 报告 JSON：交给 serde_json 处理转义，避免手写替换导致反斜杠被转义错。
    pub fn to_json(&self) -> String {
        #[derive(serde::Serialize)]
        struct Report<'a> {
            code: &'a str,
            game: &'a str,
            proxy: &'a str,
            resources: usize,
            diagnostic: bool,
            engine_copy: bool,
            launched: bool,
            restored: bool,
            retained: bool,
            render: String,
            engine: String,
            launch: String,
            uri: Option<&'a str>,
            steps: &'a [String],
        }
        let report = Report {
            code: "executed",
            game: &self.game_id,
            proxy: &self.proxy,
            resources: self.resources,
            diagnostic: self.diagnostic,
            engine_copy: self.engine_copy,
            launched: self.launched,
            restored: self.restored,
            retained: self.retained,
            render: self.render.display().to_string(),
            engine: self.engine.display().to_string(),
            launch: self.launch.display().to_string(),
            uri: self.uri.as_deref(),
            steps: &self.steps,
        };
        let mut text = serde_json::to_string_pretty(&report)
            .unwrap_or_else(|_| "{\"code\":\"executed\"}".to_owned());
        text.push('\n');
        text
    }
}

pub const MANUAL_START_PHASE: &str = "waiting-manual";
pub const DIRECT_START_PHASE: &str = "waiting-direct";
pub const MANUAL_START_MESSAGE: &str = "等待游戏启动，请从平时使用的入口打开游戏";
pub const DEPLOY_ONLY_MESSAGE: &str = "已部署，等待手动启动游戏";

#[derive(Clone, Copy, PartialEq, Eq)]
enum StartupFeedback {
    Pending,
    Manual,
    Accepted,
}

pub fn game_key(game: &str) -> String {
    launcher_core::path::sha256_upper(game.as_bytes())[..32].to_ascii_lowercase()
}

pub fn game_mutex(game: &str) -> String {
    format!("Global\\DlssgGame-{}", game_key(game))
}

pub fn directory_mutex(directory: &Path) -> String {
    let path = directory
        .canonicalize()
        .unwrap_or_else(|_| directory.to_owned());
    format!(
        "Global\\DlssgDirectory-{}",
        game_key(&path.to_string_lossy().to_lowercase())
    )
}

pub fn game_status_path(root: &Path, game: &str) -> PathBuf {
    crate::about::logs_directory(root).join(format!("status-{}.json", game_key(game)))
}

pub fn publish_startup_phase(root: &Path, game_id: &str, phase: &str, message: &str) {
    let status = launcher_win::ipc::StatusSnapshot::new(game_id, phase, message);
    let _ = launcher_win::ipc::write_status(&game_status_path(root, game_id), &status);
    let path = crate::about::logs_directory(root).join("status.json");
    let _ = launcher_win::ipc::write_status(&path, &status);
}

pub(crate) mod auto_close;

fn monitor_game(
    plan: &RunPlan,
    machine: &mut SessionMachine,
    spec: &SessionSpec,
    probe: &dyn launcher_core::ops::ProcessProbe,
    cancelled: &dyn Fn() -> Result<bool>,
    mut log: impl FnMut(&str),
) -> Result<SessionOutcome> {
    let mut timer = plan.close_delay.map(auto_close::Timer::new);
    launcher_core::session::run_session_observed(
        machine,
        spec,
        probe,
        &launcher_win::SystemClock,
        &std::thread::sleep,
        cancelled,
        |entries, event| {
            if let Some(timer) = timer.as_mut() {
                timer.poll(plan, spec, entries, cancelled, &mut log);
            }
            let Some(event) = event else { return };
            match event {
                RestartEvent::Waiting(grace) => log(&format!(
                    "游戏进程已退出，等待热重启（{} 秒）",
                    grace.as_secs()
                )),
                RestartEvent::Resumed(count) => {
                    log(&format!("检测到热重启，继续监控（第 {count} 次）"))
                }
                RestartEvent::Expired => log("热重启等待结束，未检测到游戏进程"),
            }
        },
    )
}

// 位于恢复的进程检查点。每次接续结束后必须重新取快照，直到确认可以恢复。
fn recheck_hot_restart(
    spec: &SessionSpec,
    outcome: &mut SessionOutcome,
    mut snapshot: impl FnMut() -> Result<Vec<launcher_core::ops::ProcessEntry>>,
    cancelled: impl Fn() -> bool,
    mut resume: impl FnMut(&ExecutableTargets, u32, u32) -> Result<SessionOutcome>,
) -> Result<()> {
    let targets = spec
        .game_targets
        .as_ref()
        .ok_or_else(|| Error::invalid("缺少渲染进程路径"))?;
    loop {
        let entries = snapshot()?;
        let matching = targets.matching(&entries)?;
        let Some(process) = matching.first() else {
            return Ok(());
        };
        let SessionOutcome::GameExited { restarts } = *outcome else {
            return Err(Error::invalid("目标进程仍在运行，部署已保留。"));
        };
        if cancelled() {
            return Err(Error::invalid("中止时目标进程仍在运行，部署已保留。"));
        }
        *outcome = resume(targets, process.pid, restarts)?;
    }
}

/// 直启的子进程可能只是同路径的短命中转进程。
struct StartupProbe<'a> {
    tracker: &'a launcher_win::WinProcessTracker,
    targets: &'a ExecutableTargets,
    initial: std::cell::RefCell<Option<(launcher_win::Spawned, std::time::Instant)>>,
    report_ready: &'a dyn Fn(bool),
    feedback: &'a std::cell::Cell<StartupFeedback>,
}

impl launcher_core::ops::ProcessProbe for StartupProbe<'_> {
    fn list(&self) -> Result<Vec<launcher_core::ops::ProcessEntry>> {
        use std::time::Duration;
        let mut entries = self.tracker.list()?;
        let mut initial = self.initial.borrow_mut();
        let mut direct_exited = false;
        if let Some((child, launched_at)) = initial.as_ref() {
            direct_exited = child.try_wait()?.is_some();
            let probation = launched_at.elapsed() < Duration::from_secs(3);
            if probation || direct_exited {
                entries.retain(|entry| entry.pid != child.pid);
            }
            if direct_exited || !probation {
                initial.take();
            }
        }
        if self.feedback.get() != StartupFeedback::Accepted {
            let running = self
                .targets
                .running_count(&entries)
                .is_ok_and(|count| count > 0);
            if running {
                (self.report_ready)(false);
            } else if direct_exited {
                (self.report_ready)(true);
            }
        }
        Ok(entries)
    }

    fn current(&self) -> Result<launcher_core::ops::ProcessEntry> {
        self.tracker.current()
    }
    fn started_at(&self, pid: u32) -> Result<std::time::SystemTime> {
        self.tracker.started_at(pid)
    }
}

fn launch_official(
    plan: &RunPlan,
    options: &RunOptions,
    cancellation: &launcher_win::activate::SessionCancellation,
    summary: &mut RunSummary,
) -> Result<Option<String>> {
    // 有独立官方启动器时，按完整路径核对并复用。平台客户端在部署后调用。
    let official_targets = ExecutableTargets::new(&plan.official_launchers)?;
    let mut official_launch_error = None;
    if plan.launch_kind == LaunchKind::Official && !options.skip_launch && !plan.deploy_only {
        use launcher_core::ops::ProcessProbe;
        let launch: Result<()> = (|| {
            if cancellation.requested() {
                return Ok(());
            }
            let entries = launcher_win::WinProcessProbe.list()?;
            if official_targets.matching(&entries)?.is_empty() {
                launcher_win::spawn_process(
                    &plan.launch_executable,
                    &plan.launch_arguments,
                    Some(&plan.game_directory),
                    false,
                )?
                .forget();
                summary.steps.push(format!(
                    "launcher:{}",
                    process_name(&plan.launch_executable)
                ));
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while !cancellation.requested() && std::time::Instant::now() < deadline {
                    let entries = launcher_win::WinProcessProbe.list()?;
                    if !official_targets.matching(&entries)?.is_empty() {
                        summary.steps.push("launcher:seen".to_owned());
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
            } else {
                summary.steps.push("launcher:reused".to_owned());
            }
            summary.launched = true;
            Ok(())
        })();
        if let Err(error) = launch {
            official_launch_error = Some(error.to_string());
        }
    }
    Ok(official_launch_error)
}

/// 按计划执行（`dry_run` 只模拟，不落盘），随后恢复。
pub fn execute(
    plan: &RunPlan,
    launcher_root: &Path,
    options: &RunOptions,
    on_accepted: impl FnOnce(bool),
) -> Result<RunSummary> {
    use launcher_core::{diagnostic, engine_config, journal, journal_store, resources};

    let mut summary = RunSummary {
        game_id: plan.game_id.clone(),
        proxy: plan.proxy_relative.clone(),
        render: plan.render_executable.clone(),
        engine: plan.engine_path.clone(),
        launch: plan.launch_executable.clone(),
        uri: plan.launch_uri.clone(),
        ..RunSummary::default()
    };
    let note = |log: &mut Option<launcher_core::log::LauncherLog>, message: &str| {
        if let Some(log) = log.as_mut() {
            let _ = log.write(launcher_core::log::Level::Info, message);
        }
    };
    let record_end = |outcome: &Option<SessionOutcome>,
                      log: &mut Option<launcher_core::log::LauncherLog>,
                      summary: &mut RunSummary| {
        if let Some(outcome) = outcome {
            note(log, &format!("会话结束：{outcome:?}"));
            summary.steps.push(format!("session:{outcome:?}"));
        }
    };
    let spec = session_spec(plan)?;
    let monitor = |summary: &mut RunSummary,
                   cancellation: &launcher_win::activate::SessionCancellation,
                   official_launch_error: Option<String>,
                   log: &mut Option<launcher_core::log::LauncherLog>|
     -> Result<Option<launcher_core::session::SessionOutcome>> {
        // 二游：官方启动器已经在部署前拉起（见上面的 "launcher:" 步骤），这里只等会话。
        let mut session_outcome = None;
        if options.skip_launch {
            summary.steps.push("launch:skipped".to_owned());
        } else {
            let ready = std::cell::Cell::new(Some(on_accepted));
            let feedback = std::cell::Cell::new(StartupFeedback::Pending);
            let direct_start = std::cell::Cell::new(false);
            let report_ready = |manual: bool| {
                if cancellation.requested() {
                    return;
                }
                let before = feedback.replace(if manual {
                    StartupFeedback::Manual
                } else {
                    StartupFeedback::Accepted
                });
                if manual || before == StartupFeedback::Manual || direct_start.get() {
                    let (phase, message) = if manual {
                        (
                            MANUAL_START_PHASE,
                            if plan.deploy_only {
                                DEPLOY_ONLY_MESSAGE
                            } else {
                                MANUAL_START_MESSAGE
                            },
                        )
                    } else {
                        ("running", "已核验游戏主进程")
                    };
                    publish_startup_phase(launcher_root, &plan.game_id, phase, message);
                }
                if let Some(accept) = ready.take() {
                    accept(manual);
                }
            };
            let mut spec = spec.clone();
            let mut initial = None;
            let mut manual = plan.deploy_only
                || plan.launch_kind == LaunchKind::Manual
                || official_launch_error.is_some();
            if let Some(error) = official_launch_error {
                note(log, &format!("官方启动入口不可用：{error}"));
            }
            if !cancellation.requested() && !manual && plan.launch_kind != LaunchKind::Official {
                let launched = if let Some(uri) = plan.launch_uri.as_deref() {
                    launcher_win::open_target(uri).map(|()| None)
                } else {
                    let directory = if plan.launch_kind == LaunchKind::Override {
                        plan.launch_executable
                            .parent()
                            .unwrap_or(&plan.game_directory)
                    } else {
                        &plan.game_directory
                    };
                    launcher_win::spawn_process(
                        &plan.launch_executable,
                        &plan.launch_arguments,
                        Some(directory),
                        false,
                    )
                    .map(Some)
                };
                match launched {
                    Ok(child) => {
                        summary.launched = true;
                        summary.steps.push(if plan.launch_uri.is_some() {
                            "launch:epic".to_owned()
                        } else {
                            format!("launch:{}", process_name(&plan.launch_executable))
                        });
                        if plan.launch_kind == LaunchKind::Direct {
                            direct_start.set(true);
                            publish_startup_phase(
                                launcher_root,
                                &plan.game_id,
                                DIRECT_START_PHASE,
                                "等待游戏主进程",
                            );
                            initial = child.map(|child| (child, std::time::Instant::now()));
                        }
                    }
                    Err(error) => {
                        note(log, &format!("自动启动入口不可用：{error}"));
                        manual = true;
                    }
                }
            }
            if manual {
                if !plan.deploy_only {
                    spec.tuning.startup_timeout = std::time::Duration::from_secs(120);
                }
                summary.steps.push("launch:waiting-manual".to_owned());
                report_ready(true);
            } else if summary.launched && initial.is_none() {
                report_ready(false);
            }

            let targets = spec.game_targets.as_ref().expect("运行计划包含渲染路径");
            let tracker = launcher_win::WinProcessTracker::new(targets.clone());
            let probe = StartupProbe {
                tracker: &tracker,
                targets,
                initial: std::cell::RefCell::new(initial),
                report_ready: &report_ready,
                feedback: &feedback,
            };
            let mut machine = launcher_core::session::SessionMachine::new(
                spec.clone(),
                std::time::SystemTime::now(),
            );
            let outcome = monitor_game(
                plan,
                &mut machine,
                &spec,
                &probe,
                &|| Ok(cancellation.requested()),
                |message| note(log, message),
            )
            .map_err(|error| {
                if plan.launch_only {
                    Error::invalid(format!("会话监控失败：{error}"))
                } else {
                    Error::invalid(format!(
                        "会话监控失败：{error}\n无法确认游戏已退出，部署记录仍在：{}",
                        plan.journal_path.display()
                    ))
                }
            })?;
            session_outcome = Some(outcome);
            if plan.launch_only {
                record_end(&session_outcome, log, summary);
            }
        }

        Ok(session_outcome)
    };
    if plan.launch_only {
        summary.proxy.clear();
        summary.steps.push("launch-only".to_owned());
        if options.dry_run || options.skip_launch {
            return Ok(summary);
        }
        let name = launcher_core::journal_store::deployment_mutex_name(&plan.render_directory)?;
        let _lease = launcher_win::acquire_named_session(&name, std::time::Duration::ZERO)?
            .ok_or_else(|| Error::invalid("渲染目录正在使用中"))?;
        ensure_processes_stopped(
            &DeploymentProcesses {
                render: plan.render_executable.clone(),
                launchers: Vec::new(),
            },
            true,
        )?;
        let cancellation =
            launcher_win::activate::SessionCancellation::create(&game_key(&plan.game_id))?;
        publish_startup_phase(launcher_root, &plan.game_id, "starting", "正在启动游戏");
        let error = launch_official(plan, options, &cancellation, &mut summary)?;
        let mut log = launcher_core::log::LauncherLog::open(
            launcher_root,
            "engine",
            std::time::SystemTime::now(),
            std::process::id(),
        )
        .ok();
        if matches!(
            monitor(&mut summary, &cancellation, error, &mut log)?,
            Some(launcher_core::session::SessionOutcome::StartupTimedOut)
        ) {
            return Err(Error::unavailable("120 秒内未检测到目标游戏。"));
        }
        return Ok(summary);
    }
    // 预检放在最前面：一次把缺的东西全列出来。
    let missing = preflight(plan);
    if !missing.is_empty() && !options.dry_run {
        return Err(Error::invalid(format!(
            "部署前预检未通过（{} 项）：\n{}",
            missing.len(),
            missing.join("\n")
        )));
    }
    summary.steps.push(if missing.is_empty() {
        "preflight:ok".to_owned()
    } else {
        format!("preflight:{}", missing.len())
    });

    let ops = launcher_win::WinSymlinkOps;
    let mutex = launcher_win::WinMutexOps;
    let proxy = ProxyChoice::from_index(&plan.proxy_index.to_string())?;
    let deployment = resources::Deployment::new(&plan.resource_root, &plan.render_directory, proxy);
    let existing = journal_store::load_for_game(launcher_root, &plan.game_id)?;
    if let (true, Some((path, record))) = (options.dry_run, existing.as_ref()) {
        summary
            .steps
            .push(format!("restore-required:{}", path.display()));
        summary
            .steps
            .extend(recovery_preview(launcher_root, path, record)?);
        summary.steps.push("dry-run:stop".to_owned());
        return Ok(summary);
    }

    // 起始记录：会话号 32 位小写十六进制，脚本启动时间用 PS 的 7 位小数格式。
    let now = std::time::SystemTime::now();
    let started = journal_store::format_script_started(now);
    let seed = format!(
        "{}-{}-{}-{started}",
        plan.game_id,
        std::process::id(),
        journal_store::identity(&plan.render_directory)?
    );
    let session = launcher_core::path::sha256_upper(seed.as_bytes()).to_lowercase();
    let session = session[..32].to_owned();
    let record = journal::Journal::initialize(
        &plan.game_id,
        &session,
        std::process::id(),
        started,
        &plan.render_directory,
        &plan.engine_path,
        &plan.engine_runtime_path,
        &plan.backup_path,
        false,
        None,
        false,
        plan.engine_path
            .as_os_str()
            .is_empty()
            .then_some(journal::DeploymentMode::DlssgOnly),
        &plan.proxy_relative,
    );
    // dry-run 不写记录：只按计划模拟每一步。
    if options.dry_run {
        summary.steps.push("session:simulated".to_owned());
        summary.steps.push(format!("proxy:{}", plan.proxy_relative));
        summary.resources = deployment.resource_specs().len();
        summary
            .steps
            .push(format!("resources:{}", summary.resources));
        summary.diagnostic = true;
        summary.steps.push("diagnostic".to_owned());
        summary.engine_copy = !plan.engine_path.as_os_str().is_empty();
        summary.steps.push(
            if summary.engine_copy {
                "engine.ini"
            } else {
                "engine.ini:skipped"
            }
            .to_owned(),
        );
        summary.steps.push("dry-run:stop".to_owned());
        return Ok(summary);
    }
    let processes = DeploymentProcesses {
        render: plan.render_executable.clone(),
        launchers: plan.official_launchers.clone(),
    };
    // 先恢复上一轮，再按新配置记录磁盘初始状态。
    if let Some((path, journal)) = existing {
        let original = journal.processes.as_ref().unwrap_or(&processes).clone();
        verify_recorded_render(&journal, &original)?;
        restore_record(launcher_root, path, journal, &original).map_err(|error| {
            Error::invalid(format!(
                "发现上一轮的遗留部署，先恢复它时失败：{error}\n\
                 请先点该行的「恢复原状」处理完再来启动。"
            ))
        })?;
    }

    let cancellation = launcher_win::activate::SessionCancellation::create(&record.session)?;
    let mut foreign_proxies = Vec::new();
    let mut state = journal_store::DeploymentSession::begin(
        &mutex,
        launcher_root,
        &plan.render_directory,
        record,
        |record| {
            ensure_processes_stopped(&processes, true)?;
            record.processes = Some(processes.clone());
            launcher_core::restore::validate_recovery(
                record,
                &launcher_root.join(journal_store::state_relative_path(&record.game_id)),
                &deployment.recovery_links(),
            )?;
            foreign_proxies = resources::assert_deployment(
                &deployment,
                plan.settings.requires_super_resolution_resources(),
                &ops,
            )?
            .foreign;
            diagnostic::check_diagnostic_link(
                &ops,
                &plan.render_directory.join("dlssg_sm86.ini"),
                &plan.runtime_path,
            )?;
            for path in [
                &plan.runtime_path,
                &plan.engine_runtime_path,
                &plan.backup_path,
            ] {
                if path.as_os_str().is_empty() {
                    continue;
                }
                journal_store::assert_ordinary_parents(path)?;
                match std::fs::symlink_metadata(path) {
                    Ok(_) => {
                        return Err(Error::invalid(format!(
                            "部署文件已存在，已保留：{}",
                            path.display()
                        )));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(Error::io(path, error)),
                }
            }
            if !plan.engine_path.as_os_str().is_empty() {
                record.original_hash = launcher_core::path::file_hash_or_none(&plan.engine_path)?;
                record.original_existed = record.original_hash.is_some();
            }
            record.storage_existed = deployment.storage_dll().exists();
            Ok(())
        },
    )?;
    publish_startup_phase(launcher_root, &plan.game_id, "deploying", "正在部署游戏");
    summary.steps.push("session:open".to_owned());

    // 日志：与现有实现同目录（`<根>\logs`）；写失败不影响主流程。
    let mut log =
        launcher_core::log::LauncherLog::open(launcher_root, "engine", now, std::process::id())
            .ok();
    note(
        &mut log,
        &format!(
            "游戏 {} 渲染程序 {}",
            plan.game_id,
            plan.render_executable.display()
        ),
    );
    for path in foreign_proxies {
        note(&mut log, &format!("保留其他代理并共存：{}", path.display()));
    }
    // 目录在 Steam 库里却按 Direct 启动：这类游戏（Steamworks）被直接启动时常常让 Steam
    // 重启自己，部署会在真正在跑的进程出现之前就被恢复——日志上"部署完成"，游戏却没注入。
    if !plan.deploy_only && !plan.launch_mode.eq_ignore_ascii_case("Steam") {
        if let Some(install) = launcher_core::steam::install_of_directory(&plan.game_directory) {
            note(
                &mut log,
                &format!(
                    "注意：这个目录在 Steam 库里（AppID {}，清单 {}）。Steam 游戏被直接启动时\
                     常常会要求 Steam 重启自己，注入窗口会错过；请把这条删掉重新「添加游戏」\
                     一次（会自动识别成 Steam 启动），不要用直接 EXE 启动它。",
                    install.app_id,
                    install.manifest.display()
                ),
            );
        }
    }

    let official_launch_error = launch_official(plan, options, &cancellation, &mut summary)?;
    // 部署四步：任何一步失败都要尽力回滚，避免把游戏留在半部署状态。
    let mut deployment_stage = "部署代理链接";
    let deployed: Result<()> = (|| {
        // 1) 代理链接
        resources::install_proxy_link(&mut state, &ops, &deployment, options.dry_run)?;
        summary.steps.push(format!("proxy:{}", plan.proxy_relative));

        // 2) 资源目录链接
        deployment_stage = "部署资源目录";
        let installed =
            resources::install_resources(&mut state, &ops, &deployment, options.dry_run)?;
        summary.resources = installed.created.len();
        summary
            .steps
            .push(format!("resources:{}", installed.created.len()));

        // 3) 诊断 INI（`dlssg_sm86.ini` 链接到本次生成的副本）
        deployment_stage = "部署诊断 INI";
        let identity = journal_store::identity(&plan.render_directory)?;
        let text = plan.settings.render(&identity)?;
        let diagnostic_spec = diagnostic::DiagnosticSpec {
            render_dir: plan.render_directory.clone(),
            temp_path: plan.runtime_path.clone(),
            text,
        };
        if plan.runtime_path.as_os_str().is_empty() || plan.render_directory.as_os_str().is_empty()
        {
            return Err(Error::invalid(format!(
                "运行计划缺少路径：runtime={:?} render={:?} engine={:?} source={:?}",
                plan.runtime_path, plan.render_directory, plan.engine_path, plan.engine_source
            )));
        }
        let deployed_diagnostic =
            diagnostic::deploy_diagnostic(&mut state, &ops, &diagnostic_spec, options.dry_run)?;
        summary.diagnostic = deployed_diagnostic.temp_written || options.dry_run;
        summary.steps.push("diagnostic".to_owned());

        // 4) Engine.ini 只读副本 + 备份 + 链接
        deployment_stage = "部署 Engine.ini";
        let marker = if plan.game_id == "wuthering" {
            launcher_core::engine_config::RuntimeMarker::Wuthering
        } else if plan.game_id == "nte" {
            launcher_core::engine_config::RuntimeMarker::Neverness
        } else if let Some(app_id) = &plan.app_id {
            launcher_core::engine_config::RuntimeMarker::Steam {
                app_id: app_id.clone(),
            }
        } else {
            launcher_core::engine_config::RuntimeMarker::Direct {
                game_id: plan.game_id.clone(),
            }
        };
        let engine_spec = engine_config::EngineConfigSpec {
            engine_path: plan.engine_path.clone(),
            runtime_path: plan.engine_runtime_path.clone(),
            backup_path: plan.backup_path.clone(),
            source_path: plan.engine_source.clone(),
            marker,
        };
        // 没有声明配置目录时不碰游戏配置（也不要求配置源存在）。
        if plan.engine_path.as_os_str().is_empty() {
            summary.steps.push("engine.ini:skipped".to_owned());
        } else {
            if plan.engine_runtime_path.as_os_str().is_empty()
                || plan.backup_path.as_os_str().is_empty()
            {
                return Err(Error::invalid(
                    "Engine.ini 部署路径不完整（runtime/backup 有空值）".to_owned(),
                ));
            }
            let prepared = engine_config::prepare_engine_config(
                &mut state,
                &ops,
                &engine_spec,
                options.dry_run,
            )?;
            summary.engine_copy = prepared.runtime_written || options.dry_run;
            summary.steps.push("engine.ini".to_owned());
        }
        note(
            &mut log,
            &format!(
                "部署完成：代理 {}，资源 {} 个",
                plan.proxy_relative, summary.resources
            ),
        );

        Ok(())
    })();
    if let Err(error) = deployed {
        return Err(rollback_error(
            state,
            &deployment,
            &processes,
            deployment_stage,
            error,
        ));
    }

    let mut session_outcome =
        monitor(&mut summary, &cancellation, official_launch_error, &mut log)?;
    // 已观察到游戏退出时可保留部署，其他会话结果继续走恢复与残留检查。
    if plan.keep_deployment_on_exit
        && matches!(session_outcome, Some(SessionOutcome::GameExited { .. }))
        && !cancellation.requested()
    {
        record_end(&session_outcome, &mut log, &mut summary);
        summary.retained = true;
        summary.steps.push("restore:retained".to_owned());
        note(
            &mut log,
            &format!("游戏退出后保留部署，恢复记录：{}", state.path().display()),
        );
    } else {
        let outcome = restore_deployment(state, &deployment, true, |automatic| {
            if plan.game_id == "wuthering"
                && matches!(spec.policy, SessionPolicy::HotRestart { .. })
                && let Some(outcome @ SessionOutcome::GameExited { .. }) = session_outcome.as_mut()
            {
                use launcher_core::ops::ProcessProbe;
                recheck_hot_restart(
                    &spec,
                    outcome,
                    || launcher_win::WinProcessProbe.list(),
                    || cancellation.requested(),
                    |targets, pid, previous| {
                        let mut machine = SessionMachine::resume_hot_restart(
                            spec.clone(),
                            std::time::SystemTime::now(),
                            previous,
                        );
                        note(
                            &mut log,
                            &format!(
                                "恢复前复查检测到热重启（PID {pid}，第 {} 次），保留部署并继续监控",
                                machine.restarts()
                            ),
                        );
                        let tracker = launcher_win::WinProcessTracker::new(targets.clone());
                        monitor_game(
                            plan,
                            &mut machine,
                            &spec,
                            &tracker,
                            &|| Ok(cancellation.requested()),
                            |message| note(&mut log, message),
                        )
                    },
                )?;
            } else {
                ensure_processes_stopped(&processes, automatic)?;
            }
            record_end(&session_outcome, &mut log, &mut summary);
            Ok(())
        })?;
        summary.restored = outcome.is_complete();
        for warning in &outcome.warnings {
            note(&mut log, warning);
            summary.steps.push(warning.clone());
        }
        summary
            .steps
            .push(format!("restore:{}", outcome.restored.len()));
        summary.steps.push("verify:clean".to_owned());
        note(&mut log, "恢复完成，残留检查通过");
    }
    if let Some(log) = log.as_ref() {
        summary.steps.push(format!("log:{}", log.path().display()));
    }
    if session_outcome == Some(SessionOutcome::StartupTimedOut) {
        return Err(Error::unavailable("120 秒内未检测到目标游戏，部署已恢复。"));
    }
    Ok(summary)
}
#[cfg(test)]
mod tests {
    use super::*;
    use launcher_core::preferences::GameProfile;

    #[test]
    fn recovery_rechecks_every_restart_and_preserves_the_count() {
        use launcher_core::ops::ProcessEntry;
        let path = Path::new(r"D:\game\Client.exe");
        let spec = SessionSpec::new(SessionPolicy::wuthering())
            .with_game_executable(path)
            .unwrap();
        let entry = |pid, path: &Path| ProcessEntry {
            pid,
            name: "Client".into(),
            executable: Some(path.to_owned()),
            started_at: None,
        };
        let mut snapshots = [
            vec![entry(10, path)],
            vec![entry(20, path)],
            vec![entry(30, Path::new(r"D:\other\Client.exe"))],
        ]
        .into_iter();
        let mut outcome = SessionOutcome::GameExited { restarts: 2 };
        let mut resumed = Vec::new();
        recheck_hot_restart(
            &spec,
            &mut outcome,
            || Ok(snapshots.next().unwrap()),
            || false,
            |_, pid, previous| {
                resumed.push((pid, previous));
                Ok(SessionOutcome::GameExited {
                    restarts: previous + 1,
                })
            },
        )
        .unwrap();
        assert_eq!(resumed, [(10, 2), (20, 3)]);
        assert_eq!(outcome, SessionOutcome::GameExited { restarts: 4 });
        assert_eq!(snapshots.len(), 0);

        for (cancelled, executable) in [(true, Some(path.to_owned())), (false, None)] {
            let process = ProcessEntry {
                executable,
                ..entry(40, path)
            };
            assert!(
                recheck_hot_restart(
                    &spec,
                    &mut outcome,
                    || Ok(vec![process.clone()]),
                    || cancelled,
                    |_, _, _| panic!("中止或路径不明时不能接续")
                )
                .is_err()
            );
        }
    }

    struct Tree(PathBuf);

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn tree(name: &str) -> Tree {
        let root = std::env::temp_dir().join(format!("dlssg-plan-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("根目录");
        Tree(root)
    }

    fn write(root: &Path, relative: &str, content: &[u8]) {
        let path = root.join(relative.replace('/', "\\"));
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("父目录");
        }
        std::fs::write(&path, content).expect("写文件");
    }

    /// 造一个 UE 风格的游戏目录 + 启动器根，返回 (游戏目录, 启动器根, 平台输入)
    fn fixture(name: &str) -> (Tree, PathBuf, PathBuf, PlatformPaths) {
        let sandbox = tree(name);
        let root = sandbox.0.join("启动器");
        let game = sandbox.0.join("游戏");
        write(
            &game,
            "Project/Binaries/Win64/Game-Win64-Shipping.exe",
            b"MZ",
        );
        write(&root, "配置/wuthering/Engine.ini", b"[SystemSettings]\r\n");
        write(&root, "version.dll", b"stub");
        write(&root, "dlssg_sm86.ini", b"stub");
        let paths = PlatformPaths {
            launcher_root: root.clone(),
            temp_directory: sandbox.0.join("temp"),
            pid: 4242,
        };
        std::fs::create_dir_all(&paths.temp_directory).expect("temp");
        (sandbox, game, root, paths)
    }

    fn profile(game: &Path) -> GameProfile {
        let mut profile = GameProfile::new("wuthering", "鸣潮", game.to_path_buf());
        // This legacy deployment fixture explicitly disables optional SR/RR resources.
        profile.settings = Some(launcher_core::settings::Settings {
            super_resolution: launcher_core::settings::SuperResolutionMode::Off,
            ray_reconstruction: launcher_core::settings::RayReconstructionMode::Off,
            ..Default::default()
        });
        // 二游走官方启动器，是 Direct；`GameProfile::new` 的缺省是 Steam（旧档案兼容），
        // 测试里必须写清楚，否则会撞上"Steam 档案缺 AppID"的拒绝。
        profile.launch_mode = "Direct".to_owned();
        profile.engine_host = "UE4".to_owned();
        profile.config_dir = Some(
            game.join(r"Project\Saved\Config\Windows")
                .to_string_lossy()
                .into_owned(),
        );
        profile.render_executable =
            Some(r"Project\Binaries\Win64\Game-Win64-Shipping.exe".to_owned());
        profile
    }

    #[test]
    fn repository_build_layout_resolves_payload_and_builtin_configs() {
        let (sandbox, game, _, mut paths) = fixture("repository-layout");
        let repo = sandbox.0.join("checkout");
        write(&repo, "rust/Cargo.toml", b"[workspace]");
        write(
            &repo,
            "启动脚本/scripts/common/LauncherResources.ps1",
            b"# marker",
        );
        write(&repo, "dlssg_sm86.ini", b"[General]");
        write(&repo, "version.dll", b"proxy");
        for relative in launcher_core::resources::CORE_REQUIRED {
            write(&repo, relative, b"payload");
        }
        write(
            &repo,
            "启动脚本/配置/wuthering/Engine.ini",
            b"[SystemSettings]",
        );
        write(
            &repo,
            "启动脚本/配置/虚幻通用分类/UE5/03-性能优先/Engine.ini",
            b"[SystemSettings]",
        );
        for suffix in [
            "rust/target/release",
            "rust/target/debug",
            "rust/target/x86_64-pc-windows-msvc/release",
        ] {
            let build = repo.join(suffix);
            std::fs::create_dir_all(&build).unwrap();
            assert_eq!(resource_root_of(&build), repo);
            assert_eq!(configuration_root_of(&build), repo.join("启动脚本"));
            paths.launcher_root = build.clone();
            let planned = plan(&profile(&game), &paths).unwrap();
            assert_eq!(planned.resource_root, repo);
            assert_eq!(
                planned.engine_source,
                repo.join("启动脚本/配置/wuthering/Engine.ini")
            );
            assert!(planned.journal_path.starts_with(&build));
            std::fs::create_dir_all(planned.engine_path.parent().unwrap()).unwrap();
            assert!(preflight(&planned).is_empty(), "{:?}", preflight(&planned));
            let mut form = crate::settings_form::SettingsForm::new(Default::default());
            form.engine_host = "UE5".into();
            form.set_quality(launcher_core::quality::QualityTier::Tier3);
            assert_eq!(
                form.quality_source(&build).unwrap(),
                repo.join("启动脚本/配置/虚幻通用分类/UE5/03-性能优先/Engine.ini")
            );
            form.set_quality(launcher_core::quality::QualityTier::Tier5);
            form.custom_ini_path = "custom.ini".into();
            assert_eq!(
                form.quality_source(&build).unwrap(),
                build.join("custom.ini")
            );
        }
        let build = repo.join("rust/target/release");
        write(&build, "version.dll", b"local-but-incomplete");
        assert_eq!(
            resource_root_of(&build),
            build,
            "do not mix incomplete local resources with the repo"
        );
        std::fs::create_dir_all(build.join("bin")).unwrap();
        assert_eq!(resource_root_of(&build), build.join("bin"));
        std::fs::create_dir_all(build.join("配置")).unwrap();
        assert_eq!(configuration_root_of(&build), build);
        assert_eq!(resource_root_of(&repo), repo);
    }

    #[test]
    fn arbitrary_ancestor_or_incomplete_repository_is_not_a_resource_source() {
        let sandbox = tree("no-repository-guess");
        write(&sandbox.0, "dlssg_sm86.ini", b"config");
        let build = sandbox.0.join("rust/target/release");
        std::fs::create_dir_all(&build).unwrap();
        assert_eq!(resource_root_of(&build), build);
        write(&sandbox.0, "rust/Cargo.toml", b"[workspace]");
        assert_eq!(resource_root_of(&build), build);
        write(
            &sandbox.0,
            "启动脚本/scripts/common/LauncherResources.ps1",
            b"# marker",
        );
        let other = sandbox.0.join("downloads/release");
        assert_eq!(resource_root_of(&other), other);
        let moved = sandbox.0.join("portable");
        assert_eq!(resource_root_of(&moved), moved);
    }

    #[test]
    fn wuthering_stop_includes_versioned_official_launcher_processes() {
        let sandbox = tree("wuthering-stop-targets");
        write(&sandbox.0, "launcher.exe", b"bootstrap");
        write(&sandbox.0, "3.1.0.1/launcher_main.exe", b"ui");
        write(&sandbox.0, "3.1.0.1/launcher.exe", b"worker");
        write(&sandbox.0, "3.1.0.1/launcher_updater.exe", b"updater");
        write(&sandbox.0, "unrelated/launcher_main.exe", b"other");
        let bootstrap = sandbox.0.join("launcher.exe");
        let render = sandbox.0.join("Game.exe");
        let targets = launcher_targets("Direct", &render, Some(&bootstrap), Some("launcher.exe"));
        assert_eq!(targets.len(), 4);
        assert!(targets.contains(&sandbox.0.join("3.1.0.1/launcher_main.exe")));
        assert!(!targets.contains(&sandbox.0.join("unrelated/launcher_main.exe")));
        assert!(
            launcher_targets("Steam", &render, Some(&bootstrap), Some("launcher.exe")).is_empty()
        );
        assert!(
            launcher_targets("Epic", &render, Some(&bootstrap), Some("launcher.exe")).is_empty()
        );
    }

    #[test]
    fn default_close_tracks_entry_and_explicit_target_never_falls_back() {
        let (sandbox, game, _, paths) = fixture("close-follow");
        let mut profile = profile(&game);
        profile.launcher_close.enabled = true;
        for file in [
            "launcher.exe",
            "3.1.0.1/launcher_main.exe",
            "3.1.0.1/launcher_updater.exe",
            "NTELauncher.exe",
            "NTELauncher/NTEGame.exe",
            "Custom.exe",
            "Separate.exe",
        ] {
            write(&sandbox.0, file, b"MZ");
        }
        let resolve =
            |profile: &GameProfile| auto_close::close_paths(&plan(profile, &paths).unwrap());
        let boot = sandbox.0.join("launcher.exe");
        profile.launch_override = Some(boot.display().to_string());
        let close = resolve(&profile).unwrap();
        assert_eq!(close.len(), 2);
        assert!(close.contains(&boot));
        assert!(close.contains(&sandbox.0.join("3.1.0.1/launcher_main.exe")));
        profile.deploy_engine_ini = false;
        profile.id = "nte".into();
        profile.launch_override = Some(sandbox.0.join("NTELauncher.exe").display().to_string());
        assert!(
            resolve(&profile)
                .unwrap()
                .contains(&sandbox.0.join("NTELauncher/NTEGame.exe"))
        );
        profile.id = "direct-custom".into();
        let custom = sandbox.0.join("Custom.exe");
        profile.launch_override = Some(custom.display().to_string());
        assert_eq!(resolve(&profile).unwrap(), std::slice::from_ref(&custom));
        let separate = sandbox.0.join("Separate.exe");
        profile.launcher_close.executable = Some(separate.clone());
        assert_eq!(resolve(&profile).unwrap(), [separate]);
        profile.launcher_close.executable = Some(sandbox.0.join("Missing.exe"));
        assert!(resolve(&profile).is_err());
        profile.launcher_close.executable = None;
        profile.launch_override = None;
        profile.launch_executable = Some(custom.display().to_string());
        assert_eq!(resolve(&profile).unwrap(), [custom]);
        profile.launch_executable = None;
        assert!(resolve(&profile).unwrap().is_empty());
        profile.launch_override = Some(render_path(&profile).unwrap().display().to_string());
        assert!(resolve(&profile).is_err());
    }

    #[test]
    fn automatic_launcher_close_is_opt_in_and_independent_of_deployment() {
        let (_sandbox, game, _, paths) = fixture("launcher-close");
        let mut profile = profile(&game);
        assert_eq!(plan(&profile, &paths).unwrap().close_delay, None);
        profile.launcher_close.enabled = true;
        profile.launcher_close.seconds = 23;
        for (launch, deploy) in [(false, false), (true, false), (false, true)] {
            profile.launch_only = launch;
            profile.deploy_only = deploy;
            assert_eq!(
                plan(&profile, &paths).unwrap().close_delay,
                Some(std::time::Duration::from_secs(23))
            );
        }
    }

    #[test]
    fn keeping_deployment_plans_files_outside_temp() {
        let (_sandbox, game, root, paths) = fixture("keep-deployment-paths");
        let mut profile = profile(&game);
        let automatic = plan(&profile, &paths).unwrap();
        assert!(!automatic.keep_deployment_on_exit);
        assert_eq!(
            automatic.backup_path.parent(),
            automatic.engine_path.parent()
        );

        profile.keep_deployment_on_exit = true;
        let retained = plan(&profile, &paths).unwrap();
        let state = root.join(".state/wuthering");
        assert!(retained.keep_deployment_on_exit);
        assert_eq!(retained.runtime_path.parent(), Some(state.as_path()));
        assert_eq!(retained.engine_runtime_path.parent(), Some(state.as_path()));
        assert_eq!(retained.backup_path.parent(), retained.engine_path.parent());
        assert!(!state.exists(), "规划时不能写入状态目录");
    }

    #[test]
    fn deploy_only_waits_indefinitely_and_keeps_each_games_exit_policy() {
        use launcher_core::session::{RunningSet, SessionMachine, SessionOutcome};
        use std::time::{Duration, SystemTime};
        let (_sandbox, game, _, paths) = fixture("deploy-only-timing");
        for id in ["wuthering", "nte", "steam-42", "direct-fixture"] {
            let mut profile = profile(&game);
            profile.id = id.into();
            profile.deploy_engine_ini = false;
            let mut plan = plan(&profile, &paths).unwrap();
            let ordinary = session_spec(&plan).unwrap();
            plan.deploy_only = true;
            let spec = session_spec(&plan).unwrap();
            assert_eq!(ordinary.policy, spec.policy);
            assert!(spec.tuning.startup_timeout.is_zero());
            let start = SystemTime::UNIX_EPOCH;
            let mut machine = SessionMachine::new(spec, start);
            let running = |game_count| RunningSet {
                game_count,
                launcher_running: false,
            };
            assert_eq!(
                machine.update(running(0), start + Duration::from_secs(3600)),
                None
            );
            assert_eq!(
                machine.update(running(1), start + Duration::from_secs(3601)),
                None
            );
            let exit = machine.update(running(0), start + Duration::from_secs(3602));
            if id == "wuthering" {
                assert_eq!(exit, None);
                assert_eq!(
                    machine.update(running(0), start + Duration::from_secs(3612)),
                    Some(SessionOutcome::GameExited { restarts: 0 })
                );
            } else {
                assert_eq!(exit, Some(SessionOutcome::GameExited { restarts: 0 }));
            }
        }
    }

    #[test]
    fn preflight_names_each_missing_sr_file_and_off_stays_usable() {
        use launcher_core::{resources, settings::SuperResolutionMode};

        let (_sandbox, game, root, paths) = fixture("preflight-sr");
        let mut profile = profile(&game);
        profile.config_dir = None;
        std::fs::create_dir(root.join("bin")).unwrap();
        let bin = root.join("bin");
        write(&bin, "version.dll", b"proxy");
        for relative in resources::CORE_REQUIRED
            .into_iter()
            .chain(resources::super_resolution_required())
        {
            write(&bin, relative, b"resource");
        }
        let mut plan = plan(&profile, &paths).unwrap();
        for relative in resources::super_resolution_required() {
            let path = bin.join(relative);
            std::fs::remove_file(&path).unwrap();
            plan.settings.super_resolution = SuperResolutionMode::MInt8;
            let missing = preflight(&plan);
            assert_eq!(missing.len(), 1, "{missing:?}");
            assert!(missing[0].contains(&*path.to_string_lossy()), "{missing:?}");

            plan.settings.super_resolution = SuperResolutionMode::Off;
            assert!(preflight(&plan).is_empty());
            write(&bin, relative, b"resource");
        }
        plan.settings.super_resolution = SuperResolutionMode::MInt8;
        assert!(preflight(&plan).is_empty());

        for relative in resources::super_resolution_required() {
            std::fs::remove_file(bin.join(relative)).unwrap();
        }
        assert_eq!(preflight(&plan).len(), 2);
        plan.settings.super_resolution = SuperResolutionMode::Off;
        assert!(preflight(&plan).is_empty());
    }

    #[test]
    fn preflight_uses_custom_rr_configuration_even_with_fg_off() {
        use launcher_core::resources;
        let (_sandbox, game, root, paths) = fixture("preflight-rr043");
        let mut profile = profile(&game);
        profile.config_dir = None;
        let bin = root.join("bin");
        write(&bin, "version.dll", b"proxy");
        for relative in resources::CORE_REQUIRED {
            write(&bin, relative, b"base");
        }
        let mut plan = plan(&profile, &paths).unwrap();
        plan.settings.custom_ini =
            Some("[General]\nEnabled=0\n[RayReconstruction]\nMode=Mixed\n".into());
        assert_eq!(preflight(&plan).len(), 2);
        for relative in resources::ray_reconstruction_required() {
            write(&bin, relative, b"rr");
        }
        assert!(preflight(&plan).is_empty());
        plan.settings.custom_ini = Some("[RayReconstruction]\nMode=typo\n".into());
        assert!(
            preflight(&plan)
                .iter()
                .any(|s| s.contains("自定义组件配置无效"))
        );
        plan.settings.custom_ini = Some("[RayReconstruction]\nMode=Off\n".into());
        for relative in resources::ray_reconstruction_required() {
            std::fs::remove_file(bin.join(relative)).unwrap();
        }
        assert!(preflight(&plan).is_empty());
    }

    #[test]
    fn plans_engine_ini_only_for_confirmed_unreal_hosts() {
        let (_sandbox, game, _, paths) = fixture("engine-eligibility");
        let mut profile = profile(&game);
        for unknown in ["none", "", "Unity"] {
            profile.engine_host = unknown.to_owned();
            assert!(
                plan(&profile, &paths)
                    .unwrap()
                    .engine_path
                    .as_os_str()
                    .is_empty()
            );
        }
        for confirmed in ["UE4", " ue5 "] {
            profile.engine_host = confirmed.to_owned();
            assert!(
                !plan(&profile, &paths)
                    .unwrap()
                    .engine_path
                    .as_os_str()
                    .is_empty()
            );
        }
    }

    fn recovery_record(plan: &RunPlan) -> launcher_core::journal::Journal {
        launcher_core::journal::Journal::initialize(
            &plan.game_id,
            "0123456789abcdef0123456789abcdef",
            4242,
            String::new(),
            &plan.render_directory,
            &plan.engine_path,
            &std::env::temp_dir().join(format!("dlssg_sm86-{}-4242-engine.ini", plan.game_id)),
            &plan.backup_path,
            false,
            None,
            false,
            None,
            &plan.proxy_relative,
        )
    }

    #[test]
    fn platform_and_generic_direct_use_a_bounded_startup_wait() {
        use launcher_core::session::SessionPolicy;
        use std::time::Duration;

        let (_sandbox, game, _, paths) = fixture("startup-policy");
        let mut plan = plan(&profile(&game), &paths).unwrap();
        let wuthering = session_spec(&plan).unwrap();
        assert_eq!(wuthering.policy, SessionPolicy::wuthering());
        assert!(wuthering.tuning.startup_timeout.is_zero());
        plan.game_id = "nte".to_owned();
        let nte = session_spec(&plan).unwrap();
        assert_eq!(nte.policy, SessionPolicy::FirstExit);
        assert!(nte.tuning.startup_timeout.is_zero());
        plan.game_id = "generic".to_owned();
        for mode in ["Direct", "Steam", "Epic"] {
            plan.launch_mode = mode.to_owned();
            let spec = session_spec(&plan).unwrap();
            assert_eq!(spec.policy, SessionPolicy::WaitAllTargets);
            assert_eq!(spec.tuning.startup_timeout, Duration::from_secs(120));
        }
    }

    #[test]
    fn wuthering_uses_the_saved_grace_after_each_exit() {
        use launcher_core::session::{RunningSet, SessionMachine, SessionOutcome};
        use std::time::{Duration, UNIX_EPOCH};

        let (_sandbox, game, root, paths) = fixture("wuthering-restart-grace");
        let mut profile = profile(&game);
        let mut form = crate::settings_form::SettingsForm::from_profile(
            crate::settings_form::SettingsView::Advanced,
            &profile,
            None,
        );
        form.wuthering_restart_grace_seconds = Some(25);
        form.apply_to_profile(&mut profile, &root).unwrap();
        let spec = session_spec(&plan(&profile, &paths).unwrap()).unwrap();
        assert!(spec.tuning.startup_timeout.is_zero());
        let mut session = SessionMachine::new(spec, UNIX_EPOCH);
        let mut observe = |game_count, seconds| {
            session.update(
                RunningSet {
                    game_count,
                    launcher_running: false,
                },
                UNIX_EPOCH + Duration::from_secs(seconds),
            )
        };
        assert!(observe(1, 1).is_none());
        assert!(observe(0, 2).is_none());
        assert!(observe(0, 13).is_none());
        assert!(observe(1, 26).is_none());
        assert!(observe(0, 30).is_none());
        assert!(observe(0, 54).is_none());
        assert_eq!(
            observe(0, 55),
            Some(SessionOutcome::GameExited { restarts: 1 })
        );
    }

    #[test]
    fn restore_finishes_at_the_legacy_record_path() {
        use launcher_core::journal_store;

        let (_sandbox, game, root, paths) = fixture("recover-legacy");
        let initial = plan(&profile(&game), &paths).unwrap();
        std::fs::create_dir(root.join(".state")).unwrap();
        let legacy_record = journal_store::legacy_state_root(&root)
            .join(journal_store::state_relative_path(&initial.game_id));
        journal_store::save_atomic(&legacy_record, &recovery_record(&initial)).unwrap();

        let current = plan(&profile(&game), &paths).unwrap();
        assert!(current.adopted);
        assert_eq!(current.journal_path, legacy_record);
        let saved = std::fs::read(&legacy_record).unwrap();
        let preview = execute(
            &current,
            &root,
            &RunOptions {
                dry_run: true,
                ..RunOptions::default()
            },
            |_| panic!("预览不得确认接管"),
        )
        .expect("预览旧根记录");
        assert!(
            preview
                .steps
                .iter()
                .any(|step| step.starts_with("restore-required:"))
        );
        assert_eq!(std::fs::read(&legacy_record).unwrap(), saved);
        restore_existing(&root, &initial.game_id, false, Some(&profile(&game))).expect("恢复旧根");
        assert!(!legacy_record.exists());
        assert!(!initial.journal_path.exists());
    }

    #[test]
    fn residual_conflict_keeps_record_and_allows_retry() {
        use launcher_core::journal_store;

        let (_sandbox, game, root, paths) = fixture("recover-residue");
        let plan = plan(&profile(&game), &paths).unwrap();
        journal_store::save_atomic(&plan.journal_path, &recovery_record(&plan)).unwrap();
        let proxy = plan.render_directory.join("version.dll");
        std::fs::write(&proxy, b"third-party").unwrap();

        let error = restore_existing(&root, &plan.game_id, false, Some(&profile(&game)))
            .expect_err("存在残留");
        assert!(error.to_string().contains("residue preserved"), "{error}");
        assert!(plan.journal_path.is_file());
        assert_eq!(std::fs::read(&proxy).unwrap(), b"third-party");

        std::fs::remove_file(&proxy).unwrap();
        restore_existing(&root, &plan.game_id, false, Some(&profile(&game)))
            .expect("处理冲突后可重试");
        assert!(!plan.journal_path.exists());
    }

    #[test]
    fn storage_preview_and_manual_retry_follow_the_old_proxy_and_payload() {
        use launcher_core::journal::{Operation, OperationKind, OperationState};
        use launcher_core::journal_store;
        let (_sandbox, game, root, paths) = fixture("storage-preview");
        let profile = profile(&game);
        let plan = plan(&profile, &paths).unwrap();
        let mut j = recovery_record(&plan);
        j.proxy_name = Some(r"alternatives\winmm.dll".to_owned());
        let render = &plan.render_directory;
        write(&root, "alternatives/winmm.dll", b"old");
        write(&root, "bin/alternatives/winmm.dll", b"updated");
        j.operations.push(
            Operation::new(
                OperationKind::Link,
                render.join("winmm.dll").display().to_string(),
                OperationState::Restored,
            )
            .with_target(root.join("alternatives/winmm.dll").display().to_string()),
        );
        write(render, "_storage_/winmm.dll", b"old");
        write(render, "_storage_/version.dll", b"stub");
        journal_store::save_atomic(&plan.journal_path, &j).unwrap();
        let before = std::fs::read(&plan.journal_path).unwrap();
        let preview = restore_existing(&root, &j.game_id, true, Some(&profile)).unwrap();
        assert!(
            preview.contains("storage ") && preview.contains("winmm.dll"),
            "{preview}"
        );
        let run = execute(
            &plan,
            &root,
            &RunOptions {
                dry_run: true,
                ..Default::default()
            },
            |_| panic!(),
        )
        .unwrap();
        assert!(
            run.steps
                .iter()
                .any(|s| s.contains("storage ") && s.contains("winmm.dll"))
        );
        assert_eq!(std::fs::read(&plan.journal_path).unwrap(), before);
        let storage = render.join("_storage_/winmm.dll");
        assert!(storage.is_file());

        // 无关残留阻止收尾，第二次恢复须复用原操作。
        write(render, "dlssg_sm86.ini", b"unrelated");
        restore_existing(&root, &j.game_id, false, Some(&profile)).unwrap_err();
        let saved = journal_store::load(&plan.journal_path).unwrap().unwrap();
        let entries = saved.operations_of(OperationKind::Storage);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].state, OperationState::Restored);
        assert_eq!(entries[0].hash, launcher_core::path::sha256_upper(b"old"));
        assert!(!storage.exists());
        std::fs::remove_file(render.join("dlssg_sm86.ini")).unwrap();
        restore_existing(&root, &j.game_id, false, Some(&profile)).unwrap();
        assert!(!plan.journal_path.exists());
        assert_eq!(
            std::fs::read(render.join("_storage_/version.dll")).unwrap(),
            b"stub"
        );
    }

    #[test]
    fn rollback_reports_original_failure_and_verification_result() {
        use launcher_core::journal_store::DeploymentSession;

        let (_sandbox, game, root, paths) = fixture("rollback-report");
        let plan = plan(&profile(&game), &paths).unwrap();
        let deployment =
            Deployment::new(&root, &plan.render_directory, ProxyChoice::default_choice());
        let original = || Error::invalid("测试启动失败");
        let processes = profile_processes(&profile(&game)).unwrap();
        let open = || {
            DeploymentSession::open(
                &launcher_win::WinMutexOps,
                &root,
                &plan.render_directory,
                recovery_record(&plan),
            )
            .unwrap()
        };

        // 代理在运行期生成的同哈希副本，此前的记录并没有 storage 操作。
        let session = open();
        write(&plan.render_directory, "_storage_/version.dll", b"stub");
        let rolled_back = rollback_error(session, &deployment, &processes, "启动游戏", original());
        assert!(!deployment.storage_dll().exists());
        assert!(rolled_back.to_string().contains("测试启动失败"));
        assert!(rolled_back.to_string().contains("残留检查通过"));
        assert!(!plan.journal_path.exists());

        let state = open();
        std::fs::write(plan.render_directory.join("dlssg_sm86.ini"), b"replacement").unwrap();
        let failed = rollback_error(state, &deployment, &processes, "启动游戏", original());
        let report = failed.to_string();
        assert!(report.contains("测试启动失败"), "{report}");
        assert!(report.contains("部署回滚失败"), "{report}");
        assert!(report.contains("dlssg_sm86.ini"), "{report}");
        assert!(plan.journal_path.is_file());
    }

    #[test]
    fn payload_moves_into_bin_when_that_subdirectory_exists() {
        let (_sandbox, game, root, _paths) = fixture("bin-layout");
        // 没有 bin：负载根就是启动器根（旧布局）
        assert_eq!(resource_root_of(&root), root);
        // 有 bin：负载根切到 bin
        std::fs::create_dir_all(root.join("bin")).expect("bin");
        assert_eq!(resource_root_of(&root), root.join("bin"));
        // 游戏首次运行，配置目录尚未创建。

        // 把负载挪进 bin，plan 应该照样成立（并且用它去找代理）
        std::fs::rename(root.join("version.dll"), root.join("bin/version.dll")).expect("挪代理");
        std::fs::rename(root.join("dlssg_sm86.ini"), root.join("bin/dlssg_sm86.ini"))
            .expect("挪 ini");
        write(&root, "bin/dlssg_sm86/runtime/nvngx_dlssg.dll", b"stub");
        write(&root, "bin/dlssg_sm86/backend/sm86_backend.dll", b"stub");
        write(&root, "bin/dlssg_sm86/kernels/fg_kernels.dll", b"stub");
        write(&root, "bin/dlssg_sm86/xefg/xefg_kernels.dll", b"stub");
        let paths = PlatformPaths {
            launcher_root: root.clone(),
            temp_directory: std::env::temp_dir().join("dlssg-bin-layout-temp"),
            pid: 4242,
        };
        std::fs::create_dir_all(&paths.temp_directory).expect("temp");
        let run_plan = plan(&profile(&game), &paths).expect("bin 布局应能规划");
        assert_eq!(run_plan.resource_root, root.join("bin"));
        assert!(
            preflight(&run_plan).is_empty(),
            "{:?}",
            preflight(&run_plan)
        );

        let config = run_plan.engine_path.parent().unwrap();
        let preview = execute(
            &run_plan,
            &root,
            &RunOptions {
                dry_run: true,
                ..Default::default()
            },
            |_| panic!(),
        )
        .unwrap();
        assert!(preview.engine_copy && preview.steps.iter().any(|s| s == "preflight:ok"));
        assert!(!config.exists(), "预览不能创建配置目录");
        write(&game, "Project/Saved/Config", b"occupied");
        assert!(preflight(&run_plan).iter().any(|s| s.contains("配置目录")));
        assert_eq!(
            std::fs::read(game.join("Project/Saved/Config")).unwrap(),
            b"occupied"
        );

        // 代理不在 bin 里时应报错并指出 bin
        std::fs::remove_file(root.join("bin/version.dll")).expect("删代理");
        let error = plan(&profile(&game), &paths).expect_err("缺代理应拒绝");
        assert!(error.to_string().contains("bin"), "{error}");
    }

    #[test]
    fn close_target_is_independent_of_platform_and_render_paths() {
        use crate::settings_form::{SettingsForm, SettingsView};
        let (sandbox, game, root, paths) = fixture("close-exe");
        write(&sandbox.0, "VendorLauncher.exe", b"MZ");
        write(&sandbox.0, "Steam.exe", b"MZ");
        let target = sandbox.0.join("VendorLauncher.exe");
        for (mode, id) in [
            ("Steam", "steam-42"),
            ("Epic", "epic-42"),
            ("Direct", "direct-42"),
        ] {
            let mut game_profile = profile(&game);
            game_profile.id = id.into();
            game_profile.deploy_engine_ini = false;
            game_profile.launch_mode = mode.into();
            if mode == "Steam" {
                game_profile.app_id = Some("42".into());
                game_profile.launch_executable =
                    Some(sandbox.0.join("Steam.exe").display().to_string());
            }
            if mode == "Epic" {
                game_profile.epic_app_name = Some("Test".into());
            }
            let before = plan(&game_profile, &paths).unwrap();
            assert!(auto_close::close_paths(&before).unwrap().is_empty());
            let mut form = SettingsForm::from_profile(SettingsView::Advanced, &game_profile, None);
            form.launcher_close.enabled = true;
            form.launcher_close.executable = Some(target.clone());
            form.apply_to_profile(&mut game_profile, &root).unwrap();
            let after = plan(&game_profile, &paths).unwrap();
            assert_eq!(
                auto_close::close_paths(&after).unwrap(),
                std::slice::from_ref(&target)
            );
            assert_eq!(after.close_delay, Some(std::time::Duration::from_secs(60)));
            assert_eq!(after.launch_executable, before.launch_executable);
            assert_eq!(after.launch_uri, before.launch_uri);
            assert_eq!(after.official_launchers, before.official_launchers);
            form.launcher_close.executable = Some(after.render_executable);
            assert!(!form.validate(&root));
            for name in [
                "Steam.exe",
                "EpicGamesLauncher.exe",
                "launcher_updater.exe",
                "DlssgLauncher.exe",
            ] {
                write(&sandbox.0, name, b"MZ");
                form.launcher_close.executable = Some(sandbox.0.join(name));
                assert!(!form.validate(&root), "{name}");
            }
            let mut reopened =
                SettingsForm::from_profile(SettingsView::Advanced, &game_profile, None);
            reopened.launcher_close.executable = None;
            reopened.apply_to_profile(&mut game_profile, &root).unwrap();
            assert!(game_profile.launcher_close.executable.is_none());
        }
    }

    #[test]
    fn steam_profiles_launch_through_steam_with_derived_arguments() {
        let (sandbox, game, _root, paths) = fixture("steam-plan");
        write(&sandbox.0, "Steam.exe", b"MZ");
        let executable = sandbox.0.join("Steam.exe");
        let mut steam = profile(&game);
        steam.launch_mode = "Steam".to_owned();
        steam.app_id = Some("4115450".to_owned());
        steam.launch_executable = Some(executable.display().to_string());
        steam.launcher_process_name = Some("steam.exe".to_owned());

        let planned = plan(&steam, &paths).expect("Steam 档案应能规划");
        assert_eq!(planned.launch_executable, executable);
        assert_eq!(
            planned.launch_arguments,
            vec!["-applaunch".to_owned(), "4115450".to_owned()],
            "Steam 的启动参数只能由 AppID 得出"
        );
        assert!(planned.official_launchers.is_empty());
    }

    #[test]
    fn steam_profiles_without_an_app_id_wait_for_manual_launch() {
        let (sandbox, game, _root, paths) = fixture("steam-no-appid");
        write(&sandbox.0, "Steam.exe", b"MZ");
        let executable = sandbox.0.join("Steam.exe");
        let mut steam = profile(&game);
        steam.launch_mode = "Steam".to_owned();
        steam.launch_executable = Some(executable.display().to_string());

        let planned = plan(&steam, &paths).unwrap();
        assert_eq!(planned.launch_kind, LaunchKind::Manual);
        assert!(planned.launch_executable.as_os_str().is_empty());
        assert!(planned.official_launchers.is_empty());
    }

    #[test]
    fn epic_profiles_launch_through_the_launcher_uri() {
        let (_sandbox, game, _root, paths) = fixture("epic-plan");
        let mut epic = profile(&game);
        epic.launch_mode = "Epic".to_owned();
        epic.epic_app_name = Some("Sakura".to_owned());

        let planned = plan(&epic, &paths).expect("Epic 档案应能规划");
        assert_eq!(
            planned.launch_uri.as_deref(),
            Some("com.epicgames.launcher://apps/Sakura?action=launch&silent=true")
        );
        assert!(planned.launch_executable.as_os_str().is_empty());
        assert!(
            planned.official_launchers.is_empty(),
            "不能把 Epic 启动器当成游戏进程"
        );
        assert!(planned.launch_arguments.is_empty());
    }

    #[test]
    fn epic_profiles_without_an_app_name_wait_for_manual_launch() {
        let (_sandbox, game, _root, paths) = fixture("epic-no-name");
        let mut epic = profile(&game);
        epic.launch_mode = "Epic".to_owned();

        let planned = plan(&epic, &paths).unwrap();
        assert_eq!(planned.launch_kind, LaunchKind::Manual);
        assert!(planned.launch_uri.is_none());
    }

    #[test]
    fn launch_override_precedes_platform_and_leaves_the_original_entry_intact() {
        let (sandbox, game, _root, paths) = fixture("entry-override");
        let mut profile = profile(&game);
        profile.launch_mode = "Steam".to_owned();
        profile.app_id = Some("42".to_owned());
        let steam = sandbox.0.join("Steam.exe");
        let custom = sandbox.0.join("My launcher.exe");
        std::fs::write(&steam, b"MZ").unwrap();
        std::fs::write(&custom, b"MZ").unwrap();
        profile.launch_executable = Some(steam.display().to_string());
        profile.launch_override = Some(custom.display().to_string());
        let override_plan = plan(&profile, &paths).unwrap();
        assert_eq!(override_plan.launch_kind, LaunchKind::Override);
        assert_eq!(override_plan.launch_executable, custom);
        assert!(override_plan.launch_arguments.is_empty());
        assert!(override_plan.official_launchers.is_empty());

        std::fs::remove_file(&custom).unwrap();
        let automatic = plan(&profile, &paths).unwrap();
        assert_eq!(automatic.launch_kind, LaunchKind::Platform);
        assert_eq!(automatic.launch_executable, steam);
        assert_eq!(automatic.launch_arguments, ["-applaunch", "42"]);
    }

    #[test]
    fn legacy_direct_and_builtin_official_entry_are_resolved_separately() {
        let (_sandbox, game, _root, paths) = fixture("official-entry");
        let mut detected = profile(&game);
        detected.id = "fixture".to_owned();
        detected.deploy_engine_ini = false;
        detected.launch_mode = "Direct".to_owned();
        let direct = plan(&detected, &paths).unwrap();
        assert_eq!(direct.launch_kind, LaunchKind::Direct);
        assert_eq!(direct.launch_executable, direct.render_executable);
        assert!(direct.official_launchers.is_empty());

        detected.id = "nte".to_owned();
        std::fs::write(game.join("NTELauncher.exe"), b"MZ").unwrap();
        let nte = plan(&detected, &paths).unwrap();
        assert_eq!(nte.launch_kind, LaunchKind::Official);
        assert_eq!(
            nte.official_launchers,
            [
                game.join("NTELauncher.exe"),
                game.join(r"NTELauncher\NTEGame.exe"),
            ]
        );
    }

    #[test]
    fn short_lived_direct_child_waits_for_the_next_verified_process() {
        use launcher_core::ops::ProcessProbe;
        use launcher_core::session::{SessionMachine, SessionOutcome, observe};
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant, SystemTime};

        let (_sandbox, game, _root, paths) = fixture("direct-handoff");
        let exe = game.join("HandoffFixture.exe");
        let system = std::env::var_os("SystemRoot").unwrap();
        std::fs::copy(PathBuf::from(system).join(r"System32\cmd.exe"), &exe).unwrap();
        let mut profile = profile(&game);
        profile.id = "fixture".to_owned();
        profile.deploy_engine_ini = false;
        profile.launch_mode = "Direct".to_owned();
        profile.render_executable = Some("HandoffFixture.exe".to_owned());
        let plan = plan(&profile, &paths).unwrap();
        let spec = session_spec(&plan).unwrap();
        let tracker = launcher_win::WinProcessTracker::new(spec.game_targets.clone().unwrap());
        let feedback = std::cell::Cell::new(StartupFeedback::Pending);
        let report_ready = |manual| {
            feedback.set(if manual {
                StartupFeedback::Manual
            } else {
                StartupFeedback::Accepted
            })
        };
        let child = launcher_win::spawn_process(
            &exe,
            &["/d".into(), "/c".into(), "exit 0".into()],
            None,
            true,
        )
        .unwrap();
        assert_eq!(child.wait(Duration::from_secs(5)), Some(0));
        let probe = StartupProbe {
            tracker: &tracker,
            targets: spec.game_targets.as_ref().unwrap(),
            initial: std::cell::RefCell::new(Some((child, Instant::now()))),
            report_ready: &report_ready,
            feedback: &feedback,
        };
        let start = SystemTime::now();
        let mut machine = SessionMachine::new(spec.clone(), start);
        let waiting = observe(&probe.list().unwrap(), &spec).unwrap();
        assert_eq!(waiting.game_count, 0);
        assert!(feedback.get() == StartupFeedback::Manual);
        assert_eq!(machine.update(waiting, start), None);

        let mut game_child = Command::new(&exe)
            .args(["/d", "/c", "set /p input= & exit 0"])
            .creation_flags(0x0800_0000)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let running = observe(&probe.list().unwrap(), &spec).unwrap();
        assert_eq!(running.game_count, 1);
        assert!(feedback.get() == StartupFeedback::Accepted);
        assert_eq!(
            machine.update(running, start + Duration::from_secs(5)),
            None
        );
        assert!(game_child.wait().unwrap().success());
        assert_eq!(
            machine.update(
                observe(&probe.list().unwrap(), &spec).unwrap(),
                start + Duration::from_secs(6)
            ),
            Some(SessionOutcome::GameExited { restarts: 0 })
        );
        let mut never_started = SessionMachine::new(spec, start);
        assert_eq!(
            never_started.update(waiting, start + Duration::from_secs(120)),
            Some(SessionOutcome::StartupTimedOut)
        );
    }

    #[test]
    fn epic_games_never_treat_the_epic_launcher_as_their_process() {
        let mut epic = GameProfile::new(
            "direct-0123456789abcdef0123456789abcdef",
            "Sakura",
            PathBuf::from(r"C:\Epic\Sakura"),
        );
        epic.launch_mode = "Epic".to_owned();
        epic.epic_app_name = Some("Sakura".to_owned());
        epic.render_executable = Some(r"Binaries\Win64\Sakura-Win64-Shipping.exe".to_owned());
        // 旧档案可能留着启动 EXE：Epic 模式下也不能把它算成游戏进程。
        epic.launch_executable = Some(
            r"C:\Program Files (x86)\Epic Games\Launcher\Portal\Binaries\Win64\EpicGamesLauncher.exe"
                .to_owned(),
        );
        epic.launcher_process_name = Some("EpicGamesLauncher.exe".to_owned());

        assert!(profile_processes(&epic).unwrap().launchers.is_empty());
    }

    #[test]
    fn journal_recovers_the_resource_root_it_was_deployed_from() {
        use launcher_core::journal::{Journal, Operation, OperationKind, OperationState};

        let render = PathBuf::from(r"D:\Game\Binaries\Win64");
        let mut journal = Journal::initialize(
            "nte",
            "0123456789abcdef0123456789abcdef",
            4242,
            "2026-11-23T06:00:00.0000000Z".to_owned(),
            &render,
            Path::new(r"C:\game\Engine.ini"),
            Path::new(r"C:\temp\a-engine.ini"),
            Path::new(r"C:\temp\a.bak.ini"),
            true,
            Some("ABCDEF".to_owned()),
            false,
            None,
            r"alternatives\winmm.dll",
        );
        // 记录里的代理链接：落点在游戏目录，目标在负载根（新布局是 bin）。
        let mut operation = Operation::new(
            OperationKind::Link,
            r"D:\Game\Binaries\Win64\winmm.dll",
            OperationState::Done,
        );
        operation.target = r"D:\launcher\bin\alternatives\winmm.dll".to_owned();
        journal.operations.push(operation);
        let winmm = ProxyChoice::from_name("winmm.dll").unwrap();
        assert_eq!(
            journal_resource_root(&journal, winmm),
            Some(PathBuf::from(r"D:\launcher\bin")),
            "两层代理名要退两层"
        );
        journal.proxy_name = Some("winmm.dll".to_owned());
        assert_eq!(
            journal_resource_root(&journal, winmm),
            Some(PathBuf::from(r"D:\launcher\bin")),
            "旧记录只存文件名时仍使用原负载根"
        );

        // 旧布局（version.dll 在根）也要能推对
        journal.proxy_name = Some("version.dll".to_owned());
        journal.operations.clear();
        let mut operation = Operation::new(
            OperationKind::Link,
            r"D:\Game\Binaries\Win64\version.dll",
            OperationState::Done,
        );
        operation.target = r"D:\launcher\version.dll".to_owned();
        journal.operations.push(operation);
        assert_eq!(
            journal_resource_root(&journal, ProxyChoice::default_choice()),
            Some(PathBuf::from(r"D:\launcher"))
        );
    }

    #[test]
    fn steam_games_never_treat_the_steam_client_as_their_process() {
        // Steam 入口：结束进程时绝不能把用户自己的 Steam 关掉。
        let mut steam = GameProfile::new("steam-4115450", "PBZ", PathBuf::from(r"C:\PBZ"));
        steam.launch_mode = "Steam".to_owned();
        steam.render_executable = Some(r"platform\steam\PBZ.exe".to_owned());
        steam.launch_executable = Some(r"C:\Program Files (x86)\Steam\Steam.exe".to_owned());
        steam.launcher_process_name = Some("steam.exe".to_owned());
        assert!(profile_processes(&steam).unwrap().launchers.is_empty());
    }

    #[test]
    fn render_and_launcher_paths_follow_the_profile() {
        let mut profile = GameProfile::new("wuthering", "鸣潮", PathBuf::from(r"C:\Games\WuWa"));
        profile.render_executable =
            Some(r"Client\Binaries\Win64\Client-Win64-Shipping.exe".to_owned());
        profile.launch_executable =
            Some(r"C:\Program Files\Wuthering Waves\launcher.exe".to_owned());
        assert_eq!(
            render_path(&profile),
            Some(PathBuf::from(
                r"C:\Games\WuWa\Client\Binaries\Win64\Client-Win64-Shipping.exe"
            ))
        );
        assert_eq!(
            launcher_path(&profile),
            Some(PathBuf::from(
                r"C:\Program Files\Wuthering Waves\launcher.exe"
            )),
            "绝对路径的启动器要原样使用"
        );

        let mut direct = GameProfile::new("x", "X", PathBuf::from(r"C:\X"));
        direct.render_executable = Some("Game.exe".to_owned());
        assert!(launcher_path(&direct).is_none(), "没有启动器就是 None");
    }

    #[test]
    fn plan_resolves_all_paths_for_a_ue_game() {
        let (_sandbox, game, root, paths) = fixture("ue");
        let plan = plan(&profile(&game), &paths).expect("规划");

        assert_eq!(plan.game_id, "wuthering");
        assert_eq!(plan.render_directory, game.join(r"Project\Binaries\Win64"));
        assert_eq!(plan.project_directory, game.join("Project"));
        // 档案里声明了 config_dir → Engine.ini 就在该目录下
        assert_eq!(
            plan.engine_path,
            game.join(r"Project\Saved\Config\Windows\Engine.ini")
        );
        assert_eq!(plan.engine_source, root.join(r"配置\wuthering\Engine.ini"));
        assert_eq!(
            plan.runtime_path,
            paths.temp_directory.join("dlssg_sm86-wuthering-4242.ini")
        );
        assert_eq!(
            plan.backup_path,
            plan.engine_path
                .with_file_name("Engine.ini.dlssg_sm86-wuthering-4242.bak")
        );
        assert_eq!(
            plan.journal_path,
            root.join(r".state\wuthering\active.json")
        );
        assert_eq!(plan.proxy_index, 1);
        assert_eq!(plan.proxy_relative, "version.dll");
    }

    #[test]
    fn missing_directory_or_source_is_refused() {
        let (_sandbox, game, root, paths) = fixture("missing");
        let mut broken = profile(&game);
        broken.directory = game.join("nope");
        let error = plan(&broken, &paths).expect_err("目录不存在应报错");
        assert!(error.to_string().contains("游戏目录不存在"), "{error}");

        let mut no_source = profile(&game);
        no_source.id = "neverness".to_owned();
        let error = plan(&no_source, &paths).expect_err("缺配置源应报错");
        assert!(error.to_string().contains("缺少明文配置源"), "{error}");
        assert!(!root.join("配置/neverness").exists());
    }

    #[test]
    fn existing_journal_is_adopted_not_rejected() {
        let (_sandbox, game, root, paths) = fixture("journal");
        std::fs::create_dir_all(root.join(r".state\wuthering")).expect("state");
        std::fs::write(root.join(r".state\wuthering\active.json"), b"{}").expect("记录");
        // 有记录时不再拒绝：标记为"接管"，由上层展示已部署并继续监控。
        let plan = plan(&profile(&game), &paths).expect("有记录也应能规划");
        assert!(plan.adopted, "应标记为接管");
        assert!(plan.journal_path.exists());
    }

    #[test]
    fn project_directory_falls_back_to_the_render_directory() {
        assert_eq!(
            project_of(Path::new(r"D:\Game\bin")),
            PathBuf::from(r"D:\Game\bin")
        );
        assert_eq!(
            project_of(Path::new(r"D:\Game\Project\Binaries\Win64")),
            PathBuf::from(r"D:\Game\Project")
        );
        assert_eq!(
            project_of(Path::new(r"D:\Game\Other\Win64")),
            PathBuf::from(r"D:\Game\Other\Win64")
        );
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;

    #[test]
    fn policy_follows_the_game_id_and_never_unifies_strategies() {
        use launcher_core::session::SessionPolicy;
        assert!(matches!(
            session_policy("wuthering"),
            SessionPolicy::HotRestart { .. }
        ));
        assert!(matches!(session_policy("nte"), SessionPolicy::FirstExit));
        assert!(matches!(
            session_policy("steam-4356430"),
            SessionPolicy::WaitAllTargets
        ));
        assert!(matches!(
            session_policy("direct-0123456789abcdef0123456789abcdef"),
            SessionPolicy::WaitAllTargets
        ));
    }

    #[test]
    fn process_name_strips_the_exe_suffix() {
        assert_eq!(
            process_name(Path::new(r"D:\Game\Client-Win64-Shipping.exe")),
            "Client-Win64-Shipping"
        );
        assert_eq!(process_name(Path::new(r"D:\Game\Game")), "Game");
    }

    #[test]
    fn steam_games_launch_with_applaunch_arguments() {
        let arguments = launcher_core::steam::launch_arguments("4356430").expect("参数");
        assert_eq!(
            arguments,
            vec!["-applaunch".to_owned(), "4356430".to_owned()]
        );
    }
}
