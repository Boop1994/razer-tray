# Hidden dev aid: synthetic drag of the DPI trackbar (client x1,y1 -> x2,y2).
param([int]$X1 = 70, [int]$Y1 = 90, [int]$X2 = 150)
$ErrorActionPreference = "Stop"
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public class Drag {
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern int GetWindowThreadProcessId(IntPtr h, out int pid);
    [DllImport("kernel32.dll")] public static extern int GetCurrentThreadId();
    [DllImport("user32.dll")] public static extern bool AttachThreadInput(int a, int b, bool attach);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
    [StructLayout(LayoutKind.Sequential)]
    public struct MOUSEINPUT { public int dx, dy, mouseData, flags, time; public IntPtr dwExtraInfo; }
    [StructLayout(LayoutKind.Sequential)]
    public struct INPUT { public uint type; public MOUSEINPUT mi; }
    [DllImport("user32.dll")] public static extern uint SendInput(uint n, INPUT[] inputs, int size);
    static INPUT Mi(int flags) { var i = new INPUT(); i.type = 0; i.mi.flags = flags; return i; }
    public static void Do(IntPtr h, int ax, int ay, int bx, int by) {
        int fgPid = 0;
        int fgTid = GetWindowThreadProcessId(GetForegroundWindow(), out fgPid);
        int me = GetCurrentThreadId();
        AttachThreadInput(me, fgTid, true);
        SetForegroundWindow(h);
        System.Threading.Thread.Sleep(100);
        AttachThreadInput(me, fgTid, false);
        System.Threading.Thread.Sleep(200);
        var p = new POINT(); p.X = ax; p.Y = ay; ClientToScreen(h, ref p);
        SetCursorPos(p.X, p.Y); System.Threading.Thread.Sleep(150);
        SendInput(1, new INPUT[] { Mi(2) }, Marshal.SizeOf(typeof(INPUT))); // down
        System.Threading.Thread.Sleep(150);
        for (int t = 1; t <= 10; t++) {
            int x = p.X + (bx - ax) * t / 10, y = p.Y + (by - ay) * t / 10;
            SetCursorPos(x, y); System.Threading.Thread.Sleep(30);
        }
        System.Threading.Thread.Sleep(150);
        SendInput(1, new INPUT[] { Mi(4) }, Marshal.SizeOf(typeof(INPUT))); // up
    }
}
'@
$p = Get-Process snake -ErrorAction Stop
$h = $p.MainWindowHandle
if ($h -eq 0) { Write-Host "no window"; exit 1 }
[Drag]::Do($h, $X1, $Y1, $X2, $Y1)
Write-Host "drag done"