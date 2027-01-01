# Hidden dev aid: screenshot the snake GUI window to a PNG.
$ErrorActionPreference = "Stop"
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public class Win {
    [StructLayout(LayoutKind.Sequential)]
    public struct RECT { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")]
    public static extern bool GetWindowRect(IntPtr hWnd, out RECT rect);
    [DllImport("user32.dll")]
    public static extern bool SetForegroundWindow(IntPtr hWnd);
    [DllImport("user32.dll")]
    public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")]
    public static extern int GetWindowThreadProcessId(IntPtr hWnd, out int pid);
    [DllImport("kernel32.dll")]
    public static extern int GetCurrentThreadId();
    [DllImport("user32.dll")]
    public static extern bool AttachThreadInput(int a, int b, bool attach);
    public static void Raise(IntPtr hWnd) {
        int pid = 0;
        int fg = GetWindowThreadProcessId(GetForegroundWindow(), out pid);
        int me = GetCurrentThreadId();
        AttachThreadInput(me, fg, true);
        SetForegroundWindow(hWnd);
        AttachThreadInput(me, fg, false);
    }
}
'@ -ReferencedAssemblies System.Windows.Forms
Add-Type -AssemblyName System.Drawing
$p = Get-Process snake -ErrorAction Stop
$h = $p.MainWindowHandle
Write-Host "hwnd: $h"
if ($h -eq 0) { Write-Host "no window"; exit 1 }
[Win]::Raise($h)
Start-Sleep -Milliseconds 400
$r = New-Object Win+RECT
[void][Win]::GetWindowRect($h, [ref]$r)
Write-Host "rect: $($r.Left),$($r.Top) $($r.Right)x$($r.Bottom)"
$w = $r.Right - $r.Left
$hh = $r.Bottom - $r.Top
$bmp = New-Object System.Drawing.Bitmap($w, $hh)
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen($r.Left, $r.Top, 0, 0, (New-Object System.Drawing.Size($w, $hh)))
$g.Dispose()
$out = Join-Path $PSScriptRoot "gui-shot.png"
$bmp.Save($out, [System.Drawing.Imaging.ImageFormat]::Png)
$bmp.Dispose()
Write-Host "saved $out"