param(
    [string]$ExePath = "C:\Users\lenovo\.cache\t3-glass-hud-target\release\t3-glass-hud.exe",
    [string]$Version = "2.0.0-alpha.1"
)
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.IO.Compression.FileSystem

$distDir = Split-Path -Parent $MyInvocation.MyCommand.Path
if (-not (Test-Path -LiteralPath $ExePath)) {
    throw "未找到已编译的二进制文件：$ExePath"
}

$exeItem = Get-Item -LiteralPath $ExePath
$exeHash = (Get-FileHash -LiteralPath $ExePath -Algorithm SHA256).Hash.ToLowerInvariant()
$stage = Join-Path ([System.IO.Path]::GetTempPath()) ("t3-hud-pack-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $stage | Out-Null

try {
    Copy-Item -LiteralPath $ExePath -Destination (Join-Path $stage "t3-glass-hud.exe")
    $manifest = [ordered]@{
        version    = $Version
        arch       = "win-x64"
        exe_name   = "t3-glass-hud.exe"
        exe_size   = $exeItem.Length
        exe_sha256 = $exeHash
    } | ConvertTo-Json -Depth 4
    [System.IO.File]::WriteAllText((Join-Path $stage "manifest.json"), $manifest, [System.Text.UTF8Encoding]::new($false))

    $zipPath = Join-Path $distDir "t3-glass-hud-win-x64.zip"
    $zipTmp  = Join-Path $distDir "t3-glass-hud-win-x64.zip.tmp"
    Remove-Item -LiteralPath $zipTmp -Force -ErrorAction SilentlyContinue
    [System.IO.Compression.ZipFile]::CreateFromDirectory($stage, $zipTmp, [System.IO.Compression.CompressionLevel]::Optimal, $false)
    Move-Item -LiteralPath $zipTmp -Destination $zipPath -Force

    $zipHash = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $shaPath = Join-Path $distDir "t3-glass-hud-win-x64.sha256"
    [System.IO.File]::WriteAllText($shaPath, "$zipHash`r`n", [System.Text.ASCIIEncoding]::new())

    $zipSize = (Get-Item -LiteralPath $zipPath).Length
    Write-Host "Packed: $zipPath ($zipSize bytes)"
    Write-Host "ZIP SHA256: $zipHash"
    Write-Host "EXE SHA256: $exeHash ($($exeItem.Length) bytes)"
} finally {
    Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
}