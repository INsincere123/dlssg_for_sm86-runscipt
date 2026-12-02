//! 设置页模型（M4-03）：界面与校验之间的唯一中间层，可无窗口测试。
//!
//! 从 2026-11-23 起拆成两个视图（用户要求）：
//!
//! - **帧生成**：组件的 12 个键（常用 5 + 高级 7）+ **代理文件**选择
//! - **画质**：UE 画质档位（`Tier1`..`Tier5`）+ `05-自定义` 的 INI 路径
//!
//! 12 个键的联动规则与 `settings::Settings::validate` 完全一致：
//!
//! | 键 | 组 | 联动 |
//! |---|---|---|
//! | `Enabled` | 常用 | 关闭时其余全部灰掉 |
//! | `Engine` | 常用 | 切到 XeSS 时 `MaxGeneratedFrames` 上限从 5 降到 3 并夹紧 |
//! | `MaxGeneratedFrames` | 常用 | 上限随引擎变化 |
//! | `SuperResolution.Mode` | 常用 | `Off` 时 `Level`/`Preset` 灰掉（不需要超分资源） |
//! | `Dlssg.Preset` | 常用 | 同上 |
//! | `Optimized` / `Level` | 高级 | `Level` 随超分模式灰化 |
//! | `Logging.Directory` | 高级 | 始终可编辑（非空、无非法字符） |
//! | `FlowResolution` / `UseHudless` | 高级 | 始终可编辑 |
//! | `Runtime.Mode` / `Runtime.Path` | 高级 | `Bundled` 时路径灰掉且必须为空 |
//!
//! 「自定义 INI」不在帧生成视图：它属于**画质**（`05-自定义` 里选一个 Engine.ini）。
//! 组件配置的整份覆盖（`Settings::custom_ini`）仍被 `render` 尊重，但界面不再提供导入入口；
//! 旧偏好里如果留着内容，帧生成页会提示"预设不可选"，免得用户以为按钮坏了。
//!
//! 代理与画质档位**不属于**这 12 个键：它们存在偏好里（`proxy_index` / `quality_tier`），
//! 由本模块一并搬运，因此界面只跟一个结构打交道。

use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use launcher_core::preferences::GameProfile;
use launcher_core::quality::{EngineHost, QualityTier};
use launcher_core::resources::PROXY_NAMES;
use launcher_core::session::SessionPolicy;
use launcher_core::settings::{EngineKind, Preset, RuntimeMode, Settings, SuperResolutionMode};

pub(crate) const WUTHERING_RESTART_GRACE_RANGE: RangeInclusive<u64> = 1..=3600;

/// 单款游戏配置窗口的标签页。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsView {
    /// 帧生成参数、日志与代理文件。
    #[default]
    FrameGen,
    /// 画质档位与自定义 INI。
    Quality,
    Engine,
    Paths,
    Advanced,
}

impl SettingsView {
    pub const ALL: [Self; 5] = [
        Self::FrameGen,
        Self::Quality,
        Self::Engine,
        Self::Paths,
        Self::Advanced,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::FrameGen => "帧生成",
            Self::Quality => "画质",
            Self::Engine => "引擎",
            Self::Paths => "路径",
            Self::Advanced => "高级",
        }
    }
}

/// 哪些控件当前可用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldStates {
    pub advanced_enabled: bool,
    pub max_generated_frames: u8,
    pub super_resolution_tuning: bool,
    pub runtime_path: bool,
    pub preset_choice: bool,
    /// 代理可以改（有未清理的部署时要先恢复）。
    pub proxy_choice: bool,
    /// 画质档位可以改（需要已确定 UE4/UE5）。
    pub quality_choice: bool,
    /// `05-自定义` 的路径输入框（只在 Tier5 时可用）。
    pub custom_ini_path: bool,
}

/// 一个代理选项。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProxyOption {
    /// 1 起始编号（写日志与偏好都用它）。
    pub index: u8,
    pub name: &'static str,
    pub location: &'static str,
    pub note: &'static str,
}

/// 设置页状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsForm {
    pub game_id: String,
    /// 当前标签页。
    pub view: SettingsView,
    pub settings: Settings,
    /// 代理编号 1..6。
    pub proxy_index: u8,
    original_proxy_index: u8,
    /// 画质档位。
    pub quality_tier: QualityTier,
    /// `05-自定义` 的 INI 路径（绝对或相对启动器根）。
    pub custom_ini_path: String,
    /// 引擎宿主：`none` / `UE4` / `UE5`（只展示 + 校准结果来自偏好）。
    pub engine_host: String,
    original: Option<Box<GameProfile>>,
    pub render_executable: String,
    pub launch_override: String,
    pub automatic_entry: String,
    /// 有值时显示禁止更换代理的原因。
    pub proxy_lock: Option<String>,
    pub config_directory: String,
    pub deploy_engine_ini: bool,
    pub keep_deployment_on_exit: bool,
    pub wuthering_restart_grace_seconds: Option<u64>,
    /// 最近一次校验失败的原因；`None` 表示无错。
    pub error: Option<String>,
    /// 是否有未保存的修改。
    pub dirty: bool,
}

impl SettingsForm {
    pub fn new(settings: Settings) -> Self {
        Self {
            game_id: String::new(),
            view: SettingsView::FrameGen,
            settings,
            proxy_index: 1,
            original_proxy_index: 1,
            quality_tier: QualityTier::default(),
            custom_ini_path: String::new(),
            engine_host: "none".to_owned(),
            original: None,
            render_executable: String::new(),
            launch_override: String::new(),
            automatic_entry: String::new(),
            proxy_lock: None,
            config_directory: String::new(),
            deploy_engine_ini: true,
            keep_deployment_on_exit: false,
            wuthering_restart_grace_seconds: None,
            error: None,
            dirty: false,
        }
    }

    /// 按偏好里的一条记录填好表单（缺省值由 `GameProfile` 提供）。
    pub fn from_profile(
        view: SettingsView,
        profile: &GameProfile,
        proxy_lock: Option<String>,
    ) -> Self {
        let mut form = Self::new(profile.settings.clone().unwrap_or_default());
        form.view = view;
        form.game_id = profile.id.clone();
        form.proxy_index = profile.proxy_index.clamp(1, PROXY_NAMES.len() as u8);
        form.original_proxy_index = form.proxy_index;
        form.quality_tier = QualityTier::from_text(&profile.quality_tier).unwrap_or_default();
        form.engine_host = profile.engine_host.clone();
        form.original = Some(Box::new(profile.clone()));
        form.render_executable = profile.render_executable.clone().unwrap_or_default();
        form.launch_override = profile.launch_override.clone().unwrap_or_default();
        form.proxy_lock = proxy_lock;
        form.config_directory = profile.config_dir.clone().unwrap_or_default();
        form.deploy_engine_ini = profile.deploy_engine_ini;
        form.keep_deployment_on_exit = profile.keep_deployment_on_exit;
        form.wuthering_restart_grace_seconds = wuthering_restart_grace_seconds(profile);
        form.custom_ini_path = profile
            .config_source
            .clone()
            .filter(|_| form.quality_tier == QualityTier::Tier5)
            .unwrap_or_default();
        form
    }

    /// 控件联动状态。
    pub fn field_states(&self) -> FieldStates {
        let enabled = self.settings.enabled;
        let super_resolution_on =
            enabled && !matches!(self.settings.super_resolution, SuperResolutionMode::Off);
        FieldStates {
            advanced_enabled: enabled,
            max_generated_frames: match self.settings.engine {
                EngineKind::Dlss => 5,
                EngineKind::XeSs => 3,
            },
            super_resolution_tuning: super_resolution_on,
            runtime_path: enabled && self.settings.runtime_mode.needs_path(),
            preset_choice: enabled && self.settings.custom_ini.is_none(),
            proxy_choice: self.proxy_lock.is_none(),
            quality_choice: EngineHost::confirmed(&self.engine_host).is_some(),
            custom_ini_path: self.quality_tier == QualityTier::Tier5,
        }
    }

    /// 改引擎时夹紧受影响的字段（XeSS 最多 3 帧）。
    pub fn set_engine(&mut self, engine: EngineKind) {
        self.settings.engine = engine;
        let limit = match engine {
            EngineKind::Dlss => 5,
            EngineKind::XeSs => 3,
        };
        if self.settings.max_generated_frames > limit {
            self.settings.max_generated_frames = limit;
        }
        self.dirty = true;
    }

    /// 改超分模式：关闭时把档位留在默认值，避免残留无效组合。
    pub fn set_super_resolution(&mut self, mode: SuperResolutionMode) {
        self.settings.super_resolution = mode;
        if matches!(mode, SuperResolutionMode::Off) {
            self.settings.level = 1;
        }
        self.dirty = true;
    }

    /// 改运行时模式：Bundled 时清空路径（与 validate 的互斥规则一致）。
    pub fn set_runtime_mode(&mut self, mode: RuntimeMode) {
        self.settings.runtime_mode = mode;
        if !mode.needs_path() {
            self.settings.runtime_path = None;
        }
        self.dirty = true;
    }

    /// 校验并记录错误；返回是否通过。
    pub fn validate(&mut self, root: &Path) -> bool {
        let result = match self.view {
            SettingsView::FrameGen => self.settings.validate().map_err(|error| error.to_string()),
            SettingsView::Quality => self.quality_paths(root).map(|_| ()),
            SettingsView::Engine => Ok(()),
            SettingsView::Paths => self.validate_paths(),
            SettingsView::Advanced => self.changed_wuthering_restart_grace().map(|_| ()),
        };
        self.error = result.err();
        self.error.is_none()
    }
}

impl SettingsForm {
    /// 代理选项（编号、名称、来源、说明）。
    pub fn proxy_options() -> Vec<ProxyOption> {
        PROXY_NAMES
            .iter()
            .enumerate()
            .map(|(offset, name)| {
                let index = (offset + 1) as u8;
                ProxyOption {
                    index,
                    name,
                    location: if offset == 0 {
                        "资源根目录"
                    } else {
                        "alternatives"
                    },
                    note: ProxyOption::note_for(name),
                }
            })
            .collect()
    }

    /// 选中的代理名。
    pub fn proxy_name(&self) -> &'static str {
        PROXY_NAMES[(self.proxy_index.clamp(1, 6) - 1) as usize]
    }

    /// 改代理编号（超出 1..6 直接夹紧）。
    pub fn set_proxy(&mut self, index: u8) {
        let clamped = index.clamp(1, PROXY_NAMES.len() as u8);
        if clamped != self.proxy_index {
            self.proxy_index = clamped;
            self.dirty = true;
        }
    }

    /// 该游戏建议的代理（异环必须是 `winmm.dll`：ACE 会拦 `version.dll`）。
    pub fn recommended_proxy(game_id: &str, directory: &Path) -> u8 {
        let id = game_id.to_ascii_lowercase();
        let dir = directory.to_string_lossy().to_ascii_lowercase();
        if id == "nte" || id.contains("neverness") {
            return 2;
        }
        if dir.contains("neverness") || dir.contains("异环") {
            return 2;
        }
        1
    }

    /// 与建议不一致时的提示（不给建议时返回 `None`）。
    pub fn proxy_hint(&self, game_id: &str, directory: &Path) -> Option<String> {
        let recommended = Self::recommended_proxy(game_id, directory);
        if recommended == self.proxy_index {
            return None;
        }
        let reason = if recommended == 2 {
            "该游戏的反作弊会拦 version.dll，建议用 winmm.dll"
        } else {
            "默认用 version.dll"
        };
        Some(format!("{reason}（当前 {}）", self.proxy_name()))
    }

    /// 画质档位选项（4 档 + 05-自定义）。
    pub fn quality_options() -> [QualityTier; 5] {
        [
            QualityTier::Tier1,
            QualityTier::Tier2,
            QualityTier::Tier3,
            QualityTier::Tier4,
            QualityTier::Tier5,
        ]
    }

    pub fn set_quality(&mut self, tier: QualityTier) {
        if tier != self.quality_tier {
            self.quality_tier = tier;
            self.dirty = true;
        }
    }

    /// 画质配置源：`05-自定义` 用填的路径，其余按 UE 版本落到通用分类目录。
    pub fn quality_source(&self, root: &Path) -> Result<PathBuf, String> {
        let host = EngineHost::confirmed(&self.engine_host)
            .ok_or_else(|| "尚未确认 UE4/UE5，请在「配置 → 引擎」校准。".to_owned())?;
        if self.quality_tier == QualityTier::Tier5 {
            let text = self.custom_ini_path.trim();
            if text.is_empty() {
                return Err("05-自定义 需要填写一份 Engine.ini 路径。".to_owned());
            }
            let path = PathBuf::from(text);
            return Ok(if path.is_absolute() {
                path
            } else {
                root.join(path)
            });
        }
        launcher_core::quality::resolve(host, self.quality_tier, root)
            .map(|selection| selection.path)
            .map_err(|error| error.to_string())
    }

    /// 画质视图的一句话结论（界面直接贴，不用再算）。
    pub fn quality_summary(&self, root: &Path) -> String {
        match self.quality_source(root) {
            Ok(path) => {
                let exists = path.is_file();
                format!(
                    "配置源：{}{}",
                    path.display(),
                    if exists { "" } else { "（文件不存在）" }
                )
            }
            Err(message) => message,
        }
    }

    pub fn quality_directory(&self) -> Result<PathBuf, String> {
        if !self.deploy_engine_ini {
            return Err("该档案关闭了 Engine.ini 部署，画质设置无法应用。".to_owned());
        }
        let directory = PathBuf::from(self.config_directory.trim());
        if !directory.is_absolute() || !directory.is_dir() {
            return Err("请选择这个游戏实际读取 Engine.ini 的现有配置目录。".to_owned());
        }
        Ok(directory)
    }

    pub fn draft_profile(&self) -> Option<GameProfile> {
        let mut profile = self.original.as_deref()?.clone();
        profile.render_executable = optional_text(&self.render_executable);
        profile.launch_override = optional_text(&self.launch_override);
        profile.engine_host.clone_from(&self.engine_host);
        Some(profile)
    }

    pub fn set_render_executable(&mut self, path: &Path) -> Result<(), String> {
        let original = self.original.as_deref().ok_or("未绑定游戏档案。")?;
        let relative = path
            .strip_prefix(&original.directory)
            .map_err(|_| "请选择游戏目录内的渲染 EXE。".to_owned())?
            .display()
            .to_string();
        Self::validate_render(original, &relative)?;
        if self.render_executable != relative {
            self.render_executable = relative;
            self.engine_host = EngineHost::None.as_text().to_owned();
            self.dirty = true;
        }
        Ok(())
    }

    fn validate_render(profile: &GameProfile, relative: &str) -> Result<(), String> {
        let context =
            launcher_core::path::PathContext::current().map_err(|error| error.to_string())?;
        let path = launcher_core::direct::resolve_executable(
            &context,
            &profile.directory,
            relative,
            "渲染程序",
        )
        .map_err(|error| error.to_string())?;
        if !path.is_file() {
            return Err("请选择现有的渲染 EXE。".to_owned());
        }
        Ok(())
    }

    pub fn refresh_automatic_entry(&mut self) {
        self.automatic_entry = self
            .draft_profile()
            .and_then(|mut profile| {
                profile.launch_override = None;
                let render = crate::engine::render_path(&profile)?;
                Some(crate::engine::resolve_launch_entry(&profile, &render).description())
            })
            .unwrap_or_else(|| "请先选择渲染 EXE".to_owned());
    }

    pub fn accept_saved_engine(&mut self, host: EngineHost) {
        if let Some(original) = self.original.as_mut() {
            if self.engine_host == original.engine_host
                && self.render_executable
                    == original.render_executable.as_deref().unwrap_or_default()
            {
                self.engine_host = host.as_text().to_owned();
                original.engine_host.clone_from(&self.engine_host);
            }
        }
    }

    fn validate_paths(&self) -> Result<(), String> {
        let profile = self.draft_profile().ok_or("未绑定游戏档案。")?;
        let original = self.original.as_deref().ok_or("未绑定游戏档案。")?;
        if profile.render_executable != original.render_executable {
            Self::validate_render(&profile, &self.render_executable)?;
        }
        if profile.launch_override != original.launch_override
            && profile
                .launch_override
                .as_deref()
                .is_some_and(|text| !valid_exe(Path::new(text)))
        {
            return Err("请选择现有的启动入口 EXE。".to_owned());
        }
        Ok(())
    }

    /// 将有改动的字段合并到最新档案，所有校验通过后一次性提交。
    pub fn apply_to_profile(&self, profile: &mut GameProfile, root: &Path) -> Result<(), String> {
        let original = self.original.as_deref().ok_or("未绑定游戏档案。")?;
        if profile.id != self.game_id || profile.directory != original.directory {
            return Err("游戏档案已变化，请重新打开配置。".to_owned());
        }
        let draft = self.draft_profile().ok_or("未绑定游戏档案。")?;
        let proxy_changed = self.proxy_index != self.original_proxy_index;
        let settings_changed =
            original.settings.as_ref().cloned().unwrap_or_default() != self.settings;
        let render_changed = draft.render_executable != original.render_executable;
        let launch_changed = draft.launch_override != original.launch_override;
        let recovery_changed = self.keep_deployment_on_exit != original.keep_deployment_on_exit;
        let restart_grace = self.changed_wuthering_restart_grace()?;
        let engine_changed = draft.engine_host != original.engine_host || render_changed;
        let quality_changed = self.quality_tier
            != QualityTier::from_text(&original.quality_tier).unwrap_or_default()
            || self.config_directory != original.config_dir.as_deref().unwrap_or_default()
            || (self.quality_tier == QualityTier::Tier5
                && (original.quality_tier != "Tier5"
                    || original.config_source.as_deref().unwrap_or_default()
                        != self.custom_ini_path));
        if proxy_changed
            || settings_changed
            || render_changed
            || launch_changed
            || recovery_changed
            || restart_grace.is_some()
            || engine_changed
            || quality_changed
        {
            if let Some(reason) = &self.proxy_lock {
                return Err(reason.clone());
            }
        }
        if (engine_changed || quality_changed)
            && (profile.engine_host != original.engine_host
                || profile.render_executable != original.render_executable)
        {
            return Err("渲染程序或引擎版本已变化，请重新打开配置。".to_owned());
        }
        self.validate_paths()?;
        let mut updated = profile.clone();
        if settings_changed {
            self.settings
                .validate()
                .map_err(|error| error.to_string())?;
            updated.settings = Some(self.settings.clone());
        }
        if proxy_changed {
            updated.proxy_index = self.proxy_index;
        }
        if render_changed {
            updated.render_executable = draft.render_executable;
        }
        if launch_changed {
            updated.launch_override = draft.launch_override;
        }
        if recovery_changed {
            updated.keep_deployment_on_exit = self.keep_deployment_on_exit;
        }
        if let Some(seconds) = restart_grace {
            updated.session_policy = Some(format!("hot-restart:{seconds}"));
        }
        if engine_changed {
            updated.engine_host = draft.engine_host;
        }
        if quality_changed {
            let (path, directory) = self.quality_paths(root)?;
            updated.quality_tier = self.quality_tier.as_text().to_owned();
            updated.config_source = Some(path.display().to_string());
            updated.config_dir = Some(directory.display().to_string());
        }
        *profile = updated;
        Ok(())
    }

    fn changed_wuthering_restart_grace(&self) -> Result<Option<u64>, String> {
        let Some(original) = self
            .original
            .as_deref()
            .filter(|profile| profile.id == "wuthering")
        else {
            return Ok(None);
        };
        let seconds = self
            .wuthering_restart_grace_seconds
            .filter(|&seconds| Some(seconds) != wuthering_restart_grace_seconds(original));
        if seconds.is_some_and(|seconds| !WUTHERING_RESTART_GRACE_RANGE.contains(&seconds)) {
            return Err(format!(
                "热重启等待时间须为 {}–{} 秒。",
                WUTHERING_RESTART_GRACE_RANGE.start(),
                WUTHERING_RESTART_GRACE_RANGE.end()
            ));
        }
        Ok(seconds)
    }

    fn quality_paths(&self, root: &Path) -> Result<(PathBuf, PathBuf), String> {
        let path = self.quality_source(root)?;
        if !path.is_file() {
            return Err(format!(
                "配置源不存在：{}。换一个档位，或先把这个 Engine.ini 放到该位置。",
                path.display()
            ));
        }
        let directory = self.quality_directory()?;
        let target = directory.join("Engine.ini");
        let context =
            launcher_core::path::PathContext::current().map_err(|error| error.to_string())?;
        if context
            .normalize_path(&path)
            .map_err(|error| error.to_string())?
            == context
                .normalize_path(&target)
                .map_err(|error| error.to_string())?
            || path
                .canonicalize()
                .ok()
                .is_some_and(|source| target.canonicalize().ok() == Some(source))
        {
            return Err("配置源不能使用游戏原件 Engine.ini。".to_owned());
        }
        Ok((path, directory))
    }
}

fn wuthering_restart_grace_seconds(profile: &GameProfile) -> Option<u64> {
    if profile.id != "wuthering" {
        return None;
    }
    match crate::engine::policy_from_profile(&profile.id, profile.session_policy.as_deref()) {
        SessionPolicy::HotRestart { grace } => Some(grace.as_secs()),
        SessionPolicy::FirstExit | SessionPolicy::WaitAllTargets => None,
    }
}

fn optional_text(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn valid_exe(path: &Path) -> bool {
    path.is_absolute()
        && path.is_file()
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
}

impl ProxyOption {
    /// 每个代理的用途说明（口径与 `启动脚本/README.md` 的代理表一致）。
    fn note_for(name: &str) -> &'static str {
        match name {
            "version.dll" => "最通用，多数 UE 游戏可用；反作弊可能拦",
            "winmm.dll" => "异环必须用它（ACE 不拦）",
            "dbghelp.dll" => "少数游戏的备选",
            "dinput8.dll" => "少数游戏的备选",
            "dxgi.dll" => "游戏导入 dxgi 时更稳",
            "d3d12.dll" => "游戏导入 d3d12 时更稳",
            _ => "",
        }
    }
}

/// 12 个键的悬停说明。
///
/// 口径 B（用户确认）：**先读仓库文档与组件 INI，再对着代码行为改写成界面用语**，
/// 不凭印象写。来源是仓库根目录 `dlssg_sm86.ini` 的逐键注释（组件自带、双语），
/// 数字与默认值以它为准；界面只做压缩，不加文档里没有的承诺。
pub const KEY_HINTS: [(&str, &str); 12] = [
    (
        "Enabled",
        "1 = 用随包的 Ampere 优化运行库开帧生成（默认）。\n\
         0 = 关：游戏自带的 DLSS-G 原样加载，Ampere 上等于没有帧生成。\n\
         两种情况下代理都仍然转发真正的系统 DLL。",
    ),
    (
        "Engine",
        "DLSS = NVIDIA DLSS-G 模型跑本项目的 SM86/SM75 内核（默认）。\n\
         XeSS = Intel XeSS-FG model 15 跑本项目自己的运行器，不用 Intel 的 libxess_fg.dll。\n\
         XeSS 跑不了的后缓冲格式（RGBA16F）直接拒绝，不会退回 DLSS。",
    ),
    (
        "MaxGeneratedFrames",
        "每个真实帧生成几帧：3 = 4X（出厂），5 = 6X（随包运行库 310.9.16 的上限）。\n\
         这是「要求」不是上限，会原样告诉游戏，游戏菜单可以选更低。\n\
         做不到时不启用帧生成并记日志：超过 5、Engine=XeSS 时超过 3、只支持 2X 的旧插件。",
    ),
    (
        "SuperResolution.Mode",
        "DLSS 超分，仅 RTX 30/20。Off = 不介入（默认）。\n\
         M/L-INT8 = 预设 M/L 跑本项目的 INT8 内核；M/L-FP16 = 同一预设跑 NVIDIA 自己的内核。\n\
         画质 / 平衡 / DLAA 档用 M 或 L 比游戏自己的预设 K 慢。",
    ),
    (
        "Dlssg.Preset",
        "A（默认）= 不做 UI 重组、不开轻量插帧。\n\
         B = UI 重组：只有游戏同时交出无 HUD 画面和 UI 平面才有效果，多数游戏不交，那时与 A 相同。\n\
         C = 轻量插帧：每个生成帧的 GPU 时间少 32-54%，画质略低（主要在 HUD 与遮挡边缘）。",
    ),
    (
        "Optimized",
        "一致性档位，数字越大越快、离官方画面越远。\n\
         0 = 原厂内核；1 = 全部逐位一致的加速（默认）；\n\
         2 = 再加有损图像内核（真实 4K 实拍对官方输出 PSNR 44-53 dB，并排看不出差别）；\n\
         3 = 全部有损加速，最快。2 / 3 不再逐位一致。",
    ),
    (
        "Level",
        "0 = 关闭；1 = 错误（默认）；2 = 配置与能力；3 = 内核与 Evaluate 追踪。\n\
         所有模块、所有进程都追加写 Directory\\dlssg_sm86.log 这一个文件，\n\
         每行先是本地时间、pid、EXE 名和级别字母，再看 JSON 记录。",
    ),
    (
        "Logging.Directory",
        "日志目录，默认 dlssg_sm86\\logs（相对代理所在目录）。\n\
         一个游戏的所有模块共写这个目录下的 dlssg_sm86.log，\n\
         只看一个游戏时按 EXE 名或 pid 过滤。",
    ),
    (
        "FlowResolution",
        "只对 Engine=XeSS 生效。光流分辨率 Coarse / Middle / Fine，越细越慢（默认 Middle）。\n\
         CoarseAt4K = 输出像素 ≥ 3840×2160 时用 Coarse，否则 Middle。",
    ),
    (
        "UseHudless",
        "只对 Engine=XeSS 生效。\n\
         Auto = 与 0 相同（默认）：后缓冲作为网络输入，整幅画面含 UI 一起插值。\n\
         1 = 一律用游戏的无 HUD 画面做网络输入（没给或尺寸不同就报错退出）；0 = 不做 UI 合成。",
    ),
    (
        "Runtime.Mode",
        "Bundled = 用随包的运行库 dlssg_sm86\\runtime\\nvngx_dlssg.dll（正常用这个）。\n\
         External / Pinned 是进阶用法（见组件 docs\\INSTALL.md）。\n\
         运行库用不了时帧生成不启用、日志记一条错误，不会改用别的运行库顶上。",
    ),
    (
        "Runtime.Path",
        "External / Pinned 时指定的运行库文件路径；Bundled 时必须留空。\n\
         路径指错文件同样只是让帧生成不启用，并记一条错误。",
    ),
];

/// 取某个键的悬停说明；未知键返回空串（界面直接贴，不 panic）。
pub fn key_hint(key: &str) -> &'static str {
    KEY_HINTS
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, hint)| *hint)
        .unwrap_or("")
}

/// 常用组的 5 个键名（顺序即界面顺序）。
pub const COMMON_KEYS: [&str; 5] = [
    "Enabled",
    "Engine",
    "MaxGeneratedFrames",
    "SuperResolution.Mode",
    "Dlssg.Preset",
];

/// 高级组的 7 个键名（界面顺序）。
pub const ADVANCED_KEYS: [&str; 7] = [
    "Optimized",
    "Level",
    "Logging.Directory",
    "FlowResolution",
    "UseHudless",
    "Runtime.Mode",
    "Runtime.Path",
];

/// 全部 12 个键（含自定义 INI 之外的持久化键）。
#[allow(dead_code)]
pub fn all_keys() -> Vec<&'static str> {
    COMMON_KEYS
        .iter()
        .chain(ADVANCED_KEYS.iter())
        .copied()
        .collect()
}

/// 预设可选值（界面下拉用）。
#[allow(dead_code)]
pub fn preset_options() -> Vec<Preset> {
    // 组件只认 A/B/C 三档（与 settings::Preset 一致）。
    vec![Preset::A, Preset::B, Preset::C]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form() -> SettingsForm {
        SettingsForm::new(Settings::default())
    }

    #[test]
    fn twelve_keys_are_split_five_plus_seven() {
        assert_eq!(COMMON_KEYS.len(), 5);
        assert_eq!(ADVANCED_KEYS.len(), 7);
        assert_eq!(all_keys().len(), 12);
        assert_eq!(all_keys()[0], "Enabled");
        assert_eq!(all_keys()[11], "Runtime.Path");
        assert_eq!(preset_options().len(), 3);
    }

    #[test]
    fn defaults_pass_validation_and_are_not_dirty() {
        let mut form = form();
        assert!(form.validate(Path::new(".")), "{:?}", form.error);
        assert!(!form.dirty);
    }

    #[test]
    fn switching_to_xess_clamps_frames_to_three() {
        let mut form = form();
        form.settings.max_generated_frames = 5;
        form.set_engine(EngineKind::XeSs);
        assert_eq!(form.settings.max_generated_frames, 3);
        assert_eq!(form.field_states().max_generated_frames, 3);
        assert!(form.validate(Path::new(".")), "夹紧后应通过校验");
        // 回到 DLSS 不会自动放大，但允许用户再调高
        form.set_engine(EngineKind::Dlss);
        assert_eq!(form.settings.max_generated_frames, 3);
        assert_eq!(form.field_states().max_generated_frames, 5);
    }

    #[test]
    fn invalid_frames_fail_validation_with_a_message() {
        let mut form = form();
        form.settings.max_generated_frames = 6;
        assert!(!form.validate(Path::new(".")));
        let message = form.error.clone().expect("应有错误");
        assert!(message.contains("MaxGeneratedFrames"), "{message}");
    }

    #[test]
    fn super_resolution_off_disables_tuning_and_resets_level() {
        let mut form = form();
        form.settings.level = 3;
        form.set_super_resolution(SuperResolutionMode::Off);
        assert_eq!(form.settings.level, 1);
        assert!(!form.field_states().super_resolution_tuning);
        form.set_super_resolution(SuperResolutionMode::MInt8);
        assert!(form.field_states().super_resolution_tuning);
    }

    #[test]
    fn runtime_mode_controls_the_path_field() {
        let mut form = form();
        // 默认 Bundled：路径灰掉且不能有值
        assert!(!form.field_states().runtime_path);
        form.settings.runtime_path = Some(r"D:\rt".to_owned());
        assert!(!form.validate(Path::new(".")), "Bundled 带路径应失败");
        form.set_runtime_mode(RuntimeMode::Bundled);
        assert!(form.settings.runtime_path.is_none());
        assert!(form.validate(Path::new(".")));

        form.set_runtime_mode(RuntimeMode::External);
        assert!(form.field_states().runtime_path);
        assert!(!form.validate(Path::new(".")), "需要路径的模式缺路径应失败");
        form.settings.runtime_path = Some(r"D:\rt".to_owned());
        assert!(form.validate(Path::new(".")));
    }

    #[test]
    fn every_key_has_a_non_empty_hint() {
        assert_eq!(KEY_HINTS.len(), 12);
        for key in all_keys() {
            let hint = key_hint(key);
            assert!(!hint.is_empty(), "{key} 没有悬停说明");
            assert!(hint.len() > 20, "{key} 的说明太短：{hint}");
        }
        // 名单与 12 键完全一致（顺序也一致），避免漏键或多键
        let names: Vec<&str> = KEY_HINTS.iter().map(|(name, _)| *name).collect();
        assert_eq!(names, all_keys());
        assert_eq!(key_hint("NotAKey"), "");
    }

    #[test]
    fn proxy_options_cover_all_six_names_in_order() {
        let options = SettingsForm::proxy_options();
        assert_eq!(options.len(), 6);
        assert_eq!(options[0].index, 1);
        assert_eq!(options[0].name, "version.dll");
        assert_eq!(options[0].location, "资源根目录");
        assert_eq!(options[1].name, "winmm.dll");
        assert_eq!(options[1].location, "alternatives");
        assert_eq!(options[5].name, "d3d12.dll");
        assert!(options.iter().all(|option| !option.note.is_empty()));
    }

    #[test]
    fn proxy_selection_clamps_and_marks_dirty() {
        let mut form = form();
        assert_eq!(form.proxy_name(), "version.dll");
        form.set_proxy(2);
        assert_eq!(form.proxy_name(), "winmm.dll");
        assert!(form.dirty);
        form.set_proxy(99);
        assert_eq!(form.proxy_index, 6);
        form.set_proxy(0);
        assert_eq!(form.proxy_index, 1);
    }

    #[test]
    fn nte_recommends_winmm_and_others_version() {
        assert_eq!(SettingsForm::recommended_proxy("nte", Path::new("")), 2);
        assert_eq!(
            SettingsForm::recommended_proxy(
                "direct-1",
                Path::new(r"C:\Games\Neverness To Everness")
            ),
            2,
            "目录名也能认出来"
        );
        assert_eq!(
            SettingsForm::recommended_proxy(
                "direct-1",
                Path::new(r"C:\Games\Wuthering Waves Game")
            ),
            1
        );

        let mut form = form();
        let hint = form
            .proxy_hint("nte", Path::new(""))
            .expect("用 version 时应提示");
        assert!(hint.contains("winmm.dll"), "{hint}");
        form.set_proxy(2);
        assert!(form.proxy_hint("nte", Path::new("")).is_none());
    }

    #[test]
    fn proxy_choice_locks_while_a_deployment_is_pending() {
        let mut form = form();
        assert!(form.field_states().proxy_choice);
        form.proxy_lock = Some("已有部署".to_owned());
        assert!(!form.field_states().proxy_choice, "先恢复才能换代理");
    }

    #[test]
    fn quality_source_follows_the_ue_major_and_tier_folder() {
        let mut form = form();
        form.view = SettingsView::Quality;
        form.engine_host = "UE5".to_owned();
        form.set_quality(QualityTier::Tier3);
        let root = Path::new(r"D:\Games\dlssg_for_sm86");
        assert_eq!(
            form.quality_source(root).expect("解析"),
            PathBuf::from(r"D:\Games\dlssg_for_sm86\配置\虚幻通用分类\UE5\03-性能优先\Engine.ini")
        );
        assert!(form.quality_summary(root).contains("配置源"));

        form.engine_host = "none".to_owned();
        let error = form.quality_source(root).expect_err("未确定引擎应报错");
        assert!(error.contains("尚未确认 UE4/UE5"), "{error}");
        assert!(!form.field_states().quality_choice);
    }

    #[test]
    fn custom_tier_needs_a_path_and_accepts_relative_ones() {
        let mut form = form();
        form.view = SettingsView::Quality;
        form.engine_host = "UE4".to_owned();
        form.set_quality(QualityTier::Tier5);
        assert!(form.field_states().custom_ini_path);
        let error = form
            .quality_source(Path::new(r"D:\root"))
            .expect_err("空路径应报错");
        assert!(error.contains("05-自定义"), "{error}");

        form.custom_ini_path = r"配置\我的\Engine.ini".to_owned();
        assert_eq!(
            form.quality_source(Path::new(r"D:\root")).expect("解析"),
            PathBuf::from(r"D:\root\配置\我的\Engine.ini")
        );
        form.custom_ini_path = r"E:\abs\Engine.ini".to_owned();
        assert_eq!(
            form.quality_source(Path::new(r"D:\root"))
                .expect("绝对路径"),
            PathBuf::from(r"E:\abs\Engine.ini")
        );
    }

    #[test]
    fn saving_the_frame_gen_view_leaves_the_config_source_alone() {
        let mut profile = GameProfile::new(
            "wuwa",
            "鸣潮",
            PathBuf::from(r"C:\Games\Wuthering Waves Game"),
        );
        profile.config_source = Some(r"D:\root\配置\鸣潮\Engine.ini".to_owned());
        let mut form = SettingsForm::from_profile(SettingsView::FrameGen, &profile, None);
        form.set_proxy(3);
        form.apply_to_profile(&mut profile, Path::new(r"D:\root"))
            .expect("保存");
        assert_eq!(profile.proxy_index, 3);
        assert_eq!(
            profile.config_source.as_deref(),
            Some(r"D:\root\配置\鸣潮\Engine.ini"),
            "帧生成视图不能改画质配置源"
        );
    }

    #[test]
    fn advanced_recovery_setting_defaults_off_and_round_trips_per_game() {
        let mut profile: GameProfile =
            serde_json::from_str(r#"{"id":"fixture","name":"夹具"}"#).unwrap();
        let mut form = SettingsForm::from_profile(SettingsView::Advanced, &profile, None);
        assert!(!form.keep_deployment_on_exit);
        form.keep_deployment_on_exit = true;

        form.proxy_lock = Some("请先恢复原状".to_owned());
        assert!(form.apply_to_profile(&mut profile, Path::new(".")).is_err());
        assert!(!profile.keep_deployment_on_exit);

        form.proxy_lock = None;
        form.apply_to_profile(&mut profile, Path::new(".")).unwrap();
        let saved = serde_json::to_string(&profile).unwrap();
        let reopened = serde_json::from_str(&saved).unwrap();
        let reopened = SettingsForm::from_profile(SettingsView::Advanced, &reopened, None);
        assert!(reopened.keep_deployment_on_exit);
    }

    #[test]
    fn wuthering_restart_grace_saves_in_the_existing_session_policy() {
        let root = Path::new(".");
        let mut profile = GameProfile::new("wuthering", "鸣潮", root.to_path_buf());
        let mut form = SettingsForm::from_profile(SettingsView::Advanced, &profile, None);
        assert_eq!(form.wuthering_restart_grace_seconds, Some(10));

        form.wuthering_restart_grace_seconds = Some(3601);
        assert!(!form.validate(root));
        assert!(form.apply_to_profile(&mut profile, root).is_err());
        assert_eq!(profile.session_policy, None);

        form.wuthering_restart_grace_seconds = Some(25);
        form.proxy_lock = Some("请先恢复原状".to_owned());
        assert!(form.apply_to_profile(&mut profile, root).is_err());
        form.proxy_lock = None;
        form.apply_to_profile(&mut profile, root).unwrap();
        assert_eq!(profile.session_policy.as_deref(), Some("hot-restart:25"));
        let reopened = SettingsForm::from_profile(SettingsView::Advanced, &profile, None);
        assert_eq!(reopened.wuthering_restart_grace_seconds, Some(25));
    }

    #[test]
    fn saving_advanced_preserves_existing_session_policies_without_a_grace_edit() {
        let root = Path::new(".");
        for (id, policy, seconds) in [
            ("wuthering", "hot-restart:4000", Some(4000)),
            ("wuthering", "first-exit", None),
            ("nte", "first-exit", None),
            ("steam-42", "wait-all", None),
        ] {
            let mut profile = GameProfile::new(id, id, root.to_path_buf());
            profile.session_policy = Some(policy.to_owned());
            let mut form = SettingsForm::from_profile(SettingsView::Advanced, &profile, None);
            assert_eq!(form.wuthering_restart_grace_seconds, seconds);
            form.keep_deployment_on_exit = true;
            form.apply_to_profile(&mut profile, root).unwrap();
            assert_eq!(profile.session_policy.as_deref(), Some(policy));
        }
    }

    #[test]
    fn saving_the_quality_view_rewrites_the_config_source() {
        // 只有配置源真的存在才允许写进偏好：先造一棵最小目录树。
        let root = std::env::temp_dir().join(format!("dlssg-quality-{}-save", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let tier = root
            .join("配置")
            .join("虚幻通用分类")
            .join("UE5")
            .join("01-高性能均衡");
        std::fs::create_dir_all(&tier).expect("临时目录");
        std::fs::write(tier.join("Engine.ini"), b"[SystemSettings]\n").expect("写");

        let mut profile = GameProfile::new("pbz", "PBZ", PathBuf::from(r"C:\PBZ"));
        profile.engine_host = "UE5".to_owned();
        let mut form = SettingsForm::from_profile(SettingsView::Quality, &profile, None);
        form.set_quality(QualityTier::Tier1);
        let original = profile.clone();
        assert!(
            form.apply_to_profile(&mut profile, &root)
                .unwrap_err()
                .contains("配置目录")
        );
        assert_eq!(profile, original);
        form.config_directory = root.join("GameConfig").display().to_string();
        std::fs::create_dir(&form.config_directory).unwrap();
        form.apply_to_profile(&mut profile, &root).expect("保存");
        assert_eq!(profile.quality_tier, "Tier1");
        let expected = tier.join("Engine.ini").to_string_lossy().into_owned();
        assert_eq!(profile.config_source.as_deref(), Some(expected.as_str()));
        assert_eq!(
            profile.config_dir.as_deref(),
            Some(form.config_directory.as_str())
        );
        assert_eq!(profile.settings, None, "画质不覆盖帧生成设置");
        let saved = profile.clone();
        let game_engine = Path::new(&form.config_directory).join("Engine.ini");
        std::fs::write(&game_engine, b"original").unwrap();
        form.set_quality(QualityTier::Tier5);
        form.custom_ini_path = game_engine.display().to_string();
        assert!(!form.validate(&root));
        assert!(
            form.apply_to_profile(&mut profile, &root)
                .unwrap_err()
                .contains("游戏原件")
        );
        assert_eq!(profile, saved);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_missing_quality_source_is_refused_instead_of_written() {
        let root =
            std::env::temp_dir().join(format!("dlssg-quality-{}-missing", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("临时目录");
        let mut profile = GameProfile::new("pbz", "PBZ", PathBuf::from(r"C:\PBZ"));
        profile.engine_host = "UE5".to_owned();
        profile.config_source = Some(r"D:\keep\Engine.ini".to_owned());
        let mut form = SettingsForm::from_profile(SettingsView::Quality, &profile, None);
        form.set_quality(QualityTier::Tier1);
        let error = form
            .apply_to_profile(&mut profile, &root)
            .expect_err("缺文件应拒绝");
        assert!(error.contains("配置源不存在"), "{error}");
        assert_eq!(
            profile.config_source.as_deref(),
            Some(r"D:\keep\Engine.ini"),
            "拒绝保存时不能改原有配置源"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn from_profile_reads_proxy_tier_and_pending_state() {
        let mut profile = GameProfile::new("nte", "异环", PathBuf::from(r"C:\Games\NTE"));
        profile.proxy_index = 2;
        profile.quality_tier = "Tier4".to_owned();
        profile.engine_host = "UE4".to_owned();
        profile.config_source = Some(r"D:\root\配置\异环\Engine.ini".to_owned());
        let form =
            SettingsForm::from_profile(SettingsView::Quality, &profile, Some("有遗留部署".into()));
        assert_eq!(form.view, SettingsView::Quality);
        assert_eq!(form.proxy_index, 2);
        assert_eq!(form.quality_tier, QualityTier::Tier4);
        assert!(!form.field_states().proxy_choice, "有遗留部署");
        assert!(form.field_states().quality_choice);
        // 非 Tier5 时不把现有配置源当自定义路径
        assert!(form.custom_ini_path.is_empty());
    }
}
