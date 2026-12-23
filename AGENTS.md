# Rust launcher

- Work in `rust/`. See `README.md` there for workflow and `docs/PARITY.md` for legacy behavior. Leave `启动脚本/` untouched unless requested.
- Keep UI and engine in `launcher`, portable logic in `launcher-core`, Windows APIs in `launcher-win`. Preserve per-game policies and saved preferences.
- Lock shared targets. Atomically journal intent before writes and completion afterward. Verify process paths and file ownership. Preserve originals, conflicts and pending journals until recovery is verified.
- Test in isolation. From `rust/`, run `./tools/check.ps1` for code changes. `--skip-launch` deploys. Use `--dry-run` for previews.
- Ask before key decisions. Only launch games, modify live installs, package, update submodules, push or publish on request. Use concise Chinese commit titles and bullets.
