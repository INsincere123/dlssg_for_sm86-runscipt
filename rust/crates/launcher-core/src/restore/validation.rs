//! 在更新 Phase、导入复用链接或执行任何恢复操作前，一次性验证整份记录。
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::same_path;
use crate::error::{Error, Result};
use crate::journal::{Journal, Operation, OperationKind as Kind, OperationState, valid_hash};
use crate::journal_store::{assert_ordinary_parents, checked_path};
use crate::resources::ProxyChoice;

fn check_config(j: &Journal, state: &Path, temp: &Path) -> Result<()> {
    if j.is_dlssg_only() && (!j.engine.is_empty() || !j.runtime.is_empty() || !j.backup.is_empty())
    {
        return Err(Error::invalid("仅 DLSSG 记录不能包含画面配置路径。"));
    }
    // 旧 Rust 记录即使没有配置目录也会填写未使用的 Runtime / Backup。
    if j.engine.is_empty() {
        if j.operations
            .iter()
            .any(|op| matches!(op.kind, Kind::EngineLink | Kind::Runtime | Kind::Backup))
        {
            return Err(Error::invalid("无配置路径的记录包含画面配置操作。"));
        }
        return Ok(());
    }
    if j.original_existed != j.original_hash.is_some()
        || j.original_hash
            .as_deref()
            .is_some_and(|hash| !valid_hash(hash))
    {
        return Err(Error::invalid("原件存在标记和哈希不一致。"));
    }
    let has = |kind| j.operations.iter().any(|op| op.kind == kind);
    if has(Kind::EngineLink) && (!has(Kind::Runtime) || (j.original_existed && !has(Kind::Backup)))
    {
        return Err(Error::invalid("配置链接记录缺少运行时副本或原件备份操作。"));
    }
    let engine = checked_path(&j.engine)?;
    let runtime = checked_path(&j.runtime)?;
    let backup = checked_path(&j.backup)?;
    if !engine
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("Engine.ini"))
    {
        return Err(Error::invalid("原配置路径必须指向 Engine.ini。"));
    }
    let stem = format!("dlssg_sm86-{}-{}", j.game_id, j.script_pid);
    let runtime_name = format!("{stem}-engine.ini");
    let temporary = same_path(runtime, &temp.join(&runtime_name))?;
    let rust = (temporary || same_path(runtime, &state.join(&runtime_name))?)
        && (same_path(
            backup,
            &engine.with_file_name(format!("Engine.ini.{stem}.bak")),
        )? || (temporary && same_path(backup, &temp.join(format!("{stem}.bak.ini")))?));
    let key = match j.game_id.as_str() {
        "wuthering" => "wuwaconfig",
        "nte" => "nteconfig",
        id => id,
    };
    let legacy = same_path(
        runtime,
        &engine.with_file_name(format!("Engine.{key}-runtime.ini")),
    )? && same_path(
        backup,
        &engine.with_file_name(format!("Engine.ini.before-{key}-link")),
    )?;
    if !rust && !legacy {
        return Err(Error::invalid(
            "运行时副本或备份路径不符合部署规则，已保留记录。",
        ));
    }
    for path in [engine, runtime, backup] {
        assert_ordinary_parents(path)?;
    }
    Ok(())
}

/// 链接规格由调用方按原部署的代理、负载根与渲染目录构造，不从待删除的操作列表照抄。
pub fn validate_recovery(j: &Journal, record: &Path, allowed: &[(PathBuf, PathBuf)]) -> Result<()> {
    checked_backup_intent(j, record, allowed).map(|_| ())
}

/// 早期 Rust 先记 backup 路径，再分别写目标和哈希。只接受最后一条尚未移动原件的
/// intent。先按补齐后的字段验证整份记录，再以真实原件与空闲备份位置确认没有发生移动。
pub(super) fn checked_backup_intent(
    j: &Journal,
    record: &Path,
    allowed: &[(PathBuf, PathBuf)],
) -> Result<Option<Operation>> {
    let Some(op) = j.operations.last().filter(|op| {
        op.kind == Kind::Backup && op.state == OperationState::Intent && op.hash.is_empty()
    }) else {
        validate_complete(j, record, allowed)?;
        return Ok(None);
    };
    let mut candidate = j.clone();
    let mut backup = op.clone();
    if backup.target.is_empty() {
        backup.target.clone_from(&j.backup);
    }
    backup.hash = j.original_hash.clone().unwrap_or_default();
    *candidate.operations.last_mut().unwrap() = backup.clone();
    validate_complete(&candidate, record, allowed)?;
    if j.operations.iter().any(|op| op.kind == Kind::EngineLink)
        || !matches!(std::fs::symlink_metadata(&backup.target),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
        || !super::is_ordinary_file_with_hash(Path::new(&backup.path), &backup.hash)?
    {
        return Err(Error::invalid(
            "旧备份记录不完整，无法确认原件仍在原位，已保留现场。",
        ));
    }
    Ok(Some(backup))
}

fn validate_complete(j: &Journal, record: &Path, allowed: &[(PathBuf, PathBuf)]) -> Result<()> {
    j.validate()?;
    let render = checked_path(&j.render)?;
    let proxy = ProxyChoice::recorded(j.proxy_name.as_deref())?;
    let state = record
        .parent()
        .ok_or_else(|| Error::invalid("缺少记录目录。"))?;
    let temp = std::env::temp_dir();
    check_config(j, state, &temp)?;
    let diagnostic = j.operations.iter().find(|op| op.kind == Kind::Diagnostic);
    let valid_link = |path: &Path, target: &Path| -> Result<bool> {
        if same_path(path, &render.join("dlssg_sm86.ini"))? {
            return match diagnostic {
                Some(op) => same_path(target, checked_path(&op.path)?),
                None => Ok(false),
            };
        }
        for (expected, source) in allowed {
            if same_path(path, expected)? && same_path(target, source)? {
                return Ok(true);
            }
        }
        Ok(false)
    };
    let mut reused = HashSet::new();
    for link in &j.reused {
        let path = checked_path(&link.path)?;
        if !valid_link(path, checked_path(&link.target)?)?
            || !reused.insert(crate::path::normalize(&link.path)?)
        {
            return Err(Error::invalid(format!(
                "Unexpected reused link: {}",
                link.path
            )));
        }
        assert_ordinary_parents(path)?;
    }
    let mut seen = HashSet::new();
    for op in &j.operations {
        let path = checked_path(&op.path)?;
        op.validate_fields()?;
        if !seen.insert((op.kind.as_str(), crate::path::normalize(&op.path)?)) {
            return Err(Error::invalid(format!(
                "重复操作或操作字段无效：{} {}",
                op.kind.as_str(),
                op.path
            )));
        }
        let valid = match op.kind {
            Kind::Runtime => same_path(path, Path::new(&j.runtime))?,
            Kind::Backup => {
                same_path(path, Path::new(&j.engine))?
                    && same_path(checked_path(&op.target)?, Path::new(&j.backup))?
                    && j.original_existed
                    && j.original_hash
                        .as_ref()
                        .is_some_and(|hash| hash.eq_ignore_ascii_case(&op.hash))
            }
            Kind::EngineLink => {
                same_path(path, Path::new(&j.engine))?
                    && same_path(checked_path(&op.target)?, Path::new(&j.runtime))?
            }
            Kind::Storage => same_path(path, &render.join("_storage_").join(proxy.name()))?,
            Kind::Directory => same_path(path, &render.join("dlssg_sm86"))?,
            Kind::Link => valid_link(path, checked_path(&op.target)?)?,
            Kind::Diagnostic => {
                let name = format!("dlssg_sm86-{}-{}.ini", j.game_id, j.script_pid);
                // PS 可认领上次中断的诊断文件，原始 PID 可能不同。
                let legacy = j.processes.is_none()
                    && path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .and_then(|n| n.strip_prefix(&format!("dlssg_sm86-{}-", j.game_id)))
                        .and_then(|n| n.strip_suffix(".ini"))
                        .is_some_and(|pid| {
                            !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit())
                        })
                    && path
                        .parent()
                        .is_some_and(|parent| same_path(parent, &temp).unwrap_or(false));
                legacy || same_path(path, &temp.join(&name))? || same_path(path, &state.join(name))?
            }
        };
        if !valid {
            return Err(Error::invalid(format!(
                "恢复操作与记录不符：{} {}",
                op.kind.as_str(),
                op.path
            )));
        }
        assert_ordinary_parents(path)?;
    }
    Ok(())
}
