$ErrorActionPreference = 'Continue'
$dir = 'D:\Code\deeprusting\apps\desktop'
Set-Location $dir
Remove-Item 'run-cargo.out','run-cargo.err','window-shot.png','full-shot.png' -ErrorAction SilentlyContinue

Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
public class Win32Helper {
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT lpRect);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left; public int Top; public int Right; public int Bottom; }
}
'@

$swAll = [System.Diagnostics.Stopwatch]::StartNew()
$launcher = Start-Process -FilePath 'cmd.exe' -ArgumentList '/c "cargo run > run-cargo.out 2> run-cargo.err"' -PassThru -WindowStyle Hidden
Write-Output ('launcher_pid=' + $launcher.Id)

$app = $null
$appearMs = -1
for ($i = 0; $i -lt 360; $i++) {
    Start-Sleep -Milliseconds 250
    $app = Get-Process -Name 'drust-desktop' -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($app -ne $null) { $appearMs = $swAll.ElapsedMilliseconds; break }
}
if ($app -eq $null) {
    Write-Output 'RESULT=NO_APP_PROCESS'
    Write-Output ('cargo_run_wall_sec=' + [math]::Round($swAll.Elapsed.TotalSeconds, 1))
    Write-Output '--- run-cargo.err ---'
    Get-Content 'run-cargo.err' -ErrorAction SilentlyContinue | Select-Object -Last 40
    Write-Output '--- run-cargo.out ---'
    Get-Content 'run-cargo.out' -ErrorAction SilentlyContinue | Select-Object -Last 20
    exit 2
}

Write-Output ('app_pid=' + $app.Id)
Write-Output ('time_to_app_sec=' + [math]::Round($appearMs / 1000.0, 2))

# observe for 15 seconds after the process appeared
$aliveSamples = 0
for ($s = 0; $s -lt 15; $s++) {
    Start-Sleep -Seconds 1
    $cur = Get-Process -Id $app.Id -ErrorAction SilentlyContinue
    if ($cur -ne $null) { $aliveSamples++ }
}
$app = Get-Process -Id $app.Id -ErrorAction SilentlyContinue
$alive = ($app -ne $null)
Write-Output ('alive_after_15s=' + $alive + ' alive_samples=' + $aliveSamples + '/15')
if ($app -ne $null) {
    $app.Refresh()
    Write-Output ('responding=' + $app.Responding + ' cpu_sec=' + $app.TotalProcessorTime.TotalSeconds + ' ws_mb=' + [math]::Round($app.WorkingSet64 / 1MB, 1))
    Write-Output ('main_window_title=' + $app.MainWindowTitle)
    Write-Output ('main_window_handle=' + $app.MainWindowHandle)
    $h = $app.MainWindowHandle
    if ($h -ne 0) {
        [Win32Helper]::ShowWindow($h, 9) | Out-Null
        [Win32Helper]::SetForegroundWindow($h) | Out-Null
        Start-Sleep -Milliseconds 1200
        $rect = New-Object Win32Helper+RECT
        [Win32Helper]::GetWindowRect($h, [ref]$rect) | Out-Null
        $w = $rect.Right - $rect.Left
        $ht = $rect.Bottom - $rect.Top
        Write-Output ('window_rect=' + $rect.Left + ',' + $rect.Top + ',' + $w + 'x' + $ht + ' visible=' + [Win32Helper]::IsWindowVisible($h))
        $bounds = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
        $x0 = [math]::Max($rect.Left, 0)
        $y0 = [math]::Max($rect.Top, 0)
        $x1 = [math]::Min($rect.Right, $bounds.Width)
        $y1 = [math]::Min($rect.Bottom, $bounds.Height)
        $cw = $x1 - $x0
        $ch = $y1 - $y0
        if ($cw -gt 10 -and $ch -gt 10) {
            $bmp = New-Object System.Drawing.Bitmap $cw, $ch
            $g = [System.Drawing.Graphics]::FromImage($bmp)
            $g.CopyFromScreen($x0, $y0, 0, 0, (New-Object System.Drawing.Size $cw, $ch))
            $bmp.Save((Join-Path $dir 'window-shot.png'), [System.Drawing.Imaging.ImageFormat]::Png)
            $g.Dispose(); $bmp.Dispose()
            Write-Output ('window_shot=window-shot.png bytes=' + (Get-Item 'window-shot.png').Length)
        } else {
            Write-Output 'window_rect_out_of_screen'
        }
    }
    # full screen too
    $b = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $bmp2 = New-Object System.Drawing.Bitmap $b.Width, $b.Height
    $g2 = [System.Drawing.Graphics]::FromImage($bmp2)
    $g2.CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $b.Size)
    $bmp2.Save((Join-Path $dir 'full-shot.png'), [System.Drawing.Imaging.ImageFormat]::Png)
    $g2.Dispose(); $bmp2.Dispose()
    Write-Output ('full_shot=full-shot.png bytes=' + (Get-Item 'full-shot.png').Length)
}

# kill app then launcher tree
if ($app -ne $null) { Stop-Process -Id $app.Id -Force -ErrorAction SilentlyContinue; Start-Sleep -Seconds 1 }
Write-Output ('app_killed=' + (-not (Get-Process -Id $app.Id -ErrorAction SilentlyContinue)))
& taskkill /F /T /PID $launcher.Id 2>&1 | Out-Null
Start-Sleep -Seconds 1
Write-Output ('launcher_alive=' + ((Get-Process -Id $launcher.Id -ErrorAction SilentlyContinue) -ne $null))
Write-Output ('cargo_run_wall_sec=' + [math]::Round($swAll.Elapsed.TotalSeconds, 1))
Write-Output '--- run-cargo.err (tail 60) ---'
Get-Content 'run-cargo.err' -ErrorAction SilentlyContinue | Select-Object -Last 60
Write-Output '--- run-cargo.out (tail 20) ---'
Get-Content 'run-cargo.out' -ErrorAction SilentlyContinue | Select-Object -Last 20
Write-Output 'RESULT=DONE'
