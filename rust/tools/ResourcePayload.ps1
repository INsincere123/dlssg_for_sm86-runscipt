#requires -Version 5.1
# Dot-source only: no network or repository writes on import.
Set-StrictMode -Version Latest
function Assert-PayloadFiles([string]$Root, $Files) {
    foreach ($row in $Files) {
        if ($row.path -notmatch '^(version\.dll|alternatives/(winmm|dbghelp|dinput8|dxgi|d3d12)\.dll|dlssg_sm86/(runtime|backend|kernels|xefg|sr|rr)/[a-z0-9_]+\.dll)$') { throw "非法资源路径：$($row.path)" }
        $path = Join-Path $Root $row.path
        $item = Get-Item -LiteralPath $path -Force -ErrorAction Stop
        if ($item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw "资源不是普通文件：$path" }
        if ($item.Length -ne $row.bytes -or (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -ne $row.sha256) { throw "资源大小或 SHA256 不符：$path" }
    }
}
function Assert-PayloadDestination([string]$Root, $Files) {
    $rootFull = [IO.Path]::GetFullPath($Root)
    foreach ($row in $Files) {
        $path = [IO.Path]::GetFullPath((Join-Path $rootFull $row.path))
        if (-not $path.StartsWith($rootFull.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) { throw '资源路径越界' }
        while ($path) {
            $item = Get-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue
            if ($item -and ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw "目的地包含链接：$path" }
            $parent = [IO.Path]::GetDirectoryName($path)
            if ($parent -eq $path) { break }
            $path = $parent
        }
    }
}
function Install-PayloadFiles([string]$Source, [string]$Destination, $Files, [string]$Backup) {
    Assert-PayloadFiles $Source $Files
    Assert-PayloadDestination $Destination $Files
    if (Test-Path -LiteralPath $Backup) { throw "备份目录已存在：$Backup" }
    [IO.Directory]::CreateDirectory($Backup) | Out-Null
    $previous = @()
    foreach ($row in $Files) {
        $target = Join-Path $Destination $row.path
        if (Test-Path -LiteralPath $target) {
            if ((Get-Item -LiteralPath $target).PSIsContainer) { throw "目的地是目录：$target" }
            $saved = Join-Path $Backup $row.path
            [IO.Directory]::CreateDirectory((Split-Path -Parent $saved)) | Out-Null
            $hash = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash
            Copy-Item -LiteralPath $target -Destination $saved
            if ((Get-FileHash -LiteralPath $saved -Algorithm SHA256).Hash -ne $hash) { throw '备份校验失败' }
            $previous += [pscustomobject]@{ path = $row.path; sha256 = $hash }
        }
    }
    ConvertTo-Json -InputObject @($previous) -Depth 4 | Set-Content -LiteralPath (Join-Path $Backup 'originals.json') -Encoding UTF8
    $attempted = @()
    try {
        foreach ($row in $Files) {
            $target = Join-Path $Destination $row.path
            [IO.Directory]::CreateDirectory((Split-Path -Parent $target)) | Out-Null
            $attempted += $row.path
            Copy-Item -LiteralPath (Join-Path $Source $row.path) -Destination $target -Force
        }
        Assert-PayloadFiles $Destination $Files
    }
    catch {
        $failure = $_
        foreach ($relative in $attempted) {
            $target = Join-Path $Destination $relative
            $saved = Join-Path $Backup $relative
            if (Test-Path -LiteralPath $saved) { Copy-Item -LiteralPath $saved -Destination $target -Force }
            else { Remove-Item -LiteralPath $target -Force -ErrorAction SilentlyContinue }
        }
        throw $failure
    }
}
