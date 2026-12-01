# What Windows hit-tests at a client point of a process's main window:
# WM_NCHITTEST's answer (1 client, 2 caption/drag, 8 minimize, 9 maximize, 20 close).
param([int]$procId, [int]$x, [int]$y)
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class NcHit {
  public delegate bool EnumProc(IntPtr hwnd, IntPtr lp);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr lp);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
  [DllImport("user32.dll")] public static extern IntPtr SendMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] public static extern int GetWindowTextLength(IntPtr h);
  public struct POINT { public int X; public int Y; }
}
"@
$found = [IntPtr]::Zero
$cb = [NcHit+EnumProc]{ param($h, $l) $p = 0; [void][NcHit]::GetWindowThreadProcessId($h, [ref]$p); if ($p -eq $procId -and [NcHit]::IsWindowVisible($h) -and $script:found -eq [IntPtr]::Zero) { $script:found = $h }; $true }
[void][NcHit]::EnumWindows($cb, [IntPtr]::Zero)
if ($found -eq [IntPtr]::Zero) { 'no-window'; exit 1 }
$pt = New-Object NcHit+POINT; $pt.X = $x; $pt.Y = $y
[void][NcHit]::ClientToScreen($found, [ref]$pt)
$l = (($pt.Y -band 0xffff) -shl 16) -bor ($pt.X -band 0xffff)
[NcHit]::SendMessage($found, 0x84, [IntPtr]::Zero, [IntPtr]$l).ToInt64()
