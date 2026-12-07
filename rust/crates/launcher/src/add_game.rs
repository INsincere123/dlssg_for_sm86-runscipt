//! 添加游戏（M4-05）：选目录 → 扫描候选 → 确认渲染程序 → 声明引擎宿主。
//!
//! 模型与界面分离：这里只做决策，`ui.rs` 负责画和收集输入。
//! 扫描本身在 `discovery` 里（12000 目录 / 12 层上限、可取消）；
//! 本模块只消费结果，因此可在无窗口环境下用构造好的 outcome 测试。

use std::path::{Path, PathBuf};

use launcher_core::discovery::{DiscoveryOutcome, RendererCandidate, trusted_renderer};
use launcher_core::preferences::GameProfile;

use crate::scan::{self, InstalledGame, RendererReview};

/// 引擎宿主三选一（PARITY 决策 3.6：声明而非自动识别）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HostChoice {
    #[default]
    None,
    Ue4,
    Ue5,
}

impl HostChoice {
    pub fn as_text(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Ue4 => "UE4",
            Self::Ue5 => "UE5",
        }
    }

    /// 由偏好文件里的文本还原（M4-05 之外由设置页复用）。
    #[allow(dead_code)]
    pub fn from_text(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "ue4" => Self::Ue4,
            "ue5" => Self::Ue5,
            _ => Self::None,
        }
    }

    pub fn all() -> [Self; 3] {
        [Self::None, Self::Ue4, Self::Ue5]
    }
}

/// 添加游戏对话框的状态。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddGameState {
    pub installed: Option<InstalledGame>,
    /// 用户填写的游戏目录。
    pub directory: String,
    pub host: HostChoice,
    pub candidates: Vec<RendererCandidate>,
    /// 用户选中的候选；扫描结束后按内部置信度默认预选一个。
    pub selected: Option<usize>,
    /// 内部判定：置信度是否够高（唯一且分数 ≥60）；分数本身不显示给用户。
    pub trusted: bool,
    /// 扫描过程中或结果提示。
    pub message: String,
}

impl AddGameState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_installed(installed: InstalledGame) -> Self {
        Self {
            directory: installed.directory().display().to_string(),
            installed: Some(installed),
            ..Self::default()
        }
    }

    pub fn clear_review(&mut self) {
        self.candidates.clear();
        self.selected = None;
        self.trusted = false;
        self.message.clear();
    }

    pub fn apply_review(&mut self, review: RendererReview) {
        self.clear_review();
        match review {
            Ok(outcome) if outcome.cancelled => self.message = "已取消扫描目录。".to_owned(),
            Ok(outcome) => self.apply_scan(outcome),
            Err(error) => self.message = format!("扫描失败：{error}"),
        }
    }

    /// 目录是否可用（非空、存在、是文件夹）。
    pub fn directory_ok(&self) -> bool {
        let path = Path::new(self.directory.trim());
        !self.directory.trim().is_empty() && path.is_dir()
    }

    /// 消费一次扫描结果：填候选、按内部置信度预选、写提示。
    pub fn apply_scan(&mut self, outcome: DiscoveryOutcome) {
        self.candidates = outcome.candidates;
        self.trusted = trusted_renderer(&self.candidates).is_some();
        self.selected = if self.trusted { Some(0) } else { None };
        // 置信度只影响"要不要替用户预选"，不进提示文案。
        self.message = if self.candidates.is_empty() {
            "没有找到可用的 x64 程序；请确认目录，或稍后手动指定。".to_owned()
        } else if self.trusted {
            format!(
                "找到 {} 个候选，已自动预选第一个；不对就手动选。",
                self.candidates.len()
            )
        } else {
            format!("找到 {} 个候选，请手动选择一个。", self.candidates.len())
        };
        if !outcome.issues.is_empty() {
            self.message
                .push_str(&format!("（{}）", outcome.issues.join("；")));
        }
    }

    pub fn select(&mut self, index: usize) {
        if index < self.candidates.len() {
            self.selected = Some(index);
        }
    }

    pub fn selected_candidate(&self) -> Option<&RendererCandidate> {
        self.selected.and_then(|index| self.candidates.get(index))
    }

    pub fn can_confirm(&self) -> bool {
        matches!(self.installed.as_ref(), Some(InstalledGame::Builtin { .. }))
            || self.selected_candidate().is_some()
    }

    pub fn confirm(&self, launcher_root: &Path) -> Result<GameProfile, String> {
        if let Some(InstalledGame::Builtin { located, .. }) = &self.installed {
            return scan::profile_from_builtin(launcher_root, located);
        }
        if !self.directory_ok() {
            return Err("游戏目录不可用。".to_owned());
        }
        let candidate = self
            .selected_candidate()
            .ok_or_else(|| "请选择渲染程序。".to_owned())?;
        if let Some(InstalledGame::Platform(game)) = &self.installed {
            let mut profile = scan::profile_from_platform(game, candidate)?;
            profile.engine_host = self.host.as_text().to_owned();
            return Ok(profile);
        }
        let directory = PathBuf::from(self.directory.trim());
        let name = directory
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_else(|| directory.display().to_string());
        // 手动添加的默认启动方式是 Direct；目录在 Steam 库里时改成 Steam 启动——
        // Steamworks 游戏（影之刃零/Phantom Blade Zero 就是这样）被直接启动时会让 Steam
        // 重启自己，注入窗口就错过了，代理 DLL 根本等不到真正在跑的那个进程。
        let id = launcher_core::direct::new_direct_id(&candidate.path.to_string_lossy());
        // 选中的渲染程序必须写进偏好，否则引擎无法定位（曾漏掉导致计划阶段失败）。
        let relative = scan::renderer_relative(&directory, candidate)?;
        let mut profile = GameProfile::new(&id, &name, directory);
        profile.launch_mode = "Direct".to_owned();
        profile.engine_host = self.host.as_text().to_owned();
        profile.render_executable = Some(relative);
        apply_platform_launch(&mut profile);
        Ok(profile)
    }
}

/// 目录在平台库里时把启动方式改成平台启动：Steam → `steam.exe -applaunch <AppID>`，
/// Epic → `com.epicgames.launcher://apps/<AppName>?action=launch`。
///
/// 只认库里真实存在的记录：Steam 要 `appmanifest_*.acf` + 真的 `Steam.exe`，Epic 要
/// `LauncherInstalled.dat` 里的目录配对；对不上就保持 Direct，不猜。返回是否改成了平台启动。
pub fn apply_platform_launch(profile: &mut GameProfile) -> bool {
    if apply_steam_launch(profile) {
        return true;
    }
    let Some(app_name) = launcher_win::registry::epic_app_name_for(&profile.directory) else {
        return false;
    };
    apply_epic(profile, &app_name)
}

fn apply_steam_launch(profile: &mut GameProfile) -> bool {
    let Some(install) = launcher_core::steam::install_of_directory(&profile.directory) else {
        return false;
    };
    let Ok(arguments) = launcher_core::steam::launch_arguments(&install.app_id) else {
        return false;
    };
    profile.launch_mode = "Steam".to_owned();
    profile.app_id = Some(install.app_id);
    profile.launch_arguments = Some(arguments);
    profile.launch_executable = launcher_core::steam::steam_executable_for(&install.steamapps)
        .map(|executable| executable.display().to_string());
    profile.launcher_process_name = Some("steam.exe".to_owned());
    true
}

/// Epic 档案只写 `AppName`：启动走系统 URI，没有"启动 EXE"，也不该有启动参数。
fn apply_epic(profile: &mut GameProfile, app_name: &str) -> bool {
    if launcher_core::platform::epic_launch_uri(app_name).is_err() {
        return false;
    }
    profile.launch_mode = "Epic".to_owned();
    profile.epic_app_name = Some(app_name.to_owned());
    profile.launch_arguments = None;
    profile.launch_executable = None;
    profile.launcher_process_name = None;
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use launcher_core::discovery::DiscoveryLimits;

    fn candidate(relative: &str, score: i32) -> RendererCandidate {
        RendererCandidate {
            path: PathBuf::from(format!(r"D:\Games\Fixture\{relative}")),
            relative: relative.to_owned(),
            score,
            reasons: vec!["测试".to_owned()],
        }
    }

    fn outcome(items: Vec<RendererCandidate>) -> DiscoveryOutcome {
        DiscoveryOutcome {
            candidates: items,
            ..DiscoveryOutcome::default()
        }
    }

    fn state_with_dir(name: &str) -> (AddGameState, PathBuf) {
        let directory =
            std::env::temp_dir().join(format!("dlssg-addgame-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("临时目录");
        let mut state = AddGameState::new();
        state.directory = directory.to_string_lossy().into_owned();
        (state, directory)
    }

    fn candidate_in(directory: &Path, relative: &str, score: i32) -> RendererCandidate {
        let mut entry = candidate(relative, score);
        entry.path = directory.join(relative);
        std::fs::create_dir_all(entry.path.parent().unwrap()).unwrap();
        std::fs::write(&entry.path, b"MZ").unwrap();
        entry
    }

    #[test]
    fn only_a_trusted_candidate_is_pre_selected() {
        let (mut state, _directory) = state_with_dir("trusted");
        state.apply_scan(outcome(vec![
            candidate("Binaries/Win64/Game-Win64-Shipping.exe", 140),
            candidate("Other.exe", 0),
        ]));
        assert!(state.trusted);
        assert_eq!(state.selected, Some(0));
        assert!(state.message.contains("自动预选"));

        let (mut tied, _directory2) = state_with_dir("tied");
        tied.apply_scan(outcome(vec![
            candidate("A.exe", 60),
            candidate("B.exe", 60),
        ]));
        assert!(!tied.trusted, "同分不可信");
        assert_eq!(tied.selected, None);
        assert!(tied.message.contains("手动选择"));
    }

    #[test]
    fn empty_scan_explains_itself() {
        let (mut state, _directory) = state_with_dir("empty");
        state.apply_scan(outcome(Vec::new()));
        assert!(state.candidates.is_empty());
        assert!(state.message.contains("没有找到"));
        assert!(state.confirm(Path::new(".")).is_err());
    }

    #[test]
    fn confirm_builds_a_direct_profile_with_the_declared_host() {
        let (mut state, directory) = state_with_dir("confirm");
        state.apply_scan(outcome(vec![candidate_in(
            &directory,
            "Binaries/Win64/Game-Win64-Shipping.exe",
            140,
        )]));
        state.host = HostChoice::Ue5;
        let profile = state.confirm(Path::new(".")).expect("应能确认");
        assert_eq!(profile.launch_mode, "Direct");
        assert_eq!(profile.engine_host, "UE5");
        assert_eq!(profile.directory, directory);
        assert!(
            launcher_core::direct::validate_direct_id(&profile.id).is_ok(),
            "{}",
            profile.id
        );
        assert_eq!(
            profile.name,
            directory.file_name().unwrap().to_string_lossy()
        );
    }

    #[test]
    fn confirm_requires_directory_and_selection() {
        let mut state = AddGameState::new();
        state.apply_scan(outcome(vec![candidate("Game.exe", 60)]));
        assert!(state.confirm(Path::new(".")).is_err(), "目录为空不能确认");

        let (mut good, directory) = state_with_dir("no-selection");
        good.apply_scan(outcome(vec![
            candidate("A.exe", 60),
            candidate_in(&directory, "B.exe", 60),
        ]));
        assert_eq!(good.selected, None);
        assert!(good.confirm(Path::new(".")).is_err(), "未选候选不能确认");

        good.select(1);
        assert!(good.confirm(Path::new(".")).is_ok(), "手动选中后可以确认");
    }

    #[test]
    fn host_text_round_trips() {
        for host in HostChoice::all() {
            assert_eq!(HostChoice::from_text(host.as_text()), host);
        }
        assert_eq!(HostChoice::from_text("ue4"), HostChoice::Ue4);
        assert_eq!(HostChoice::from_text("bogus"), HostChoice::None);
    }

    #[test]
    fn scan_limits_are_the_default_budget() {
        let limits = DiscoveryLimits::default();
        assert_eq!(limits.max_directories, 12_000);
        assert_eq!(limits.max_depth, 12);
    }

    #[test]
    fn epic_games_are_recorded_without_a_launch_executable() {
        let mut profile = GameProfile::new(
            &launcher_core::direct::new_direct_id(r"D:\Epic\Sakura"),
            "Sakura",
            PathBuf::from(r"D:\Epic\Sakura"),
        );
        assert!(apply_epic(&mut profile, "Sakura"));
        assert_eq!(profile.launch_mode, "Epic");
        assert_eq!(profile.epic_app_name.as_deref(), Some("Sakura"));
        assert!(
            profile.launch_executable.is_none(),
            "Epic 走系统 URI，没有启动 EXE"
        );
        assert!(profile.launch_arguments.is_none());
        assert!(profile.app_id.is_none());
        assert!(
            !apply_epic(&mut profile, "bad name"),
            "非法 AppName 不能改写档案"
        );
    }

    #[test]
    fn a_steam_library_game_is_added_with_steam_launch() {
        let (mut state, root) = state_with_dir("steam");
        let steamapps = root.join("steamapps");
        let game = steamapps.join("common").join("PBZ");
        std::fs::create_dir_all(game.join("platform").join("steam")).expect("目录");
        std::fs::write(game.join(r"platform\steam\PBZ.exe"), b"MZ").expect("渲染程序");
        std::fs::write(
            steamapps.join("appmanifest_4115450.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\t\"4115450\"\n\t\"name\"\t\t\"Phantom Blade Zero\"\n\
             \t\"installdir\"\t\t\"PBZ\"\n}\n",
        )
        .expect("清单");
        std::fs::write(root.join("Steam.exe"), b"MZ").expect("Steam.exe");

        state.directory = game.display().to_string();
        state.apply_scan(outcome(vec![RendererCandidate {
            path: game.join(r"platform\steam\PBZ.exe"),
            relative: r"platform\steam\PBZ.exe".to_owned(),
            score: 140,
            reasons: vec!["测试".to_owned()],
        }]));

        let profile = state.confirm(Path::new(".")).expect("应能确认");
        assert_eq!(
            profile.launch_mode, "Steam",
            "Steam 库里的游戏要按 Steam 启动"
        );
        assert_eq!(profile.app_id.as_deref(), Some("4115450"));
        assert_eq!(
            profile.launch_arguments,
            Some(vec!["-applaunch".to_owned(), "4115450".to_owned()])
        );
        assert_eq!(
            profile.launch_executable.as_deref(),
            Some(root.join("Steam.exe").to_string_lossy().as_ref()),
            "启动程序必须是库里的 Steam.exe"
        );
        assert_eq!(profile.launcher_process_name.as_deref(), Some("steam.exe"));
        assert_eq!(
            profile.render_executable.as_deref(),
            Some(r"platform\steam\PBZ.exe")
        );
    }
}
