# Hidden dev aid: post a WM_HSCROLL drag to the GUI's DPI trackbar so the
# slider -> command -> device path can be verified without foreground.
# Requires the app to run with RT_GUI_LOG=1 to see the result in
# %TEMP%\rt-gui-status.log.
param([int]$Pos = 3000)
$ErrorActionPreference = "Stop"
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public class Gui {
    [DllImport("user32.dll")]
    public static extern IntPtr FindWindowW(string cls, string title);
    [DllImport("user32.dll")]
    public static extern IntPtr GetWindow(IntPtr h, uint cmd);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    public static extern int GetClassName(IntPtr h, System.Text.StringBuilder s, int n);
    [DllImport("user32.dll")]
    public static extern bool PostMessageW(IntPtr h, uint msg, IntPtr w, IntPtr l);
    public static IntPtr FindTrackbar(IntPtr parent, int which) {
        IntPtr h = GetWindow(parent, 5);
        int n = 0;
        var sb = new System.Text.StringBuilder(256);
        while (h != IntPtr.Zero) {
            GetClassName(h, sb, 256);
            if (sb.ToString() == "msctls_trackbar32") {
                if (n == which) return h;
                n++;
            }
            h = GetWindow(h, 2);
        }
        return IntPtr.Zero;
    }
}
'@
$p = Get-Process snake -ErrorAction Stop
$h = $p.MainWindowHandle
if ($h -eq 0) { $h = [Gui]::FindWindowW("snake-gui", $null) }
if ($h -eq 0) { Write-Host "no window"; exit 1 }
$tb = [Gui]::FindTrackbar($h, 0)
Write-Host "hwnd=$h trackbar=$tb"
if ($tb -eq 0) { Write-Host "no trackbar"; exit 1 }
$w1 = [IntPtr]((5 -bor ($Pos -shl 16)))   # SB_THUMBTRACK + pos
[void][Gui]::PostMessageW($h, 0x0114, $w1, $tb)   # WM_HSCROLL
Start-Sleep -Milliseconds 120
[void][Gui]::PostMessageW($h, 0x0114, [IntPtr]8, $tb)  # SB_ENDSCROLL
Write-Host "posted drag to $Pos"