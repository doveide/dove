# The window the `computer` scenario's worker drives: a small settings window
# ("Corner Shop till") at <x>,<y> physical px, off every monitor, never
# activated, off the taskbar. It records itself: every change of what it
# shows (PrintWindow, which draws a window off screen too) goes to <out> as
# frame-NNNNN.png, cropped to its visible frame, and frames.json lists each
# with its time (Unix ms) and its frame on screen. It prints its handle,
# and closes once <out>\stop exists.
#   testwin.ps1 <x> <y> <scale> <out>
param([int]$x, [int]$y, [double]$scale, [string]$out)
Add-Type -ReferencedAssemblies System.Windows.Forms, System.Drawing -TypeDefinition @"
using System;
using System.Drawing;
using System.Drawing.Imaging;
using System.IO;
using System.Text;
using System.Windows.Forms;
using System.Runtime.InteropServices;

public class ReelTarget : Form {
    [DllImport("user32.dll")] static extern bool PrintWindow(IntPtr h, IntPtr dc, uint flags);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr h, int attribute, out RECT r, int size);
    [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr value);
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int l, t, r, b; }

    readonly string dir;
    readonly float s;
    readonly Timer timer = new Timer();
    readonly StringBuilder index = new StringBuilder();
    readonly Label saved;
    byte[] last;
    int written;

    int S(float logical) { return (int)Math.Round(logical * s); }

    public ReelTarget(int x, int y, float scale, string dir) {
        this.dir = dir;
        s = scale;
        Text = "Corner Shop till";
        AutoScaleMode = AutoScaleMode.None;
        FormBorderStyle = FormBorderStyle.FixedSingle;
        MaximizeBox = false;
        MinimizeBox = false;
        ShowInTaskbar = false;
        StartPosition = FormStartPosition.Manual;
        BackColor = Color.FromArgb(250, 250, 250);
        Font = new Font("Segoe UI", 10f);
        ClientSize = new Size(S(440), S(292));
        Location = new Point(x, y);

        var heading = new Label { Text = "Checkout", Font = new Font("Segoe UI Semibold", 13f), AutoSize = true, Location = new Point(S(24), S(18)) };
        var about = new Label { Text = "What customers can do at the till.", ForeColor = Color.FromArgb(100, 100, 110), AutoSize = true, Location = new Point(S(24), S(50)) };
        Controls.Add(heading);
        Controls.Add(about);
        string[] options = { "Accept discount codes", "Email a receipt", "Ask for a tip" };
        for (int i = 0; i < options.Length; i++) {
            Controls.Add(new CheckBox { Text = options[i], AutoSize = true, Location = new Point(S(26), S(88 + 34 * i)) });
        }
        Controls.Add(new Label { BorderStyle = BorderStyle.Fixed3D, Location = new Point(S(24), S(204)), Size = new Size(S(392), 2) });
        saved = new Label { Text = "", ForeColor = Color.FromArgb(22, 128, 61), AutoSize = true, Location = new Point(S(24), S(236)) };
        Controls.Add(saved);
        var save = new Button { Text = "Save", Location = new Point(S(320), S(226)), Size = new Size(S(96), S(36)) };
        save.Click += delegate { saved.Text = "Saved \u2713  Discount codes are on"; };
        Controls.Add(save);

        timer.Interval = 33;
        timer.Tick += delegate { Tick(); };
        Shown += delegate {
            Console.Out.WriteLine(Handle.ToInt64());
            Console.Out.Flush();
            timer.Start();
        };
    }

    protected override bool ShowWithoutActivation { get { return true; } }

    protected override CreateParams CreateParams {
        get {
            var p = base.CreateParams;
            p.ExStyle |= 0x08000000; // WS_EX_NOACTIVATE
            return p;
        }
    }

    void Tick() {
        if (File.Exists(Path.Combine(dir, "stop"))) {
            timer.Stop();
            File.WriteAllText(Path.Combine(dir, "frames.json"), "{\"frames\":[" + index.ToString() + "]}");
            Close();
            return;
        }
        RECT window, frame;
        GetWindowRect(Handle, out window);
        if (DwmGetWindowAttribute(Handle, 9, out frame, Marshal.SizeOf(typeof(RECT))) != 0) frame = window; // DWMWA_EXTENDED_FRAME_BOUNDS
        int w = frame.r - frame.l, h = frame.b - frame.t;
        using (var whole = new Bitmap(window.r - window.l, window.b - window.t, PixelFormat.Format32bppArgb)) {
            using (var g = Graphics.FromImage(whole)) {
                IntPtr dc = g.GetHdc();
                PrintWindow(Handle, dc, 2); // PW_RENDERFULLCONTENT
                g.ReleaseHdc(dc);
            }
            using (var shown = whole.Clone(new Rectangle(frame.l - window.l, frame.t - window.t, w, h), PixelFormat.Format32bppArgb)) {
                var data = shown.LockBits(new Rectangle(0, 0, w, h), ImageLockMode.ReadWrite, PixelFormat.Format32bppArgb);
                var bytes = new byte[data.Stride * h];
                Marshal.Copy(data.Scan0, bytes, 0, bytes.Length);
                // Opaque: PrintWindow leaves alpha 0 where GDI drew; the frame's
                // edge comes out black (on screen DWM draws it as a light border).
                for (int i = 3; i < bytes.Length; i += 4) bytes[i] = 255;
                for (int py = 0; py < h; py++) {
                    for (int px = 0; px < w; px++) {
                        if (px > 2 && py > 2 && px < w - 3 && py < h - 3) continue;
                        int i = py * data.Stride + px * 4;
                        if (bytes[i] < 40 && bytes[i + 1] < 40 && bytes[i + 2] < 40) { bytes[i] = 196; bytes[i + 1] = 192; bytes[i + 2] = 190; }
                    }
                }
                Marshal.Copy(bytes, 0, data.Scan0, bytes.Length);
                shown.UnlockBits(data);
                if (last != null && Same(bytes, last)) return;
                last = bytes;
                string file = "frame-" + written.ToString("D5") + ".png";
                shown.Save(Path.Combine(dir, file), ImageFormat.Png);
                long t = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
                if (written > 0) index.Append(',');
                index.Append("{\"t\":" + t + ",\"file\":\"" + file + "\",\"rect\":[" + frame.l + "," + frame.t + "," + w + "," + h + "]}");
                written++;
            }
        }
    }

    static bool Same(byte[] a, byte[] b) {
        if (a.Length != b.Length) return false;
        for (int i = 0; i < a.Length; i++) if (a[i] != b[i]) return false;
        return true;
    }
}
"@
# Physical pixels (DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2), before any window.
[void][ReelTarget]::SetProcessDpiAwarenessContext([IntPtr](-4))
[System.Windows.Forms.Application]::EnableVisualStyles()
New-Item -ItemType Directory -Force -Path $out | Out-Null
[System.Windows.Forms.Application]::Run((New-Object ReelTarget($x, $y, [single]$scale, $out)))
