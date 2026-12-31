# Hidden dev aid: real synthetic mouse click at client coords of the GUI window.
param([int]$CX = 0, [int]$CY = 0)
$ErrorActionPreference = "Stop"
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public class Click {
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
    [StructLayout(LayoutKind.Sequential)]
    public struct MOUSEINPUT { public int dx, dy, mouseData, flags, time; public IntPtr dwExtraInfo; }
    [StructLayout(LayoutKind.Sequential)]
    public struct INPUT { public uint type; public MOUSEINPUT mi; }
    [DllImport("user32.dll")] public static extern uint SendInput(uint n, INPUT[] inputs, int size);
    public static void ClickAt(int x, int y) {
        SetCursorPos(x, y);
        System.Threading.Thread.Sleep(120);
        var down = new INPUT(); down.type = 0; down.mi.flags = 2; // LEFTDOWN
        var up = new INPUT(); up.type = 0; up.mi.flags = 4;   // LEFTUP
        INPUT[] arr = new INPUT[] { down, up };
        SendInput(2, arr, Marshal.SizeOf(typeof(INPUT)));
    }
}
'@
$p = Get-Process razer-tray -ErrorAction Stop
$h = $p.MainWindowHandle
if ($h -eq 0) { Write-Host "no window"; exit 1 }
[void][Click]::SetForegroundWindow($h)
Start-Sleep -Milliseconds 300
$pt = New-Object Click+POINT
$pt.X = $CX; $pt.Y = $CY
[void][Click]::ClientToScreen($h, [ref]$pt)
Write-Host "clicking screen $($pt.X),$($pt.Y)"
[Click]::ClickAt($pt.X, $pt.Y)