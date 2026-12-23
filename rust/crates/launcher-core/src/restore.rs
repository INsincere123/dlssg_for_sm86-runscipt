//! 恢复（Phase 1 步 10–11）。
//!
//! 对照 `Restore-RecordedDeployment`（`DeploymentJournal.ps1:393-498`）与 PARITY C3–C5、C13：
//! - 顺序：`engineLink → backup → runtime → storage → link → diagnostic → directory`，同类逆序
//! - 依赖未完成时**保留依赖文件**（engineLink → backup/runtime；backup → runtime；link → diagnostic）
//! - 单步冲突只记录并继续，最后报 `Recovery incomplete; journal retained: ...`
//! - `Engine.ini` 被游戏替换成普通文件时先归档到 `recovered/<Session>-Engine.ini`
//! - 三种模式：`engine_only`（只碰画面配置）、`preview`（只列计划）、`automatic`（只查游戏进程）
//!
//! 进程检查由调用方注入，core 不猜进程名。

use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::journal::{Journal, Operation, OperationKind, OperationState, is_valid_session};
use crate::journal_store::DeploymentSession;
use crate::ops::{LinkKind, SymlinkOps};

mod validation;
pub use validation::validate_recovery;

/// 恢复开关，对应 PowerShell 的三个 switch。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RestoreOptions {
    /// 只恢复画面配置相关操作（backup/runtime/engineLink）。
    pub engine_only: bool,
    /// 只列计划，不动磁盘、不写记录。
    pub preview: bool,
    /// 正常退出触发的自动恢复：只要求游戏已退出。
    pub automatic: bool,
}

/// 一次恢复的结果。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RestoreOutcome {
    pub restored: Vec<PathBuf>,
    pub archived: Vec<(PathBuf, PathBuf)>,
    pub conflicts: Vec<String>,
    pub warnings: Vec<String>,
    pub plan: Vec<String>,
}

impl RestoreOutcome {
    pub fn is_complete(&self) -> bool {
        self.conflicts.is_empty()
    }
}

/// 进程检查：`automatic` 表示正常退出的自动恢复（宽松），否则要求游戏与启动器都已退出。
pub type ProcessGate<'a> = dyn Fn(bool) -> Result<()> + 'a;

/// 恢复记录里的部署操作。调用方在持锁状态下完成残留检查后调用 `finish` 删除记录。
///
/// `allowed_links` 用于校验旧记录里的 `Reused` 链接（PS 的 `Assert-DeploymentLinkSpec`）：
/// 代理和资源链接必须命中规格，诊断链接必须匹配已校验的诊断副本。恢复包括 `Reused` 导入。
pub fn restore(
    session: &mut DeploymentSession<'_>,
    ops: &dyn SymlinkOps,
    options: &RestoreOptions,
    ensure_stopped: &ProcessGate<'_>,
    allowed_links: &[(PathBuf, PathBuf)],
) -> Result<RestoreOutcome> {
    restore_with_gate(session, ops, options, ensure_stopped, allowed_links)
}

/// 允许引擎在恢复前的最后一次进程检查中接续监控并更新会话结果。
pub fn restore_with_gate(
    session: &mut DeploymentSession<'_>,
    ops: &dyn SymlinkOps,
    options: &RestoreOptions,
    ensure_stopped: impl FnOnce(bool) -> Result<()>,
    allowed_links: &[(PathBuf, PathBuf)],
) -> Result<RestoreOutcome> {
    if options.preview {
        return preview_recovery(
            session.journal(),
            session.path(),
            allowed_links,
            options.engine_only,
        );
    }
    let backup =
        validation::checked_backup_intent(session.journal(), session.path(), allowed_links)?;
    ensure_stopped(options.automatic)?;
    let mut outcome = RestoreOutcome::default();
    let extra = if options.engine_only {
        Vec::new()
    } else {
        additional_operations(session.journal(), allowed_links, &mut outcome)?
    };
    session.begin_recovery(backup)?;
    for op in extra {
        let index = session.start_intent(op)?;
        session.complete_operation(index)?;
    }
    for index in pending_indices(session.journal(), options.engine_only) {
        let operation = session.journal().operations[index].clone();
        match restore_one(session, ops, index, &operation) {
            Ok(action) => {
                match action {
                    Action::Restored => outcome.restored.push(PathBuf::from(&operation.path)),
                    Action::Archived(saved) => {
                        outcome
                            .archived
                            .push((PathBuf::from(&operation.path), saved.clone()));
                        outcome.restored.push(PathBuf::from(&operation.path));
                    }
                    Action::AlreadyGone => {}
                }
                session.mark_restored(index)?;
            }
            Err(conflict) => outcome.conflicts.push(conflict.to_string()),
        }
    }

    if !outcome.conflicts.is_empty() {
        return Err(Error::invalid(format!(
            "Recovery incomplete; journal retained: {}",
            outcome.conflicts.join("; ")
        )));
    }
    Ok(outcome)
}

enum Action {
    Restored,
    Archived(PathBuf),
    AlreadyGone,
}

fn restore_one(
    session: &mut DeploymentSession<'_>,
    ops: &dyn SymlinkOps,
    index: usize,
    operation: &Operation,
) -> Result<Action> {
    check_dependencies(session, index, operation)?;
    let session_id = session.journal().session.clone();
    match operation.kind {
        OperationKind::EngineLink => restore_engine_link(session, ops, operation, &session_id),
        OperationKind::Backup => restore_backup(ops, operation),
        OperationKind::Runtime => remove_temporary(operation, true),
        OperationKind::Storage => {
            crate::journal_store::assert_ordinary_parents(Path::new(&operation.path))?;
            remove_temporary(operation, false)
        }
        OperationKind::Diagnostic => remove_temporary(operation, false),
        OperationKind::Link => remove_link(ops, operation),
        OperationKind::Directory => remove_directory(operation),
    }
}

/// 依赖未完成时保留依赖文件（PARITY C4）。
fn check_dependencies(
    session: &DeploymentSession<'_>,
    index: usize,
    operation: &Operation,
) -> Result<()> {
    let pending = |kind: OperationKind, skip: usize| -> Vec<usize> {
        session
            .journal()
            .operations
            .iter()
            .enumerate()
            .filter(|(position, candidate)| {
                *position != skip
                    && candidate.kind == kind
                    && candidate.state != OperationState::Restored
            })
            .map(|(position, _)| position)
            .collect()
    };

    if matches!(
        operation.kind,
        OperationKind::Backup | OperationKind::Runtime
    ) && !pending(OperationKind::EngineLink, index).is_empty()
    {
        return Err(Error::invalid(
            "Engine link unresolved; dependent files preserved.",
        ));
    }
    if operation.kind == OperationKind::Runtime && !pending(OperationKind::Backup, index).is_empty()
    {
        return Err(Error::invalid("Backup unresolved; runtime preserved."));
    }
    if operation.kind == OperationKind::Diagnostic {
        let target = normalized(&operation.path)?;
        let blocking =
            session
                .journal()
                .operations
                .iter()
                .enumerate()
                .any(|(position, candidate)| {
                    position != index
                        && candidate.kind == OperationKind::Link
                        && candidate.state != OperationState::Restored
                        && normalized(&candidate.target)
                            .map(|value| value == target)
                            .unwrap_or(false)
                });
        if blocking {
            return Err(Error::invalid(
                "Diagnostic link unresolved; target preserved.",
            ));
        }
    }
    Ok(())
}

fn restore_engine_link(
    session: &DeploymentSession<'_>,
    ops: &dyn SymlinkOps,
    operation: &Operation,
    session_id: &str,
) -> Result<Action> {
    let backup = session
        .journal()
        .operations
        .iter()
        .find(|candidate| candidate.kind == OperationKind::Backup)
        .cloned();

    let path = Path::new(&operation.path);
    if let Some(backup) = &backup {
        let backup_intact = is_ordinary_file_with_hash(Path::new(&backup.target), &backup.hash)?;
        if !backup_intact && exists(path) {
            return Err(Error::invalid(
                "Backup missing/changed; Engine.ini preserved.",
            ));
        }
    }

    // 游戏可能把只读软链接替换成普通文件：先归档，再恢复原件。
    if exists(path) {
        let metadata = std::fs::symlink_metadata(path).map_err(|error| Error::io(path, error))?;
        if operation.state == OperationState::Done
            && !metadata.is_dir()
            && !crate::journal_store::is_reparse(&metadata)
        {
            if !is_valid_session(session_id) {
                return Err(Error::invalid("Invalid recovery session."));
            }
            let recovered_directory = session
                .path()
                .parent()
                .expect("记录一定有父目录")
                .join("recovered");
            let saved = recovered_directory.join(format!("{session_id}-Engine.ini"));
            if exists(&saved) {
                return Err(Error::invalid(format!(
                    "Replacement backup already exists; both files preserved: {}",
                    saved.display()
                )));
            }
            crate::journal_store::assert_ordinary_parents(&saved)?;
            std::fs::create_dir_all(&recovered_directory)
                .map_err(|error| Error::io(&recovered_directory, error))?;
            move_file(ops, path, &saved)?;
            return Ok(Action::Archived(saved));
        }
    }

    let info = ops.inspect(path)?;
    if !exists(path) && info.is_none() {
        return Ok(Action::AlreadyGone);
    }
    match info {
        Some(link)
            if link.kind == LinkKind::SymbolicLink
                && !link.target_is_dir
                && link.target.is_absolute()
                && same_path(&link.target, Path::new(&operation.target))? =>
        {
            ops.remove(path)?;
            Ok(Action::Restored)
        }
        _ => Err(Error::invalid(format!(
            "Link changed; preserved: {}",
            operation.path
        ))),
    }
}

fn restore_backup(ops: &dyn SymlinkOps, operation: &Operation) -> Result<Action> {
    let backup = Path::new(&operation.target);
    let original = Path::new(&operation.path);
    if exists(backup) {
        if !is_ordinary_file_with_hash(backup, &operation.hash)? {
            return Err(Error::invalid(format!(
                "Backup changed; preserved: {}",
                operation.target
            )));
        }
        if exists(original) {
            let intact = is_ordinary_file_with_hash(original, &operation.hash)?;
            return if intact {
                Err(Error::invalid(format!(
                    "Both original and backup exist; preserved: {}",
                    operation.path
                )))
            } else {
                Err(Error::invalid(format!(
                    "Original path occupied: {}",
                    operation.path
                )))
            };
        }
        move_file(ops, backup, original)?;
        return Ok(Action::Restored);
    }
    if is_ordinary_file_with_hash(original, &operation.hash)? {
        Ok(Action::AlreadyGone)
    } else {
        Err(Error::invalid(format!(
            "Original/backup missing or changed: {}",
            operation.path
        )))
    }
}

/// `runtime` 允许游戏改写内容，因此不校验哈希；`diagnostic`/`storage` 必须哈希一致。
fn remove_temporary(operation: &Operation, allow_rewrite: bool) -> Result<Action> {
    let path = Path::new(&operation.path);
    if !exists(path) {
        return Ok(Action::AlreadyGone);
    }
    let metadata = std::fs::symlink_metadata(path).map_err(|error| Error::io(path, error))?;
    if metadata.is_dir() || crate::journal_store::is_reparse(&metadata) {
        return Err(Error::invalid(format!(
            "Temporary file replaced; preserved: {}",
            operation.path
        )));
    }
    if !allow_rewrite && !is_ordinary_file_with_hash(path, &operation.hash)? {
        return Err(Error::invalid(format!(
            "File hash changed; preserved: {}",
            operation.path
        )));
    }
    // 运行时副本是只读的：现有实现用 `Remove-Item -Force`，这里先清属性再删。
    crate::engine_config::clear_readonly(path)?;
    std::fs::remove_file(path).map_err(|error| Error::io(path, error))?;
    Ok(Action::Restored)
}

fn remove_link(ops: &dyn SymlinkOps, operation: &Operation) -> Result<Action> {
    let path = Path::new(&operation.path);
    let info = ops.inspect(path)?;
    if !exists(path) && info.is_none() {
        return Ok(Action::AlreadyGone);
    }
    match info {
        Some(link)
            if link.kind == LinkKind::SymbolicLink
                && link.target.is_absolute()
                && same_path(&link.target, Path::new(&operation.target))? =>
        {
            ops.remove(path)?;
            Ok(Action::Restored)
        }
        _ => Err(Error::invalid(format!(
            "Link changed; preserved: {}",
            operation.path
        ))),
    }
}

fn remove_directory(operation: &Operation) -> Result<Action> {
    let path = Path::new(&operation.path);
    if !exists(path) {
        return Ok(Action::AlreadyGone);
    }
    let metadata = std::fs::symlink_metadata(path).map_err(|error| Error::io(path, error))?;
    if !metadata.is_dir() || crate::journal_store::is_reparse(&metadata) {
        return Err(Error::invalid(format!(
            "Resource directory changed; preserved: {}",
            operation.path
        )));
    }
    // 只删空目录：游戏日志等无关内容必须保留，绝不递归删除。
    let mut entries = std::fs::read_dir(path).map_err(|error| Error::io(path, error))?;
    if entries.next().is_none() {
        std::fs::remove_dir(path).map_err(|error| Error::io(path, error))?;
    }
    Ok(Action::Restored)
}

fn pending_indices(journal: &Journal, engine_only: bool) -> Vec<usize> {
    let mut indices = journal.restore_order_indices();
    indices.retain(|&index| {
        let op = &journal.operations[index];
        op.state != OperationState::Restored
            && (!engine_only
                || matches!(
                    op.kind,
                    OperationKind::Backup | OperationKind::Runtime | OperationKind::EngineLink
                ))
    });
    indices
}

/// 与实际恢复共用认领规则和顺序。只在内存副本上补齐未登记项。
pub fn preview_recovery(
    journal: &Journal,
    record: &Path,
    allowed: &[(PathBuf, PathBuf)],
    engine_only: bool,
) -> Result<RestoreOutcome> {
    validate_recovery(journal, record, allowed)?;
    let mut preview = journal.clone();
    let mut outcome = RestoreOutcome::default();
    if !engine_only {
        preview
            .operations
            .extend(additional_operations(journal, allowed, &mut outcome)?);
    }
    if !outcome.conflicts.is_empty() {
        return Err(Error::invalid(outcome.conflicts.join("; ")));
    }
    for index in pending_indices(&preview, engine_only) {
        let op = &preview.operations[index];
        outcome
            .plan
            .push(format!("Recovery: {} {}", op.kind.as_str(), op.path));
    }
    Ok(outcome)
}

// 只对尚未登记的副本比对当前代理。已登记的操作始终沿用原路径和原哈希。
fn additional_operations(
    journal: &Journal,
    allowed: &[(PathBuf, PathBuf)],
    outcome: &mut RestoreOutcome,
) -> Result<Vec<Operation>> {
    use crate::resources::{ProxyChoice, StorageClaim, classify_storage};
    let mut extra = Vec::new();
    for link in &journal.reused {
        if !journal.operations.iter().any(|op| {
            op.kind == OperationKind::Link
                && same_path(Path::new(&op.path), Path::new(&link.path)).unwrap_or(false)
        }) {
            extra.push(
                Operation::new(OperationKind::Link, &link.path, OperationState::Intent)
                    .with_target(&link.target),
            );
        }
    }
    if journal
        .operations
        .iter()
        .any(|op| op.kind == OperationKind::Storage)
    {
        return Ok(extra);
    }
    let name = ProxyChoice::recorded(journal.proxy_name.as_deref())?.name();
    let render = Path::new(&journal.render);
    let proxy_path = render.join(name);
    for (path, source) in allowed {
        if !same_path(path, &proxy_path)? {
            continue;
        }
        let storage = render.join("_storage_").join(name);
        match classify_storage(&storage, source) {
            Err(error) => outcome.conflicts.push(error.to_string()),
            Ok(StorageClaim::Owned(hash)) => extra.push(
                Operation::new(
                    OperationKind::Storage,
                    storage.display().to_string(),
                    OperationState::Intent,
                )
                .with_hash(hash),
            ),
            Ok(StorageClaim::Foreign(_)) => outcome
                .warnings
                .push(format!("无法确认归属，已保留：{}", storage.display())),
            Ok(StorageClaim::Absent) => {}
        }
        break;
    }
    Ok(extra)
}

fn exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn is_ordinary_file_with_hash(path: &Path, expected: &str) -> Result<bool> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(_) => return Ok(false),
    };
    if metadata.is_dir() || crate::journal_store::is_reparse(&metadata) {
        return Ok(false);
    }
    Ok(crate::path::file_hash_or_none(path)?
        .is_some_and(|hash| hash.eq_ignore_ascii_case(expected)))
}

fn normalized(path: &str) -> Result<String> {
    crate::path::PathContext::current()?.normalize(path)
}

fn same_path(left: &Path, right: &Path) -> Result<bool> {
    let context = crate::path::PathContext::current()?;
    Ok(context.normalize(&left.to_string_lossy())?
        == context.normalize(&right.to_string_lossy())?)
}

/// 跨盘移动：`rename` 在不同卷上会返回 ERROR_NOT_SAME_DEVICE(17)，
/// 这里退化成"复制 + 删除源"，保证 `.state` 与游戏配置不在同一盘时也能恢复。
fn move_file(ops: &dyn SymlinkOps, from: &Path, to: &Path) -> Result<()> {
    match ops.rename_new(from, to) {
        Ok(()) => Ok(()),
        Err(error) if error.raw_os_error() == Some(17) => {
            // 旧版跨卷备份和替换文件归档也不能覆盖已有文件。
            let mut source = std::fs::File::open(from).map_err(|e| Error::io(from, e))?;
            let mut target = std::fs::File::create_new(to).map_err(|e| Error::io(to, e))?;
            std::io::copy(&mut source, &mut target).map_err(|e| Error::io(to, e))?;
            target.sync_all().map_err(|e| Error::io(to, e))?;
            drop(source);
            std::fs::remove_file(from).map_err(|error| Error::io(from, error))?;
            Ok(())
        }
        Err(error) => Err(Error::io(from, error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_options_are_a_full_restore() {
        let options = RestoreOptions::default();
        assert!(!options.engine_only);
        assert!(!options.preview);
        assert!(!options.automatic);
    }
}
