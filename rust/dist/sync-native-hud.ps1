param(
    [Parameter(Mandatory = $true)][string]$DistDir,
    [Parameter(Mandatory = $true)][string]$TargetBinDir
)
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.IO.Compression.FileSystem

$zipPath = Join-Path $DistDir "t3-glass-hud-win-x64.zip"
$shaPath = Join-Path $DistDir "t3-glass-hud-win-x64.sha256"

if (-not (Test-Path -LiteralPath $zipPath) -or -not (Test-Path -LiteralPath $shaPath)) {
    Write-Error "未找到云盘同步包（$zipPath）。请等待 Google 云盘同步完成后重试。"
    exit 1
}

$expectedZipHash = ([System.IO.File]::ReadAllText($shaPath)).Trim().ToLowerInvariant()
$actualZipHash = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
if (-not $expectedZipHash -or $actualZipHash -ne $expectedZipHash) {
    Write-Error "挂件同步包尚未同步完整（SHA-256 不一致）。请等待 Google 云盘完成同步后重试。"
    exit 1
}

New-Item -ItemType Directory -Force -Path $TargetBinDir | Out-Null
$targetExe = Join-Path $TargetBinDir "t3-glass-hud.exe"
$targetStamp = Join-Path $TargetBinDir "t3-glass-hud.sha256"

# Already synced to exact bundle hash
if ((Test-Path -LiteralPath $targetExe) -and (Test-Path -LiteralPath $targetStamp)) {
    $installedHash = ([System.IO.File]::ReadAllText($targetStamp)).Trim().ToLowerInvariant()
    if ($installedHash -eq $expectedZipHash) {
        exit 0
    }
}

$stage = Join-Path $TargetBinDir (".sync-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $stage | Out-Null

try {
    [System.IO.Compression.ZipFile]::ExtractToDirectory($zipPath, $stage)
    $stagedExe = Join-Path $stage "t3-glass-hud.exe"
    $manifestPath = Join-Path $stage "manifest.json"
    if (-not (Test-Path -LiteralPath $stagedExe) -or -not (Test-Path -LiteralPath $manifestPath)) {
        Write-Error "同步包内容不完整，请等待云盘同步完成后重试。"
        exit 1
    }
    $manifest = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
    $actualExeHash = (Get-FileHash -LiteralPath $stagedExe -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($manifest.exe_sha256 -and ($actualExeHash -ne $manifest.exe_sha256.ToLowerInvariant())) {
        Write-Error "解压后的程序校验失败，请重新同步。"
        exit 1
    }

    # Stop any running instance launched from the same target path before replacing
    $normTarget = [System.IO.Path]::GetFullPath($targetExe).ToLowerInvariant()
    Get-Process -Name "t3-glass-hud" -ErrorAction SilentlyContinue | ForEach-Object {
        try {
            if ($_.Path -and ([System.IO.Path]::GetFullPath($_.Path).ToLowerInvariant() -eq $normTarget)) {
                Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue
            }
        } catch {}
    }
    Start-Sleep -Milliseconds 150

    Move-Item -LiteralPath $stagedExe -Destination $targetExe -Force
    [System.IO.File]::WriteAllText($targetStamp, "$expectedZipHash`r`n", [System.Text.ASCIIEncoding]::new())

    $runCmd = (Get-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "T3 Glass HUD" -ErrorAction SilentlyContinue)."T3 Glass HUD"
    if ($runCmd -and $runCmd.Trim().ToLowerInvariant() -eq "`"$normTarget`" watch-t3") {
        Start-Process -FilePath $targetExe -ArgumentList "watch-t3" -WorkingDirectory $TargetBinDir -WindowStyle Hidden
    }
} finally {
    Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
}