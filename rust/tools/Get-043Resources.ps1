#requires -Version 5.1
<#
.SYNOPSIS
    获取锁定版本的全部官方 DLL 资源，校验后备份并替换；不触碰游戏目录。
.PARAMETER ArchivePath
    可选本地官方 ZIP。省略则下载 ZIP；固定哈希与逐文件清单仍须匹配。
#>
[CmdletBinding()]
param([string]$ArchivePath)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'ResourcePayload.ps1')
$repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$lock = Get-Content -LiteralPath (Join-Path $PSScriptRoot '../resources/0.4.3.json') -Raw -Encoding UTF8 | ConvertFrom-Json
$work = Join-Path ([IO.Path]::GetTempPath()) ('dlssg-' + $lock.version + '-' + [guid]::NewGuid().ToString('N'))
[IO.Directory]::CreateDirectory($work) | Out-Null
try {
    if (-not $ArchivePath) {
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
        $ArchivePath = Join-Path $work 'release.zip'
        Invoke-WebRequest -UseBasicParsing -Uri $lock.url -OutFile $ArchivePath
    }
    if ((Get-FileHash -LiteralPath $ArchivePath -Algorithm SHA256).Hash -ne $lock.sha256) { throw '发布 ZIP SHA256 校验失败，原资源保持不变' }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead($ArchivePath)
    try {
        $manifestEntry = @($zip.Entries | Where-Object { $_.FullName -eq 'manifest.json' })
        $manifest = $null
        $manifestRequired = $lock.PSObject.Properties['manifestRequired']
        if ($manifestEntry.Count -eq 1) {
            $reader = New-Object IO.StreamReader($manifestEntry[0].Open())
            try { $manifest = $reader.ReadToEnd() | ConvertFrom-Json } finally { $reader.Dispose() }
            if ($manifest.bundle.version -ne $lock.version) { throw '包内版本不匹配' }
        } elseif ($manifestEntry.Count -ne 0 -or -not $manifestRequired -or $manifestRequired.Value -ne $false) {
            throw '官方包缺少唯一 manifest.json'
        }
        foreach ($row in $lock.files) {
            $entries = @($zip.Entries | Where-Object { $_.FullName -eq $row.path })
            if ($entries.Count -ne 1) { throw "发布包缺少唯一资源：$($row.path)" }
            if ($entries[0].Length -ne $row.bytes) { throw "包内资源大小不匹配：$($row.path)" }
            if ($null -ne $manifest) {
                $declared = @($manifest.files | Where-Object { $_.path -eq $row.path })
                if ($declared.Count -ne 1 -or $declared[0].sha256 -ne $row.sha256 -or $declared[0].size -ne $row.bytes) { throw "包内清单不匹配：$($row.path)" }
            }
            $target = Join-Path $work $row.path
            [IO.Directory]::CreateDirectory((Split-Path -Parent $target)) | Out-Null
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entries[0], $target)
        }
    } finally { $zip.Dispose() }
    Assert-PayloadFiles $work $lock.files
    $gitDir = Join-Path $repo '.git'
    if (-not (Test-Path -LiteralPath $gitDir -PathType Container)) { throw '仅供仓库 checkout 使用，未找到 .git 目录' }
    $backup = Join-Path $gitDir ('upgrade-backups/' + $lock.version + '-' + [guid]::NewGuid().ToString('N'))
    Install-PayloadFiles $work $repo $lock.files $backup
    Write-Output "$($lock.version) 全部 DLL 资源已补齐并校验。旧文件备份：$backup"
}
finally {
    $parent = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\')
    if ([IO.Path]::GetDirectoryName([IO.Path]::GetFullPath($work)).TrimEnd('\') -ne $parent) { throw '临时目录越界，保留现场' }
    Remove-Item -LiteralPath $work -Recurse -Force
}
