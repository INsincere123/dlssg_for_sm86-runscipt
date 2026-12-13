//! 资源与代理部署（Phase 1 步 8–9）。
//!
//! 对应现有实现 `LauncherResources.ps1:64-165` 与 `Run-*.ps1` 里的 `Assert-LinkOrAbsent`：
//! - 6 个代理名严格映射到 `1..6`，只有 `version.dll` 在资源根，其余在 `alternatives\`
//! - 6 个资源目录链接：`<渲染目录>\dlssg_sm86\{runtime,backend,kernels,xefg,sr,rr}`
//! - 断言分层（PARITY N-5）：核心 5 项永远要求；`sr` 两项只在超分未关闭时要求
//! - 其他代理名位置出现**指向本项目的旧链接**要停下（先恢复）；普通文件属第三方，记录后共存
//! - `_storage_\<proxy>` 只有哈希与项目代理一致时才认领
//!
//! 所有链接操作都走 [`SymlinkOps`]，因此测试不需要管理员权限。

use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::journal::{Operation, OperationKind, OperationState};
use crate::journal_store::DeploymentSession;
use crate::ops::SymlinkOps;

/// 代理编号到文件名的严格映射（`1` 起）。
pub const PROXY_NAMES: [&str; 6] = [
    "version.dll",
    "winmm.dll",
    "dbghelp.dll",
    "dinput8.dll",
    "dxgi.dll",
    "d3d12.dll",
];

/// 资源目录顺序与 `LauncherResources.ps1:77` 一致。
pub const RESOURCE_DIRS: [&str; 6] = ["runtime", "backend", "kernels", "xefg", "sr", "rr"];

/// 可缺席的负载：兼容旧布局；启用功能时由相应必需文件清单预检。
pub const OPTIONAL_DIRS: [&str; 2] = ["sr", "rr"];

/// 永远要求的资源（相对启动器根）。
pub const CORE_REQUIRED: [&str; 5] = [
    "dlssg_sm86.ini",
    "dlssg_sm86\\runtime\\nvngx_dlssg.dll",
    "dlssg_sm86\\backend\\sm86_backend.dll",
    "dlssg_sm86\\kernels\\fg_kernels.dll",
    "dlssg_sm86\\xefg\\xefg_kernels.dll",
];

/// 超分必需文件。打包脚本读取同一份相对路径清单，运行时使用编译进 EXE 的副本。
pub fn super_resolution_required() -> impl Iterator<Item = &'static str> {
    include_str!("resources/super-resolution-required.txt")
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
}

pub fn missing_super_resolution_files(resource_root: &Path) -> Vec<PathBuf> {
    super_resolution_required()
        .map(|relative| resource_root.join(relative))
        .filter(|path| !path.is_file())
        .collect()
}

/// RR required resources shared by UI, engine and packaging.
pub fn ray_reconstruction_required() -> impl Iterator<Item = &'static str> {
    include_str!("resources/ray-reconstruction-required.txt")
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}
pub fn missing_ray_reconstruction_files(root: &Path) -> Vec<PathBuf> {
    ray_reconstruction_required()
        .map(|p| root.join(p))
        .filter(|p| !p.is_file())
        .collect()
}

/// 代理选择。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProxyChoice {
    index: usize,
}

impl ProxyChoice {
    /// `代理DLL=1..6`，省略时是 1（`version.dll`）。
    pub fn from_index(index: &str) -> Result<Self> {
        let trimmed = index.trim();
        let parsed: usize = trimmed
            .parse()
            .map_err(|_| Error::invalid(format!("代理DLL 编号非法：{trimmed}")))?;
        if !(1..=PROXY_NAMES.len()).contains(&parsed) {
            return Err(Error::invalid(format!(
                "代理DLL 编号超出范围（1..{}）：{trimmed}",
                PROXY_NAMES.len()
            )));
        }
        Ok(Self { index: parsed - 1 })
    }

    pub fn from_name(name: &str) -> Result<Self> {
        let wanted = name.trim().to_ascii_lowercase();
        PROXY_NAMES
            .iter()
            .position(|candidate| candidate.eq_ignore_ascii_case(&wanted))
            .map(|index| Self { index })
            .ok_or_else(|| Error::invalid(format!("不是受支持的代理名：{name}")))
    }

    /// PS 保存文件名，Rust 也可能保存相对路径。其他路径不得退回代理 1。
    pub fn recorded(value: Option<&str>) -> Result<Self> {
        let value = value.unwrap_or("version.dll").replace('/', "\\");
        let choice = Self::from_name(value.rsplit('\\').next().unwrap_or_default())?;
        if !value.eq_ignore_ascii_case(choice.name())
            && !value.eq_ignore_ascii_case(&choice.relative().to_string_lossy())
        {
            return Err(Error::invalid("部署记录的代理路径非法。"));
        }
        Ok(choice)
    }

    pub fn default_choice() -> Self {
        Self { index: 0 }
    }

    /// 1 起始编号，写进日志用。
    pub fn number(self) -> usize {
        self.index + 1
    }

    pub fn name(self) -> &'static str {
        PROXY_NAMES[self.index]
    }

    /// 相对启动器根的路径：`version.dll` 或 `alternatives\<name>`。
    pub fn relative(self) -> PathBuf {
        if self.index == 0 {
            PathBuf::from(self.name())
        } else {
            Path::new("alternatives").join(self.name())
        }
    }

    pub fn project_path(self, project_root: &Path) -> PathBuf {
        project_root.join(self.relative())
    }
}

/// 一条链接规格。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkSpec {
    pub path: PathBuf,
    pub target: PathBuf,
    pub target_is_dir: bool,
}

/// 一个渲染目录的部署视图。
#[derive(Debug, Clone)]
pub struct Deployment<'a> {
    pub project_root: &'a Path,
    pub render_dir: &'a Path,
    pub proxy: ProxyChoice,
}

impl<'a> Deployment<'a> {
    pub fn new(project_root: &'a Path, render_dir: &'a Path, proxy: ProxyChoice) -> Self {
        Self {
            project_root,
            render_dir,
            proxy,
        }
    }

    /// `<渲染目录>\dlssg_sm86`
    pub fn resource_root(&self) -> PathBuf {
        self.render_dir.join("dlssg_sm86")
    }

    /// 代理链接位置：`<渲染目录>\<代理名>`
    pub fn proxy_path(&self) -> PathBuf {
        self.render_dir.join(self.proxy.name())
    }

    /// 代理在项目里的真实文件。
    pub fn proxy_target(&self) -> PathBuf {
        self.proxy.project_path(self.project_root)
    }

    /// `_storage_\<proxy>` 副本位置。
    pub fn storage_dll(&self) -> PathBuf {
        self.render_dir.join("_storage_").join(self.proxy.name())
    }

    /// 资源目录链接：4 个核心目录 + 存在时的 `sr` / `rr`。
    ///
    /// SR/RR 在源目录不存在时不部署，避免悬空链接；关闭的功能不要求对应资源。
    pub fn resource_specs(&self) -> Vec<LinkSpec> {
        RESOURCE_DIRS
            .iter()
            .filter(|name| {
                !OPTIONAL_DIRS.contains(name)
                    || self.project_root.join("dlssg_sm86").join(name).is_dir()
            })
            .map(|name| LinkSpec {
                path: self.resource_root().join(name),
                target: self.project_root.join("dlssg_sm86").join(name),
                target_is_dir: true,
            })
            .collect()
    }

    /// 代理链接。
    pub fn proxy_spec(&self) -> LinkSpec {
        LinkSpec {
            path: self.proxy_path(),
            target: self.proxy_target(),
            target_is_dir: false,
        }
    }

    /// 恢复时即使升级移除了 SR/RR 资源，也必须能安全拆除原链接。
    pub fn recovery_links(&self) -> Vec<(PathBuf, PathBuf)> {
        let mut links = vec![(self.proxy_path(), self.proxy_target())];
        links.extend(RESOURCE_DIRS.iter().map(|name| {
            (
                self.resource_root().join(name),
                self.project_root.join("dlssg_sm86").join(name),
            )
        }));
        links
    }

    /// 部署与恢复都要认的链接集合：代理在前，与 `linkSpecs[0]` 一致。
    pub fn all_specs(&self) -> Vec<LinkSpec> {
        let mut specs = vec![self.proxy_spec()];
        specs.extend(self.resource_specs());
        specs
    }
}

/// 按超分是否启用给出必需文件清单。
pub fn required_files(super_resolution: bool) -> Vec<&'static str> {
    let mut required = CORE_REQUIRED.to_vec();
    if super_resolution {
        required.extend(super_resolution_required());
    }
    required
}

/// 必需资源是否齐全。缺失时指出第一个缺的文件。
pub fn assert_required_files(project_root: &Path, super_resolution: bool) -> Result<()> {
    for relative in required_files(super_resolution) {
        let path = project_root.join(relative);
        if !path.is_file() {
            return Err(Error::invalid(format!(
                "Missing DLSSG resource: {}",
                path.display()
            )));
        }
    }
    Ok(())
}

/// 其他代理名位置的扫描结果。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ProxyScan {
    /// 指向本项目、但当前未选中的旧链接：必须先恢复，不能直接部署。
    pub stale: Vec<PathBuf>,
    /// 非本项目的普通文件（mod 注入器等）：只记录，共存加载。
    pub foreign: Vec<PathBuf>,
}

/// 扫描除所选代理之外的其他 5 个代理名位置。
pub fn scan_other_proxies(deployment: &Deployment<'_>, ops: &dyn SymlinkOps) -> Result<ProxyScan> {
    let mut scan = ProxyScan::default();
    let project_prefix = project_prefix(deployment.project_root)?;
    for name in PROXY_NAMES {
        if name == deployment.proxy.name() {
            continue;
        }
        let path = deployment.render_dir.join(name);
        if !exists_as_link_or_file(ops, &path)? {
            continue;
        }
        let info = ops.inspect(&path)?;
        let points_into_project = match &info {
            Some(link) => {
                let target =
                    crate::path::PathContext::with_working_directory(deployment.render_dir)
                        .full_path(&link.target.to_string_lossy())?;
                let target = target.trim_end_matches('\\').to_lowercase();
                info_kind_matches(link, &target, &project_prefix)
            }
            None => false,
        };
        if points_into_project {
            scan.stale.push(path);
        } else {
            scan.foreign.push(path);
        }
    }
    Ok(scan)
}

fn info_kind_matches(link: &crate::ops::LinkInfo, target: &str, project_prefix: &str) -> bool {
    link.kind == crate::ops::LinkKind::SymbolicLink && target.starts_with(project_prefix)
}

/// 部署前检查核心资源、代理、资源根及六个资源位置。
///
/// 对应 `Assert-DlssgDeployment`（`LauncherResources.ps1:84-122`）。
pub fn assert_deployment(
    deployment: &Deployment<'_>,
    super_resolution: bool,
    ops: &dyn SymlinkOps,
) -> Result<ProxyScan> {
    assert_required_files(deployment.project_root, super_resolution)?;

    let scan = scan_other_proxies(deployment, ops)?;
    if let Some(path) = scan.stale.first() {
        return Err(Error::invalid(format!(
            "Stale deployment link must be restored first: {}",
            path.display()
        )));
    }

    check_proxy_link(deployment, ops)?;
    check_resource_root(deployment, ops)?;
    for spec in deployment.resource_specs() {
        check_resource_slot(&spec, ops)?;
    }
    // 可选源缺失时也不能放过游戏侧旧链接，否则恢复必定报残留。
    for name in OPTIONAL_DIRS {
        let path = deployment.resource_root().join(name);
        if !deployment
            .project_root
            .join("dlssg_sm86")
            .join(name)
            .is_dir()
            && exists_as_link_or_file(ops, &path)?
        {
            return Err(Error::invalid(format!(
                "Resource path conflict (preserved): {}",
                path.display()
            )));
        }
    }
    Ok(scan)
}

fn check_resource_root(deployment: &Deployment<'_>, ops: &dyn SymlinkOps) -> Result<()> {
    let root = deployment.resource_root();
    crate::journal_store::assert_ordinary_parents(&root)?;
    let ordinary = match std::fs::symlink_metadata(&root) {
        Ok(meta) => meta.is_dir() && !crate::journal_store::is_reparse(&meta),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(e) => return Err(Error::io(&root, e)),
    };
    if !ordinary || ops.inspect(&root)?.is_some() {
        return Err(Error::invalid(format!(
            "Resource root must be an ordinary directory: {}",
            root.display()
        )));
    }
    Ok(())
}

fn check_resource_slot(spec: &LinkSpec, ops: &dyn SymlinkOps) -> Result<bool> {
    if !exists_as_link_or_file(ops, &spec.path)? {
        return Ok(false);
    }
    if let Some(link) = ops.inspect(&spec.path)?
        && link.kind == crate::ops::LinkKind::SymbolicLink
        && link.target_is_dir == spec.target_is_dir
        && link.target.is_absolute()
        && same_path(&link.target, &spec.target)?
    {
        return Ok(true);
    }
    Err(Error::invalid(format!(
        "Resource path conflict (preserved): {}",
        spec.path.display()
    )))
}

/// 一次资源安装的结果。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct InstallOutcome {
    pub created: Vec<LinkSpec>,
    pub reused: Vec<LinkSpec>,
    pub directory_created: Option<PathBuf>,
}

/// 部署 6 个资源目录链接，把每一步写进记录。
///
/// 对应 `Install-DlssgResources`（`LauncherResources.ps1:124-144`）：
/// 已存在的正确链接按"复用"登记，不重复创建；资源根不存在时先建目录并记为 `directory`。
pub fn install_resources(
    session: &mut DeploymentSession<'_>,
    ops: &dyn SymlinkOps,
    deployment: &Deployment<'_>,
    dry_run: bool,
) -> Result<InstallOutcome> {
    let mut outcome = InstallOutcome::default();
    for spec in deployment.resource_specs() {
        check_resource_root(deployment, ops)?;
        if check_resource_slot(&spec, ops)? {
            if !dry_run {
                register_reused_link(session, &spec)?;
            }
            outcome.reused.push(spec);
            continue;
        }
        if dry_run {
            outcome.created.push(spec);
            continue;
        }
        if !path_exists(&deployment.resource_root())
            && ops.inspect(&deployment.resource_root())?.is_none()
        {
            let index = session.start_intent(Operation::new(
                OperationKind::Directory,
                path_text(&deployment.resource_root())?,
                OperationState::Intent,
            ))?;
            let root_path = deployment.resource_root();
            std::fs::create_dir(&root_path).map_err(|error| Error::io(&root_path, error))?;
            session.complete_operation(index)?;
            outcome.directory_created = Some(deployment.resource_root());
        }
        let index = start_link(session, &spec)?;
        ops.create(&spec.path, &spec.target, spec.target_is_dir)?;
        session.complete_operation(index)?;
        outcome.created.push(spec);
    }
    Ok(outcome)
}

/// 部署代理链接（`<渲染目录>\<代理名>` → 项目里的代理文件）。
///
/// 对应 `Select-DlssgProxy` 之后的 `Ensure-Link`：已存在且指向同一目标就复用，
/// 否则记一条 `link` 操作再建链接。
pub fn install_proxy_link(
    session: &mut DeploymentSession<'_>,
    ops: &dyn SymlinkOps,
    deployment: &Deployment<'_>,
    dry_run: bool,
) -> Result<LinkOutcome> {
    let spec = deployment.proxy_spec();
    let outcome = check_proxy_link(deployment, ops)?;
    if dry_run {
        return Ok(outcome);
    }
    if outcome == LinkOutcome::Reused {
        register_reused_link(session, &spec)?;
    } else {
        let index = start_link(session, &spec)?;
        ops.create(&spec.path, &spec.target, false)?;
        session.complete_operation(index)?;
    }
    Ok(outcome)
}

/// 检查选定代理位置，可在尚未写入部署记录时调用。
pub fn check_proxy_link(deployment: &Deployment<'_>, ops: &dyn SymlinkOps) -> Result<LinkOutcome> {
    let spec = deployment.proxy_spec();
    if let Some(info) = ops.inspect(&spec.path)? {
        let matches = info.kind == crate::ops::LinkKind::SymbolicLink
            && !info.target_is_dir
            && info.target.is_absolute()
            && same_path(&info.target, &spec.target)?;
        if !matches {
            return Err(Error::invalid(format!(
                "代理位置已被占用且不是本次的链接：{}",
                spec.path.display()
            )));
        }
        return Ok(LinkOutcome::Reused);
    }
    if std::fs::symlink_metadata(&spec.path).is_ok() {
        return Err(Error::invalid(format!(
            "代理位置已有普通文件（第三方代理），不做覆盖：{}\n\
             这个文件属于别的注入器/模组加载器，本程序既不改也不删它。\n\
             可以到「帧生成」里换一个没被占用的代理再启动：{}",
            spec.path.display(),
            free_proxy_hint(spec.path.parent())
        )));
    }
    Ok(LinkOutcome::Created)
}

/// 代理链接的部署结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkOutcome {
    Created,
    Reused,
}

/// 群里还有哪些代理位置是空的（给"被占用"的报错用一句话）。
///
/// 只看文件是否存在：存在就是被占（可能是别人的普通文件，也可能是别的代理名被占），
/// 不动它们，也不做自动轮换——换哪个由用户在「帧生成」里选。
fn free_proxy_hint(directory: Option<&Path>) -> String {
    let Some(directory) = directory else {
        return "（无法确定渲染目录）".to_owned();
    };
    let free: Vec<&str> = PROXY_NAMES
        .iter()
        .copied()
        .filter(|name| !directory.join(name).exists())
        .collect();
    if free.is_empty() {
        "这个目录里 6 个代理名都被占了，需要先手动清理其中一个。".to_owned()
    } else {
        free.join("、")
    }
}

/// 拆除资源链接：只删链接本身，资源根只在空时删除。
///
/// 对应 `Undo-DlssgResources`（`LauncherResources.ps1:146-165`）。
pub fn undo_resources(ops: &dyn SymlinkOps, deployment: &Deployment<'_>) -> Result<UndoOutcome> {
    let mut outcome = UndoOutcome::default();
    for spec in deployment.resource_specs() {
        if !exists_as_link_or_file(ops, &spec.path)? {
            continue;
        }
        let is_ours = match ops.inspect(&spec.path)? {
            Some(link) => {
                link.kind == crate::ops::LinkKind::SymbolicLink
                    && same_path(&link.target, &spec.target)?
            }
            None => false,
        };
        if !is_ours {
            outcome.preserved.push(spec.path);
            continue;
        }
        ops.remove(&spec.path)?;
        outcome.removed.push(spec.path);
    }
    let root = deployment.resource_root();
    if root.is_dir() && is_directory_empty(&root)? {
        std::fs::remove_dir(&root).map_err(|error| Error::io(&root, error))?;
        outcome.root_removed = true;
    }
    Ok(outcome)
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct UndoOutcome {
    pub removed: Vec<PathBuf>,
    pub preserved: Vec<PathBuf>,
    pub root_removed: bool,
}

fn start_link(session: &mut DeploymentSession<'_>, spec: &LinkSpec) -> Result<usize> {
    session.start_intent(
        Operation::new(
            OperationKind::Link,
            path_text(&spec.path)?,
            OperationState::Intent,
        )
        .with_target(path_text(&spec.target)?),
    )
}

fn register_reused_link(session: &mut DeploymentSession<'_>, spec: &LinkSpec) -> Result<()> {
    let path = path_text(&spec.path)?;
    let already = session.journal().operations.iter().any(|operation| {
        operation.kind == OperationKind::Link && same_text(&operation.path, &path)
    });
    if already {
        return Ok(());
    }
    let index = start_link(session, spec)?;
    session.complete_operation(index)
}

fn path_text(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::invalid(format!("路径不是合法 UTF-8：{}", path.display())))
}

fn same_text(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
}

fn same_path(left: &Path, right: &Path) -> Result<bool> {
    let context = crate::path::PathContext::current()?;
    Ok(context.normalize(&left.to_string_lossy())?
        == context.normalize(&right.to_string_lossy())?)
}

fn project_prefix(project_root: &Path) -> Result<String> {
    let context = crate::path::PathContext::current()?;
    let normalized = context.normalize(&project_root.to_string_lossy())?;
    Ok(format!("{normalized}\\"))
}

/// 恢复收尾检查：本启动器部署的东西不能留在游戏目录里（日志除外）。
///
/// 对应 `Assert-DeploymentResourcesRemoved`（`DeploymentJournal.ps1:369-379`）：
/// - 7 条链接（代理 + 6 个资源目录）都不能存在
/// - 非 DLSSG 模式下 `Engine.ini` 的运行时副本与备份也不能存在
/// - `_storage_\<proxy>` 若仍在，哈希不能再等于项目代理（等于就说明是我们的残留）
///
/// 现有实现把这一步放在删除记录**之前**；core 的 `restore` 没有部署上下文，
/// 因此由调用方在删除记录前调用本函数（见 PARITY-REPORT 的 D-9）。
pub fn assert_resources_removed(
    deployment: &Deployment<'_>,
    engine_runtime: Option<&Path>,
    engine_backup: Option<&Path>,
    ops: &dyn SymlinkOps,
) -> Result<()> {
    let resource_root = deployment.resource_root();
    let paths = [
        deployment.proxy_path(),
        deployment.render_dir.join("dlssg_sm86.ini"),
    ]
    .into_iter()
    .chain(RESOURCE_DIRS.iter().map(|name| resource_root.join(name)));
    for path in paths {
        if exists_as_link_or_file(ops, &path)? {
            return Err(Error::invalid(format!(
                "Deployment residue preserved; recovery incomplete: {}",
                path.display()
            )));
        }
    }
    for path in [engine_runtime, engine_backup].into_iter().flatten() {
        if exists_as_link_or_file(ops, path)? {
            return Err(Error::invalid(format!(
                "Deployment residue preserved; recovery incomplete: {}",
                path.display()
            )));
        }
    }
    if let StorageClaim::Owned(_) = claim_storage(deployment)? {
        return Err(Error::invalid(format!(
            "Owned storage DLL remains: {}",
            deployment.storage_dll().display()
        )));
    }
    Ok(())
}

/// 判断路径是否存在（含悬空链接）。
fn path_exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// 链接能力里登记过、或磁盘上真实存在，都算"已存在"。
/// 这样测试可以只用假链接实现，不必真的建链接。
fn exists_as_link_or_file(ops: &dyn SymlinkOps, path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(ops.inspect(path)?.is_some())
        }
        Err(error) => Err(Error::io(path, error)),
    }
}

/// `_storage_\<proxy>` 的归属。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageClaim {
    /// 不存在，无需处理。
    Absent,
    /// 与项目代理哈希一致：属于本启动器的旧副本。
    Owned(String),
    /// 哈希不一致：保留并告警。
    Foreign(String),
}

/// 按哈希认领 `_storage_\<proxy>`（PARITY C6）。
pub fn claim_storage(deployment: &Deployment<'_>) -> Result<StorageClaim> {
    classify_storage(&deployment.storage_dll(), &deployment.proxy_target())
}

/// 不跟随目录联接或文件链接。只用受信资源规格中的代理源来认领旧副本。
pub(crate) fn classify_storage(storage: &Path, proxy: &Path) -> Result<StorageClaim> {
    crate::journal_store::assert_ordinary_parents(storage)?;
    match std::fs::symlink_metadata(storage) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(StorageClaim::Absent),
        Err(e) => return Err(Error::io(storage, e)),
        Ok(meta) if !meta.is_file() || crate::journal_store::is_reparse(&meta) => {
            return Err(Error::invalid(format!(
                "storage 不是普通文件，已保留：{}",
                storage.display()
            )));
        }
        Ok(_) => {}
    }
    let Some(hash) = crate::path::file_hash_or_none(storage)? else {
        return Ok(StorageClaim::Absent);
    };
    let project_hash = crate::path::file_hash_or_none(proxy)?;
    match project_hash {
        Some(project) if project == hash => Ok(StorageClaim::Owned(hash)),
        _ => Ok(StorageClaim::Foreign(hash)),
    }
}

fn is_directory_empty(path: &Path) -> Result<bool> {
    let mut entries = std::fs::read_dir(path).map_err(|error| Error::io(path, error))?;
    Ok(entries.next().is_none())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_indices_follow_the_documented_order() {
        let expected = [
            (1, "version.dll"),
            (2, "winmm.dll"),
            (3, "dbghelp.dll"),
            (4, "dinput8.dll"),
            (5, "dxgi.dll"),
            (6, "d3d12.dll"),
        ];
        for (index, name) in expected {
            let choice = ProxyChoice::from_index(&index.to_string()).expect("编号");
            assert_eq!(choice.name(), name);
            assert_eq!(choice.number(), index);
        }
        assert_eq!(ProxyChoice::default_choice().name(), "version.dll");
        assert_eq!(
            ProxyChoice::from_index("1").expect("1").relative(),
            PathBuf::from("version.dll")
        );
        assert_eq!(
            ProxyChoice::from_index("2").expect("2").relative(),
            PathBuf::from("alternatives\\winmm.dll")
        );
        assert!(ProxyChoice::from_index("0").is_err());
        assert!(ProxyChoice::from_index("7").is_err());
        assert!(ProxyChoice::from_index("version.dll").is_err());
        assert!(ProxyChoice::from_name("nope.dll").is_err());
        assert_eq!(
            ProxyChoice::from_name("DXGI.DLL")
                .expect("大小写不敏感")
                .name(),
            "dxgi.dll"
        );
    }

    #[test]
    fn required_files_depend_on_super_resolution() {
        assert_eq!(required_files(false).len(), 5);
        assert_eq!(required_files(true).len(), 7);
        assert!(
            !required_files(false)
                .iter()
                .any(|item| item.contains("sr\\"))
        );
    }

    #[test]
    fn specs_put_the_proxy_first_and_skip_missing_optional_directories() {
        let deployment = Deployment::new(
            Path::new(r"D:\launcher"),
            Path::new(r"D:\game"),
            ProxyChoice::from_index("2").expect("2"),
        );
        let specs = deployment.all_specs();
        // `D:\launcher\dlssg_sm86\sr` 在测试机上不存在 → 只下发 4 个核心目录
        assert_eq!(specs.len(), 5, "{specs:?}");
        assert_eq!(specs[0].path, PathBuf::from(r"D:\game\winmm.dll"));
        assert_eq!(
            specs[0].target,
            PathBuf::from(r"D:\launcher\alternatives\winmm.dll")
        );
        assert!(!specs[0].target_is_dir);
        let directories: Vec<String> = specs[1..]
            .iter()
            .map(|spec| {
                spec.path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(directories, vec!["runtime", "backend", "kernels", "xefg"]);
        assert!(specs[1..].iter().all(|spec| spec.target_is_dir));
    }

    #[test]
    fn optional_directory_is_included_once_it_exists() {
        // 用临时目录造一个真的 `dlssg_sm86\sr`：轻量版没有它，全量版有，两边都要正确。
        let root = std::env::temp_dir().join(format!("dlssg-sr-spec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(r"dlssg_sm86\sr")).expect("sr");
        let deployment =
            Deployment::new(&root, Path::new(r"D:\game"), ProxyChoice::default_choice());
        let names: Vec<String> = deployment
            .resource_specs()
            .iter()
            .map(|spec| {
                spec.path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names, vec!["runtime", "backend", "kernels", "xefg", "sr"]);
        assert_eq!(
            deployment.storage_dll(),
            PathBuf::from(r"D:\game\_storage_\version.dll")
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
