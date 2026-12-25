# Resize latency probe for Dizzy Spell on Windows.
# Widens and narrows the window with SetWindowPos and times, by polling a screen pixel just
# inside the new right edge of the client area, how long until the app has painted there.
# Usage: powershell -ExecutionPolicy Bypass -File resize-probe.ps1 -Label dx12-mailbox [-Steps 40]
param([string]$Label = "run", [int]$Steps = 40, [string]$Title = "Dizzy Spell")
Add-Type @"
using System; using System.Runtime.InteropServices; using System.Diagnostics; using System.Threading;
public static class RProbe {
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindow(string c, string t);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x, int y, int w, int hh, uint f);
  [DllImport("user32.dll")] public static extern IntPtr GetDC(IntPtr h);
  [DllImport("gdi32.dll")] public static extern uint GetPixel(IntPtr dc, int x, int y);
  public struct RECT { public int L, T, R, B; }
  public struct POINT { public int X; public int Y; }
  public static string Run(string title, int steps) {
    SetProcessDPIAware();
    IntPtr w = FindWindow(null, title);
    if (w == IntPtr.Zero) return "no window titled " + title;
    SetForegroundWindow(w); Thread.Sleep(300);
    RECT wr; GetWindowRect(w, out wr);
    int x0 = wr.L, y0 = wr.T, w0 = wr.R - wr.L, h0 = wr.B - wr.T;
    IntPtr dc = GetDC(IntPtr.Zero);
    var lat = new System.Collections.Generic.List<double>(); int missed = 0;
    for (int i = 0; i < steps; i++) {
      int width = w0 + ((i % 2 == 0) ? 60 : 0);
      SetWindowPos(w, IntPtr.Zero, x0, y0, width, h0, 0x0004 | 0x0010); // NOZORDER|NOACTIVATE
      // The pixel 20px inside the new client right edge, half way down.
      RECT cr; GetClientRect(w, out cr); POINT o = new POINT(); ClientToScreen(w, ref o);
      int px = o.X + cr.R - 20, py = o.Y + cr.B / 2;
      var sw = Stopwatch.StartNew();
      uint first = GetPixel(dc, px, py); bool seen = false;
      // Painted when the pixel is the app's light or dark background-ish (not the black or
      // stale pixel the resize uncovered): wait for it to change and then stay for 2 reads.
      uint last = first; int same = 0;
      while (sw.ElapsedMilliseconds < 1000) {
        uint p = GetPixel(dc, px, py);
        if (p != first) { if (p == last) { same++; if (same >= 2) { seen = true; break; } } else { same = 0; last = p; } }
      }
      if (seen) lat.Add(sw.Elapsed.TotalMilliseconds); else missed++;
      Thread.Sleep(120);
    }
    SetWindowPos(w, IntPtr.Zero, x0, y0, w0, h0, 0x0004 | 0x0010);
    lat.Sort();
    if (lat.Count == 0) return "missed all " + missed;
    return String.Format("resize n {0} unchanged {1} median {2:F1} p90 {3:F1} max {4:F1} ms",
      lat.Count, missed, lat[lat.Count/2], lat[(int)(lat.Count*0.9)], lat[lat.Count-1]);
  }
}
"@
"$Label`t" + [RProbe]::Run($Title, $Steps)
