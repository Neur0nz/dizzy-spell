# Hover latency probe for Dizzy Spell on Windows.
# Moves the pointer from row to row of the results list and times, by polling one screen
# pixel, how long until the row under it is painted with the hover colour.
# Usage: powershell -ExecutionPolicy Bypass -File hover-probe.ps1 -Label vulkan-fifo [-Moves 40]
param([string]$Label = "run", [int]$Moves = 40, [string]$Title = "Dizzy Spell")
Add-Type @"
using System; using System.Runtime.InteropServices; using System.Diagnostics; using System.Threading;
public static class Probe {
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindow(string c, string t);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
  [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern IntPtr GetDC(IntPtr h);
  [DllImport("gdi32.dll")] public static extern uint GetPixel(IntPtr dc, int x, int y);
  public struct POINT { public int X; public int Y; }
  public static string Run(string title, int moves) {
    SetProcessDPIAware();
    IntPtr w = FindWindow(null, title);
    if (w == IntPtr.Zero) return "no window titled " + title;
    SetForegroundWindow(w); Thread.Sleep(300);
    double s = GetDpiForWindow(w) / 96.0;
    POINT o = new POINT(); ClientToScreen(w, ref o);
    IntPtr dc = GetDC(IntPtr.Zero);
    int x = o.X + (int)(14 * s);
    var lat = new System.Collections.Generic.List<double>(); int missed = 0;
    SetCursorPos(o.X + (int)(400 * s), o.Y + (int)(30 * s)); Thread.Sleep(400);
    for (int i = 0; i < moves; i++) {
      int y = o.Y + (int)((133 + (i % 8) * 28) * s);
      uint before = GetPixel(dc, x, y);
      var sw = Stopwatch.StartNew();
      SetCursorPos(x + (int)(300 * s), y);
      bool seen = false;
      while (sw.ElapsedMilliseconds < 1000) { if (GetPixel(dc, x, y) != before) { seen = true; break; } }
      if (seen) lat.Add(sw.Elapsed.TotalMilliseconds); else missed++;
      Thread.Sleep(150);
    }
    lat.Sort();
    if (lat.Count == 0) return "scale " + s + " missed all " + missed;
    return String.Format("scale {0} n {1} missed {2} median {3:F1} p90 {4:F1} max {5:F1} ms",
      s, lat.Count, missed, lat[lat.Count/2], lat[(int)(lat.Count*0.9)], lat[lat.Count-1]);
  }
}
"@
"$Label`t" + [Probe]::Run($Title, $Moves)
