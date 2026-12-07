#requires -Version 5.1
# Isolated fixtures only. No real game path or repository payload is modified.
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'ResourcePayload.ps1')
$sandbox = Join-Path ([IO.Path]::GetTempPath()) ('dlssg-tools-test-' + [guid]::NewGuid().ToString('N'))
[IO.Directory]::CreateDirectory($sandbox) | Out-Null
function Check([bool]$Condition, [string]$Message) { if (-not $Condition) { throw $Message } }
function Put([string]$Path, [string]$Text) {
    [IO.Directory]::CreateDirectory((Split-Path -Parent $Path)) | Out-Null
    [IO.File]::WriteAllText($Path, $Text, (New-Object Text.UTF8Encoding($false)))
}
function Must-Fail([scriptblock]$Action) {
    $failed = $false
    try { & $Action | Out-Null } catch { $failed = $true }
    Check $failed '操作应失败'
}
try {
    $source = Join-Path $sandbox 'source'
    $destination = Join-Path $sandbox 'destination'
    $rows = @()
    foreach ($relative in 'dlssg_sm86/sr/sr_kernels.dll', 'dlssg_sm86/sr/nvngx_dlss.dll', 'dlssg_sm86/rr/rr_kernels.dll', 'dlssg_sm86/rr/nvngx_dlssd.dll') {
        $path = Join-Path $source $relative
        Put $path 'new'
        Put (Join-Path $destination $relative) 'old'
        $rows += [pscustomobject]@{ path = $relative; bytes = 3; sha256 = (Get-FileHash -LiteralPath $path).Hash }
    }
    Put (Join-Path $source $rows[0].path) 'corrupt'
    Must-Fail { Install-PayloadFiles $source $destination $rows (Join-Path $sandbox 'bad-backup') }
    Check ((Get-Content -LiteralPath (Join-Path $destination $rows[0].path) -Raw) -eq 'old') '哈希错误改动了原件'
    Put (Join-Path $source $rows[0].path) 'new'
    Remove-Item -LiteralPath (Join-Path $source $rows[1].path)
    Must-Fail { Install-PayloadFiles $source $destination $rows (Join-Path $sandbox 'missing-backup') }
    Put (Join-Path $source $rows[1].path) 'new'
    # Inject exactly one replacement failure after the first successful replacement.
    $script:injected = $false
    function Copy-Item {
        param([string]$LiteralPath, [string]$Destination, [switch]$Force)
        if (-not $script:injected -and $LiteralPath -eq (Join-Path $source $rows[1].path) -and $Destination.StartsWith($destinationRoot)) {
            $script:injected = $true
            throw 'injected copy failure'
        }
        Microsoft.PowerShell.Management\Copy-Item -LiteralPath $LiteralPath -Destination $Destination -Force:$Force
    }
    $destinationRoot = $destination
    Must-Fail { Install-PayloadFiles $source $destination $rows (Join-Path $sandbox 'rollback-backup') }
    Check $script:injected '未触发中途失败'
    Remove-Item Function:\Copy-Item
    foreach ($row in $rows) { Check ((Get-Content -LiteralPath (Join-Path $destination $row.path) -Raw) -eq 'old') '回滚未恢复原件' }
    Install-PayloadFiles $source $destination $rows (Join-Path $sandbox 'success-backup')
    Assert-PayloadFiles $destination $rows
    Check (Test-Path -LiteralPath (Join-Path $sandbox 'success-backup/originals.json')) '未保存原件哈希'

    # Build a complete miniature repository to exercise the real packaging script.
    $fixture = Join-Path $sandbox 'repo'
    $tools = Join-Path $fixture 'rust/tools'
    [IO.Directory]::CreateDirectory($tools) | Out-Null
    foreach ($name in 'pack.ps1', 'ResourcePayload.ps1', 'Get-043Resources.ps1') { Copy-Item -LiteralPath (Join-Path $PSScriptRoot $name) -Destination $tools }
    foreach ($name in 'super-resolution-required.txt', 'ray-reconstruction-required.txt') {
        $target = Join-Path $fixture ('rust/crates/launcher-core/src/resources/' + $name)
        [IO.Directory]::CreateDirectory((Split-Path -Parent $target)) | Out-Null
        Copy-Item -LiteralPath (Join-Path $PSScriptRoot ('../crates/launcher-core/src/resources/' + $name)) -Destination $target
    }
    foreach ($row in $rows) { Put (Join-Path $fixture $row.path) 'new' }
    $proxy = Join-Path $fixture 'version.dll'
    Put $proxy 'base'
    $packageRows = $rows + [pscustomobject]@{ path = 'version.dll'; bytes = 4; sha256 = (Get-FileHash -LiteralPath $proxy).Hash }
    $lock = [pscustomobject]@{ version = '0.4.3-bugfix'; url = 'http://127.0.0.1:9/unavailable.zip'; sha256 = ('0' * 64); files = $packageRows }
    Put (Join-Path $fixture 'rust/resources/0.4.3.json') ($lock | ConvertTo-Json -Depth 5)
    Put (Join-Path $fixture 'rust/target/release/DlssgLauncher.exe') 'fake executable: version probing falls back to Cargo.toml'
    Put (Join-Path $fixture 'rust/crates/launcher/Cargo.toml') "version = `"0.3.1`""
    foreach ($relative in 'dlssg_sm86.ini', 'alternatives/winmm.dll', 'dlssg_sm86/runtime/nvngx_dlssg.dll', 'dlssg_sm86/backend/sm86_backend.dll', 'dlssg_sm86/kernels/fg_kernels.dll', 'dlssg_sm86/xefg/xefg_kernels.dll') { Put (Join-Path $fixture $relative) 'base' }
    foreach ($family in 'UE4', 'UE5') { foreach ($tier in '01', '02', '03', '04', '05') { Put (Join-Path $fixture "启动脚本/配置/虚幻通用分类/$family/$tier/Engine.ini") 'fixture' } }
    foreach ($game in '鸣潮', '异环') { Put (Join-Path $fixture "启动脚本/配置/$game/Engine.ini") 'fixture' }
    $out = Join-Path $sandbox 'packages'
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $tools 'pack.ps1') -Output $out -Compress zip > (Join-Path $sandbox 'pack.log') 2>&1
    Check ($LASTEXITCODE -eq 0) "打包测试失败，日志：$sandbox/pack.log"
    $package = Join-Path $out 'DlssgLauncher-v0.3.1'
    Assert-PayloadFiles (Join-Path $package 'bin') $rows
    Check (Test-Path -LiteralPath ($package + '.zip')) '未生成测试 ZIP'
    $manifest = Get-Content -LiteralPath (Join-Path $package 'package-manifest.json') -Raw -Encoding UTF8 | ConvertFrom-Json
    Check ($manifest.componentVersion -eq $lock.version) '包组件版本错误'
    Check ((Get-Content -LiteralPath (Join-Path $package 'README.txt') -Raw -Encoding UTF8).Contains($lock.version)) '包内说明缺少组件版本'
    foreach ($row in $rows) { Check (@($manifest.files | Where-Object { $_.path -eq ('bin\' + $row.path.Replace('/', '\')) }).Count -eq 1) 'SR/RR 清单缺失或重复' }
    $ErrorActionPreference = 'Continue' # Expected native failures write stderr in Windows PowerShell 5.1.
    foreach ($mode in 'light', 'sr') {
        & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $tools 'pack.ps1') -Mode $mode *> $null
        Check ($LASTEXITCODE -ne 0) '旧打包模式应明确拒绝'
    }
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $tools 'pack.ps1') -Mode full -Output $out -Compress max -Force > (Join-Path $sandbox 'pack-max.log') 2>&1
    Check ($LASTEXITCODE -eq 0) "全量 max 打包测试失败，日志：$sandbox/pack-max.log"
    Assert-PayloadFiles (Join-Path $package 'bin') $rows
    # Bad ZIP and unreachable download must leave existing resources and package intact.
    Put (Join-Path $sandbox 'bad.zip') 'bad archive'
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $tools 'Get-043Resources.ps1') -ArchivePath (Join-Path $sandbox 'bad.zip') *> $null
    Check ($LASTEXITCODE -ne 0) '错误 ZIP 应被拒绝'
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $tools 'Get-043Resources.ps1') *> $null
    Check ($LASTEXITCODE -ne 0) '下载失败应报错'
    Assert-PayloadFiles $fixture $rows
    $oldManifest = (Get-FileHash -LiteralPath (Join-Path $package 'package-manifest.json')).Hash
    Remove-Item -LiteralPath (Join-Path $fixture $rows[0].path)
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $tools 'pack.ps1') -Output $out -Force *> $null
    Check ($LASTEXITCODE -ne 0) '缺文件打包应失败'
    Check ((Get-FileHash -LiteralPath (Join-Path $package 'package-manifest.json')).Hash -eq $oldManifest) '失败打包覆盖了已有包'
    Write-Output "资源工具与全量 ZIP 测试通过：$sandbox"
}
finally {
    # Keep temporary fixtures and logs for review; never recursively delete computed paths here.
    if (Test-Path Function:\Copy-Item) { Remove-Item Function:\Copy-Item }
}
