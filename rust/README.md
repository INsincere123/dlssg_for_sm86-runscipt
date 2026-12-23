# rust/ — Rust 单 EXE 启动器（v0.4.0，组件 0.4.3-bugfix2）

界面 + 引擎都在一个 `DlssgLauncher.exe` 里：不带参数是单窗口界面，带 `--engine` 是引擎。
计划与任务清单见 [plan/plan.md](plan/plan.md)（源：`plan/plan.json`）。版本号取自
`crates/launcher/Cargo.toml`，`DlssgLauncher.exe --version --report out.json` 可查。

> 磁盘：`target/` 与 `spike/target/` 都不入库。跑过 `check.ps1` 之后
> `target/debug` 会长到几个 G（本次约 4.4 G），`cargo clean` 或直接删目录都能再长回来；
> `target/release` 只有约 660 MB，里面是发布用的 exe。

| 路径 | 内容 |
|---|---|
| `docs/PARITY.md` | 行为等价契约：14 条兼容契约 + 8 条新增规则 + 8 条有意偏离 |
| `docs/parity-functions.md` | 193 个 PS 函数的逐行映射（`tools/gen-parity-inventory.ps1` 生成，**不入库**） |
| `docs/M0-REPORT.md` | M0 门禁报告：样本状态、spike 实测、未达标项与选项 |
| `docs/PARITY-REPORT.md` | 等价报告：逐条契约的验证方式与剩余未知 |
| `docs/M4-REPORT.md` | 界面验收：内存/首帧/DPI 实测与测量方法 |
| `docs/M6-DIFF.md` | PS ↔ Rust 差分报告：21 项差异 0，及不可比项清单 |
| `docs/m4-ui-150.png` | 150% 缩放下的窗口截图 |
| `docs/phase1-progress.md` | Phase 1 进度与关卡 A–E 结论 |
| `plan/plan.json` | **机器可读计划**：任务、依赖、验收、规则、关卡（事实来源） |
| `plan/plan.md` | 计划的只读视图（`tools/gen-plan.ps1` 生成，**不入库**） |
| `fixtures/` | 51 个黄金样本 + 再生脚本说明（`-text` 保护，勿手改） |
| `tools/gen-fixtures.ps1` | 调用现有 PS 实现生成样本（只在 `%TEMP%` 写入） |
| `tools/gen-parity-inventory.ps1` | 重新生成函数级清单 |
| `tools/measure-spike.ps1` | spike 实测（冷启动 / 内存 / 无控制台 / DPI / 中文） |
| `tools/check.ps1` | 一键检查：fmt + clippy + test（`-IncludeIgnored` 跑真实链接用例） |
| `tools/gen-plan.ps1` | 由 `plan/plan.json` 生成 `plan/plan.md` |
| `tools/diff-parity.ps1` | 差分核对：PS 现算 vs 入库样本（诊断 INI 12 份 + 识别 9 条） |
| `tools/measure-ui.ps1` | 界面验收：3 次启动采样内存/首帧并截图 |
| `tools/shot-ui.ps1` | 开发期截图：按标题抓窗口（Per-Monitor V2 DPI、整屏裁切、可悬停触发提示） |
| `spike/` | egui + glow 的最小工程，只用于测指标，不进产品 |

## 运行根布局

正式包**只有一个 exe 在根目录**，DLL 与 INI 放进 `bin\`：

```
DlssgLauncher.exe
bin\dlssg_sm86.ini
bin\version.dll
bin\alternatives\{winmm,dbghelp,dinput8,dxgi,d3d12}.dll
bin\dlssg_sm86\{runtime,backend,kernels,xefg}\*.dll
bin\dlssg_sm86\sr\{sr_kernels,nvngx_dlss}.dll
bin\dlssg_sm86\rr\{rr_kernels,nvngx_dlssd}.dll
配置\虚幻通用分类\UE{4,5}\{01..05}\Engine.ini
配置\鸣潮\Engine.ini   配置\异环\Engine.ini
```

`bin\` 存在就把负载根切到它，不存在就用启动器根（旧布局照旧可用）。
`logs\`、`.state\` 始终跟着启动器运行根。恢复原状时按部署记录里的代理链接
反推负载根，所以换过布局也能正确收尾。

开发构建可直接运行 `rust/target/debug/DlssgLauncher.exe` 或 `rust/target/release/DlssgLauncher.exe`，无需先打包。
没有同级 `bin/` 或组件时，会核验本仓库结构（`rust/Cargo.toml`、`启动脚本/scripts/common/LauncherResources.ps1`、根 INI），
从仓库根读取 DLL/INI，从 `启动脚本/配置` 读取内置游戏及通用画质源；也支持 `target/<平台>/debug|release`。
识别相对于 EXE / 运行根进行，不依赖启动时的工作目录，不写死编译机器路径。界面显示实际资源目录，悬停可查看选择规则及画质源根。
同级资源及显式自定义配置保持优先，资源不完整时不会从其他布局拼凑；自定义相对路径仍相对于运行根。
日志、部署状态和偏好位置不因资源回退改变，旧会话仍按原部署记录恢复。

恢复优先读取运行根的 `.state`，可回退到旧的 `启动脚本\.state`。已命中的记录在原路径更新，
持有渲染目录部署锁和适用的 Engine.ini 配置锁，直到恢复和残留检查都通过才删除记录。
配置锁按实际 Engine.ini 路径计算，与 PowerShell 入口共用。部署或启动失败时，报告会同时包含
原始错误和回滚结果。回滚或残留检查失败时保留记录，处理冲突后可重试「恢复原状」。

部署前引擎会持锁核对所选代理、其他代理和资源目录。指向本项目的其他代理链接、异常资源根、普通目录占用资源位置或链接目标不符都会中止部署。未选中的第三方代理文件会保留并记入日志。

启用画质部署时，原件备份始终放在 `Engine.ini` 同目录，文件名为 `Engine.ini.dlssg_sm86-<gameId>-<pid>.bak`。
同名备份或临时文件已存在时停止，不覆盖。普通运行的副本在 `%TEMP%`，保留部署时放在该游戏的 `.state` 子目录。
恢复会先检查整份记录的部署模式、操作路径、链接目标和哈希字段，兼容原 `%TEMP%` 备份和旧脚本的同目录命名。
记录不符时保留现场。请使用原运行根和原用户环境重试，勿删除记录或备份。

首次运行可填写尚未创建的画质配置目录。请使用完整绝对路径，避开卷根、文件和目录联接。保存、预检和预览均不会创建该目录。
实际部署时才创建缺失的目录。若原先没有 `Engine.ini`，恢复后该文件仍不存在，目录及其他文件保留。

每项部署操作在执行前一次性写入 `intent` 及所需路径、目标或 SHA256。旧记录末尾的备份意图若缺少哈希，
仅在原件仍与记录中的原始哈希一致、备份位置为空且未部署配置链接时补齐。无法核实时保留现场。

完整恢复及预览按记录中的代理名检查 `_storage_`。已登记副本沿用原哈希，未登记的普通文件仅在 SHA256 与对应代理一致时纳入恢复。
哈希不同的未登记文件会保留并提示。异常链接或目录占位会保留记录，其他无依赖冲突的步骤仍会继续。

新记录同时保存渲染 EXE 和独立官方启动器的完整路径。手动恢复会核验这些进程均已退出，
无法读取同名候选的路径时会保留部署。旧记录需要原游戏偏好来补足路径。

## 0.4.3-bugfix2 配置与资源

新建游戏默认：插帧 DLSS / 4X / Quality / Optimized=1 / Preset=A，SR 为 Auto-INT8，RR 为 Mixed；HUD 与逐帧计时关闭。已有游戏保留保存的值，旧偏好缺少 RR 字段时继续关闭。完整自定义 INI 未写 SR/RR 时遵循组件上游默认 Off。
已有偏好保留旧值，缺失的新字段补默认值；启动器版本与组件版本分别显示。

「配置 → 帧生成」支持 SR 自动精确/性能档与强制 M/L 档、RR Off/Mixed/Performance，以及两种插帧引擎各自的 Quality/Performance。
`DLSSG.Optimized` 位于常用区，仅启用 DLSS 插帧时可编辑。新增参数的标题和选项提供悬停说明，包含作用、默认值、限制及画质取舍。
高级区最前面是日志等级（关闭/错误/常规/详细四选一）、目录及 FrameTiming。插帧引擎选 DLSS 时只显示 DLSSG 参数，选 XeSS 时只显示 XeSSFG 参数；切换保留各自保存的值。
高级区域提供六个逐画质档 SR 覆写、HUD、官方 FP16 对比热键、HUD 位置与缩放、FrameTiming。
关闭帧生成不影响独立使用 SR/RR/HUD；RR 需要游戏本身启用光线重建。SR 同一会话不能混用 INT8 与 PERF 家族。
Auto-PERF/Auto-INT8 默认只在性能/超级性能画质档加速，其他档位保持原生。

修改配置需要退出并重启游戏；设置了 ToggleOfficialKey 后，可在游戏中热切官方 FP16 做 SR/RR 对比。
性能档可能改变画质，实际效果需要逐游戏检查。历史组件配置全文仍原样输出，预检按全文计算 SR/RR 资源需求。

全部上游 DLL（代理、后端、内核、运行库、SR/RR）统一外置；首次 clone 或升级后，在仓库根目录运行：

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File rust/tools/Get-043Resources.ps1
# 已有官方下载包时可复用：
powershell -NoProfile -ExecutionPolicy Bypass -File rust/tools/Get-043Resources.ps1 -ArchivePath C:\下载\dlssg-release-0.4.3-bugfix2-x64.zip
```

固定版本、官方下载地址、压缩包及全部 DLL 的哈希记录在 `resources/0.4.3.json`。
工具先核对 ZIP 的固定 SHA256，再按锁定清单验证临时目录中的全部资源，随后替换仓库内的对应 DLL。
旧文件及哈希保存在 `.git/upgrade-backups/0.4.3-bugfix2-<GUID>`，替换失败会回滚。
升级资源前先结束游戏会话并完成部署恢复。上游 PTX JIT 缓存位于游戏侧 `dlssg_sm86/jit/`，启动器恢复时会保留该目录。
不改游戏目录，不更新上游 Git；旧 `.git/upgrade-backups/0.4.2-final` 备份保留。

界面、引擎预检与打包使用共用必需文件清单。缺少 SR/RR 时提示路径，阻止开启相应功能；
关闭的功能不要求其资源。完整发行包始终包含六个目录。

## 统一全量包

只维护一个包含 SR/RR 的包，不再生成轻量版和超分补丁。
在 `rust/` 下先构建，只有需要正式打包时才调用第二条命令：

```powershell
cargo build -p launcher --release
powershell -NoProfile -ExecutionPolicy Bypass -File .\tools\pack.ps1 -Force -Compress max
```

默认或 `-Mode full` 均生成 `DlssgLauncher-v<完整版本>`。旧 `-Mode light/sr` 明确报错，不会生成缺资源的包。
`-Compress none`（默认）只生成目录；`zip` 逐条目验证大小及 SHA256；`max` 优先 Bandizip 7z/LZMA2 等级9，
依次回退到 7-Zip、tar+xz，并检查归档及提取出的 SR/RR 文件哈希。`-Zip` 等价于 `-Compress zip`；`-ArchiveOnly` 仅发布压缩包。
资源与归档校验通过后才替换已有输出。`rust/dist/` 旧产物不代表当前代码。

新版清单资源统一归基础包，历史 `sr` 分类仍可读取；包内 `package-manifest.json` 记录版本、组件版本和逐文件哈希。
旧 0.4.2 布局及此前分包体积记录属于历史基线，不能用来估计本版体积。
详细验证及兼容约束见 [0.4.3 适配记录](docs/0.4.3-ADAPTATION.md)。

## 界面

主窗口一行一个游戏：`[启动] 游戏名 [配置] 状态 … [恢复原状] [移除]`，
游戏目录移到「配置 → 路径」，游戏名用强调色和较大字号显示。
底栏「关于」右侧的按钮显示当前模式。点击依次切换「自动隐藏」→「自动最小化」→「不隐藏」→「自动隐藏」。设置保存在本机，默认自动隐藏。旧版关闭自动隐藏的用户沿用「不隐藏」。
关闭窗口或自动收进托盘时会记住主窗口位置，下次打开时恢复。

- **改名**：双击列表里的游戏标题进入编辑，输入框会全选原名，回车保存；Esc 放弃，
  点别处也算保存。只改偏好里的 `name`——id、目录、部署记录都不动，所以引擎在跑或有未完成
  部署时也能改；名字只影响 `<根>\配置\<游戏名>\Engine.ini` 这条兜底配置源（显式写过
  `config_source` 的档案不受影响），空白名字或超过 60 字会被拒绝并保留原名。
- **切换显卡**（底栏「添加游戏」后面）：改系统里显卡的显示名称，只改注册表的 `DeviceDesc`，
  不动驱动、不改变真实能力。窗口里设备只读显示，目标名可编辑；**只支持单张 NVIDIA 显卡**
  （核显与 N 卡的 HD 音频功能都忽略，多张直接报错不猜），默认填 `NVIDIA GeForce RTX 5070`，
  之后用上次成功切换的名字。状态备份与 PS 工具同路径同字段
  （`%ProgramData%\Toggle-NvidiaDeviceName\state.json`），两个工具可以互相还原；
  没有备份时按驱动 `DriverDesc` 兜底还原。改名与还原都要重启才生效：**本次运行里改成功后**
  窗口里出现红字「立即重启电脑」（切换和还原都出现，重启电脑或重开启动器后消失）；
  如果随后又改回**本次运行开始时的名字**（净改动为零），提示与按钮直接消失，不用重启。
  点它先二次确认，再 `shutdown /r /t 10`；引擎正在跑（部署/恢复/游戏）时改名与重启都置灰。

- **扫描游戏**：先从 Steam / GOG / Epic 的平台记录与注册表发现安装位置。鸣潮、异环的
  安装位置确认后，按内置模板自动加入主列表。选择其他游戏后，启动器在后台查找其渲染 EXE，
  并预选唯一可信的候选。点击「确定」保存后回到主列表。
  Steam 游戏一律写成 **Steam 启动**（`steam.exe -applaunch <AppID>`，AppID 只从
  `appmanifest_*.acf` 读）；找不到 `Steam.exe` 时仍保存平台档案，部署后可等待用户手动启动。
  Epic 游戏写成 **Epic 启动**（`com.epicgames.launcher://apps/<AppName>?action=launch`，
  AppName 只从 `LauncherInstalled.dat` 读）；GOG 保持 Direct——DRM-free，直接起 EXE 就是正常方式。
  鸣潮这类"注册表只登记启动器、游戏本体装在别的盘"的情况（真机：启动器在
  `C:\Program Files\Wuthering Waves`，游戏在 `C:\Games\Wuthering Waves Game`）另有一层
  **浅层兜底**：在固定磁盘前 3 层里按模板的文件夹名找，且必须 `<目录>\<渲染 EXE>` 真的存在
  才算，找到多个只报歧义；实测 3 个固定磁盘只读 317 个目录、16 毫秒左右，有目录上限并跳过系统目录。
- **添加游戏**：浏览并选定目录后自动扫描候选，也可以直接输入路径后点「扫描目录」。
  扫描期间可取消，扫描结果可重试。目录在平台库里时自动改成平台启动：
  Steam（`<库>\steamapps\common\<installdir>` 且有匹配清单，`Steam.exe` 取注册表或库根）或
  Epic（`LauncherInstalled.dat` 里目录对得上，写 AppName）；两个平台都对不上才保持 Direct。
  已知的平台或官方入口不可用时，部署后等待用户手动打开游戏。
- **配置**：一个窗口包含「帧生成｜画质｜引擎｜路径｜高级」，默认打开帧生成，各页共用保存和取消。
  帧生成包含组件设置与 6 种代理。画质在确认 UE4／UE5 后开放，仍在本页选择游戏实际读取的配置目录。
  引擎识别和校准作用于当前草稿的渲染 EXE。路径页可纠正游戏目录内的渲染 EXE，并可选择单独的启动入口。
  「恢复自动识别」清除启动覆盖。配置绑定打开时的游戏；游戏运行或有待恢复部署时禁止更改，保存时再次核验。
- **仅启动** 在「配置 → 高级」开启，与「仅部署」互斥。两项都关闭时按原流程部署并启动。
  仅启动沿用游戏入口、进程监控和退出策略，可点「中止」或「结束」，全程不部署、不恢复，也不要求提供部署资源。
- **并发操作** 不同目录的游戏可以同时启动或部署，每行独立显示等待和运行状态。同一目录一次只能执行一个任务。
- **高级**：可按游戏勾选「仅部署」，保存后游戏行的「启动」改为「部署」。部署后不调用官方启动器、Steam、Epic 或手动覆盖入口，
  后台持续等待你从原入口启动游戏，没有 120 秒等待上限；界面提示「已部署，等待手动启动游戏」，不会自动隐藏。
  等待期间可点「中止并恢复」，游戏启动后的监控及退出策略保持原样。
  可另行勾选「游戏退出后保留部署」，默认退出后自动恢复；此选项同样适用于仅部署。勾选后，已核验的游戏会话结束时保留
  代理、资源链接和部署记录，可从原游戏入口再次启动。要撤销部署、重新部署或修改配置时，关闭游戏和独立官方启动器，
  再点游戏行的「恢复原状」。
  启动超时、中止或部分部署失败仍走原有的恢复流程。
  所有游戏均可在「配置 → 高级」勾选「自动关闭游戏官方启动器」。每个游戏独立保存，默认关闭，延迟默认 60 秒，可设为 1–3600 秒。
  关闭目标默认跟随「路径 → 启动入口」，鸣潮和异环的官方入口还会识别常驻启动器进程。入口是游戏本体、平台客户端或手动启动时，默认跳过。
  若要关闭其他独立启动器，点「选择启动器 EXE…」单独指定，游戏启动入口保持不变。指定目标失效时跳过，不回退。点「跟随启动入口」可恢复默认行为。
  从确认游戏渲染进程开始计时，提前退出或中止时取消。鸣潮热重启后重新计满设定时间。到期强制结束对应官方启动器进程，包括事先打开的实例。不会关闭游戏、更新程序、Steam、Epic 或 Rust 启动器。
  目标无法核验时跳过，操作结果写入 `logs/engine_*.log`，游戏监控与部署恢复继续运行。

  鸣潮的「热重启等待时间」默认 10 秒，可改为 1–3600 秒。游戏退出后在这段时间内重新启动，继续使用本次部署。
  如果热更新在等待结束后、自动恢复前的复查时已拉起同一路径的游戏，启动器会保留部署并继续监控。每次退出都重新等待。
  在 `logs/engine_*.log` 中可查看等待开始、检测到热重启、等待结束及恢复前接续的记录。
- 启动、恢复和结束游戏都交给独立的提权子进程。界面会显示等待授权、子进程已创建、
  引擎已接管或最终结果。取消 UAC、引擎会话占用和启动失败都有各自的提示。
  及时收到自动启动的接管确认后，「自动隐藏」收进托盘，「自动最小化」保留任务栏窗口，游戏退出后不会自动还原。「不隐藏」或等待手动启动时保持窗口原状。
  恢复和结束游戏完成后弹出结果卡片。
- 子进程创建后，等待接管确认 15 秒或等待恢复类操作结果 180 秒仍无消息，会提示等待超时，
  同时继续跟踪原子进程。迟到的接管确认不会再自动隐藏窗口。对一个正在处理的启动请求，
  仍可向同一游戏提交一次「中止并恢复」请求。交接报告在 `logs/ui-<操作>-<请求ID>.json`。
- **会话**：启用手动覆盖时使用所选 EXE，否则依次使用 Steam／Epic、内置官方启动器或游戏 EXE。
  直启子进程启动后 3 秒内退出时，继续在 120 秒启动窗口内寻找后续渲染实例。自动入口不可用时，
  界面提示从平时使用的入口打开游戏。普通启动在 120 秒内未发现游戏会恢复，仅部署模式持续等待，期间可点「中止并恢复」。
  「结束并恢复」仅结束路径核验通过的渲染程序和已知的独立官方启动器；单独填写的启动覆盖不增加结束目标。
  鸣潮按高级页设置等待热重启，异环在首次退出时结束会话。自动恢复允许官方启动器继续运行。
  引擎和界面按完整路径核验渲染进程，并持有可用的 Windows 等待句柄直到进程退出。
  枚举负责发现新实例，自动恢复前会重新核验目标均已退出。没有已核验目标在运行且存在路径暂不可读的同名进程时，
  会话监控默认每秒复查，最多等待 5 秒。若仍无法核验，保留部署记录并报告错误。
- **托盘**：左键单击图标 = 打开窗口，右键 = 菜单（显示窗口 / 打开日志目录 / 退出）。
  关闭主窗口会退出 GUI 进程，留下同一 EXE 的原生托盘进程。收进托盘后，托盘继续等引擎结果，
  启动失败时会自动打开窗口并显示原因。重新打开会读入已保存的设置并刷新游戏列表。
  正在编辑、扫描或等待恢复等操作时，窗口会提示先处理当前事项。「退出」会关闭界面和托盘，
  已接管的独立引擎继续监控游戏和恢复部署。普通最小化保留界面。
- **弹窗键盘操作**：Esc 取消或关闭最上层窗口，编辑草稿不会保存；下拉菜单打开时先关闭菜单。
  结果提示默认聚焦「确定」，按空格确认，可用 Tab 切换到「打开日志」。编辑窗口中的空格保持正常输入。
  显卡名称正在写入时仍须等待结果，不能关闭；重启确认中的 Esc 仅取消本次重启确认。
- **单实例 / 再次运行程序**：再次双击 `DlssgLauncher.exe` 会激活现有窗口，或者让托盘启动新的 GUI
  进程。托盘和 GUI 各持有独立的单实例锁，托盘唤醒使用命名事件，界面操作使用子进程管道。
- **中文字体**：用系统 `msyh.ttc`（18.8 MB），先只读**内存映射**再交给 egui（`FontData::from_blob`），
  不整块读进堆；映射不可用（字体缺失、无权限、空文件）时回退 `fs::read`。专用内存因此少约 18.9 MB，
  见 `docs/M4-REPORT.md` §6，实现见 `launcher-win/src/fontmap.rs`。

## 调试与验收入口

`--dry-run` 仅限 `--engine run` 和 `--engine restore`。预览不启动或结束游戏，也不修改部署，可写报告及状态文件。
恢复预览返回 `restore-preview` 和计划，实际恢复成功返回 `restored`。`stop`、`check` 或 `--gpu` 搭配 `--dry-run` 返回参数错误（退出码 2）。
`--skip-launch` 会实际部署并恢复，只跳过启动游戏。
本机游戏档案的 `deploy_only` 默认 `false`；设为 `true` 后，`--engine run` 仅部署并无限期等待手动启动。
它不增加 CLI 参数，不改变 `--dry-run`，也不覆盖 `--skip-launch` 的部署后立即恢复行为。

```powershell
# 引擎：只检查 / 真跑 / 恢复
DlssgLauncher.exe --engine check --report out.json
DlssgLauncher.exe --engine run --game <id> --root <运行根> --report out.json
DlssgLauncher.exe --engine restore --game <id> --root <运行根> --report out.json

# 显卡名称：只读状态 / 切换 / 还原 / 清旧备份（写操作必须提权；界面自己会拉起提权子进程）
DlssgLauncher.exe --gpu status  --report out.json
DlssgLauncher.exe --gpu apply   --name "NVIDIA GeForce RTX 5070" --report out.json
DlssgLauncher.exe --gpu restore --report out.json
DlssgLauncher.exe --gpu reset-state --report out.json

# 界面自检（开窗 hold 毫秒后自动关闭，写报告）
DlssgLauncher.exe --ui-selftest 2200 out.json

# 界面预览（不连引擎，只摆出某个界面，配合 tools/shot-ui.ps1 截图）
DlssgLauncher.exe --ui-preview restore-ok|restore-fail|framegen|quality|scan
```

真机探针（`--ignored`，默认不跑）：

```powershell
cd rust
# 引擎识别：需要 DLSSG_UE_PROBE=<游戏目录>、DLSSG_UE_PROBE_EXE=<渲染 EXE>
cargo test -p launcher-core --lib unreal -- --ignored --nocapture probe_real_game
# 扫描计时：分别测量安装发现和赛马娘日服渲染 EXE 扫描，不写偏好
cargo test -p launcher --bin DlssgLauncher scan -- --ignored --nocapture probe_real_scan
# 显卡名称：只读枚举本机 NVIDIA 显卡、状态备份与窗口初始按钮，不写注册表
cargo test -p launcher gpu -- --ignored --nocapture probe_real_gpu
```

## 与现有实现的关系

- 现有 PowerShell 实现（`启动脚本/`）**未改动**，仍是当前可用的唯一实现。
- 本目录所有脚本都只读现有源码；写操作只发生在 `rust/` 内与 `%TEMP%`。
- 计划与任务清单见 [plan/plan.md](plan/plan.md)（源：`plan/plan.json`）。

## 常用命令

```powershell
# 重新生成样本（管理员身份可补真实软链接样本）
powershell -NoProfile -ExecutionPolicy Bypass -File rust\tools\gen-fixtures.ps1

# 刷新函数级清单
powershell -NoProfile -ExecutionPolicy Bypass -File rust\tools\gen-parity-inventory.ps1

# 一键检查（fmt + clippy + test）
powershell -NoProfile -ExecutionPolicy Bypass -File rust\tools\check.ps1

# 实测 spike
cd rust\spike; cargo build --release
powershell -NoProfile -ExecutionPolicy Bypass -File rust\tools\measure-spike.ps1 -HoldMs 4000
```

“中止并恢复 / 结束并恢复”同时结束游戏与其官方启动器。鸣潮包含已记录入口旁数字版本目录内的 launcher_main.exe、launcher.exe 和 launcher_updater.exe，按完整路径核验；旧记录也使用记录中的启动器路径补足。Steam/Epic 客户端不作为结束目标。正常退出后的自动恢复策略不变。
