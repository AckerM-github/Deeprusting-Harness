<#
.SYNOPSIS
  Build the release desktop app and stage a portable folder plus a zip.
.DESCRIPTION
  Produces:
    dist\DeepRusting\DeepRusting.cmd   launcher that keeps data next to the exe
    dist\DeepRusting\drust-desktop.exe release binary
    dist\DeepRusting\data\settings.json template settings
    dist\DeepRusting\使用说明.txt
    dist\DeepRusting-<version>-win-x64.zip
#>
[CmdletBinding()]
param(
    [string]$Version = "0.1.0",
    [switch]$SkipUiBuild,
    [switch]$SkipReleaseBuild,
    [switch]$Offline
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$ui = Join-Path $root "apps\desktop\ui"
$app = Join-Path $root "apps\desktop"
$dist = Join-Path $root "dist"
$stage = Join-Path $dist "stage\DeepRusting"
$local = Join-Path $dist "DeepRusting"

function Invoke-Checked([string]$label, [scriptblock]$block) {
    & $block
    if ($LASTEXITCODE -ne 0) { throw "$label failed with exit code $LASTEXITCODE" }
}

if (-not $SkipUiBuild) {
    Write-Host "==> ui build"
    Push-Location $ui
    try {
        if (-not (Test-Path (Join-Path $ui "node_modules"))) {
            Invoke-Checked "npm ci" { cmd /c "npm ci" }
        }
        Invoke-Checked "npm run build" { cmd /c "npm run build" }
    }
    finally { Pop-Location }
}

if (-not $SkipReleaseBuild) {
    Write-Host "==> cargo build --release"
    # frontendDist is embedded at compile time; touching the crate root makes
    # cargo re-run the build script after a UI rebuild.
    (Get-Item (Join-Path $app "src\lib.rs")).LastWriteTime = Get-Date
    Push-Location $app
    try {
        $cargoArgs = @("build", "--release")
        if ($Offline) { $cargoArgs += "--offline" }
        Invoke-Checked "cargo build --release" { & cargo @cargoArgs }
    }
    finally { Pop-Location }
}

$exe = Join-Path $app "target\release\drust-desktop.exe"
if (-not (Test-Path $exe)) { throw "missing $exe; run without -SkipReleaseBuild" }

Write-Host "==> stage"
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Path (Join-Path $stage "data") -Force | Out-Null
# Keep the Chinese file name out of this script: a no-BOM PowerShell file is
# decoded as ANSI by 5.1, so the literal would not survive the copy anyway.
$readme = Get-ChildItem (Join-Path $root "packaging") -Filter "*.txt" | Select-Object -First 1
if (-not $readme) { throw "missing packaging\*.txt" }
Copy-Item $exe $stage
Copy-Item (Join-Path $root "packaging\DeepRusting.cmd") $stage
Copy-Item $readme.FullName (Join-Path $stage $readme.Name)
Copy-Item (Join-Path $root "packaging\settings.json") (Join-Path $stage "data")

New-Item -ItemType Directory -Path (Join-Path $local "data") -Force | Out-Null
Copy-Item $exe $local -Force
Copy-Item (Join-Path $root "packaging\DeepRusting.cmd") $local -Force
Copy-Item $readme.FullName (Join-Path $local $readme.Name) -Force
if (-not (Test-Path (Join-Path $local "data\settings.json"))) {
    Copy-Item (Join-Path $root "packaging\settings.json") (Join-Path $local "data")
}

Write-Host "==> zip"
$zip = Join-Path $dist ("DeepRusting-{0}-win-x64.zip" -f $Version)
if (Test-Path $zip) { Remove-Item $zip -Force }
# ZipFile rather than Compress-Archive: it writes the UTF-8 name flag, so the
# Chinese readme keeps its name when the zip is opened anywhere.
Add-Type -AssemblyName System.IO.Compression.FileSystem | Out-Null
[System.IO.Compression.ZipFile]::CreateFromDirectory(
    $stage,
    $zip,
    [System.IO.Compression.CompressionLevel]::Optimal,
    $true
)

$exeItem = Get-Item $exe
$exeHash = (Get-FileHash $exe -Algorithm SHA256).Hash
$zipItem = Get-Item $zip
$zipHash = (Get-FileHash $zip -Algorithm SHA256).Hash
$zipFiles = (Get-ChildItem $stage -Recurse -File).Count
Write-Host ""
Write-Host ("exe   {0}  {1:N0} bytes  sha256 {2}" -f $exeItem.Name, $exeItem.Length, $exeHash)
Write-Host ("zip   {0}  {1:N0} bytes  {2} files  sha256 {3}" -f $zipItem.Name, $zipItem.Length, $zipFiles, $zipHash)
Write-Host ("local {0}" -f $local)
Write-Host ("zip   {0}" -f $zip)

Remove-Item $stage -Recurse -Force
exit 0
