using System;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Imaging;
using System.IO;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using System.Windows.Forms;
using MotionWM.Desktop;

static class SettingsSmoke
{
    const int EM_GETCUEBANNER = 0x1502;
    const int WM_CLOSE = 0x0010;
    delegate bool EnumWindowsProc(IntPtr hwnd, IntPtr lParam);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern IntPtr SendMessage(IntPtr hwnd, int msg, StringBuilder wParam, int lParam);
    [DllImport("user32.dll")]
    static extern bool EnumWindows(EnumWindowsProc proc, IntPtr lParam);
    [DllImport("user32.dll")]
    static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint processId);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern int GetClassName(IntPtr hwnd, StringBuilder buffer, int maxCount);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern int GetWindowText(IntPtr hwnd, StringBuilder buffer, int maxCount);
    [DllImport("user32.dll")]
    static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")]
    static extern bool PostMessage(IntPtr hwnd, int msg, IntPtr wParam, IntPtr lParam);

    static bool CloseModalWithTitle(uint targetPid, string expectedTitle)
    {
        bool closed = false;
        EnumWindows(delegate(IntPtr hwnd, IntPtr lParam)
        {
            uint pid;
            GetWindowThreadProcessId(hwnd, out pid);
            if (pid != targetPid || !IsWindowVisible(hwnd)) return true;
            var cls = new StringBuilder(64);
            GetClassName(hwnd, cls, cls.Capacity);
            if (cls.ToString() != "#32770") return true;
            var title = new StringBuilder(256);
            GetWindowText(hwnd, title, title.Capacity);
            if (title.ToString() != expectedTitle) return true;
            PostMessage(hwnd, WM_CLOSE, IntPtr.Zero, IntPtr.Zero);
            closed = true;
            return false;
        }, IntPtr.Zero);
        return closed;
    }

    static bool RunDismissingErrorDialog(string expectedTitle, Action action)
    {
        uint pid = (uint)Process.GetCurrentProcess().Id;
        int dismissed = 0;
        int ticking = 0;
        var timer = new System.Threading.Timer(delegate(object state)
        {
            if (Interlocked.CompareExchange(ref ticking, 1, 0) != 0) return;
            try
            {
                if (CloseModalWithTitle(pid, expectedTitle))
                    Interlocked.Increment(ref dismissed);
            }
            finally { Interlocked.Exchange(ref ticking, 0); }
        }, null, 25, 25);
        try
        {
            action();
        }
        finally
        {
            using (var disposed = new ManualResetEvent(false))
            {
                timer.Dispose(disposed);
                disposed.WaitOne();
            }
        }
        return Volatile.Read(ref dismissed) > 0;
    }

    static string CueOf(TextBox box)
    {
        var _ = box.Handle;
        var sb = new StringBuilder(256);
        SendMessage(box.Handle, EM_GETCUEBANNER, sb, sb.Capacity);
        return sb.ToString();
    }
    static void Check(bool ok, string label)
    {
        if (!ok) throw new Exception(label);
        Console.WriteLine("PASS " + label);
    }

    static T Find<T>(Form f, string name) where T : Control
    {
        return (T)f.Controls.Find(name, true)[0];
    }

    const int Win = 0x5B, Shift = 0xA0, Ctrl = 0xA2, Alt = 0xA4, Back = 0x08, Escape = 0x1B, Left = 0x25;

    /// Presses keys while a field listens. Nobody else may hear of them.
    static void Press(KeyField field, params int[] keys)
    {
        field.Listen();
        foreach (int key in keys) if (!field.Press(key, true)) throw new Exception("a key went on: " + key);
        foreach (int key in keys) if (!field.Press(key, false)) throw new Exception("a release went on: " + key);
    }

    static void ShortcutLists()
    {
        string text = "[bindings]\n'shift + win + f12' = 'close' # mine\n\"Win+Q\" = \"launch wt.exe\"\n[niri.bindings]\n\"Win+O\" = \"unbind\"\n";
        var document = new Document(text);
        var niri = new Shortcuts(document, "niri");
        Func<Shortcuts, string, Shortcuts.Entry> with = (list, usual) => list.Entries.Find(e => e.Usual == usual);
        Check(with(niri, "Win+Q").Keys == "shift + win + f12" && with(niri, "Win+O").Keys == null &&
            with(new Shortcuts(document, "hyprland"), "Win+O").Keys == "Win+O", "read shortcuts of both styles and of one");
        niri.Give(with(niri, "Win+O"), "Win+O");
        Check(document.Text == text.Replace("\"Win+O\" = \"unbind\"\n", "") && with(niri, "Win+O").Keys == "Win+O",
            "a usual shortcut needs no line");
        niri.Give(with(niri, "Win+Q"), "Win+Q");
        Check(document.Get("niri.bindings", "Win+Q", "") == "close" && document.Get("niri.bindings", "Win+Shift+F12", "") == "unbind" &&
            document.Get("bindings", "Win+Q", "") == "launch wt.exe", "one style can differ from what counts for both");
        Check(niri.Give(with(niri, "Win+M"), "Win+Q") == "Close the window" && with(niri, "Win+Q").Keys == null, "tell what has lost its shortcut");
        niri.Reset();
        Check(document.Names("niri.bindings").Length == 0 && document.Names("bindings").Length == 2 &&
            new Shortcuts(new Document(""), "niri").Entries.TrueForAll(e => e.Keys == e.Usual), "go back to the usual shortcuts");
        // Shortcuts that somebody has written themselves stay, also those in the place of a usual one.
        document = new Document("[niri.bindings]\n\"Win+Q\" = \"launch wt.exe\"\n\"Win+F01\" = \"launch calc.exe\"\n");
        niri = new Shortcuts(document, "niri");
        Check(with(niri, "Win+Q").Keys == null && niri.Give(with(niri, "Win+Q"), "Ctrl+Q") == null &&
            document.Get("niri.bindings", "Win+Q", "") == "launch wt.exe" && document.Get("niri.bindings", "Ctrl+Q", "") == "close",
            "a launcher in the place of a usual shortcut stays");
        Check(niri.Give(with(niri, "Win+M"), "Win+F1") == "launch calc.exe" && document.Names("niri.bindings").Length == 4 &&
            document.Get("niri.bindings", "Win+F1", "") == "toggle-minimized", "F01 and F1 are the same key");
    }

    static void StackBarsSmoke()
    {
        Check(Bars.SanitizeTitle("\uF17A PC", "WindowsTerminal") == "PC",
            "SanitizeTitle strips BMP PUA icon prefix");
        Check(Bars.SanitizeTitle("\uDB80\uDC01 \uE0B0 - ", "WindowsTerminal") == "Windows Terminal",
            "SanitizeTitle strips supplementary PUA and falls back to humanized process name");
        Check(Bars.SanitizeTitle("MotionWM / Are have enough...", "T3 Code (Nightly)") == "MotionWM / Are have enough...",
            "SanitizeTitle preserves normal title separators");

        string primary, secondary;
        Bars.SplitTitle("New Tab - Google Chrome", "chrome", out primary, out secondary);
        Check(primary == "New Tab" && secondary == "",
            "SplitTitle strips trailing browser suffix");
        Bars.SplitTitle("MotionWM / PR #98", "T3 Code (Nightly)", out primary, out secondary);
        Check(primary == "MotionWM" && secondary == "PR #98",
            "SplitTitle splits slash separator into primary and secondary");
        Bars.SplitTitle("config.toml - MotionWM - Visual Studio Code", "code", out primary, out secondary);
        Check(primary == "config.toml" && secondary == "MotionWM",
            "SplitTitle strips editor suffix before splitting primary and secondary");
        Bars.SplitTitle("\uF17A PC", "WindowsTerminal", out primary, out secondary);
        Check(primary == "PC" && secondary == "",
            "SplitTitle sanitizes PUA icon prefix without inventing secondary");
        Bars.SplitTitle("Docs \u2014 MotionWM", "firefox", out primary, out secondary);
        Check(primary == "Docs" && secondary == "MotionWM",
            "SplitTitle splits em-dash separator");
        Bars.SplitTitle("Spec \u2013 Draft", "notepad", out primary, out secondary);
        Check(primary == "Spec" && secondary == "Draft",
            "SplitTitle splits en-dash separator");
        Bars.SplitTitle("Repo | PR #99", "chrome", out primary, out secondary);
        Check(primary == "Repo" && secondary == "PR #99",
            "SplitTitle splits pipe separator");
        Bars.SplitTitle("Administrator: pwsh.exe", "WindowsTerminal", out primary, out secondary);
        Check(primary == "Administrator" && secondary == "pwsh.exe",
            "SplitTitle splits colon separator");
        Bars.SplitTitle(null, "WindowsTerminal", out primary, out secondary);
        Check(primary == "Windows Terminal" && secondary == "",
            "SplitTitle falls back cleanly on null title");

        Check(Bars.ParseWinId("win-2") < Bars.ParseWinId("win-10") &&
              Bars.ParseWinId("win--5") == Int64.MaxValue &&
              Bars.ParseWinId("win- 2") == Int64.MaxValue &&
              Bars.ParseWinId("bad") == Int64.MaxValue,
            "ParseWinId orders numerically and rejects signed/whitespace/malformed IDs");

        double e25 = Bars.CubicBezierEase(0.25);
        double e50 = Bars.CubicBezierEase(0.50);
        double e75 = Bars.CubicBezierEase(0.75);
        Check(Bars.CubicBezierEase(0.0) == 0.0 &&
              Bars.CubicBezierEase(1.0) == 1.0 &&
              Bars.CubicBezierEase(-0.5) == 0.0 &&
              Bars.CubicBezierEase(1.5) == 1.0 &&
              Bars.CubicBezierEase(Double.NaN) == 0.0 &&
              Math.Abs(e25 - 0.84947) < 0.005 &&
              Math.Abs(e50 - 0.96624) < 0.005 &&
              Math.Abs(e75 - 0.99493) < 0.005 &&
              e50 > e25 && e75 > e50 && e75 < 1.0,
            "CubicBezierEase matches cubic-bezier(0.1, 0.9, 0.2, 1.0) accuracy, monotonicity, and clamping");

        var items = new[] {
            new Bars.Window { id = "win-1", handle = 0, title = "\uF17A PC", processName = "WindowsTerminal", isStackActive = false },
            new Bars.Window { id = "win-2", handle = 0, title = "MotionWM / Are have enough...", processName = "T3 Code (Nightly)", isStackActive = true, hasFocus = true },
            new Bars.Window { id = "win-3", handle = 0, title = "\uDB80\uDC01 \uE0B0 - ", processName = "code", isStackActive = false }
        };
        var roundedStyle = new Bars.BarStyle {
            Bg = Color.FromArgb(0x0a, 0x0e, 0x16),
            ActiveBg = Color.FromArgb(0x0e, 0x13, 0x1d),
            HoverBg = Color.FromArgb(0x19, 0x1d, 0x25),
            Text = Color.FromArgb(0xa3, 0xac, 0xbe),
            ActiveText = Color.FromArgb(0xa3, 0xac, 0xbe),
            Indicator = Color.FromArgb(206, 184, 248),
            CornerRadius = 8,
            HasExplicitActiveText = false
        };
        foreach (var spec in new[] {
            new { W = 1200, H = 34, S = 1.0 },
            new { W = 1200, H = 26, S = 1.25 },
            new { W = 1200, H = 20, S = 1.0 }
        })
        {
            int rawGap = spec.H >= 28
                ? Math.Max(3, (int)Math.Round(4.0 * spec.S))
                : Math.Max(2, (int)Math.Round(2.5 * spec.S));
            int barH = Math.Max(Math.Min(spec.H, 16), spec.H - rawGap);
            var activeTabRect = new RectangleF(1f + (spec.W - 2) / 3f, 1f, (spec.W - 2) / 3f, barH - 2f);
            RectangleF closeRect = Bars.CloseButtonRect(activeTabRect, spec.S);
            Check(!closeRect.IsEmpty &&
                  closeRect.Left > activeTabRect.Left &&
                  closeRect.Right < activeTabRect.Right &&
                  closeRect.Top > activeTabRect.Top &&
                  closeRect.Bottom < activeTabRect.Bottom,
                "CloseButtonRect lies strictly inside tab rect for " + spec.W + "x" + spec.H);

            using (var bmp = Bars.RenderBarBitmap(spec.W, spec.H, spec.S, roundedStyle, items, -1, true))
            {
                Check(bmp.PixelFormat == PixelFormat.Format32bppPArgb,
                    "RenderBarBitmap returns Format32bppPArgb for " + spec.W + "x" + spec.H);
                Check(bmp.GetPixel(0, 0).A == 0,
                    "rounded bar corner (0,0) is transparent for " + spec.W + "x" + spec.H);
                Check(bmp.GetPixel(600, spec.H - 1).A == 0,
                    "rounded bar bottom gap is transparent for " + spec.W + "x" + spec.H);
                Color interior = bmp.GetPixel(412, 3);
                Check(interior.A == 255 && interior.R == 0x0e && interior.G == 0x13 && interior.B == 0x1d,
                    "active tab interior is solid ActiveBg for " + spec.W + "x" + spec.H);
                Color nearBottom = bmp.GetPixel(412, barH - 3);
                Check(nearBottom.A == 255 && nearBottom.R == 0x0e && nearBottom.G == 0x13 && nearBottom.B == 0x1d,
                    "active tab has no bottom accent bar or glow for " + spec.W + "x" + spec.H);
            }
        }
        var squareStyle = roundedStyle;
        squareStyle.CornerRadius = 0;
        using (var bmp = Bars.RenderBarBitmap(1200, 34, 1.0, squareStyle, items, -1, true))
        {
            Check(bmp.PixelFormat == PixelFormat.Format32bppPArgb && bmp.GetPixel(0, 0).A == 255,
                "unrounded bar corner (0,0) is opaque");
        }

        var defaultSentinel = roundedStyle;
        defaultSentinel.Indicator = Color.FromArgb(255, 0, 255);
        defaultSentinel.HasExplicitIndicator = false;
        Check(defaultSentinel.Equals(roundedStyle),
            "BarStyle.Equals ignores Indicator when HasExplicitIndicator is false");

        var explicitIndicator = defaultSentinel;
        explicitIndicator.HasExplicitIndicator = true;
        var differentExplicitIndicator = explicitIndicator;
        differentExplicitIndicator.Indicator = Color.FromArgb(0, 255, 255);
        Check(!explicitIndicator.Equals(defaultSentinel) && !explicitIndicator.Equals(differentExplicitIndicator),
            "BarStyle.Equals compares HasExplicitIndicator and explicit Indicator ARGB");

        Func<Color, bool> isMagenta = delegate(Color c)
        {
            return c.A > 0 && c.R > 180 && c.G < 80 && c.B > 180;
        };
        using (var bmp = Bars.RenderBarBitmap(1200, 34, 1.0, defaultSentinel, items, -1, true))
        {
            int magentaCount = 0;
            for (int y = 0; y < bmp.Height; ++y)
            for (int x = 0; x < bmp.Width; ++x)
            {
                if (isMagenta(bmp.GetPixel(x, y))) magentaCount++;
            }
            Check(magentaCount == 0,
                "default bar with HasExplicitIndicator = false draws no indicator accent pixels");
        }
        using (var bmp = Bars.RenderBarBitmap(1200, 34, 1.0, explicitIndicator, items, -1, true))
        {
            int innerW = 1200 - 2;
            int activeLeft = 1 + innerW / 3;
            int activeRight = 1 + (2 * innerW) / 3;
            int barH = 34 - Math.Max(3, (int)Math.Round(4.0 * 1.0));
            int activeBottomMagenta = 0;
            int activeUpperMagenta = 0;
            int inactiveMagenta = 0;
            for (int y = 0; y < bmp.Height; ++y)
            for (int x = 0; x < bmp.Width; ++x)
            {
                if (!isMagenta(bmp.GetPixel(x, y))) continue;
                if (x >= activeLeft && x < activeRight)
                {
                    if (y >= barH - 4 && y < barH) activeBottomMagenta++;
                    else activeUpperMagenta++;
                }
                else
                {
                    inactiveMagenta++;
                }
            }
            Check(activeBottomMagenta > 0 && activeUpperMagenta == 0 && inactiveMagenta == 0,
                "explicit indicator draws accent pixels only along the bottom of the active tab");
        }
    }

    [STAThread]
    public static void Main(string[] args)
    {
        Application.EnableVisualStyles();
        string path = args[0], original = File.ReadAllText(path);
        Check(!new Document("[layout]\n\"smart_gaps\" = true").CanEdit &&
            !new Document("layout.smart_gaps = true").CanEdit &&
            !new Document("['layout']\nsmart_gaps = true").CanEdit &&
            !new Document("[niri]\nbindings = { \"Win+O\" = \"close\" }").CanEdit &&
            !new Document("[hyprland]\nbindings.\"Win+O\" = \"close\"").CanEdit &&
            !new Document("[tags]\nbindings = { \"Win+0\" = \"view-all-tags\" }").CanEdit &&
            !new Document("tags = { bindings = {} }").CanEdit &&
            !new Document("tag_rules = [{ tag = 1 }]").CanEdit &&
            !new Document("bindings = { \"Win+O\" = \"close\" }").CanEdit &&
            !new Document("[updates]\n\"check_on_startup\" = false").CanEdit &&
            !new Document("updates.check_on_startup = false").CanEdit &&
            !new Document("updates = { check_on_startup = false }").CanEdit &&
            !new Document("[app]\n\"always_run_as_admin\" = true").CanEdit &&
            !new Document("app.always_run_as_admin = true").CanEdit &&
            !new Document("app = { always_run_as_admin = true }").CanEdit &&
            !new Document("scratchpad = { special_mode = \"deck\" }").CanEdit &&
            !new Document("imports = [\"theme.toml\"]").CanEdit &&
            !new Document("optional_imports = [\"local.toml\"]").CanEdit &&
            !new Document("[scratchpad]\n\"special_mode\" = \"deck\"").CanEdit &&
            new Document("[scratchpad]\nspecial_mode = \"deck\"").CanEdit &&
            new Document("[app]\nalways_run_as_admin = true").CanEdit &&
            new Document("[appearance]\nupdates = false").CanEdit &&
            new Document("[updates]\ncheck_on_startup = false").CanEdit &&
            new Document("[niri]\n[niri.bindings]\n\"Win+O\" = \"close\"").CanEdit &&
            new Document("[tags]\n[tags.bindings]\n\"Win+0\" = \"view-all-tags\"\n[[tag_rules]]\ntag = 2\nmode = \"dwindle\"").CanEdit &&
            new Document("[bindings]\n'Alt+T' = 'launch wt'").CanEdit, "guard unsupported TOML keys");
        var escaped = new Document("[input]\nbare_win_message = \"a\\\\b\\\"c\\u0021\"");
        Check(escaped.Get("input", "bare_win_message", "") == "a\\b\"c!", "decode escaped TOML strings");
        var barDoc = new Document("[bar_compat]\nenabled = true\ntrusted_clients = [\n  'D:\\bar\\caelestia.exe', # primary\n  \"C:\\\\Program Files\\\\glzr.io\\\\Zebar\\\\zebar.exe\",\n]\n");
        string[] parsedBars = barDoc.GetStringArray("bar_compat", "trusted_clients");
        Check(barDoc.CanEdit && parsedBars.Length == 2 &&
            parsedBars[0] == @"D:\bar\caelestia.exe" &&
            parsedBars[1] == @"C:\Program Files\glzr.io\Zebar\zebar.exe",
            "read multiline trusted_clients array with comments");
        var multiPresetDoc = new Document("[input]\ntiled_resize_presets = [\n  \"33%\",\n  \"50%\",\n]\n");
        string[] parsedMultiPresets = multiPresetDoc.GetSizeArray("input", "tiled_resize_presets");
        Check(multiPresetDoc.CanEdit && parsedMultiPresets.Length == 2 &&
            parsedMultiPresets[0] == "33%" && parsedMultiPresets[1] == "50%",
            "multiline preset arrays in [input] remain editable by the form");
        barDoc.SetStringArray("bar_compat", "trusted_clients", new[] { @"C:\Program Files\glzr.io\Zebar\zebar.exe" });
        string[] updatedBars = barDoc.GetStringArray("bar_compat", "trusted_clients");
        Check(updatedBars.Length == 1 && updatedBars[0] == @"C:\Program Files\glzr.io\Zebar\zebar.exe" &&
            barDoc.Get("bar_compat", "enabled", "") == "true",
            "replace multiline trusted_clients while keeping sibling keys");
        var quotedSingle = new Document("[bar_compat]\n\"trusted_clients\" = ['C:\\Program Files\\glzr.io\\Zebar\\zebar.exe']\n");
        string[] parsedQuoted = quotedSingle.GetStringArray("bar_compat", "trusted_clients");
        Check(quotedSingle.CanEdit && parsedQuoted.Length == 1 &&
            parsedQuoted[0] == @"C:\Program Files\glzr.io\Zebar\zebar.exe",
            "read quoted single-line trusted_clients key");
        quotedSingle.SetStringArray("bar_compat", "trusted_clients", new[] { @"D:\bar\caelestia.exe" });
        Check(quotedSingle.Text.Contains("\"trusted_clients\" = ['D:\\bar\\caelestia.exe']") &&
            quotedSingle.Text.IndexOf("trusted_clients", quotedSingle.Text.IndexOf("trusted_clients") + 1) < 0,
            "replace quoted single-line trusted_clients without duplicating key");
        var quotedMulti = new Document("[bar_compat]\n'trusted_clients' = [\n  'D:\\bar\\caelestia.exe',\n]\nenabled = true\n");
        quotedMulti.SetStringArray("bar_compat", "trusted_clients", new[] { @"C:\Program Files\glzr.io\Zebar\zebar.exe", @"D:\bar\caelestia.exe" });
        string[] parsedMultiQuoted = quotedMulti.GetStringArray("bar_compat", "trusted_clients");
        Check(parsedMultiQuoted.Length == 2 &&
            quotedMulti.Text.Contains("'trusted_clients' = [") &&
            quotedMulti.Text.IndexOf("trusted_clients", quotedMulti.Text.IndexOf("trusted_clients") + 1) < 0 &&
            quotedMulti.Get("bar_compat", "enabled", "") == "true",
            "replace quoted multiline trusted_clients while preserving key spelling");
        var tripleQuoteDoc = new Document("[bar_compat]\nenabled = true\n");
        string tripleQuotePath = @"C:\O'''Brien\zebar.exe";
        tripleQuoteDoc.SetStringArray("bar_compat", "trusted_clients", new[] { tripleQuotePath });
        string[] parsedTriple = tripleQuoteDoc.GetStringArray("bar_compat", "trusted_clients");
        Check(tripleQuoteDoc.CanEdit && parsedTriple.Length == 1 && parsedTriple[0] == tripleQuotePath,
            "keep paths with triple apostrophes editable by the form");
        tripleQuoteDoc.SetStringArray("bar_compat", "trusted_clients", new string[0]);
        Check(tripleQuoteDoc.CanEdit && tripleQuoteDoc.GetStringArray("bar_compat", "trusted_clients").Length == 0,
            "remove path with triple apostrophes without breaking CanEdit");
        ShortcutLists();
        StackBarsSmoke();
        using (var f = new Settings(path))
        {
            var field = typeof(Settings).GetField("document", BindingFlags.Instance | BindingFlags.NonPublic);
            var doc = (Document)field.GetValue(f);
            var chromeTip = (ToolTip)typeof(Settings).GetField("chromeTip", BindingFlags.Instance | BindingFlags.NonPublic).GetValue(f);
            var pageTip = (ToolTip)typeof(Settings).GetField("pageTip", BindingFlags.Instance | BindingFlags.NonPublic).GetValue(f);
            var tabs = (Button[])typeof(Settings).GetField("tabs", BindingFlags.Instance | BindingFlags.NonPublic).GetValue(f);
            var saveBtn = Find<Button>(f, "save");
            var checkBtn = Find<Button>(f, "validate");
            var reloadBtn = Find<Button>(f, "reload");
            var reloadAppBtn = Find<Button>(f, "reload_app");

            // Initial placement stays centered inside both landscape and narrow portrait displays.
            Rectangle wide = Settings.CenteredBounds(new Rectangle(0, 0, 2880, 1752), new Size(1631, 1416), new Size(928, 770));
            Check(wide.Width == 1631 && wide.Height == 1416 && wide.Left == 624 && wide.Top == 168,
                "center settings cleanly on a wide primary display");
            Rectangle portrait = Settings.CenteredBounds(new Rectangle(-1080, 0, 1080, 1870), new Size(1631, 1416), new Size(928, 770));
            Check(portrait.Left >= -1080 && portrait.Right <= 0 && portrait.Top >= 0 && portrait.Bottom <= 1870 &&
                portrait.Width == 1080 && portrait.Height == 1416,
                "clamp and center settings inside a narrower negative-x portrait display");
            Check(f.StartPosition == FormStartPosition.Manual, "use manual start position so cursor display bounds are honored");

            // Chrome tooltips exist on all sidebar tabs and footer action buttons.
            bool allTabsTipped = true;
            foreach (var tab in tabs)
                if (String.IsNullOrEmpty(chromeTip.GetToolTip(tab))) allTabsTipped = false;
            Check(allTabsTipped &&
                !String.IsNullOrEmpty(chromeTip.GetToolTip(saveBtn)) &&
                !String.IsNullOrEmpty(chromeTip.GetToolTip(checkBtn)) &&
                !String.IsNullOrEmpty(chromeTip.GetToolTip(reloadBtn)) &&
                !String.IsNullOrEmpty(chromeTip.GetToolTip(reloadAppBtn)),
                "sidebar tabs, header reload button and footer buttons have tooltips");

            // Busy state disables footer and reload actions without disabling the form itself (avoids focus/repaint blink).
            var setBusy = typeof(Settings).GetMethod("SetBusy", BindingFlags.Instance | BindingFlags.NonPublic);
            setBusy.Invoke(f, new object[] { true });
            Check(f.Enabled && !saveBtn.Enabled && !checkBtn.Enabled && !reloadBtn.Enabled && !reloadAppBtn.Enabled,
                "busy state keeps form enabled while disabling footer and reload actions");
            setBusy.Invoke(f, new object[] { false });
            Check(f.Enabled && !saveBtn.Enabled && checkBtn.Enabled && reloadBtn.Enabled && reloadAppBtn.Enabled,
                "clearing busy state restores footer and reload actions cleanly");

            var reloadGate = new TaskCompletionSource<string>();
            bool reloadCalled = false;
            Task reloadTask = f.ReloadAppAsync(delegate
            {
                reloadCalled = true;
                return reloadGate.Task;
            });
            Check(reloadCalled && !reloadAppBtn.Enabled, "ReloadAppAsync invokes delegate and disables reload_app while in flight");
            reloadGate.SetResult(null);
            reloadTask.GetAwaiter().GetResult();
            Check(reloadAppBtn.Enabled, "ReloadAppAsync re-enables reload_app on completion");

            bool fakeStartup = false;
            bool lastStartupEnable = false;
            bool lastStartupAdmin = false;
            int startupWriteCount = 0;
            bool cancelNextStartup = false;
            f.StartupReader = delegate { return fakeStartup; };
            f.StartupWriter = delegate(bool enable, bool admin)
            {
                if (cancelNextStartup) throw new OperationCanceledException("cancelled");
                startupWriteCount++;
                lastStartupEnable = enable;
                lastStartupAdmin = admin;
                fakeStartup = enable;
            };
            for (int i = 0; i < 7; i++) f.Navigate(i);
            Check(doc.Text == original, "opening all seven pages is read-only");

            // Typing directly into a NumericUpDown (including its inner edit box) enables Save immediately.
            f.Navigate(1);
            var borderField = Find<NumericUpDown>(f, "border_width");
            Check(!saveBtn.Enabled, "save starts disabled before any edits");
            Check(!String.IsNullOrEmpty(pageTip.GetToolTip(borderField)) &&
                borderField.Controls.Count > 1 &&
                !String.IsNullOrEmpty(pageTip.GetToolTip(borderField.Controls[1])),
                "numeric fields and their inner edit box have tooltips");
            borderField.Controls[1].Text = "4";
            Check(saveBtn.Enabled && doc.Get("appearance", "border_width", "") == "4",
                "typing a number enables Save immediately without waiting for focus loss");
            borderField.Controls[1].Text = "99";
            Check(doc.Get("appearance", "border_width", "") == "12",
                "typing an above-maximum number clamps the document value cleanly");
            borderField.Controls[1].Text = "";
            Check(doc.Get("appearance", "border_width", "") == "12",
                "clearing a numeric box does not corrupt the configuration");
            borderField.Controls[1].Text = "0";
            Check(doc.Get("appearance", "border_width", "") == "0" && !saveBtn.Enabled,
                "restoring the original numeric text disables Save again");

            var opacityField = Find<NumericUpDown>(f, "focused_opacity");
            opacityField.Controls[1].Text = "8";
            Check(saveBtn.Enabled && doc.Get("appearance", "focused_opacity", "") == "10" &&
                opacityField.Controls[1].Text == "8",
                "typing the first digit of a bounded number preserves the typed text while enabling Save");
            opacityField.Controls[1].Text = "85";
            Check(doc.Get("appearance", "focused_opacity", "") == "85",
                "completing a multi-digit bounded number writes the full typed value");
            opacityField.Controls[1].Text = "100";
            Check(!saveBtn.Enabled, "restoring focused_opacity to 100 clears dirty state");

            // Verify tooltips exist on every control across pages 0..4 (including Hyprland and Niri layout modes).
            Action<string[]> checkTips = delegate(string[] names)
            {
                foreach (string name in names)
                {
                    var ctrl = Find<Control>(f, name);
                    Check(!String.IsNullOrEmpty(pageTip.GetToolTip(ctrl)), "tooltip present on " + name);
                }
            };
            f.Navigate(0);
            checkTips(new[] { "style", "default_mode", "scrolling_columns", "local_workspaces_per_monitor",
                "max_workspaces_per_monitor", "persistent_empty_workspaces", "smart_gaps",
                "inner_logical_px", "outer_logical_px", "reserved_top_logical_px",
                "reserved_bottom_logical_px", "reserved_left_logical_px", "reserved_right_logical_px" });
            f.Navigate(1);
            checkTips(new[] { "borders_enabled", "focused_border_enabled", "unfocused_border_enabled",
                "focused_border_hex", "unfocused_border_hex", "border_width",
                "rounded_corners", "custom_border_radius", "grouped_borders", "light_mode_borders",
                "stack_tabs", "stack_bar_height", "stack_bar_rounded", "stack_bar_bg_hex",
                "stack_bar_active_bg_hex", "stack_bar_hover_bg_hex", "stack_bar_text_hex",
                "shadows_enabled", "backdrop",
                "focused_opacity", "unfocused_opacity",
                "hover_highlight", "hide_title_bars", "hide_taskbar", "hide_inactive_workspace_windows", "enabled",
                "trusted_clients", "add_zebar", "browse_bar", "remove_bar" });
            f.Navigate(2);
            checkTips(new[] { "enabled", "follow_windows", "renderer", "workspace_easing",
                "window_easing", "open_style", "close_style", "move_style", "workspace_style",
                "scratchpad_style", "zoom_start_percent", "workspace_switch_ms", "move_and_follow_ms",
                "monitor_transfer_ms", "open_ms", "close_ms", "small_adjustment_ms", "reflow_or_swap_ms",
                "swap_ms", "border_ms", "gpu_surface_cache", "adaptive_repaint_protection" });
            f.Navigate(3);
            checkTips(new[] { "focus_follows_cursor", "mouse_follows_focus", "drag_with_win",
                "resize_step_percent", "floating_move_step_percent",
                "tiled_resize_step", "floating_resize_step", "floating_move_step",
                "tiled_resize_presets", "floating_resize_presets",
                "route_launcher_to_cursor_monitor", "bare_win_message",
                "jump_labels", "overview_jump_labels", "jump_active_monitor_only",
                "scope", "replace_alt_tab", "show_minimized", "show_thumbnails", "max_visible_cards" });
            f.Navigate(6);
            Check(Find<Label>(f, "about_version").Text.StartsWith("MotionWM "), "about page displays MotionWM version");
            Check(Find<Label>(f, "about_runtime").Text.Contains("GPL-3.0-only"), "about page displays license and runtime info");
            Check(Startup.FormatVersion(new Version(0, 2, 6, 0)) == "v0.2.6" &&
                Startup.FormatVersion(new Version(0, 0, 0, 0)) == null &&
                Startup.FormatVersion(null) == null, "Startup.FormatVersion formats semantic versions and ignores 0.0.0");
            checkTips(new[] { "open_github", "open_releases", "open_config_folder",
                "start_with_windows", "always_run_as_admin", "check_on_startup", "auto_install" });
            var startupToggle = Find<CheckBox>(f, "start_with_windows");
            Check(!startupToggle.Checked, "start_with_windows reads initial state from StartupReader");
            string beforeStartupText = doc.Text;
            startupToggle.Checked = true;
            Check(startupWriteCount == 1 && lastStartupEnable && !lastStartupAdmin && doc.Text == beforeStartupText,
                "toggling start_with_windows invokes StartupWriter without dirtying config.toml");
            cancelNextStartup = true;
            startupToggle.Checked = false;
            cancelNextStartup = false;
            Check(startupToggle.Checked && startupWriteCount == 1,
                "cancelling start_with_windows elevation cleanly reverts the toggle");
            startupToggle.Checked = false;
            Check(!startupToggle.Checked && startupWriteCount == 2 && !lastStartupEnable,
                "disabling start_with_windows invokes StartupWriter(false)");
            f.Navigate(4);
            checkTips(new[] { "shown_style", "Win+Q", "reset_shortcuts" });
            var stylePicker = Find<Control>(f, "shown_style");
            setBusy.Invoke(f, new object[] { true });
            Check(!stylePicker.Enabled, "shortcut style selector disables while save/validation is busy");
            setBusy.Invoke(f, new object[] { false });
            Check(stylePicker.Enabled, "shortcut style selector re-enables after busy finishes");

            // Edits made while Save is in flight must stay dirty, and same-page refreshes must not be dropped.
            f.Navigate(1);
            var inflightBorder = Find<NumericUpDown>(f, "border_width");
            inflightBorder.Controls[1].Text = "4";
            var gate = new TaskCompletionSource<string>();
            string submittedText = null;
            Task saveTask = f.ValidateAndSaveAsync(true, delegate(string p, string oldText, string newText, bool apply)
            {
                submittedText = newText;
                return gate.Task;
            });
            inflightBorder.Controls[1].Text = "7";
            Find<CheckBox>(f, "custom_border_radius").Checked = true;
            f.Navigate(1);
            Check(f.Controls.Find("border_radius", true).Length == 0,
                "same-page refresh defers cleanly while save is in flight");
            gate.SetResult(null);
            saveTask.GetAwaiter().GetResult();
            var origField = typeof(Settings).GetField("original", BindingFlags.Instance | BindingFlags.NonPublic);
            string newOriginal = (string)origField.GetValue(f);
            Check(newOriginal == submittedText &&
                doc.Get("appearance", "border_width", "") == "7" &&
                saveBtn.Enabled &&
                f.Controls.Find("border_radius", true).Length == 1,
                "in-flight edit stays dirty against submitted snapshot and deferred same-page refresh executes");
            origField.SetValue(f, original);
            doc.Text = original;

            // ReloadAppWithPromptAsync handles Cancel, No (discard), Yes (save succeeds), and Yes (save fails).
            f.Navigate(1);
            var promptBorder = Find<NumericUpDown>(f, "border_width");
            promptBorder.Controls[1].Text = "5";
            Check(saveBtn.Enabled && doc.Text != original, "setup dirty state for ReloadAppWithPromptAsync tests");

            bool cancelValidatorRan = false;
            bool cancelReloaderRan = false;
            f.ReloadAppWithPromptAsync(
                delegate { return DialogResult.Cancel; },
                delegate(string p, string oldText, string newText, bool apply)
                {
                    cancelValidatorRan = true;
                    return Task.FromResult<string>(null);
                },
                delegate
                {
                    cancelReloaderRan = true;
                    return Task.FromResult<string>(null);
                }).GetAwaiter().GetResult();
            Check(!cancelValidatorRan && !cancelReloaderRan &&
                doc.Get("appearance", "border_width", "") == "5" && saveBtn.Enabled,
                "ReloadAppWithPromptAsync Cancel skips validator and reloader and keeps edits dirty");

            bool noValidatorRan = false;
            bool noReloaderRan = false;
            f.ReloadAppWithPromptAsync(
                delegate { return DialogResult.No; },
                delegate(string p, string oldText, string newText, bool apply)
                {
                    noValidatorRan = true;
                    return Task.FromResult<string>(null);
                },
                delegate
                {
                    noReloaderRan = true;
                    return Task.FromResult<string>(null);
                }).GetAwaiter().GetResult();
            Check(!noValidatorRan && noReloaderRan &&
                doc.Text == original && !saveBtn.Enabled,
                "ReloadAppWithPromptAsync No discards unsaved edits, reloads from disk, and runs reloader");

            f.Navigate(1);
            Find<NumericUpDown>(f, "border_width").Controls[1].Text = "6";
            bool yesValidatorRan = false;
            bool yesApply = false;
            bool yesReloaderRan = false;
            f.ReloadAppWithPromptAsync(
                delegate { return DialogResult.Yes; },
                delegate(string p, string oldText, string newText, bool apply)
                {
                    yesValidatorRan = true;
                    yesApply = apply;
                    return Task.FromResult<string>(null);
                },
                delegate
                {
                    yesReloaderRan = true;
                    return Task.FromResult<string>(null);
                }).GetAwaiter().GetResult();
            Check(yesValidatorRan && yesApply && yesReloaderRan && !saveBtn.Enabled,
                "ReloadAppWithPromptAsync Yes with valid save applies, clears dirty state, and runs reloader");

            origField.SetValue(f, original);
            doc.Text = original;
            f.Navigate(1);
            Find<NumericUpDown>(f, "border_width").Controls[1].Text = "8";
            string dirtyBeforeFail = doc.Text;
            bool failValidatorRan = false;
            bool failReloaderRan = false;
            bool dismissedError = RunDismissingErrorDialog(f.Text, delegate
            {
                f.ReloadAppWithPromptAsync(
                    delegate { return DialogResult.Yes; },
                    delegate(string p, string oldText, string newText, bool apply)
                    {
                        failValidatorRan = true;
                        var failed = new TaskCompletionSource<string>();
                        failed.SetException(new InvalidDataException("simulated reload save failure"));
                        return failed.Task;
                    },
                    delegate
                    {
                        failReloaderRan = true;
                        return Task.FromResult<string>(null);
                    }).GetAwaiter().GetResult();
            });
            Check(failValidatorRan && !failReloaderRan &&
                doc.Text == dirtyBeforeFail && saveBtn.Enabled &&
                (string)origField.GetValue(f) == original && dismissedError,
                "ReloadAppWithPromptAsync Yes with failing validator skips reloader and keeps edits dirty");

            origField.SetValue(f, original);
            doc.Text = original;

            f.Navigate(0);
            Find<CheckBox>(f, "smart_gaps").Checked = true;
            Find<NumericUpDown>(f, "scrolling_columns").Value = 3;
            Find<NumericUpDown>(f, "inner_logical_px").Value = 19;
            Find<NumericUpDown>(f, "reserved_top_logical_px").Value = 40;
            Find<NumericUpDown>(f, "reserved_bottom_logical_px").Value = 12;
            var layout = Find<ComboBox>(f, "default_mode");
            layout.SelectedIndex = layout.FindStringExact("Deck");
            Check(doc.Get("layout","default_mode","") == "deck", "deck layout option writes deck default_mode");
            layout.SelectedIndex = layout.FindStringExact("Monocle");
            Check(doc.Get("layout","default_mode","") == "monocle", "monocle layout option writes monocle default_mode");
            var layoutPreview = (PictureBox)typeof(Settings).GetField("preview", BindingFlags.Instance | BindingFlags.NonPublic).GetValue(f);
            using (var bmp = new Bitmap(Math.Max(1, layoutPreview.Width), Math.Max(1, layoutPreview.Height)))
                layoutPreview.DrawToBitmap(bmp, new Rectangle(Point.Empty, bmp.Size));
            Check(true, "monocle layout preview renders cleanly");
            layout.SelectedIndex = layout.FindStringExact("Scrolling");
            Check(doc.Get("layout","default_mode","") == "scrolling" &&
                doc.Get("layout","smart_gaps","") == "true" &&
                doc.Get("layout","scrolling_columns","") == "3" &&
                doc.Get("gaps","inner_logical_px","") == "19" &&
                doc.Get("gaps","reserved_top_logical_px","") == "40" &&
                doc.Get("gaps","reserved_bottom_logical_px","") == "12", "layout and gap controls edit separate sections");
            Find<RadioButton>(f, "niri").Checked = true;
            f.Navigate(0);
            Check(doc.Get("layout","style","") == "niri" && Find<RadioButton>(f, "niri").Checked &&
                f.Controls.Find("default_mode", true).Length == 0, "the style of Niri replaces the starting layout");
            Find<CheckBox>(f, "center_focused_column").Checked = true;
            var direction = Find<ComboBox>(f, "scrolling_direction");
            Check(!String.IsNullOrEmpty(pageTip.GetToolTip(direction)) &&
                !String.IsNullOrEmpty(pageTip.GetToolTip(Find<CheckBox>(f, "center_focused_column"))),
                "niri layout controls have tooltips");
            direction.SelectedIndex = direction.FindStringExact("Down");
            Check(doc.Get("layout","scrolling_direction","") == "down" &&
                doc.Get("layout","center_focused_column","") == "true", "strip controls edit the expected fields");
            f.Navigate(4);
            var left = Find<KeyField>(f, "Win+Left");
            Check(left.Shown == "Win+Left" && Find<RadioButton>(f, "niri").Checked, "the shortcuts begin with the style in use");
            Press(left, Win, Shift, 'A');
            Check(left.Shown == "Win+Shift+A" && !left.Listens &&
                doc.Get("niri.bindings","Win+Shift+A","") == "focus --direction left" &&
                doc.Get("niri.bindings","Win+Left","") == "unbind", "a field takes the keys that somebody presses");
            var close = Find<KeyField>(f, "Win+Q");
            var overview = Find<KeyField>(f, "Win+O");
            Press(close, Win, 'O');
            Check(close.Shown == "Win+O" && overview.Shown == null && overview.Text == "None" &&
                doc.Get("niri.bindings","Win+O","") == "close" && doc.Get("niri.bindings","Win+Q","") == "unbind", "keys do one thing only");
            Press(overview, Win, 'Q');
            Check(overview.Shown == "Win+Q" && doc.Get("niri.bindings","Win+Q","") == "toggle-overview", "two shortcuts can change places");
            var letter = Find<KeyField>(f, "Win+L");
            Press(letter, Back);
            Check(letter.Shown == null && doc.Get("niri.bindings","Win+L","") == "unbind", "Backspace takes a shortcut away");
            Press(close, Shift, 'A');
            bool waits = close.Listens;
            Press(close, Escape);
            Check(waits && !close.Listens && close.Shown == "Win+O" && !close.Press(Win, true), "a field waits for keys that work, and Escape ends that");
            // After Ctrl + Alt + Del, nobody has heard that these came up.
            close.Listen();
            bool ours = close.Press(Ctrl, true) && close.Press(Alt, true) && close.Press(Escape, true);
            Check(ours && !close.Listens && close.Shown == "Win+O", "Escape ends it also with keys that seem to be down");
            foreach (int key in new[] { Escape, Alt, Ctrl }) close.Press(key, false);
            f.Navigate(4);
            Check(Find<KeyField>(f, "Win+Left").Shown == "Win+Shift+A" && Find<KeyField>(f, "Win+L").Shown == null, "the page shows them again");
            Find<RadioButton>(f, "hyprland").Checked = true;
            f.Navigate(4);
            Check(doc.Get("layout","style","") == "niri" && Find<KeyField>(f, "Win+Left").Shown == "Win+Left" &&
                Find<KeyField>(f, "Win+O").Shown == "Win+O", "the other style keeps its shortcuts");
            Press(Find<KeyField>(f, "Win+Shift+Left"), Win, Alt, 'X');
            Check(doc.Get("hyprland.bindings","Win+Alt+X","") == "swap --direction left", "and has a list of its own");
            Find<RadioButton>(f, "tags").Checked = true;
            f.Navigate(4);
            Check(doc.Get("layout","style","") == "niri" &&
                Find<KeyField>(f, "Win+0").Shown == "Win+0" &&
                Find<KeyField>(f, "Win+Shift+0").Shown == "Win+Shift+0" &&
                Find<KeyField>(f, "Win+Backspace").Shown == "Win+Backspace",
                "tags style displays its dedicated shortcuts");
            Press(Find<KeyField>(f, "Win+0"), Win, Alt, 'Y');
            Check(doc.Get("tags.bindings","Win+Alt+Y","") == "view-all-tags" &&
                doc.Get("tags.bindings","Win+0","") == "unbind",
                "tags shortcuts write into [tags.bindings]");
            Check(Find<KeyField>(f, "Win+Ctrl+1").Shown == "Win+Ctrl+1" &&
                Find<KeyField>(f, "Win+Ctrl+Shift+1").Shown == "Win+Ctrl+Shift+1",
                "tags shortcuts expose Win+Ctrl+1..9 and Win+Ctrl+Shift+1..9");

            // Selecting Tags and lowering Tags per display below 4 keeps local_workspaces_per_monitor valid!
            string tagsLimitPath = Path.Combine(Path.GetDirectoryName(path), "tags-limit.toml");
            File.WriteAllText(tagsLimitPath, "[layout]\nstyle = \"tags\"\nlocal_workspaces_per_monitor = 4\nmax_workspaces_per_monitor = 10\n");
            try
            {
                string updatedTags;
                using (var tf = new Settings(tagsLimitPath))
                {
                    tf.Navigate(0);
                    Find<NumericUpDown>(tf, "max_workspaces_per_monitor").Value = 2;
                    var tDoc = (Document)field.GetValue(tf);
                    Check(tDoc.Get("layout", "max_workspaces_per_monitor", "") == "2" &&
                        tDoc.Get("layout", "local_workspaces_per_monitor", "") == "2",
                        "lowering Tags per display clamps retained local_workspaces_per_monitor");
                    updatedTags = tDoc.Text;
                }
                System.Threading.SynchronizationContext.SetSynchronizationContext(null);
                ConfigStore.Validate(tagsLimitPath, File.ReadAllText(tagsLimitPath), updatedTags, false).GetAwaiter().GetResult();
            }
            finally { if (File.Exists(tagsLimitPath)) File.Delete(tagsLimitPath); }
            f.Navigate(1);
            Find<NumericUpDown>(f, "border_width").Value = 3;
            Find<CheckBox>(f, "custom_border_radius").Checked = true;
            f.Navigate(1);
            var radiusField = Find<NumericUpDown>(f, "border_radius");
            Check(!String.IsNullOrEmpty(pageTip.GetToolTip(radiusField)), "tooltip present on border_radius");
            radiusField.Controls[1].Text = "10";
            Check(saveBtn.Enabled && doc.Get("appearance", "border_radius", "") == "10",
                "typing border_radius enables Save immediately");
            Find<CheckBox>(f, "grouped_borders").Checked = true;
            Find<CheckBox>(f, "light_mode_borders").Checked = true;
            f.Navigate(1);
            Check(Find<Button>(f, "light_stacked_focused_border_hex").Text == "#f9e2af" &&
                Find<Button>(f, "light_stacked_unfocused_border_hex").Text == "#585b70" &&
                doc.Get("appearance", "light_stacked_focused_border_hex", "") == "" &&
                doc.Get("appearance", "light_stacked_unfocused_border_hex", "") == "",
                "omitted light stacked swatches show inherited dark stacked colors without writing");
            Find<CheckBox>(f, "unfocused_border_enabled").Checked = false;
            f.Navigate(1);
            Check(doc.Get("appearance", "unfocused_border_enabled", "") == "false" &&
                f.Controls.Find("focused_border_hex", true).Length == 1 &&
                f.Controls.Find("stacked_focused_border_hex", true).Length == 1 &&
                f.Controls.Find("light_focused_border_hex", true).Length == 1 &&
                f.Controls.Find("light_stacked_focused_border_hex", true).Length == 1 &&
                f.Controls.Find("unfocused_border_hex", true).Length == 0 &&
                f.Controls.Find("stacked_unfocused_border_hex", true).Length == 0 &&
                f.Controls.Find("light_unfocused_border_hex", true).Length == 0 &&
                f.Controls.Find("light_stacked_unfocused_border_hex", true).Length == 0,
                "disabling unfocused border hides all unfocused swatches while keeping focused ones");
            Find<CheckBox>(f, "focused_border_enabled").Checked = false;
            f.Navigate(1);
            Check(doc.Get("appearance", "focused_border_enabled", "") == "false" &&
                f.Controls.Find("focused_border_hex", true).Length == 0 &&
                f.Controls.Find("unfocused_border_hex", true).Length == 0 &&
                f.Controls.Find("border_width", true).Length == 0 &&
                f.Controls.Find("border_radius", true).Length == 0,
                "disabling both border states hides all swatches and border sizing controls");
            Find<CheckBox>(f, "focused_border_enabled").Checked = true;
            f.Navigate(1);
            Check(doc.Get("appearance", "focused_border_enabled", "") == "true" &&
                f.Controls.Find("focused_border_hex", true).Length == 1 &&
                f.Controls.Find("unfocused_border_hex", true).Length == 0 &&
                f.Controls.Find("border_width", true).Length == 1,
                "re-enabling focused border restores focused swatch and border width");
            Find<CheckBox>(f, "unfocused_border_enabled").Checked = true;
            f.Navigate(1);
            Find<NumericUpDown>(f, "stack_bar_height").Value = 30;
            Find<CheckBox>(f, "stack_bar_rounded").Checked = false;
            Find<CheckBox>(f, "shadows_enabled").Checked = true;
            f.Navigate(1);
            checkTips(new[] { "shadow_radius", "shadow_offset_x", "shadow_offset_y",
                "focused_shadow_hex", "focused_shadow_opacity", "unfocused_shadow_hex", "unfocused_shadow_opacity" });
            Find<NumericUpDown>(f, "shadow_radius").Value = 24;
            Find<NumericUpDown>(f, "shadow_offset_x").Value = -4;
            Find<NumericUpDown>(f, "shadow_offset_y").Value = 8;
            Find<NumericUpDown>(f, "focused_shadow_opacity").Value = 55;
            Find<NumericUpDown>(f, "unfocused_shadow_opacity").Value = 20;
            Find<ComboBox>(f, "backdrop").SelectedIndex = 1;
            Find<CheckBox>(f, "hide_taskbar").Checked = true;
            Find<CheckBox>(f, "hide_inactive_workspace_windows").Checked = true;
            Check(f.AddTrustedBar(@"C:\Program Files\glzr.io\Zebar\zebar.exe") &&
                !f.AddTrustedBar(@"c:\program files\glzr.io\zebar\zebar.exe"),
                "trusted bar helper adds path once case-insensitively");
            f.Navigate(1);
            var barList = Find<ListBox>(f, "trusted_clients");
            Check(barList.Items.Count == 1 && (string)barList.Items[0] == @"C:\Program Files\glzr.io\Zebar\zebar.exe",
                "trusted bar list shows configured executables");
            var removeBtn = Find<Button>(f, "remove_bar");
            Check(!removeBtn.Enabled, "remove button starts disabled without selection");
            barList.SelectedIndex = 0;
            Check(removeBtn.Enabled && f.RemoveTrustedBarAt(barList.SelectedIndex),
                "remove enables on selection and removes trusted bar");
            f.Navigate(1);
            Check(Find<ListBox>(f, "trusted_clients").Items.Count == 0 &&
                doc.GetStringArray("bar_compat", "trusted_clients").Length == 0,
                "trusted bar list reflects removal");
            Check(f.AddTrustedBar(@"C:\Program Files\glzr.io\Zebar\zebar.exe"),
                "re-adding trusted bar succeeds for validation");
            f.Navigate(2);
            Find<ComboBox>(f, "open_style").SelectedIndex = 1;
            Find<ComboBox>(f, "close_style").SelectedIndex = 2;
            Find<ComboBox>(f, "move_style").SelectedIndex = 1;
            Find<ComboBox>(f, "workspace_style").SelectedIndex = 2;
            Find<ComboBox>(f, "scratchpad_style").SelectedIndex = 3;
            Find<NumericUpDown>(f, "zoom_start_percent").Value = 85;
            Find<NumericUpDown>(f, "workspace_switch_ms").Value = 177;
            Find<NumericUpDown>(f, "close_ms").Value = 160;
            f.Navigate(3);
            Check(CueOf(Find<TextBox>(f, "tiled_resize_step")) == "2%" &&
                CueOf(Find<TextBox>(f, "floating_resize_step")) == "2%" &&
                CueOf(Find<TextBox>(f, "floating_move_step")) == "5%" &&
                CueOf(Find<TextBox>(f, "tiled_resize_presets")) == "33.33%, 50%, 66.67%, 83.33%, 100%" &&
                CueOf(Find<TextBox>(f, "floating_resize_presets")) == "33.33%, 50%, 66.67%, 83.33%",
                "optional size fields show effective default values as placeholders");
            Find<CheckBox>(f, "mouse_follows_focus").Checked = true;
            Find<CheckBox>(f, "drag_with_win").Checked = false;
            Find<NumericUpDown>(f, "resize_step_percent").Value = 4;
            Find<NumericUpDown>(f, "floating_move_step_percent").Value = 8;
            Check(CueOf(Find<TextBox>(f, "tiled_resize_step")) == "4%" &&
                CueOf(Find<TextBox>(f, "floating_resize_step")) == "4%" &&
                CueOf(Find<TextBox>(f, "floating_move_step")) == "8%",
                "size placeholders update live when fallback percentages change");
            Find<TextBox>(f, "tiled_resize_step").Text = "2.555";
            Check(CueOf(Find<TextBox>(f, "floating_resize_step")) == "2.56%",
                "floating resize placeholder rounds inherited percentage to basis-point precision");
            Find<TextBox>(f, "tiled_resize_step").Text = "0.005";
            Check(CueOf(Find<TextBox>(f, "floating_resize_step")) == "0.01%",
                "floating resize placeholder clamps tiny inherited percentage to 0.01%");
            Find<TextBox>(f, "tiled_resize_step").Text = "3%";
            Check(CueOf(Find<TextBox>(f, "floating_resize_step")) == "3%",
                "floating resize placeholder inherits live tiled_resize_step");
            Find<TextBox>(f, "floating_resize_step").Text = "80px";
            Find<TextBox>(f, "floating_move_step").Text = "64px";
            Find<TextBox>(f, "tiled_resize_presets").Text = "33%, 50%, 66%";
            Find<TextBox>(f, "floating_resize_presets").Text = "640px, 960px, 1280px";
            f.Navigate(6);
            Find<CheckBox>(f, "check_on_startup").Checked = false;
            Find<CheckBox>(f, "auto_install").Checked = false;
            Find<CheckBox>(f, "always_run_as_admin").Checked = true;
            int beforeUnsavedCount = startupWriteCount;
            var unsavedStartupToggle = Find<CheckBox>(f, "start_with_windows");
            unsavedStartupToggle.Checked = true;
            Check(!unsavedStartupToggle.Checked && startupWriteCount == beforeUnsavedCount,
                "start_with_windows blocks immediate change while always_run_as_admin edit is unsaved");
            Check(doc.Get("appearance","border_width","") == "3" &&
                doc.Get("appearance","border_radius","") == "10" &&
                doc.Get("appearance","stacked_focused_border_hex","") == "#f9e2af" &&
                doc.Get("appearance","light_focused_border_hex","") == "#1e66f5" &&
                doc.Get("appearance","stack_bar_height","") == "30" &&
                doc.Get("appearance","stack_bar_rounded","") == "false" &&
                doc.Get("appearance","shadows_enabled","") == "true" &&
                doc.Get("appearance","shadow_radius","") == "24" &&
                doc.Get("appearance","shadow_offset_x","") == "-4" &&
                doc.Get("appearance","shadow_offset_y","") == "8" &&
                doc.Get("appearance","focused_shadow_opacity","") == "55" &&
                doc.Get("appearance","unfocused_shadow_opacity","") == "20" &&
                doc.Get("appearance","backdrop","") == "mica" &&
                doc.Get("appearance","hide_taskbar","") == "true" &&
                doc.Get("appearance","hide_inactive_workspace_windows","") == "true" &&
                doc.Get("motion","open_style","") == "zoom" &&
                doc.Get("motion","close_style","") == "fade" &&
                doc.Get("motion","move_style","") == "zoom" &&
                doc.Get("motion","workspace_style","") == "fade" &&
                doc.Get("motion","scratchpad_style","") == "popin" &&
                doc.Get("motion","zoom_start_percent","") == "85" &&
                doc.Get("motion","workspace_switch_ms","") == "177" &&
                doc.Get("motion","close_ms","") == "160" &&
                doc.Get("layout","mouse_follows_focus","") == "true" &&
                doc.Get("input","drag_with_win","") == "false" &&
                doc.Get("input","resize_step_percent","") == "4" &&
                doc.Get("input","floating_move_step_percent","") == "8" &&
                doc.Get("input","tiled_resize_step","") == "3%" &&
                doc.Get("input","floating_resize_step","") == "80px" &&
                doc.Get("input","floating_move_step","") == "64px" &&
                string.Join(",", doc.GetStringArray("input","tiled_resize_presets")) == "33%,50%,66%" &&
                string.Join(",", doc.GetStringArray("input","floating_resize_presets")) == "640px,960px,1280px", "appearance, motion and input controls edit the expected fields");
            int updates = doc.Text.IndexOf("[updates]");
            int toggled = updates < 0 ? -1 : doc.Text.IndexOf("check_on_startup = false", updates);
            int autoToggled = updates < 0 ? -1 : doc.Text.IndexOf("auto_install = false", updates);
            int next = updates < 0 ? -1 : doc.Text.IndexOf("\n[", updates + 1);
            Check(doc.Get("updates","check_on_startup","") == "false" && toggled > updates &&
                (next < 0 || toggled < next), "the update toggle writes check_on_startup = false under [updates]");
            Check(doc.Get("updates","auto_install","") == "false" && autoToggled > updates &&
                (next < 0 || autoToggled < next), "the auto_install toggle writes auto_install = false under [updates]");
            int appSection = doc.Text.IndexOf("[app]");
            int adminToggled = appSection < 0 ? -1 : doc.Text.IndexOf("always_run_as_admin = true", appSection);
            int appNext = appSection < 0 ? -1 : doc.Text.IndexOf("\n[", appSection + 1);
            Check(doc.Get("app","always_run_as_admin","") == "true" && adminToggled > appSection &&
                (appNext < 0 || adminToggled < appNext), "the admin toggle writes always_run_as_admin = true under [app]");
            Check(doc.Text.Contains("[[rules]]") && doc.Text.Contains("#"), "preserve rules and comments");
            System.Threading.SynchronizationContext.SetSynchronizationContext(null);
            ConfigStore.Validate(path, original, doc.Text, false).GetAwaiter().GetResult();
            bool invalid = false;
            try { ConfigStore.Validate(path, original, doc.Text + "\n[layout]", true).GetAwaiter().GetResult(); }
            catch (InvalidDataException) { invalid = true; }
            Check(invalid && File.ReadAllText(path) == original, "reject invalid edits before replacing the file");
            bool conflict = false;
            try { ConfigStore.Validate(path, original + "x", doc.Text, true).GetAwaiter().GetResult(); }
            catch (IOException) { conflict = true; }
            Check(conflict && File.ReadAllText(path) == original, "preserve concurrent edits");
            byte[] bytes = Encoding.UTF8.GetBytes("# \u2603");
            File.WriteAllText(path, "concurrent");
            conflict = false;
            try { ConfigStore.Save(path, original, bytes, null).GetAwaiter().GetResult(); }
            catch (IOException) { conflict = true; }
            Check(conflict && File.ReadAllText(path) == "concurrent", "preserve a late edit in the active file");
            string request = null;
            string warning = ConfigStore.Save(path, "concurrent", bytes, delegate(string command)
            {
                request = command;
                using (var file = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete))
                using (var reader = new StreamReader(file))
                    Check(reader.ReadToEnd() == "# \u2603", "the engine can read the complete revision while reloading");
                bool blocked = false;
                try { File.WriteAllText(path, "late writer"); }
                catch (IOException) { blocked = true; }
                Check(blocked, "block competing writes during reload");
                blocked = false;
                try { File.Delete(path); }
                catch (IOException) { blocked = true; }
                Check(blocked, "block file removal during reload");
                return Task.FromResult("applied");
            }).GetAwaiter().GetResult();
            Check(warning == null && request == "reload --expect \"" + Path.GetFullPath(path) +
                "\" fc7b4ca8b67174c25bee55661051ee1a5a0bfad66af4cfc131fbbbba2577657a",
                "request the saved path and exact UTF-8 revision");
            Check(File.ReadAllText(path) == "# \u2603" && File.ReadAllText(path + ".bak") == "concurrent",
                "save the new value and preserve previous bytes");
            conflict = false;
            using (var busy = File.OpenRead(path + ".bak"))
            {
                try { ConfigStore.Save(path, "# \u2603", Encoding.UTF8.GetBytes(original), null).GetAwaiter().GetResult(); }
                catch (IOException) { conflict = true; }
            }
            Check(conflict && File.ReadAllText(path) == "# \u2603", "leave the active file intact when backup fails");
            warning = ConfigStore.Save(path, "# \u2603", Encoding.UTF8.GetBytes(original), delegate
            {
                throw new InvalidDataException("placement failed");
            }).GetAwaiter().GetResult();
            Check(warning == "placement failed" && File.ReadAllText(path) == original &&
                File.ReadAllText(path + ".bak") == "# \u2603", "surface failed placement after a successful save");

            string lightOnlyPath = Path.Combine(Path.GetDirectoryName(path), "light-stacked-only.toml");
            File.WriteAllText(lightOnlyPath, "[appearance]\nlight_stacked_focused_border_hex = \"#123456\"\n");
            using (var lightOnly = new Settings(lightOnlyPath))
            {
                lightOnly.Navigate(1);
                Check(Find<CheckBox>(lightOnly, "grouped_borders").Checked &&
                    Find<CheckBox>(lightOnly, "light_mode_borders").Checked &&
                    Find<Button>(lightOnly, "light_stacked_focused_border_hex").Text == "#123456",
                    "light_stacked_* alone enables grouped and light switches");
            }
            File.Delete(lightOnlyPath);

            string unfocusedOffPath = Path.Combine(Path.GetDirectoryName(path), "unfocused-off.toml");
            File.WriteAllText(unfocusedOffPath, "[appearance]\nunfocused_border_enabled = false\nfocused_border_enabled = true\n");
            using (var unfocusedOff = new Settings(unfocusedOffPath))
            {
                unfocusedOff.Navigate(1);
                Check(Find<CheckBox>(unfocusedOff, "focused_border_enabled").Checked &&
                    !Find<CheckBox>(unfocusedOff, "unfocused_border_enabled").Checked &&
                    unfocusedOff.Controls.Find("focused_border_hex", true).Length == 1 &&
                    unfocusedOff.Controls.Find("unfocused_border_hex", true).Length == 0,
                    "loading unfocused_border_enabled = false round-trips UI state");
            }
            File.Delete(unfocusedOffPath);

            string noneHexPath = Path.Combine(Path.GetDirectoryName(path), "unfocused-none.toml");
            File.WriteAllText(noneHexPath, "[appearance]\nunfocused_border_hex = \"none\"\nstacked_focused_border_hex = \"#f9e2af\"\nlight_focused_border_hex = \"\"\n");
            using (var noneHex = new Settings(noneHexPath))
            {
                noneHex.Navigate(1);
                Check(Find<CheckBox>(noneHex, "light_mode_borders").Checked &&
                    Find<Button>(noneHex, "unfocused_border_hex").Text == "none" &&
                    Find<Button>(noneHex, "stacked_unfocused_border_hex").Text == "none" &&
                    Find<Button>(noneHex, "light_focused_border_hex").Text == "none" &&
                    Find<Button>(noneHex, "light_unfocused_border_hex").Text == "none",
                    "unfocused_border_hex = \"none\" and explicit \"\" light override keep switches enabled and render without crashing");
            }
            File.Delete(noneHexPath);

            string precisionPath = Path.Combine(Path.GetDirectoryName(path), "preset-precision.toml");
            File.WriteAllText(precisionPath, "[input]\nfloating_resize_presets = [33.3349999, 50]\n");
            using (var prec = new Settings(precisionPath))
            {
                prec.Navigate(3);
                Check(CueOf(Find<TextBox>(prec, "tiled_resize_presets")) == "33.33%, 50%, 66.67%",
                    "non-scrolling tiled preset placeholder shows three-value default");
                var box = Find<TextBox>(prec, "floating_resize_presets");
                box.Text = "33.3349999, 60";
                var precDoc = (Document)field.GetValue(prec);
                var saved = precDoc.GetSizeArray("input", "floating_resize_presets");
                Check(saved.Length == 2 && saved[0] == "33.3349999%" && saved[1] == "60%",
                    "preset list normalization preserves round-trip precision");
            }
            File.Delete(precisionPath);

            string customWidthsPath = Path.Combine(Path.GetDirectoryName(path), "custom-widths.toml");
            File.WriteAllText(customWidthsPath, "[layout]\nstyle = \"niri\"\ncolumn_widths = [25, 50, 75]\n");
            using (var cw = new Settings(customWidthsPath))
            {
                cw.Navigate(3);
                Check(CueOf(Find<TextBox>(cw, "tiled_resize_presets")) == "25%, 50%, 75%",
                    "scrolling tiled preset placeholder reflects custom layout.column_widths");
            }
            File.Delete(customWidthsPath);

            string sizeNormPath = Path.Combine(Path.GetDirectoryName(path), "size-norm.toml");
            File.WriteAllText(sizeNormPath, "[scratchpad]\n");
            try
            {
                string firstText, secondText;
                using (var sz = new Settings(sizeNormPath))
                {
                    sz.Navigate(0);
                    var sw = Find<TextBox>(sz, "special_width");
                    var sh = Find<TextBox>(sz, "special_height");
                    var szDoc = (Document)field.GetValue(sz);
                    sw.Text = "+80";
                    sh.Text = "8e1";
                    Check(szDoc.Get("scratchpad", "special_width", "") == "80%" &&
                        szDoc.Get("scratchpad", "special_height", "") == "80%",
                        "OptionalSizeAmount normalizes TOML numeric inputs like +80 and 8e1 to percentage strings");
                    firstText = szDoc.Text;
                    sw.Text = "8_0.5";
                    sh.Text = "600px";
                    Check(szDoc.Get("scratchpad", "special_width", "") == "80.5%" &&
                        szDoc.Get("scratchpad", "special_height", "") == "600px",
                        "OptionalSizeAmount preserves underscore numeric percentages and pixel strings");
                    secondText = szDoc.Text;
                }
                System.Threading.SynchronizationContext.SetSynchronizationContext(null);
                ConfigStore.Validate(sizeNormPath, "[scratchpad]\n", firstText, false).GetAwaiter().GetResult();
                ConfigStore.Validate(sizeNormPath, "[scratchpad]\n", secondText, false).GetAwaiter().GetResult();
            }
            finally { if (File.Exists(sizeNormPath)) File.Delete(sizeNormPath); }

            string switcherPath = Path.Combine(Path.GetDirectoryName(path), "phase2-switcher.toml");
            File.WriteAllText(switcherPath, "[input]\n[switcher]\n");
            try
            {
                string switcherText;
                using (var swForm = new Settings(switcherPath))
                {
                    swForm.Navigate(3);
                    var jl = Find<TextBox>(swForm, "jump_labels");
                    var sc = Find<ComboBox>(swForm, "scope");
                    var rep = Find<CheckBox>(swForm, "replace_alt_tab");
                    jl.Text = "asdfjkl";
                    sc.SelectedItem = "Grouped";
                    rep.Checked = true;
                    var swDoc = (Document)field.GetValue(swForm);
                    Check(swDoc.Get("input", "jump_labels", "") == "asdfjkl" &&
                        swDoc.Get("switcher", "scope", "") == "grouped" &&
                        swDoc.Get("switcher", "replace_alt_tab", "") == "true",
                        "Phase 2 jump_labels and switcher controls write expected TOML values");
                    switcherText = swDoc.Text;
                }
                System.Threading.SynchronizationContext.SetSynchronizationContext(null);
                ConfigStore.Validate(switcherPath, "[input]\n[switcher]\n", switcherText, false).GetAwaiter().GetResult();
            }
            finally { if (File.Exists(switcherPath)) File.Delete(switcherPath); }

            // About page stays accessible even when a TOML file is too complex for the form editor,
            // and Start with Windows reads the persisted always_run_as_admin setting even from complex TOML.
            Check(Startup.IsStartupApprovedEnabled(null) &&
                Startup.IsStartupApprovedEnabled(new byte[0]) &&
                Startup.IsStartupApprovedEnabled(new byte[] { 0x02, 0, 0, 0 }) &&
                Startup.IsStartupApprovedEnabled(new byte[] { 0x06, 0, 0, 0 }) &&
                !Startup.IsStartupApprovedEnabled(new byte[] { 0x03, 0, 0, 0 }) &&
                !Startup.IsStartupApprovedEnabled(new byte[] { 0x01, 0, 0, 0 }),
                "Startup.IsStartupApprovedEnabled distinguishes Windows enabled and disabled StartupApproved values");
            string complexPath = Path.Combine(Path.GetDirectoryName(path), "complex-about.toml");
            File.WriteAllText(complexPath,
                "note = \"\"\"\n[app]\nalways_run_as_admin = false\n\"\"\"\n[updates]\n\"check_on_startup\" = false\n[app]\n\"\\u0061lways_run_as_admin\" = true\n",
                new UTF8Encoding(false));
            try
            {
                Check(Startup.ReadAlwaysRunAsAdmin(complexPath),
                    "Startup.ReadAlwaysRunAsAdmin ignores multiline strings and decodes escaped keys");
                bool complexAdminArg = false;
                bool complexEnableArg = false;
                using (var complexForm = new Settings(complexPath))
                {
                    complexForm.StartupReader = delegate { return false; };
                    complexForm.StartupWriter = delegate(bool enable, bool admin)
                    {
                        complexEnableArg = enable;
                        complexAdminArg = admin;
                    };
                    complexForm.Navigate(6);
                    Check(Find<Label>(complexForm, "about_version").Text.StartsWith("MotionWM ") &&
                        Find<Control>(complexForm, "start_with_windows") != null &&
                        Find<Control>(complexForm, "about_toml_note") != null &&
                        complexForm.Controls.Find("auto_install", true).Length == 0,
                        "about page remains accessible on complex TOML files while deferring config toggles to TOML editor");
                    Find<CheckBox>(complexForm, "start_with_windows").Checked = true;
                    Check(complexEnableArg && complexAdminArg,
                        "enabling start_with_windows on complex TOML passes persisted always_run_as_admin = true");
                }
            }
            finally { if (File.Exists(complexPath)) File.Delete(complexPath); }
        }
    }
}
