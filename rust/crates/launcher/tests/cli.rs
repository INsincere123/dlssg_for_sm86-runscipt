//! `DlssgLauncher` 命令行契约（M2/M4/M8）：无控制台、参数校验、退出码、单会话、引擎编排。

use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

// 单会话是机器级互斥：涉及会话锁的用例必须串行。
static SESSION_LOCK: Mutex<()> = Mutex::new(());

/// 等机器级的单会话锁空出来（最多 30 秒）。
///
/// 这把锁不只测试在用：用户开着的启动器窗口、真在跑的游戏会话都会占着它
/// （`Global\DlssgSession`）。占着时引擎会按设计返回 `session-busy`，
/// 用例若直接开跑就会把"别人正在跑游戏"误判成失败（真机 2026-11-23 遇到过）。
fn wait_for_free_session() {
    let deadline = Instant::now() + Duration::from_secs(30);
    while launcher_win::session_active() {
        assert!(
            Instant::now() < deadline,
            "等待单会话锁超时：本机还有引擎或游戏会话在跑，稍后重试"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_DlssgLauncher"))
}

fn scratch(name: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!("dlssg-cli-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("临时目录");
    directory
}

fn run(arguments: &[&str]) -> std::process::ExitStatus {
    Command::new(binary())
        .args(arguments)
        .status()
        .expect("启动 launcher")
}

fn write_file(root: &std::path::Path, relative: &str) {
    let path = root.join(relative.replace('/', "\\"));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("父目录");
    }
    std::fs::write(&path, b"stub").expect("写文件");
}

/// 可规划、可部署的最小环境：资源、配置源、假游戏（含原件）、偏好文件。
fn engine_fixture(name: &str) -> (PathBuf, PathBuf) {
    let root = scratch(name);
    for relative in [
        "配置/fixture/Engine.ini",
        "dlssg_sm86.ini",
        "version.dll",
        "dlssg_sm86/runtime/nvngx_dlssg.dll",
        "dlssg_sm86/backend/sm86_backend.dll",
        "dlssg_sm86/kernels/fg_kernels.dll",
        "dlssg_sm86/xefg/xefg_kernels.dll",
        "dlssg_sm86/sr/sr_kernels.dll",
        "dlssg_sm86/sr/nvngx_dlss.dll",
        "dlssg_sm86/rr/rr_kernels.dll",
        "dlssg_sm86/rr/nvngx_dlssd.dll",
        "dlssg_sm86/version.dll",
    ] {
        write_file(&root, relative);
    }
    let game = root.join("game");
    std::fs::create_dir_all(game.join("Project/Binaries/Win64")).expect("游戏目录");
    std::fs::write(
        game.join("Project/Binaries/Win64/Game-Win64-Shipping.exe"),
        b"MZ",
    )
    .expect("渲染程序");
    let engine = game.join("Project/Saved/Config/Windows/Engine.ini");
    std::fs::create_dir_all(engine.parent().expect("父目录")).expect("配置目录");
    std::fs::write(&engine, b"original=\r\n").expect("游戏原件");

    let preferences = root.join("preferences.json");
    let text = format!(
        "{{\"version\":1,\"games\":[{{\"id\":\"fixture\",\"name\":\"夹具\",\"directory\":\"{0}\",\"config_dir\":\"{0}/Project/Saved/Config/Windows\",\"launch_mode\":\"Direct\",\"engine_host\":\"UE5\",\"quality_tier\":\"Tier2\",\"proxy_index\":1,\"render_executable\":\"Project\\\\Binaries\\\\Win64\\\\Game-Win64-Shipping.exe\"}}]}}",
        game.to_string_lossy().replace('\\', "\\\\")
    );
    std::fs::write(&preferences, text).expect("偏好");
    (root, preferences)
}

fn has_link_privilege(root: &std::path::Path) -> bool {
    let probe = root.join("privilege-probe.dll");
    match std::os::windows::fs::symlink_file(root.join("version.dll"), &probe) {
        Ok(()) => {
            std::fs::remove_file(probe).unwrap();
            true
        }
        Err(e)
            if e.raw_os_error() == Some(1314)
                && std::env::var_os("DLSSG_REQUIRE_SYMLINK_TESTS").is_none() =>
        {
            eprintln!("当前环境无真实链接权限，无法验证成功部署。");
            false
        }
        Err(e) => panic!("无法探测符号链接权限：{e}"),
    }
}

// 普通终端仍执行真实引擎，独立探测确认缺权后才改验部署失败的回滚。
fn verified_permission_rollback(
    root: &std::path::Path,
    report: &std::path::Path,
    status: std::process::ExitStatus,
) -> bool {
    if status.success() || has_link_privilege(root) {
        return false;
    }
    assert_eq!(status.code(), Some(2));
    let text = std::fs::read_to_string(report).unwrap();
    assert!(
        text.contains("部署代理链接失败")
            && text.contains("os error 1314")
            && text.contains("部署已回滚，残留检查通过"),
        "{text}"
    );
    assert_eq!(
        std::fs::read(root.join("game/Project/Saved/Config/Windows/Engine.ini")).unwrap(),
        b"original=\r\n"
    );
    for path in [
        ".state/fixture/active.json",
        "game/Project/Binaries/Win64/version.dll",
        "game/Project/Binaries/Win64/dlssg_sm86.ini",
        "game/Project/Binaries/Win64/dlssg_sm86",
    ] {
        assert_eq!(
            std::fs::symlink_metadata(root.join(path))
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::NotFound
        );
    }
    true
}

fn process_fixture_journal(root: &std::path::Path, render: PathBuf, session: &str) -> PathBuf {
    use launcher_core::journal::{DeploymentProcesses, Journal};
    use launcher_core::journal_store;

    let path = root.join(journal_store::state_relative_path("fixture"));
    let mut journal =
        Journal::from_json(&launcher_core::fixtures::read_text("journal/01-new.json")).unwrap();
    journal.session = session.to_owned();
    journal.render = render.parent().unwrap().display().to_string();
    journal.engine = String::new();
    journal.runtime = String::new();
    journal.backup = String::new();
    journal.processes = Some(DeploymentProcesses {
        render,
        launchers: vec![],
    });
    journal_store::save_atomic(&path, &journal).unwrap();
    path
}

#[test]
fn engine_check_writes_a_report_without_a_console_window() {
    let directory = scratch("check");
    let report = directory.join("report.json");
    let status = run(&[
        "--engine",
        "check",
        "--report",
        report.to_str().expect("路径"),
    ]);
    assert!(status.success(), "check 应成功，实际 {status:?}");
    let text = std::fs::read_to_string(&report).expect("读报告");
    assert!(text.contains("\"command\": \"check\""), "{text}");
    assert!(
        text.contains("\"console_window\": 0"),
        "windows 子系统不应有控制台窗口：{text}"
    );
    assert!(text.contains("\"elevated\": "), "{text}");
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn manual_restore_checks_render_path_and_stop_only_ends_the_target() {
    let (root, preferences) = engine_fixture("verified-processes");
    let render = root.join("game/Project/Binaries/Win64/Game-Win64-Shipping.exe");
    let other_dir = root.join("other");
    std::fs::create_dir(&other_dir).unwrap();
    let same_name = other_dir.join(render.file_name().unwrap());
    let helper = render.with_file_name("Updater.exe");
    for path in [&render, &same_name, &helper] {
        std::fs::copy(binary(), path).unwrap();
    }
    let mut children: Vec<_> = [&render, &same_name, &helper]
        .into_iter()
        .map(|path| {
            Command::new(path)
                .args(["--engine", "check", "--sleep-ms", "15000"])
                .spawn()
                .unwrap()
        })
        .collect();

    let session = format!("a{:031x}", std::process::id());
    let journal_path = process_fixture_journal(&root, render, &session);
    let before = std::fs::read(&journal_path).unwrap();

    let report = root.join("report.json");
    let invoke = |action| {
        let status = run(&[
            "--engine",
            action,
            "--game",
            "fixture",
            "--root",
            root.to_str().unwrap(),
            "--preferences",
            preferences.to_str().unwrap(),
            "--report",
            report.to_str().unwrap(),
        ]);
        let result =
            serde_json::from_slice::<serde_json::Value>(&std::fs::read(&report).unwrap()).unwrap();
        (status, result)
    };
    let (blocked_status, blocked) = invoke("restore");
    let retained = std::fs::read(&journal_path).unwrap();
    let (stopped_status, stopped) = invoke("stop");
    let exited: Vec<_> = children
        .iter_mut()
        .map(|child| child.try_wait().unwrap().is_some())
        .collect();
    for child in &mut children {
        let _ = child.kill();
        let _ = child.wait();
    }

    assert_eq!(blocked_status.code(), Some(2));
    assert!(
        blocked["error"]
            .as_str()
            .unwrap()
            .contains("目标进程仍在运行"),
        "{blocked}"
    );
    assert_eq!(before, retained);
    assert!(stopped_status.success(), "{stopped}");
    assert_eq!(stopped["killed"], 1);
    assert_eq!(exited, vec![true, false, false]);
    assert!(!journal_path.exists());
}

#[test]
fn stop_signals_a_waiting_session_before_reporting_recovery() {
    use launcher_win::activate::SessionCancellation;

    let (root, preferences) = engine_fixture("cancel-waiting");
    let session = format!("b{:031x}", std::process::id());
    let render = root.join("game/Project/Binaries/Win64/Game-Win64-Shipping.exe");
    let journal = process_fixture_journal(&root, render, &session);
    let cancellation = SessionCancellation::create(&session).unwrap();
    let engine_root = root.clone();
    let receiver = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !cancellation.requested() {
            assert!(Instant::now() < deadline, "等待会话未收到中止信号");
            std::thread::sleep(Duration::from_millis(25));
        }
        run(&[
            "--engine",
            "restore",
            "--game",
            "fixture",
            "--root",
            engine_root.to_str().unwrap(),
        ])
    });
    let report = root.join("stop.json");
    let stopped = run(&[
        "--engine",
        "stop",
        "--game",
        "fixture",
        "--root",
        root.to_str().unwrap(),
        "--preferences",
        preferences.to_str().unwrap(),
        "--report",
        report.to_str().unwrap(),
    ]);
    assert!(receiver.join().unwrap().success());
    assert!(stopped.success());
    let result: serde_json::Value =
        serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
    assert_eq!(result["killed"], 0);
    assert_eq!(result["restored"], true);
    assert!(!journal.exists());
}

#[test]
fn ui_restore_carries_the_request_identity_on_success_and_failure() {
    let (root, preferences) = engine_fixture("ui-restore");
    let render = root.join("game/Project/Binaries/Win64/Game-Win64-Shipping.exe");
    let journal = process_fixture_journal(&root, render, "11111111111111111111111111111111");
    for (request, expected) in [
        ("22222222222222222222222222222222", "completed"),
        ("33333333333333333333333333333333", "failed"),
    ] {
        let report = root.join(format!("ui-restore-{request}.json"));
        let child = Command::new(binary())
            .args([
                "--engine",
                "restore",
                "--game",
                "fixture",
                "--ui-request",
                request,
                "--root",
                root.to_str().unwrap(),
                "--preferences",
                preferences.to_str().unwrap(),
                "--report",
                report.to_str().unwrap(),
            ])
            .spawn()
            .unwrap();
        let pid = child.id();
        let status = child.wait_with_output().unwrap().status;
        let result: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
        assert_eq!(status.success(), expected == "completed");
        assert_eq!(result["request"]["id"], request);
        assert_eq!(result["request"]["game"], "fixture");
        assert_eq!(result["request"]["command"], "restore");
        assert_eq!(result["pid"], pid);
        assert_eq!(result["outcome"]["status"], expected);
        assert!(!report.with_extension("accepted.json").exists());
    }
    assert!(!journal.exists());
}

#[test]
fn busy_ui_run_emits_only_a_bound_terminal_result() {
    let _tests = SESSION_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    wait_for_free_session();
    let _session = launcher_win::acquire_single_session(Duration::ZERO)
        .unwrap()
        .expect("预占会话锁");
    let root = scratch("ui-busy");
    let report = root.join("ui-run.json");
    let request = "44444444444444444444444444444444";
    let status = run(&[
        "--engine",
        "run",
        "--game",
        "fixture",
        "--ui-request",
        request,
        "--root",
        root.to_str().unwrap(),
        "--report",
        report.to_str().unwrap(),
    ]);
    let result: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
    assert_eq!(status.code(), Some(6));
    assert_eq!(result["request"]["id"], request);
    assert_eq!(result["outcome"]["status"], "session-busy");
    assert!(!report.with_extension("accepted.json").exists());
    assert!(!root.join(".state").exists());
}

#[test]
fn unknown_arguments_exit_with_usage_code() {
    assert_eq!(run(&["--nope"]).code(), Some(2));
    assert_eq!(run(&["--engine"]).code(), Some(2));
    assert_eq!(run(&["--engine", "bogus"]).code(), Some(2));
    assert_eq!(run(&["--engine", "run"]).code(), Some(2));
}

#[test]
fn restore_requires_a_game_and_reports_missing_records() {
    // 缺 --game 是参数错误
    assert_eq!(run(&["--engine", "restore"]).code(), Some(2));
    // 记录不存在时明确报错，而不是假装恢复成功
    let directory = scratch("restore-none");
    let report = directory.join("r.json");
    let status = run(&[
        "--engine",
        "restore",
        "--game",
        "fixture",
        "--root",
        directory.to_str().expect("路径"),
        "--report",
        report.to_str().expect("路径"),
    ]);
    assert_eq!(status.code(), Some(2));
    let text = std::fs::read_to_string(&report).expect("报告");
    assert!(text.contains("恢复失败"), "{text}");
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn run_without_a_known_game_is_a_usage_error() {
    let _guard = SESSION_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    wait_for_free_session();
    let directory = scratch("no-game");
    let report = directory.join("r.json");
    let status = run(&[
        "--engine",
        "run",
        "--game",
        "missing",
        "--root",
        directory.to_str().expect("路径"),
        "--report",
        report.to_str().expect("路径"),
    ]);
    assert_eq!(status.code(), Some(2));
    let text = std::fs::read_to_string(&report).expect("错误报告");
    assert!(text.contains("error"), "{text}");
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn version_is_reported_into_the_report_file() {
    let directory = scratch("version");
    let report = directory.join("version.json");
    let status = run(&["--version", "--report", report.to_str().expect("路径")]);
    assert!(status.success());
    let text = std::fs::read_to_string(&report).expect("读报告");
    assert!(text.contains(env!("CARGO_PKG_VERSION")), "{text}");
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn elevate_runs_the_child_and_the_child_reports_high_integrity() {
    let directory = scratch("elevate");
    let report = directory.join("report.json");
    let status = run(&[
        "--engine",
        "check",
        "--elevate",
        "--report",
        report.to_str().expect("路径"),
    ]);
    let code = status.code();
    assert!(
        matches!(code, Some(0) | Some(4) | Some(5)),
        "提权结果应是 0/4/5，实际 {code:?}"
    );
    let text = std::fs::read_to_string(&report).expect("父报告");
    if code == Some(5) {
        assert!(text.contains("\"elevation\": \"cancelled\""), "{text}");
        let _ = std::fs::remove_dir_all(&directory);
        return;
    }
    assert!(text.contains("\"elevation\": \"finished\""), "{text}");
    if code == Some(0) {
        let child = directory.join("elevated-child.json");
        let child_text = std::fs::read_to_string(&child).expect("子报告");
        assert!(
            child_text.contains("\"elevated\": true"),
            "子进程应处于高完整性：{child_text}"
        );
    }
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn dry_run_reports_the_plan_without_touching_anything() {
    let _guard = SESSION_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    wait_for_free_session();
    let (root, preferences) = engine_fixture("plan");
    let report = root.join("plan.json");
    let status = run(&[
        "--engine",
        "run",
        "--game",
        "fixture",
        "--dry-run",
        "--root",
        root.to_str().expect("路径"),
        "--preferences",
        preferences.to_str().expect("路径"),
        "--report",
        report.to_str().expect("路径"),
    ]);
    assert_eq!(status.code(), Some(0), "dry-run 应成功");
    let text = std::fs::read_to_string(&report).expect("执行报告");
    for key in [
        "\"code\": \"executed\"",
        "\"game\": \"fixture\"",
        "\"proxy\": \"version.dll\"",
        "\"diagnostic\": true",
        "\"engine_copy\": true",
        "\"dry-run:stop\"",
    ] {
        assert!(text.contains(key), "dry-run 报告缺少 {key}：{text}");
    }
    // 不落盘：无记录、无链接、无临时副本
    assert!(
        !root.join(".state/fixture/active.json").exists(),
        "不应写记录"
    );
    let render = root.join("game/Project/Binaries/Win64");
    assert!(!render.join("version.dll").exists(), "不应建代理链接");
    assert!(!render.join("dlssg_sm86.ini").exists(), "不应建诊断链接");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn deploy_and_restore_a_fake_game_without_launching() {
    let _guard = SESSION_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    wait_for_free_session();
    let (root, preferences) = engine_fixture("deploy");
    let engine = root.join("game/Project/Saved/Config/Windows/Engine.ini");
    let report = root.join("run.json");
    let status = run(&[
        "--engine",
        "run",
        "--game",
        "fixture",
        "--skip-launch",
        "--root",
        root.to_str().expect("路径"),
        "--preferences",
        preferences.to_str().expect("路径"),
        "--report",
        report.to_str().expect("路径"),
    ]);
    if verified_permission_rollback(&root, &report, status) {
        std::fs::remove_dir_all(root).unwrap();
        return;
    }
    assert_eq!(
        status.code(),
        Some(0),
        "skip-launch 应成功；报告见 {}",
        report.display()
    );
    let text = std::fs::read_to_string(&report).expect("报告");
    assert!(text.contains("\"restored\": true"), "应完成恢复：{text}");
    assert!(text.contains("\"verify:clean\""), "残留检查应通过：{text}");
    assert_eq!(
        std::fs::read(&engine).expect("原件"),
        b"original=\r\n",
        "Engine.ini 必须按字节恢复"
    );
    assert!(
        !root.join(".state/fixture/active.json").exists(),
        "记录应删除"
    );
    let render = root.join("game/Project/Binaries/Win64");
    for leftover in ["version.dll", "dlssg_sm86.ini", "dlssg_sm86"] {
        assert!(!render.join(leftover).exists(), "残留：{leftover}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// 全链路：部署 → 启动一个真的会活一会儿的进程 → 等待退出 → 自动恢复。
#[test]
fn launch_wait_and_restore_a_fake_game() {
    let _guard = SESSION_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    wait_for_free_session();
    let (root, preferences) = engine_fixture("launch");
    // 让假游戏跨过直启交接窗口，覆盖真正的直启和首次退出恢复。
    let fake_render = root.join("game/Project/Binaries/Win64/Game-Win64-Shipping.exe");
    std::fs::copy(binary(), &fake_render).expect("复制自身作为假游戏");
    let preferences_text = std::fs::read_to_string(&preferences).expect("偏好");
    let preferences_text = preferences_text.replace(
        "\"id\":\"fixture\"",
        "\"id\":\"fixture\",\"session_policy\":\"first-exit\",\"launch_arguments\":[\"--engine\",\"check\",\"--sleep-ms\",\"5000\"]",
    );
    std::fs::write(&preferences, preferences_text).expect("改偏好");

    let report = root.join("launch.json");
    let status = run(&[
        "--engine",
        "run",
        "--game",
        "fixture",
        "--root",
        root.to_str().expect("路径"),
        "--preferences",
        preferences.to_str().expect("路径"),
        "--report",
        report.to_str().expect("路径"),
    ]);
    if verified_permission_rollback(&root, &report, status) {
        std::fs::remove_dir_all(root).unwrap();
        return;
    }
    assert_eq!(
        status.code(),
        Some(0),
        "启动并等待应成功；报告见 {}",
        report.display()
    );
    let text = std::fs::read_to_string(&report).expect("报告");
    assert!(text.contains("\"launched\": true"), "应真的启动过：{text}");
    assert!(text.contains("session:"), "应记录会话结果：{text}");
    assert!(text.contains("\"restored\": true"), "应自动恢复：{text}");
    assert_eq!(
        std::fs::read(root.join("game/Project/Saved/Config/Windows/Engine.ini")).expect("原件"),
        b"original=\r\n",
        "原件必须按字节恢复"
    );
    // 日志要有内容，而不只是目录
    let logs = root.join("logs");
    assert!(logs.is_dir(), "应写下日志目录：{}", logs.display());
    let mut log_text = String::new();
    for entry in std::fs::read_dir(&logs).expect("读日志目录") {
        let path = entry.expect("条目").path();
        if path.extension().and_then(|value| value.to_str()) == Some("log") {
            log_text.push_str(&std::fs::read_to_string(&path).expect("读日志"));
        }
    }
    assert!(log_text.contains("部署完成"), "日志应记录部署：{log_text}");
    assert!(log_text.contains("恢复完成"), "日志应记录恢复：{log_text}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn game_exit_can_keep_deployment_until_manual_restore() {
    let _guard = SESSION_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    wait_for_free_session();
    let (root, preferences) = engine_fixture("keep-deployment");
    if !has_link_privilege(&root) {
        let _ = std::fs::remove_dir_all(&root);
        return;
    }
    let render = root.join("game/Project/Binaries/Win64");
    std::fs::copy(binary(), render.join("Game-Win64-Shipping.exe")).unwrap();
    let mut prefs = launcher_core::preferences::load(&preferences).unwrap();
    let profile = &mut prefs.games[0];
    profile.keep_deployment_on_exit = true;
    profile.launch_arguments = Some(
        ["--engine", "check", "--sleep-ms", "5000"]
            .map(String::from)
            .to_vec(),
    );
    launcher_core::preferences::save(&preferences, &prefs).unwrap();
    let report = root.join("run.json");
    let invoke = |action: &str| {
        Command::new(binary())
            .args(["--engine", action, "--game", "fixture", "--root"])
            .arg(&root)
            .arg("--preferences")
            .arg(&preferences)
            .arg("--report")
            .arg(&report)
            .status()
            .unwrap()
    };
    let status = invoke("run");
    let text = std::fs::read_to_string(&report).unwrap();
    assert!(status.success(), "{text}");
    assert!(
        text.contains("session:GameExited") && text.contains("\"retained\": true"),
        "{text}"
    );
    assert!(text.contains("\"restored\": false"), "{text}");

    let (record_path, journal) = launcher_core::journal_store::load_for_game(&root, "fixture")
        .unwrap()
        .unwrap();
    let engine = PathBuf::from(journal.engine);
    let runtime = PathBuf::from(journal.runtime);
    let backup = PathBuf::from(journal.backup);
    assert_eq!(runtime.parent(), record_path.parent());
    assert_eq!(backup.parent(), engine.parent());
    assert_eq!(std::fs::read(&backup).unwrap(), b"original=\r\n");
    assert!(render.join("version.dll").is_symlink());
    let diagnostic = std::fs::read_link(render.join("dlssg_sm86.ini")).unwrap();
    assert_eq!(diagnostic.parent(), record_path.parent());
    assert!(engine.is_symlink());

    let status = invoke("restore");
    let text = std::fs::read_to_string(&report).unwrap();
    assert!(status.success(), "{text}");
    assert_eq!(std::fs::read(&engine).unwrap(), b"original=\r\n");
    assert!(!engine.is_symlink());
    for path in [
        record_path,
        runtime,
        diagnostic,
        backup,
        render.join("version.dll"),
    ] {
        assert!(
            std::fs::symlink_metadata(&path).is_err(),
            "残留：{}",
            path.display()
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn failed_direct_launch_waits_until_user_cancels_and_restores() {
    let _guard = SESSION_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    wait_for_free_session();
    let (root, preferences) = engine_fixture("manual-fallback");
    let mut prefs = launcher_core::preferences::load(&preferences).unwrap();
    prefs.games[0].keep_deployment_on_exit = true;
    launcher_core::preferences::save(&preferences, &prefs).unwrap();
    if !has_link_privilege(&root) {
        let _ = std::fs::remove_dir_all(&root);
        return;
    }
    let report = root.join("run.json");
    let mut engine = Command::new(binary())
        .args(["--engine", "run", "--game", "fixture", "--root"])
        .arg(&root)
        .arg("--preferences")
        .arg(&preferences)
        .arg("--report")
        .arg(&report)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut waiting = false;
    while Instant::now() < deadline && engine.try_wait().unwrap().is_none() {
        if launcher_win::ipc::read_status(&root.join("logs/status.json"))
            .is_some_and(|state| state.phase == "waiting-manual" && state.pid == engine.id())
        {
            waiting = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let stop_report = root.join("stop.json");
    let stopped = run(&[
        "--engine",
        "stop",
        "--game",
        "fixture",
        "--root",
        root.to_str().unwrap(),
        "--preferences",
        preferences.to_str().unwrap(),
        "--report",
        stop_report.to_str().unwrap(),
    ]);
    let deadline = Instant::now() + Duration::from_secs(5);
    let engine_exit = loop {
        if let Some(status) = engine.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() >= deadline {
            let _ = engine.kill();
            let _ = engine.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(waiting, "无效的假游戏 EXE 应转为手动等待");
    assert!(stopped.success());
    assert!(engine_exit.is_some_and(|status| status.success()));
    let text = std::fs::read_to_string(&report).unwrap();
    assert!(
        text.contains("session:Cancelled") && text.contains("verify:clean"),
        "{text}"
    );
    assert!(!root.join(".state/fixture/active.json").exists());
    assert_eq!(
        std::fs::read(root.join("game/Project/Saved/Config/Windows/Engine.ini")).unwrap(),
        b"original=\r\n"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn deploy_only_skips_launch_entries_and_monitors_manual_games_or_cancellation() {
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let _guard = SESSION_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    wait_for_free_session();
    for mode in ["Direct", "Official", "Steam", "Override", "Cancel"] {
        let (root, preferences) = engine_fixture(&format!("deploy-only-{mode}"));
        let link_privilege = has_link_privilege(&root);
        let render = root.join("game/Project/Binaries/Win64/Game-Win64-Shipping.exe");
        std::fs::copy(binary(), &render).unwrap();
        let launcher = root.join("game/FixtureLauncher.exe");
        std::fs::copy(binary(), &launcher).unwrap();
        let marker = root.join("automatic-launch.json");
        let mut prefs = launcher_core::preferences::load(&preferences).unwrap();
        let profile = &mut prefs.games[0];
        profile.deploy_only = true;
        profile.keep_deployment_on_exit = matches!(mode, "Official" | "Cancel");
        profile.launch_arguments = Some(vec![
            "--engine".into(),
            "check".into(),
            "--report".into(),
            marker.display().to_string(),
        ]);
        match mode {
            "Official" => profile.launch_executable = Some(launcher.display().to_string()),
            "Steam" => {
                profile.launch_mode = "Steam".into();
                profile.launch_executable = Some(launcher.display().to_string());
                profile.app_id = Some("42".into());
            }
            "Override" => {
                // 无效 EXE：若误调用，日志中会留下自动启动失败，不能悄悄当作正常手动等待。
                std::fs::write(&launcher, b"MZ").unwrap();
                profile.launch_override = Some(launcher.display().to_string());
            }
            _ => {}
        }
        launcher_core::preferences::save(&preferences, &prefs).unwrap();
        let report = root.join("run.json");
        if !link_privilege {
            let status = run(&[
                "--engine",
                "run",
                "--game",
                "fixture",
                "--root",
                root.to_str().unwrap(),
                "--preferences",
                preferences.to_str().unwrap(),
                "--report",
                report.to_str().unwrap(),
            ]);
            assert!(verified_permission_rollback(&root, &report, status));
            assert!(!marker.exists());
            std::fs::remove_dir_all(root).unwrap();
            continue;
        }
        let request = "1234567890abcdef1234567890abcdef";
        let mut engine = Child(
            Command::new(binary())
                .args(["--engine", "run", "--game", "fixture", "--root"])
                .arg(&root)
                .arg("--preferences")
                .arg(&preferences)
                .arg("--report")
                .arg(&report)
                .args(["--ui-request", request])
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if launcher_win::ipc::read_status(&root.join("logs/status.json")).is_some_and(|state| {
                state.pid == engine.0.id()
                    && state.phase == "waiting-manual"
                    && state.message == "已部署，等待手动启动游戏"
            }) && report.with_extension("accepted.json").exists()
            {
                break;
            }
            assert!(
                engine.0.try_wait().unwrap().is_none(),
                "{mode}: 引擎过早结束"
            );
            assert!(Instant::now() < deadline, "{mode}: 没有进入手动等待");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!marker.exists(), "不能自动启动：{mode}");
        let accepted: serde_json::Value =
            serde_json::from_slice(&std::fs::read(report.with_extension("accepted.json")).unwrap())
                .unwrap();
        assert_eq!(
            accepted["outcome"]["status"], "accepted-manual",
            "{accepted}"
        );
        if mode == "Cancel" {
            // Keep the first deployment waiting while another directory deploys and restores.
            let mut other = prefs.games[0].clone();
            other.id = "parallel".into();
            other.directory = root.join("other");
            other.deploy_engine_ini = false;
            let target = other
                .directory
                .join("Project/Binaries/Win64/Game-Win64-Shipping.exe");
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::copy(binary(), &target).unwrap();
            prefs.games.push(other);
            launcher_core::preferences::save(&preferences, &prefs).unwrap();
            let parallel_report = root.join("parallel.json");
            assert!(
                Command::new(binary())
                    .args([
                        "--engine",
                        "run",
                        "--game",
                        "parallel",
                        "--skip-launch",
                        "--root"
                    ])
                    .arg(&root)
                    .arg("--preferences")
                    .arg(&preferences)
                    .arg("--report")
                    .arg(&parallel_report)
                    .status()
                    .unwrap()
                    .success()
            );
            let result: serde_json::Value =
                serde_json::from_slice(&std::fs::read(parallel_report).unwrap()).unwrap();
            assert_eq!(result["restored"], true);
            assert!(engine.0.try_wait().unwrap().is_none());
            let (_, record) = launcher_core::journal_store::load_for_game(&root, "fixture")
                .unwrap()
                .unwrap();
            assert!(launcher_win::activate::SessionCancellation::request(&record.session).unwrap());
        } else {
            let mut game = Child(
                Command::new(&render)
                    .args(["--engine", "check", "--sleep-ms", "2000"])
                    .spawn()
                    .unwrap(),
            );
            assert!(game.0.wait().unwrap().success());
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = engine.0.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "{mode}: 会话没有结束");
            std::thread::sleep(Duration::from_millis(50));
        };
        let text = std::fs::read_to_string(&report).unwrap();
        assert!(status.success(), "{mode}: {text}");
        // GUI 交接报告仍提供最终结果；详细执行记录位于日志。
        assert!(text.contains("completed"), "{text}");
        let log = std::fs::read_dir(root.join("logs"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "log"))
            .map(|entry| std::fs::read_to_string(entry.path()).unwrap())
            .collect::<String>();
        assert!(
            !log.contains("自动启动入口不可用") && !log.contains("官方启动入口不可用"),
            "{mode}: {log}"
        );
        assert!(!marker.exists(), "{mode}");
        let retained = mode == "Official";
        assert_eq!(
            root.join(".state/fixture/active.json").exists(),
            retained,
            "{mode}: {log}"
        );
        if retained {
            assert!(
                run(&[
                    "--engine",
                    "restore",
                    "--game",
                    "fixture",
                    "--root",
                    root.to_str().unwrap(),
                    "--preferences",
                    preferences.to_str().unwrap()
                ])
                .success()
            );
        }
        assert_eq!(
            std::fs::read(root.join("game/Project/Saved/Config/Windows/Engine.ini")).unwrap(),
            b"original=\r\n"
        );
        drop(engine);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn launch_only_runs_independently_and_locks_shared_directories() {
    let _guard = SESSION_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    wait_for_free_session();
    let (root, preferences) = engine_fixture("parallel-launch");
    let mut prefs = launcher_core::preferences::load(&preferences).unwrap();
    let profile = &mut prefs.games[0];
    profile.launch_only = true;
    profile.launch_arguments = Some(vec![
        "--engine".into(),
        "check".into(),
        "--sleep-ms".into(),
        "5500".into(),
    ]);
    profile.session_policy = Some("first-exit".into());
    let mut alias = profile.clone();
    alias.id = "alias".into();
    let mut second = profile.clone();
    second.id = "second".into();
    second.directory = root.join("other");
    prefs.games.extend([alias, second]);
    launcher_core::preferences::save(&preferences, &prefs).unwrap();
    for dir in ["game", "other"] {
        let render = root
            .join(dir)
            .join("Project/Binaries/Win64/Game-Win64-Shipping.exe");
        std::fs::create_dir_all(render.parent().unwrap()).unwrap();
        std::fs::copy(binary(), render).unwrap();
    }
    std::fs::remove_file(root.join("version.dll")).unwrap();
    std::fs::remove_file(root.join("配置/fixture/Engine.ini")).unwrap();
    let command = |action: &str, id: &str| {
        let mut cmd = Command::new(binary());
        cmd.args(["--engine", action, "--game", id, "--root"])
            .arg(&root)
            .arg("--preferences")
            .arg(&preferences)
            .arg("--report")
            .arg(root.join(format!("{action}-{id}.json")));
        cmd
    };
    let start = |id: &str| {
        let mut child = command("run", id).spawn().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let key = launcher_core::path::sha256_upper(id.as_bytes())[..32].to_ascii_lowercase();
        let status = root.join(format!("logs/status-{key}.json"));
        while !launcher_win::ipc::read_status(&status)
            .is_some_and(|s| s.game_id == id && s.phase == "waiting-direct")
        {
            assert!(
                child.try_wait().unwrap().is_none() && std::time::Instant::now() < deadline,
                "{id}: {}",
                root.display()
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            launcher_core::journal_store::load_for_game(&root, id)
                .unwrap()
                .is_none()
        );
        child
    };
    let mut first = start("fixture");
    assert_eq!(command("run", "alias").status().unwrap().code(), Some(6));
    let mut second = start("second");
    assert!(command("stop", "fixture").status().unwrap().success());
    assert!(first.wait().unwrap().success());
    assert!(second.try_wait().unwrap().is_none());
    assert!(second.wait().unwrap().success());
    for id in ["fixture", "second"] {
        let report: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root.join(format!("run-{id}.json"))).unwrap())
                .unwrap();
        assert_eq!(report["launched"], true);
        assert_eq!(report["restored"], false);
        assert_eq!(report["resources"], 0);
    }
    assert!(
        command("run", "alias")
            .arg("--dry-run")
            .status()
            .unwrap()
            .success()
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn second_session_is_refused_while_the_first_holds_the_lock() {
    let _guard = SESSION_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    wait_for_free_session();
    let (root, preferences) = engine_fixture("session");
    let root_arg = root.to_string_lossy().into_owned();
    let preferences_arg = preferences.to_string_lossy().into_owned();
    let first_report = root.join("first.json");
    let second_report = root.join("second.json");

    let mut first = Command::new(binary())
        .args([
            "--engine",
            "run",
            "--game",
            "fixture",
            "--root",
            &root_arg,
            "--preferences",
            &preferences_arg,
            "--hold-ms",
            "1500",
            "--skip-launch",
            "--report",
            first_report.to_str().expect("路径"),
        ])
        .spawn()
        .expect("起第一个会话");
    std::thread::sleep(std::time::Duration::from_millis(500));

    let second = Command::new(binary())
        .args([
            "--engine",
            "run",
            "--game",
            "fixture",
            "--root",
            &root_arg,
            "--preferences",
            &preferences_arg,
            "--skip-launch",
            "--report",
            second_report.to_str().expect("路径"),
        ])
        .status()
        .expect("起第二个会话");
    assert_eq!(second.code(), Some(6), "第二个会话必须被拒（session-busy）");
    let text = std::fs::read_to_string(&second_report).expect("第二份报告");
    assert!(text.contains("session-busy"), "{text}");

    let status_text = std::fs::read_to_string(root.join("status.json")).expect("状态");
    assert!(
        status_text.contains("\"phase\":\"starting\""),
        "{status_text}"
    );

    let first_status = first.wait().expect("等第一个会话");
    if !verified_permission_rollback(&root, &first_report, first_status) {
        assert_eq!(first_status.code(), Some(0), "第一个会话应正常结束");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn running_launcher_is_detected_and_reported() {
    let _guard = SESSION_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    wait_for_free_session();
    let (root, preferences) = engine_fixture("reuse");
    let root_arg = root.to_string_lossy().into_owned();
    let preferences_arg = preferences.to_string_lossy().into_owned();
    let mut decoy = Command::new("ping")
        .args(["-n", "4", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("起 ping");
    std::thread::sleep(std::time::Duration::from_millis(300));

    let hit = root.join("hit.json");
    let status = run(&[
        "--engine",
        "run",
        "--game",
        "fixture",
        "--root",
        &root_arg,
        "--preferences",
        &preferences_arg,
        "--launcher-name",
        "PING",
        "--skip-launch",
        "--report",
        hit.to_str().expect("路径"),
    ]);
    assert!(status.success() || verified_permission_rollback(&root, &hit, status));
    let status_text = std::fs::read_to_string(root.join("status.json")).expect("状态");
    assert!(status_text.contains("复用"), "应说明复用：{status_text}");

    let miss = root.join("miss.json");
    let status = run(&[
        "--engine",
        "run",
        "--game",
        "fixture",
        "--root",
        &root_arg,
        "--preferences",
        &preferences_arg,
        "--launcher-name",
        "NoSuchLauncherXyz",
        "--skip-launch",
        "--report",
        miss.to_str().expect("路径"),
    ]);
    assert!(status.success() || verified_permission_rollback(&root, &miss, status));
    let status_text = std::fs::read_to_string(root.join("status.json")).expect("状态");
    assert!(!status_text.contains("复用"), "不该误报复用：{status_text}");

    let _ = decoy.kill();
    let _ = decoy.wait();
    let _ = std::fs::remove_dir_all(&root);
}
#[test]
fn nte_settings_match_old_script() {
    let text = r#"{"enabled":true,"engine":"Dlss","max_generated_frames":3,"preset":"C","optimized":2,"super_resolution":"LFp16","level":0,"directory":"dlssg_sm86\\logs","flow_resolution":"Middle","use_hudless":"Auto","runtime_mode":"Bundled","runtime_path":null,"custom_ini":null}"#;
    let settings: launcher_core::settings::Settings = serde_json::from_str(text).expect("解析设置");
    assert_eq!(settings.preset, launcher_core::settings::Preset::C);
    assert_eq!(settings.optimized, 2);
    assert_eq!(settings.level, 0);
    assert_eq!(
        settings.super_resolution,
        launcher_core::settings::SuperResolutionMode::LFp16
    );
    let ini = settings.render("test-identity").expect("生成诊断 INI");
    assert!(!ini.trim().is_empty(), "诊断 INI 不应为空");
    assert!(ini.contains("DlssgLauncher"), "{ini}");
}

#[test]
fn dry_run_stop_never_terminates_the_target_or_restores_files() {
    let (root, preferences) = engine_fixture("dry-stop");
    let render = root.join("game/Project/Binaries/Win64/Game-Win64-Shipping.exe");
    std::fs::copy(binary(), &render).unwrap();
    let mut child = Command::new(&render)
        .args(["--engine", "check", "--sleep-ms", "8000"])
        .spawn()
        .unwrap();
    let record = process_fixture_journal(&root, render, "1234567890abcdef1234567890abcdef");
    let before = std::fs::read(&record).unwrap();
    let report = root.join("response.json");
    let status = Command::new(binary())
        .args([
            "--engine",
            "stop",
            "--dry-run",
            "--game",
            "fixture",
            "--root",
        ])
        .arg(&root)
        .arg("--preferences")
        .arg(preferences)
        .arg("--report")
        .arg(&report)
        .status()
        .unwrap();
    let alive = child.try_wait().unwrap().is_none();
    if alive {
        child.kill().unwrap();
    }
    child.wait().unwrap();
    assert!(alive);
    assert_eq!(status.code(), Some(2));
    assert!(
        std::fs::read_to_string(report)
            .unwrap()
            .contains("--dry-run")
    );
    assert_eq!(std::fs::read(record).unwrap(), before);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn resource_conflict_blocks_run_before_journal_or_proxy() {
    let _guard = SESSION_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    wait_for_free_session();
    let (root, prefs) = engine_fixture("conflict");
    let render = root.join("game/Project/Binaries/Win64");
    let occupied = render.join("dlssg_sm86/runtime");
    std::fs::create_dir_all(&occupied).unwrap();
    let report = root.join("report.json");
    let status = Command::new(binary())
        .args([
            "--engine",
            "run",
            "--skip-launch",
            "--game",
            "fixture",
            "--root",
        ])
        .arg(&root)
        .arg("--preferences")
        .arg(prefs)
        .arg("--report")
        .arg(&report)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(2));
    let message = std::fs::read_to_string(report).unwrap();
    assert!(message.contains("Resource path conflict"), "{message}");
    assert!(occupied.is_dir());
    assert!(!root.join(".state/fixture/active.json").exists());
    assert!(std::fs::symlink_metadata(render.join("version.dll")).is_err());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn restore_preview_validates_the_plan_and_preserves_the_journal() {
    use launcher_core::journal::{Operation, OperationKind, OperationState};
    use launcher_core::journal_store;
    let (root, prefs) = engine_fixture("preview");
    let render = root.join("game/Project/Binaries/Win64/Game-Win64-Shipping.exe");
    let dir = render.parent().unwrap().join("dlssg_sm86");
    std::fs::create_dir(&dir).unwrap();
    let record = process_fixture_journal(&root, render, "0123456789abcdef0123456789abcdef");
    let mut j = journal_store::load(&record).unwrap().unwrap();
    j.operations.push(Operation::new(
        OperationKind::Directory,
        dir.display().to_string(),
        OperationState::Done,
    ));
    let report = root.join("response.json");
    for valid in [true, false] {
        if !valid {
            j.operations[0].path = root.display().to_string();
        }
        journal_store::save_atomic(&record, &j).unwrap();
        let before = std::fs::read(&record).unwrap();
        let status = Command::new(binary())
            .args([
                "--engine",
                "restore",
                "--dry-run",
                "--game",
                "fixture",
                "--root",
            ])
            .arg(&root)
            .arg("--preferences")
            .arg(&prefs)
            .arg("--report")
            .arg(&report)
            .status()
            .unwrap();
        let response: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
        if valid {
            assert!(status.success(), "{response}");
            assert_eq!(response["code"], "restore-preview");
            assert!(response["message"].as_str().unwrap().contains("directory "));
        } else {
            assert_eq!(status.code(), Some(2));
            assert!(response["error"].is_string());
        }
        assert_eq!(std::fs::read(&record).unwrap(), before);
        assert!(dir.is_dir());
    }
    std::fs::remove_dir_all(root).unwrap();
}
