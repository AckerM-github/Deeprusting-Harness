param(
    [string]$Prompt = '',
    [int]$WaitAfterKeys = 30,
    [string]$Tag = 'live',
    [int]$ClickYOffset = 96
)

$ErrorActionPreference = 'Continue'
$dir = 'D:\Code\deeprusting\apps\desktop'
$exe = Join-Path $dir 'target\debug\drust-desktop.exe'

$env:DRUST_HOME = 'D:\Code\deeprusting\.desktop-data'
$env:DRUST_BASE_URL = 'http://127.0.0.1:8000/v1'
$env:DRUST_MODEL = 'deepseek-v4-pro-qwen3.5-9b'

Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
public class LiveWin32 {
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT lpRect);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint dx, uint dy, uint data, UIntPtr extra);
    [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr value);
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left; public int Top; public int Right; public int Bottom; }
}
'@

[LiveWin32]::SetProcessDpiAwarenessContext([IntPtr](-4)) | Out-Null

Stop-Process -Name 'drust-desktop' -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 400

$app = Start-Process -FilePath $exe -PassThru
Write-Output ('app_pid=' + $app.Id)
$hwnd = [IntPtr]::Zero
for ($i = 0; $i -lt 80; $i++) {
    Start-Sleep -Milliseconds 250
    $p = Get-Process -Id $app.Id -ErrorAction SilentlyContinue
    if ($p -ne $null) {
        $p.Refresh()
        if ($p.MainWindowHandle -ne [IntPtr]::Zero) { $hwnd = $p.MainWindowHandle; break }
    }
}
if ($hwnd -eq [IntPtr]::Zero) { Write-Output 'RESULT=NO_WINDOW'; exit 2 }
Write-Output ('window_ready_after_ms=' + ($i * 250))

[LiveWin32]::ShowWindow($hwnd, 9) | Out-Null
[LiveWin32]::SetForegroundWindow($hwnd) | Out-Null
Start-Sleep -Milliseconds 2500

function Grab([string]$name) {
    $rect = New-Object LiveWin32+RECT
    [LiveWin32]::GetWindowRect($hwnd, [ref]$rect) | Out-Null
    $w = $rect.Right - $rect.Left
    $h = $rect.Bottom - $rect.Top
    $bmp = New-Object System.Drawing.Bitmap $w, $h
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.CopyFromScreen($rect.Left, $rect.Top, 0, 0, (New-Object System.Drawing.Size $w, $h))
    $path = Join-Path $dir ($name + '.png')
    $bmp.Save($path, [System.Drawing.Imaging.ImageFormat]::Png)
    $g.Dispose(); $bmp.Dispose()
    Write-Output ('shot=' + $name + '.png ' + $w + 'x' + $h + ' bytes=' + (Get-Item $path).Length)
}

Grab ($Tag + '-1-list')

$rect = New-Object LiveWin32+RECT
[LiveWin32]::GetWindowRect($hwnd, [ref]$rect) | Out-Null
$cx = [int](($rect.Left + $rect.Right) / 2)
$cy = [int]($rect.Bottom - $ClickYOffset)
[LiveWin32]::SetCursorPos($cx, $cy) | Out-Null
Start-Sleep -Milliseconds 300
# First click may only activate an unfocused window; the second reaches the control.
[LiveWin32]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero)
[LiveWin32]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
Start-Sleep -Milliseconds 600
[LiveWin32]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero)
[LiveWin32]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
Start-Sleep -Milliseconds 600
Write-Output ('clicked=' + $cx + ',' + $cy)

if ($Prompt -ne '') {
    $shell = New-Object -ComObject WScript.Shell
    Start-Sleep -Milliseconds 300
    $shell.SendKeys($Prompt)
    Start-Sleep -Milliseconds 900
    Grab ($Tag + '-2-typed')
    $shell.SendKeys('{ENTER}')
    Write-Output 'sent_enter'
    Start-Sleep -Seconds 4
    Grab ($Tag + '-3-running')
    Start-Sleep -Seconds $WaitAfterKeys
    Grab ($Tag + '-4-done')
}

$p = Get-Process -Id $app.Id -ErrorAction SilentlyContinue
if ($p -ne $null) {
    $p.Refresh()
    Write-Output ('alive=' + $p.Responding + ' ws_mb=' + [math]::Round($p.WorkingSet64 / 1MB, 1))
    Stop-Process -Id $app.Id -Force -ErrorAction SilentlyContinue
}
Write-Output 'RESULT=DONE'