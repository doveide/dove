# Window helper for the reel recorder. It only touches the windows of the pid
# it is given (a test dove started by lib/dove.mjs).
#   win.ps1 fg                    the foreground window's handle (to give back after park)
#   win.ps1 park <pid> <h> <w> <h2>  move that process's main window off every monitor, size its
#                                 window rectangle to w x h2 physical pixels, show it without
#                                 activating, take it off the taskbar, and give the foreground
#                                 back to window <h> if it took it
#   win.ps1 rect <pid>            that process's main window rectangle: "x y width height"
param([string]$op = 'fg', [long]$a = 0, [long]$b = 0, [int]$w = 0, [int]$h = 0)
Add-Type @"
using System;
using System.Text;
using System.Collections.Generic;
using System.Runtime.InteropServices;
public static class ReelWin {
    public delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr l);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
    [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr h);
    [DllImport("user32.dll", EntryPoint = "GetWindowLongPtrW")] public static extern IntPtr GetWindowLongPtr(IntPtr h, int index);
    [DllImport("user32.dll", EntryPoint = "SetWindowLongPtrW")] public static extern IntPtr SetWindowLongPtr(IntPtr h, int index, IntPtr value);
    [DllImport("user32.dll")] public static extern bool AttachThreadInput(uint from, uint to, bool attach);
    [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
    [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr value);
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int l, t, r, b; }
    // No taskbar button, not in Alt+Tab: WS_EX_TOOLWINDOW on, WS_EX_APPWINDOW off.
    public static void OffTaskbar(IntPtr h) {
        long ex = GetWindowLongPtr(h, -20).ToInt64();
        SetWindowLongPtr(h, -20, new IntPtr((ex | 0x80L) & ~0x40000L));
    }
    public static bool GiveForeground(IntPtr from, IntPtr to) {
        uint pid;
        uint owner = GetWindowThreadProcessId(from, out pid);
        uint me = GetCurrentThreadId();
        AttachThreadInput(me, owner, true);
        bool ok = SetForegroundWindow(to);
        AttachThreadInput(me, owner, false);
        return ok;
    }
    public static string Title(IntPtr h) { var s = new StringBuilder(256); GetWindowText(h, s, 256); return s.ToString(); }
    // The process's titled top-level windows; the main one is the largest.
    public static IntPtr MainOf(uint pid) {
        IntPtr best = IntPtr.Zero; long area = -1;
        EnumWindows((h, l) => {
            uint p; GetWindowThreadProcessId(h, out p);
            if (p == pid && Title(h).Length > 0) {
                RECT r; GetWindowRect(h, out r);
                long a = (long)(r.r - r.l) * (r.b - r.t);
                if (a > area) { area = a; best = h; }
            }
            return true;
        }, IntPtr.Zero);
        return best;
    }
}
"@
# Physical pixels, not the coordinates Windows scales for DPI-unaware processes
# (DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).
[void][ReelWin]::SetProcessDpiAwarenessContext([IntPtr](-4))
switch ($op) {
    'fg' { [ReelWin]::GetForegroundWindow().ToInt64() }
    'park' {
        $win = [ReelWin]::MainOf([uint32]$a)
        if ($win -eq [IntPtr]::Zero) { 'no window'; exit 1 }
        [void][ReelWin]::ShowWindow($win, 0)
        [ReelWin]::OffTaskbar($win)
        # HWND_BOTTOM, SWP_NOACTIVATE (0x10); then SW_SHOWNOACTIVATE.
        [void][ReelWin]::SetWindowPos($win, [IntPtr]1, 200, 30000, $w, $h, 0x10)
        [void][ReelWin]::ShowWindow($win, 4)
        $took = [ReelWin]::GetForegroundWindow() -eq $win
        if ($took -and $b -ne 0 -and [ReelWin]::IsWindow([IntPtr]$b)) { [void][ReelWin]::GiveForeground($win, [IntPtr]$b) }
        "parked took_foreground=$took"
    }
    'rect' {
        $win = [ReelWin]::MainOf([uint32]$a)
        $r = New-Object ReelWin+RECT
        [void][ReelWin]::GetWindowRect($win, [ref]$r)
        "$($r.l) $($r.t) $($r.r - $r.l) $($r.b - $r.t)"
    }
}
