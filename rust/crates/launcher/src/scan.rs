//! Installed-game discovery and on-demand renderer confirmation.

use std::path::{Path, PathBuf};

use launcher_core::builtin::{self, Located};
use launcher_core::discovery::{self, DiscoveryLimits, DiscoveryOutcome, RendererCandidate};
use launcher_core::platform::{self, FoundGame};
use launcher_core::preferences::GameProfile;

/// Platform games need a smaller budget than a manually chosen directory.
const PLATFORM_LIMITS: DiscoveryLimits = DiscoveryLimits {
    max_directories: 4_000,
    max_depth: 10,
};

const SEARCH_LIMITS: builtin::SearchLimits = builtin::SearchLimits {
    max_depth: 3,
    max_directories: 4_000,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstalledGame {
    Builtin {
        located: Located,
        needs_choice: bool,
    },
    Platform(FoundGame),
}

impl InstalledGame {
    fn id(&self) -> String {
        match self {
            Self::Builtin { located, .. } => located.game.id.to_owned(),
            Self::Platform(game) => profile_id(game),
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Builtin { located, .. } => located.game.name,
            Self::Platform(game) => &game.name,
        }
    }

    pub fn directory(&self) -> &Path {
        match self {
            Self::Builtin { located, .. } => &located.directory,
            Self::Platform(game) => &game.directory,
        }
    }

    pub fn source(&self) -> &str {
        match self {
            Self::Builtin { located, .. } => &located.source,
            Self::Platform(game) => &game.source,
        }
    }
}

pub type RendererReview = Result<DiscoveryOutcome, String>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogEntry {
    pub game: InstalledGame,
    pub review: Option<RendererReview>,
    pub note: Option<String>,
}

impl CatalogEntry {
    pub fn new(game: InstalledGame) -> Self {
        Self {
            game,
            review: None,
            note: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Catalog {
    pub entries: Vec<CatalogEntry>,
    pub notes: Vec<String>,
}

fn directory_key(path: &Path) -> Option<String> {
    if path.as_os_str().is_empty() {
        return None;
    }
    launcher_core::path::normalize(&path.to_string_lossy()).ok()
}

pub fn same_directory(left: &Path, right: &Path) -> bool {
    directory_key(left).is_some_and(|key| directory_key(right).as_ref() == Some(&key))
}

fn is_known(game: &InstalledGame, existing: &[(String, PathBuf)]) -> bool {
    let id = game.id();
    existing.iter().any(|(existing_id, directory)| {
        existing_id == &id || same_directory(directory, game.directory())
    })
}

fn append_platform_games(
    catalog: &mut Catalog,
    found: Vec<FoundGame>,
    existing: &[(String, PathBuf)],
) {
    for game in platform::deduplicate(found)
        .into_iter()
        .map(InstalledGame::Platform)
    {
        if !is_known(&game, existing)
            && !catalog
                .entries
                .iter()
                .any(|entry| same_directory(entry.game.directory(), game.directory()))
        {
            catalog.entries.push(CatalogEntry::new(game));
        }
    }
}

/// Only read platform installation records and locate built-in templates.
pub fn discover(existing: &[(String, PathBuf)], cancel: &dyn Fn() -> bool) -> Catalog {
    let mut catalog = Catalog::default();
    let entries = launcher_win::registry::uninstall_entries();
    let mut located = builtin::locate(&entries);
    let drives = launcher_win::drives::fixed_drive_roots();
    for game in builtin::known_games() {
        if cancel() {
            return catalog;
        }
        if existing.iter().any(|(id, _)| id == game.id) {
            continue;
        }
        if let Some(index) = located.iter().position(|item| item.game.id == game.id) {
            let game = InstalledGame::Builtin {
                located: located.remove(index),
                needs_choice: false,
            };
            if !is_known(&game, existing) {
                catalog.entries.push(CatalogEntry::new(game));
            }
            continue;
        }
        let entry = entries
            .iter()
            .find(|entry| builtin::entry_matches(game, entry));
        let outcome = builtin::search_game_directory(game, &drives, SEARCH_LIMITS);
        if !outcome.directories.is_empty() {
            let needs_choice = outcome.directories.len() > 1 || outcome.truncated;
            for directory in outcome.directories {
                let game = InstalledGame::Builtin {
                    located: Located {
                        game,
                        launcher: builtin::launcher_path(game, entry, &directory),
                        directory,
                        source: "浅层查找：目录名 + 渲染程序核对".to_owned(),
                    },
                    needs_choice,
                };
                if !is_known(&game, existing) {
                    let mut row = CatalogEntry::new(game);
                    if needs_choice {
                        row.note = Some("请确认实际使用的安装目录".to_owned());
                    }
                    catalog.entries.push(row);
                }
            }
            continue;
        }
        let mut note = format!("未找到「{}」的安装目录，可手动添加", game.name);
        if let Some(rejected) = outcome.rejected.first() {
            note.push_str(&format!("；同名目录里没有渲染程序：{}", rejected.display()));
        }
        if outcome.truncated {
            note.push_str("；浅层查找达到目录上限");
        }
        catalog.notes.push(note);
    }

    let libraries = launcher_win::registry::steam_library_steamapps();
    if libraries.is_empty() {
        catalog.notes.push("没读到 Steam 库位置".to_owned());
    }
    let mut found = Vec::new();
    for steamapps in libraries {
        if cancel() {
            return catalog;
        }
        found.extend(platform::steam_games(&steamapps));
    }
    if cancel() {
        return catalog;
    }
    let gog = launcher_win::registry::gog_games();
    if gog.is_empty() {
        catalog.notes.push("没有 GOG 记录".to_owned());
    }
    found.extend(platform::gog_games(&gog));
    let epic = launcher_win::registry::epic_games();
    if epic.is_empty() {
        catalog.notes.push("没有 Epic 记录".to_owned());
    }
    found.extend(platform::epic_games(&epic));
    append_platform_games(&mut catalog, found, existing);
    catalog
}

pub fn scan_renderer(
    directory: &Path,
    platform_game: bool,
    cancel: &dyn Fn() -> bool,
) -> RendererReview {
    let limits = if platform_game {
        PLATFORM_LIMITS
    } else {
        DiscoveryLimits::default()
    };
    discovery::renderer_candidates(directory, None, limits, cancel)
        .map_err(|error| error.to_string())
}

pub fn profile_from_platform(
    game: &FoundGame,
    candidate: &RendererCandidate,
) -> Result<GameProfile, String> {
    let relative = renderer_relative(&game.directory, candidate)?;
    let id = profile_id(game);
    let mut profile = GameProfile::new(&id, &game.name, game.directory.clone());
    profile.launch_mode.clone_from(&game.launch_mode);
    profile.render_executable = Some(relative);
    profile.proxy_index =
        crate::settings_form::SettingsForm::recommended_proxy(&id, &game.directory);
    if let Some(app_id) = &game.app_id {
        profile.launch_arguments = Some(
            launcher_core::steam::launch_arguments(app_id).map_err(|error| error.to_string())?,
        );
        profile.app_id = Some(app_id.clone());
        profile.launch_executable =
            platform_launcher(&game.directory).map(|executable| executable.display().to_string());
        profile.launcher_process_name = Some("steam.exe".to_owned());
    } else if let Some(app_name) = &game.epic_app_name {
        launcher_core::platform::epic_launch_uri(app_name).map_err(|error| error.to_string())?;
        profile.epic_app_name = Some(app_name.clone());
    }
    Ok(profile)
}

pub fn renderer_relative(
    directory: &Path,
    candidate: &RendererCandidate,
) -> Result<String, String> {
    let relative = candidate
        .path
        .strip_prefix(directory)
        .map_err(|_| "渲染程序必须位于所选游戏目录。".to_owned())?;
    if !std::fs::symlink_metadata(&candidate.path).is_ok_and(|metadata| metadata.is_file()) {
        return Err("所选渲染程序已不可用，请重新扫描。".to_owned());
    }
    Ok(relative.to_string_lossy().replace('/', "\\"))
}

/// Steam 游戏要用的 `Steam.exe`：先注册表（主库），再从游戏目录自己的库推。
///
/// 注册表读不到 `SteamPath` 时（便携版、换过盘），游戏目录自己在
/// `<库>\steamapps\common\` 下面，库根就有 `Steam.exe`。两个来源都没有时返回 `None`：
/// 宁可不加，也不能生成一条"写着 Steam 却直接起 EXE"的档案。
fn platform_launcher(directory: &Path) -> Option<PathBuf> {
    let from_registry =
        launcher_win::registry::steam_install_directory().map(|steam| steam.join("Steam.exe"));
    platform_launcher_with(from_registry, directory)
}

fn platform_launcher_with(from_registry: Option<PathBuf>, directory: &Path) -> Option<PathBuf> {
    from_registry.filter(|path| path.is_file()).or_else(|| {
        launcher_core::steam::install_of_directory(directory)
            .and_then(|install| launcher_core::steam::steam_executable_for(&install.steamapps))
    })
}

/// Steam 游戏用 `steam-<AppID>`，其它用目录推导的稳定 ID。
fn profile_id(game: &FoundGame) -> String {
    match game.app_id.as_deref() {
        Some(app_id) => format!("steam-{app_id}"),
        None => launcher_core::direct::new_direct_id(&game.directory.to_string_lossy()),
    }
}

/// 用内置模板生成一份完整配置（渲染 EXE / 配置目录 / 启动器 / 代理 / 会话）。
pub fn profile_from_builtin(launcher_root: &Path, item: &Located) -> Result<GameProfile, String> {
    let directory = item.directory.clone();
    let render = Path::new(item.game.render_executable);
    if !directory.join(render).is_file() {
        return Err(format!("缺少渲染程序：{}", render.display()));
    }
    let mut profile = GameProfile::new(item.game.id, item.game.name, directory.clone());
    profile.launch_mode = "Direct".to_owned();
    profile.render_executable = Some(item.game.render_executable.to_owned());
    profile.proxy_index = item.game.proxy_index;
    profile.session_policy = Some(item.game.session_policy.to_owned());
    profile.config_dir = Some(item.config_directory().display().to_string());
    // 只有配置源真的存在才写进档案：写一个不存在的路径会让 plan 直接失败（曾经因此
    // 让"扫描出来的异环"完全启动不了）。不存在时留空，由引擎按约定路径去找。
    let config_source = item.config_source(launcher_root);
    profile.config_source = config_source
        .is_file()
        .then(|| config_source.display().to_string());
    if let Some(launcher) = item.launcher.as_ref() {
        profile.launch_executable = Some(launcher.display().to_string());
        // 等的是真正的启动器进程名（鸣潮入口 NTELauncher.exe → 进程 NTEGame.exe）。
        profile.launcher_process_name = Some(item.launcher_process_name().to_owned());
    }
    // 引擎版本交给后台识别；识别不出来时用户在「画质」里手动校准。
    profile.engine_host = "none".to_owned();
    Ok(profile)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_compare_ignores_case_and_trailing_separator() {
        assert!(same_directory(
            Path::new(r"D:\Games\A"),
            Path::new(r"d:\games\a\")
        ));
        assert!(!same_directory(
            Path::new(r"D:\Games\A"),
            Path::new(r"D:\Games\B")
        ));
    }

    #[test]
    fn steam_ids_use_the_app_id() {
        let game = FoundGame {
            name: "黑神话：悟空".to_owned(),
            directory: PathBuf::from(r"D:\Steam\steamapps\common\BlackMythWukong"),
            source: "Steam".to_owned(),
            app_id: Some("2358720".to_owned()),
            epic_app_name: None,
            launch_mode: "Steam".to_owned(),
        };
        assert_eq!(profile_id(&game), "steam-2358720");
    }

    #[test]
    fn direct_ids_are_stable_and_valid() {
        let game = FoundGame {
            name: "PBZ".to_owned(),
            directory: PathBuf::from(r"C:\Games\PBZ"),
            source: "GOG".to_owned(),
            app_id: None,
            epic_app_name: None,
            launch_mode: "Direct".to_owned(),
        };
        let id = profile_id(&game);
        assert_eq!(id, profile_id(&game), "同一目录必须得到同一 ID");
        assert!(
            launcher_core::direct::validate_direct_id(&id).is_ok(),
            "{id}"
        );
    }

    struct TestGame(PathBuf);

    impl TestGame {
        fn new(label: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("dlssg-scan-{}-{label}", std::process::id()));
            std::fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn platform(&self, mode: &str) -> FoundGame {
            FoundGame {
                name: "清单里的游戏名".to_owned(),
                directory: self.0.clone(),
                source: mode.to_owned(),
                app_id: (mode == "Steam").then(|| "123456".to_owned()),
                epic_app_name: (mode == "Epic").then(|| "TestApp".to_owned()),
                launch_mode: mode.to_owned(),
            }
        }

        fn write_exe(&self, relative: &str) {
            let mut bytes = [0u8; 90];
            bytes[..2].copy_from_slice(b"MZ");
            bytes[60..64].copy_from_slice(&64u32.to_le_bytes());
            bytes[64..68].copy_from_slice(b"PE\0\0");
            bytes[68..70].copy_from_slice(&0x8664u16.to_le_bytes());
            bytes[86] = 2;
            let path = self.0.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }
    }

    impl Drop for TestGame {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn catalog_filters_existing_and_defers_renderer_scans() {
        let test = TestGame::new("catalog");
        test.write_exe("Binaries/Win64/Game-Win64-Shipping.exe");
        let game = test.platform("Steam");
        let mut catalog = Catalog::default();
        append_platform_games(&mut catalog, vec![game.clone()], &[]);
        assert_eq!(catalog.entries[0].game.directory(), test.0);
        assert!(catalog.entries[0].review.is_none());
        let review = scan_renderer(catalog.entries[0].game.directory(), true, &|| false).unwrap();
        assert_eq!(review.candidates.len(), 1);
        assert!(review.visited > 1);

        let mut existing = Catalog::default();
        append_platform_games(
            &mut existing,
            vec![game],
            &[("direct-old".to_owned(), test.0.join("."))],
        );
        assert!(existing.entries.is_empty());
    }

    #[test]
    fn platform_profiles_keep_catalog_metadata_and_stable_ids() {
        let test = TestGame::new("platform-profile");
        test.write_exe("Game.exe");
        let outcome = scan_renderer(&test.0, true, &|| false).unwrap();
        for mode in ["Steam", "Epic", "Direct"] {
            let game = test.platform(mode);
            let profile = profile_from_platform(&game, &outcome.candidates[0]).unwrap();
            assert_eq!(profile.id, profile_id(&game));
            assert_eq!(profile.name, game.name);
            assert_eq!(profile.launch_mode, mode);
            assert_eq!(profile.app_id, game.app_id);
            assert_eq!(profile.epic_app_name, game.epic_app_name);
            assert_eq!(profile.render_executable.as_deref(), Some("Game.exe"));
            if mode == "Steam" {
                assert_eq!(profile.launch_arguments.unwrap(), ["-applaunch", "123456"]);
            } else {
                assert!(profile.launch_executable.is_none());
            }
        }
    }

    #[test]
    fn builtin_profile_carries_the_verified_fields() {
        let root = std::env::temp_dir().join(format!("dlssg-scan-{}-builtin", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game = root.join("Neverness To Everness");
        let render = game.join(r"Client\WindowsNoEditor\HT\Binaries\Win64");
        std::fs::create_dir_all(&render).expect("目录");
        std::fs::write(render.join("HTGame.exe"), b"MZ").expect("写");
        std::fs::write(game.join("NTELauncher.exe"), b"MZ").expect("写");

        let item = Located {
            game: &builtin::NTE,
            directory: game.clone(),
            launcher: Some(game.join("NTELauncher.exe")),
            source: "注册表".to_owned(),
        };
        let profile = profile_from_builtin(Path::new(r"D:\root"), &item).expect("应能生成");
        assert_eq!(profile.id, "nte");
        assert_eq!(profile.proxy_index, 2, "异环必须 winmm.dll");
        assert_eq!(profile.session_policy.as_deref(), Some("first-exit"));
        assert!(
            profile.config_source.is_none(),
            "配置源不存在时不能写进档案（否则 plan 会直接失败）：{:?}",
            profile.config_source
        );
        assert_eq!(
            profile.render_executable.as_deref(),
            Some(builtin::NTE.render_executable)
        );
        assert!(
            profile
                .config_dir
                .as_deref()
                .unwrap_or_default()
                .ends_with(r"HT\Saved\Config\Windows")
        );
        assert!(profile.launch_executable.is_some(), "启动器路径要写进去");

        let wuthering = Located {
            game: &builtin::WUTHERING,
            directory: root.join("Wuthering Waves Game"),
            launcher: Some(root.join("launcher.exe")),
            source: "浅层查找".to_owned(),
        };
        let wuthering_exe = wuthering.directory.join(wuthering.game.render_executable);
        std::fs::create_dir_all(wuthering_exe.parent().unwrap()).unwrap();
        std::fs::write(&wuthering_exe, b"MZ").unwrap();
        let profile = profile_from_builtin(&root, &wuthering).unwrap();
        assert_eq!(profile.id, "wuthering");
        assert_eq!(profile.proxy_index, 1);
        assert_eq!(profile.session_policy.as_deref(), Some("hot-restart:10"));
        assert_eq!(
            profile.launch_executable.as_deref(),
            wuthering.launcher.as_ref().and_then(|p| p.to_str())
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_renderer_is_refused() {
        let root = std::env::temp_dir().join(format!("dlssg-scan-{}-missing", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("目录");
        let item = Located {
            game: &builtin::NTE,
            directory: root.clone(),
            launcher: None,
            source: "注册表".to_owned(),
        };
        let error = profile_from_builtin(Path::new(r"D:\root"), &item).expect_err("应拒绝");
        assert!(error.contains("缺少渲染程序"), "{error}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[ignore = "真机检查用：只读安装记录和赛马娘日服目录"]
    fn probe_real_scan() {
        let start = std::time::Instant::now();
        let catalog = discover(&[], &|| false);
        println!(
            "发现安装：{} 个，用时 {:?}",
            catalog.entries.len(),
            start.elapsed()
        );
        let Some(entry) = catalog
            .entries
            .iter()
            .find(|entry| entry.game.directory().ends_with("UmamusumePrettyDerby_Jpn"))
        else {
            println!("未发现赛马娘日服，跳过单游戏扫描");
            return;
        };
        let start = std::time::Instant::now();
        let outcome = scan_renderer(entry.game.directory(), true, &|| false).expect("扫描");
        println!(
            "单游戏：{}，{} 个目录，{} 个候选，用时 {:?}",
            entry.game.name(),
            outcome.visited,
            outcome.candidates.len(),
            start.elapsed()
        );
    }

    #[test]
    fn a_steam_game_falls_back_to_the_library_steam_exe() {
        let root =
            std::env::temp_dir().join(format!("dlssg-scan-{}-steam-launcher", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let steamapps = root.join("steamapps");
        let game = steamapps.join("common").join("PBZ");
        std::fs::create_dir_all(&game).expect("游戏目录");
        std::fs::write(
            steamapps.join("appmanifest_4115450.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\t\"4115450\"\n\t\"name\"\t\t\"Phantom Blade Zero\"\n\
             \t\"installdir\"\t\t\"PBZ\"\n}\n",
        )
        .expect("清单");
        std::fs::write(root.join("Steam.exe"), b"MZ").expect("Steam.exe");

        // 注册表没给：从游戏自己的库推出来
        let found = platform_launcher_with(None, &game).expect("库根应能找到 Steam.exe");
        assert!(found.ends_with("Steam.exe"), "{}", found.display());
        // 注册表给了一个不存在的路径：不能当成可用
        assert_eq!(
            platform_launcher_with(Some(root.join("nope.exe")), &game),
            Some(found.clone())
        );
        // 注册表给的是真文件：优先用它
        let other = root.join("Other.exe");
        std::fs::write(&other, b"MZ").expect("另一个启动程序");
        assert_eq!(
            platform_launcher_with(Some(other.clone()), &game),
            Some(other)
        );
        // 普通目录、两个来源都没有：必须报 None，不能编一个启动方式
        let plain = root.join("plain");
        std::fs::create_dir_all(&plain).expect("普通目录");
        assert!(platform_launcher_with(None, &plain).is_none());

        let _ = std::fs::remove_dir_all(&root);
    }
}
