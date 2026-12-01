param(
    [string]$LockFile = "D:\Code\deeprusting\apps\desktop\Cargo.lock",
    [string]$CacheDir = "$env:USERPROFILE\.cargo\registry\cache\index.crates.io-1949cf8c6b5b557f"
)
$ErrorActionPreference = 'Continue'

$lock = Get-Content $LockFile -Raw
$entries = [regex]::Matches($lock, '(?ms)^\[\[package\]\]\r?\nname = "([^"]+)"\r?\nversion = "([^"]+)"(.*?)(?=^\[\[package\]\]|\z)')
$pairs = @()
foreach ($m in $entries) {
    $name = $m.Groups[1].Value
    $ver = $m.Groups[2].Value
    $rest = $m.Groups[3].Value
    if ($rest -match 'source = "registry') {
        $pairs += [pscustomobject]@{ name = $name; ver = $ver; file = ($name + "-" + $ver + ".crate") }
    }
}
$have = @{}
Get-ChildItem $CacheDir -File -ErrorAction SilentlyContinue | ForEach-Object { $have[$_.Name] = $true }
$missing = @($pairs | Where-Object { -not $have.ContainsKey($_.file) })
Write-Output ("lock registry packages=" + $pairs.Count + " cached=" + $have.Count + " missing=" + $missing.Count)

$i = 0
$fail = @()
foreach ($m in $missing) {
    $i++
    $url = "https://static.crates.io/crates/" + $m.name + "/" + $m.file
    $dest = Join-Path $CacheDir $m.file
    $ok = $false
    for ($try = 1; $try -le 3 -and -not $ok; $try++) {
        try {
            $sw = [System.Diagnostics.Stopwatch]::StartNew()
            Invoke-WebRequest -Uri $url -UseBasicParsing -OutFile $dest -TimeoutSec 90
            $sw.Stop()
            Write-Output ("[" + $i + "/" + $missing.Count + "] OK " + $m.file + " " + [math]::Round($sw.Elapsed.TotalSeconds, 2) + "s")
            $ok = $true
        } catch {
            Write-Output ("[" + $i + "/" + $missing.Count + "] RETRY" + $try + " " + $m.file + " : " + $_.Exception.Message)
            Start-Sleep -Seconds 2
        }
    }
    if (-not $ok) { $fail += $m.file }
}

Write-Output ("PREFETCH_DONE missing=" + $missing.Count + " failures=" + $fail.Count)
if ($fail.Count -gt 0) { Write-Output ("FAILED: " + ($fail -join ",")) }
