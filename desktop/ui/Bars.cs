using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Drawing.Text;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Net;
using System.Net.WebSockets;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;
using System.Threading.Tasks;
using System.Web.Script.Serialization;
using System.Windows.Forms;

namespace MotionWM.Desktop
{
    // The helper subscribes to changes rather than inspecting other apps or polling
    // their contents. Window titles stay inside this process and the loopback socket.
    sealed class Bars : ApplicationContext
    {
        sealed class Message
        {
            public string messageType { get; set; }
            public string clientMessage { get; set; }
            public bool success { get; set; }
            public object data { get; set; }
        }
        sealed class Theme
        {
            public bool bordersEnabled { get; set; }
            public bool stackTabs { get; set; }
            public int borderWidth { get; set; }
            public bool roundedCorners { get; set; }
            public string focusedBorder { get; set; }
            public string unfocusedBorder { get; set; }
            public string stackedFocusedBorder { get; set; }
            public string stackedUnfocusedBorder { get; set; }
            public string stackBarBg { get; set; }
            public string stackBarActiveBg { get; set; }
            public string stackBarHoverBg { get; set; }
            public string stackBarText { get; set; }
            public string stackBarActiveText { get; set; }
            public string stackBarIndicator { get; set; }
            public bool stackBarRounded { get; set; }
        }
        internal struct BarStyle : IEquatable<BarStyle>
        {
            public Color Bg, ActiveBg, HoverBg, Text, ActiveText, Indicator;
            public int CornerRadius;
            public bool HasExplicitActiveText;
            public bool HasExplicitIndicator;

            public bool Equals(BarStyle o)
            {
                return Bg == o.Bg && ActiveBg == o.ActiveBg && HoverBg == o.HoverBg &&
                    Text == o.Text && ActiveText == o.ActiveText &&
                    CornerRadius == o.CornerRadius && HasExplicitActiveText == o.HasExplicitActiveText &&
                    HasExplicitIndicator == o.HasExplicitIndicator &&
                    (!HasExplicitIndicator || Indicator.ToArgb() == o.Indicator.ToArgb());
            }
        }
        sealed class Snapshot { public Monitor[] monitors { get; set; } }
        sealed class Monitor
        {
            public double scaleFactor { get; set; }
            public Workspace[] children { get; set; }
        }
        sealed class Workspace
        {
            public bool isDisplayed { get; set; }
            public Window[] children { get; set; }
        }
        internal sealed class Window
        {
            public string id { get; set; }
            public long handle { get; set; }
            public int x { get; set; }
            public int y { get; set; }
            public int width { get; set; }
            public int height { get; set; }
            public bool hasFocus { get; set; }
            public bool isVisible { get; set; }
            public bool isStackActive { get; set; }
            public string[] stack { get; set; }
            public int stackBarHeight { get; set; }
            public string title { get; set; }
            public string processName { get; set; }
            public State state { get; set; }
        }
        internal sealed class State { public string type { get; set; } }

        enum GlyphKind { Doc, Term, Web, Folder }

        static readonly string FontFamilyName = ResolveFontFamily();
        static readonly char[] TrimSeparators = {
            ' ', '-', '\u2013', '\u2014', '|', '\u2022', '\u00B7', ':', '/', '\u00BB', '\u276F'
        };
        static readonly string[] SuffixSeparators = { " \u2014 ", " \u2013 ", " - " };
        static readonly string[] AppSuffixes = {
            "Google Chrome",
            "Microsoft Edge",
            "Mozilla Firefox",
            "Brave",
            "Vivaldi",
            "Opera",
            "Visual Studio Code",
            "Cursor",
            "Windows Terminal",
            "Notepad"
        };
        static readonly string[] TitleSeparators = { " \u2014 ", " \u2013 ", " - ", " / ", " | ", ": " };
        static readonly HashSet<string> TermProcesses = new HashSet<string>(StringComparer.OrdinalIgnoreCase) {
            "windowsterminal", "wt", "pwsh", "powershell", "cmd", "alacritty",
            "wezterm-gui", "wezterm", "kitty", "foot", "mintty", "conhost",
            "rio", "ghostty", "hyper", "tabby", "openconsole"
        };
        static readonly HashSet<string> WebProcesses = new HashSet<string>(StringComparer.OrdinalIgnoreCase) {
            "chrome", "msedge", "firefox", "brave", "vivaldi", "opera",
            "zen", "arc", "waterfox", "thorium", "librewolf", "helium", "chromium"
        };

        readonly string path, address;
        readonly JavaScriptSerializer json = new JavaScriptSerializer();
        readonly Dictionary<string, Overlay> tabs = new Dictionary<string, Overlay>(StringComparer.Ordinal);
        readonly HashSet<string> usedTabs = new HashSet<string>(StringComparer.Ordinal);
        readonly System.Windows.Forms.Timer idleExit = new System.Windows.Forms.Timer { Interval = 5000 };
        readonly SemaphoreSlim writer = new SemaphoreSlim(1);
        ClientWebSocket socket;
        Theme theme;
        bool paused, requested, dirty, hasAnyStack;

        internal Bars(string config, string endpoint)
        {
            path = config;
            address = endpoint;
            idleExit.Tick += delegate {
                idleExit.Stop();
                if (Idle && !requested) Application.ExitThread();
            };
            Application.Idle += Start;
        }

        bool Idle
        {
            get { return socket != null && socket.State == WebSocketState.Open && theme != null &&
                         !hasAnyStack && tabs.Count == 0; }
        }

        protected override void Dispose(bool disposing)
        {
            if (disposing)
            {
                idleExit.Dispose();
                usedTabs.Clear();
                RemoveUnused(tabs, usedTabs);
            }
            base.Dispose(disposing);
        }

        static string ResolveFontFamily()
        {
            try
            {
                using (var fonts = new InstalledFontCollection())
                {
                    foreach (var family in fonts.Families)
                    {
                        if (String.Equals(family.Name, "Segoe UI Variable Text", StringComparison.OrdinalIgnoreCase))
                            return family.Name;
                    }
                }
            }
            catch (Exception ex) { Debug.WriteLine(ex.Message); }
            return "Segoe UI";
        }

        static int ClampByte(int value)
        {
            if (value < 0) return 0;
            if (value > 255) return 255;
            return value;
        }

        static Color Mix(Color a, Color b, float t)
        {
            if (t < 0f) t = 0f;
            if (t > 1f) t = 1f;
            int r = ClampByte((int)Math.Round(a.R + (b.R - a.R) * t));
            int g = ClampByte((int)Math.Round(a.G + (b.G - a.G) * t));
            int bl = ClampByte((int)Math.Round(a.B + (b.B - a.B) * t));
            return Color.FromArgb(255, r, g, bl);
        }

        static Color WithAlpha(Color c, int alpha)
        {
            return Color.FromArgb(ClampByte(alpha), c.R, c.G, c.B);
        }

        static bool IsLightColor(Color c)
        {
            return (0.299 * c.R + 0.587 * c.G + 0.114 * c.B) > 145.0;
        }

        static bool IsCloseColor(Color c, int r, int g, int b, int tolerance)
        {
            return Math.Abs(c.R - r) <= tolerance &&
                   Math.Abs(c.G - g) <= tolerance &&
                   Math.Abs(c.B - b) <= tolerance;
        }

        static Color StripLineColor(Color bg, bool isLight)
        {
            if (!isLight && IsCloseColor(bg, 0x0a, 0x0e, 0x16, 4))
                return Color.FromArgb(255, 0x24, 0x2f, 0x45);
            Color target = isLight
                ? Color.FromArgb(255, 0x0f, 0x17, 0x2a)
                : Color.FromArgb(255, 0x8b, 0xa4, 0xd0);
            return Mix(bg, target, 0.16f);
        }

        static double NormalizeScale(double scale)
        {
            if (scale <= 0.0 || Double.IsNaN(scale) || Double.IsInfinity(scale)) return 1.0;
            return scale;
        }

        static void ComputeMetrics(int height, double scale, out int barH, out int bottomGap)
        {
            int rawGap = height >= 28
                ? Math.Max(3, (int)Math.Round(4.0 * scale))
                : Math.Max(2, (int)Math.Round(2.5 * scale));
            int minBarH = Math.Min(height, 16);
            barH = Math.Max(minBarH, height - rawGap);
            bottomGap = Math.Max(0, height - barH);
        }

        static RectangleF TabRect(int index, int count, int width, int barH)
        {
            if (count <= 0 || width <= 2 || barH <= 2) return RectangleF.Empty;
            int innerW = width - 2;
            int left = 1 + (int)((long)index * innerW / count);
            int right = 1 + (int)((long)(index + 1) * innerW / count);
            return new RectangleF(left, 1f, Math.Max(0, right - left), barH - 2);
        }

        internal static RectangleF CloseButtonRect(RectangleF tabRect, double scale)
        {
            scale = NormalizeScale(scale);
            float size = Math.Max(12f, Math.Min(tabRect.Height - 4f, 18f * (float)scale));
            if (tabRect.Height <= 4f || tabRect.Width < size * 2.6f) return RectangleF.Empty;
            float rightInset = Math.Max(3f, 6f * (float)scale);
            float x = tabRect.Right - rightInset - size;
            if (x <= tabRect.Left + 2f) return RectangleF.Empty;
            float y = tabRect.Top + (tabRect.Height - size) * 0.5f;
            return new RectangleF(x, y, size, size);
        }

        // Exact CSS cubic-bezier(0.1, 0.9, 0.2, 1.0)
        internal static double CubicBezierEase(double t)
        {
            if (Double.IsNaN(t) || t <= 0.0) return 0.0;
            if (t >= 1.0) return 1.0;

            const double x1 = 0.1;
            const double y1 = 0.9;
            const double x2 = 0.2;
            const double y2 = 1.0;

            double lo = 0.0;
            double hi = 1.0;
            double u = t;
            for (int i = 0; i < 12; ++i)
            {
                double inv = 1.0 - u;
                double bx = 3.0 * inv * inv * u * x1 + 3.0 * inv * u * u * x2 + u * u * u;
                double err = bx - t;
                if (Math.Abs(err) < 1e-7) break;
                if (err < 0.0) lo = u;
                else hi = u;

                double dbx = 3.0 * inv * inv * x1 + 6.0 * inv * u * (x2 - x1) + 3.0 * u * u * (1.0 - x2);
                double next = Math.Abs(dbx) > 1e-6 ? u - err / dbx : 0.5 * (lo + hi);
                if (next <= lo || next >= hi) next = 0.5 * (lo + hi);
                u = next;
            }
            double mu = 1.0 - u;
            double y = 3.0 * mu * mu * u * y1 + 3.0 * mu * u * u * y2 + u * u * u;
            if (y < 0.0) return 0.0;
            if (y > 1.0) return 1.0;
            return y;
        }

        static GraphicsPath CreateRoundedRect(RectangleF rect, float radius)
        {
            var path = new GraphicsPath();
            if (rect.Width <= 0f || rect.Height <= 0f) return path;
            float r = Math.Min(radius, Math.Min(rect.Width, rect.Height) * 0.5f);
            if (r <= 0.01f)
            {
                path.AddRectangle(rect);
                path.CloseFigure();
                return path;
            }
            float d = r * 2f;
            path.AddArc(rect.X, rect.Y, d, d, 180f, 90f);
            path.AddArc(rect.Right - d, rect.Y, d, d, 270f, 90f);
            path.AddArc(rect.Right - d, rect.Bottom - d, d, d, 0f, 90f);
            path.AddArc(rect.X, rect.Bottom - d, d, d, 90f, 90f);
            path.CloseFigure();
            return path;
        }

        static string ProcessStem(string processName)
        {
            if (String.IsNullOrWhiteSpace(processName)) return "";
            string stem = processName.Trim();
            if (stem.EndsWith(".exe", StringComparison.OrdinalIgnoreCase))
                stem = stem.Substring(0, stem.Length - 4).Trim();
            return stem;
        }

        static string HumanizeProcessName(string processName)
        {
            string stem = ProcessStem(processName);
            if (stem.Length == 0) return "Window";
            string key = stem.ToLowerInvariant();
            switch (key)
            {
                case "windowsterminal":
                case "wt":
                    return "Windows Terminal";
                case "pwsh":
                case "powershell":
                    return "PowerShell";
                case "cmd":
                    return "Command Prompt";
                case "chrome":
                    return "Chrome";
                case "msedge":
                    return "Edge";
                case "firefox":
                    return "Firefox";
                case "code":
                    return "VS Code";
                case "explorer":
                    return "File Explorer";
                case "notepad":
                    return "Notepad";
                case "mspaint":
                    return "Paint";
                case "alacritty":
                    return "Alacritty";
                case "wezterm-gui":
                    return "WezTerm";
                default:
                    return stem;
            }
        }

        static GlyphKind ClassifyProcess(string processName)
        {
            string stem = ProcessStem(processName);
            if (stem.Length == 0) return GlyphKind.Doc;
            if (TermProcesses.Contains(stem)) return GlyphKind.Term;
            if (WebProcesses.Contains(stem)) return GlyphKind.Web;
            if (String.Equals(stem, "explorer", StringComparison.OrdinalIgnoreCase)) return GlyphKind.Folder;
            return GlyphKind.Doc;
        }

        static string TryCleanTitle(string title)
        {
            if (String.IsNullOrEmpty(title)) return null;
            var sb = new StringBuilder(title.Length);
            bool pendingSpace = false;
            for (int i = 0; i < title.Length; )
            {
                int cp;
                if (Char.IsHighSurrogate(title[i]) && i + 1 < title.Length && Char.IsLowSurrogate(title[i + 1]))
                {
                    cp = Char.ConvertToUtf32(title[i], title[i + 1]);
                    i += 2;
                }
                else
                {
                    cp = title[i];
                    i += 1;
                }
                bool skip = (cp >= 0xE000 && cp <= 0xF8FF) ||
                    (cp >= 0xF0000 && cp <= 0xFFFFD) ||
                    (cp >= 0x100000 && cp <= 0x10FFFD) ||
                    cp == 0xFFFD ||
                    (cp >= 0x00 && cp <= 0x1F) ||
                    (cp >= 0x7F && cp <= 0x9F);
                if (!skip)
                {
                    UnicodeCategory cat = cp <= 0xFFFF
                        ? Char.GetUnicodeCategory((char)cp)
                        : Char.GetUnicodeCategory(Char.ConvertFromUtf32(cp), 0);
                    if (cat == UnicodeCategory.Control || cat == UnicodeCategory.Format)
                        skip = true;
                }
                if (skip)
                {
                    if (cp >= 0x09 && cp <= 0x0D) pendingSpace = true;
                    continue;
                }
                bool isSpace = cp <= 0xFFFF
                    ? Char.IsWhiteSpace((char)cp)
                    : Char.IsWhiteSpace(Char.ConvertFromUtf32(cp), 0);
                if (isSpace)
                {
                    pendingSpace = true;
                    continue;
                }
                if (pendingSpace && sb.Length > 0) sb.Append(' ');
                pendingSpace = false;
                if (cp <= 0xFFFF) sb.Append((char)cp);
                else sb.Append(Char.ConvertFromUtf32(cp));
            }
            string cleaned = sb.ToString().Trim(TrimSeparators);
            return cleaned.Length > 0 ? cleaned : null;
        }

        internal static string SanitizeTitle(string title, string processName)
        {
            return TryCleanTitle(title) ?? HumanizeProcessName(processName);
        }

        static string StripTrailingAppSuffix(string text)
        {
            string current = text;
            bool stripped = true;
            while (stripped)
            {
                stripped = false;
                for (int s = 0; s < SuffixSeparators.Length && !stripped; ++s)
                {
                    string sep = SuffixSeparators[s];
                    for (int a = 0; a < AppSuffixes.Length; ++a)
                    {
                        string tail = sep + AppSuffixes[a];
                        if (current.Length > tail.Length &&
                            current.EndsWith(tail, StringComparison.OrdinalIgnoreCase))
                        {
                            string head = current.Substring(0, current.Length - tail.Length).Trim();
                            if (head.Length > 0)
                            {
                                current = head;
                                stripped = true;
                                break;
                            }
                        }
                    }
                }
            }
            return current;
        }

        internal static void SplitTitle(string title, string processName, out string primary, out string secondary)
        {
            string cleaned = TryCleanTitle(title);
            if (cleaned == null)
            {
                primary = HumanizeProcessName(processName);
                secondary = "";
                return;
            }

            cleaned = StripTrailingAppSuffix(cleaned);

            int bestIndex = -1;
            int bestLen = 0;
            for (int i = 0; i < TitleSeparators.Length; ++i)
            {
                string sep = TitleSeparators[i];
                int searchFrom = 0;
                while (searchFrom < cleaned.Length)
                {
                    int idx = cleaned.IndexOf(sep, searchFrom, StringComparison.Ordinal);
                    if (idx < 0) break;
                    string left = cleaned.Substring(0, idx).Trim();
                    string right = cleaned.Substring(idx + sep.Length).Trim();
                    if (left.Length > 0 && right.Length > 0)
                    {
                        if (bestIndex < 0 || idx < bestIndex || (idx == bestIndex && sep.Length > bestLen))
                        {
                            bestIndex = idx;
                            bestLen = sep.Length;
                        }
                        break;
                    }
                    searchFrom = idx + 1;
                }
            }

            if (bestIndex >= 0)
            {
                primary = cleaned.Substring(0, bestIndex).Trim();
                secondary = cleaned.Substring(bestIndex + bestLen).Trim();
            }
            else
            {
                primary = cleaned;
                secondary = "";
            }
        }

        static void DrawGlyph(Graphics g, GlyphKind kind, float x, float y, float size, Color color)
        {
            float s = size / 14f;
            float strokeWidth = (kind == GlyphKind.Term ? 1.3f : 1.2f) * s;
            using (var pen = new Pen(color, strokeWidth))
            {
                pen.LineJoin = LineJoin.Round;
                if (kind == GlyphKind.Term)
                {
                    pen.StartCap = LineCap.Round;
                    pen.EndCap = LineCap.Round;
                    g.DrawLines(pen, new[] {
                        new PointF(x + 2.5f * s, y + 4.0f * s),
                        new PointF(x + 5.5f * s, y + 7.0f * s),
                        new PointF(x + 2.5f * s, y + 10.0f * s)
                    });
                    g.DrawLine(pen, x + 7.5f * s, y + 10.5f * s, x + 11.5f * s, y + 10.5f * s);
                }
                else if (kind == GlyphKind.Web)
                {
                    g.DrawEllipse(pen, x + 1.8f * s, y + 1.8f * s, 10.4f * s, 10.4f * s);
                    g.DrawLine(pen, x + 1.8f * s, y + 7.0f * s, x + 12.2f * s, y + 7.0f * s);
                    g.DrawBezier(pen,
                        new PointF(x + 7.0f * s, y + 1.8f * s),
                        new PointF(x + 8.6f * s, y + 3.4f * s),
                        new PointF(x + 8.6f * s, y + 10.6f * s),
                        new PointF(x + 7.0f * s, y + 12.2f * s));
                    g.DrawBezier(pen,
                        new PointF(x + 7.0f * s, y + 1.8f * s),
                        new PointF(x + 5.4f * s, y + 3.4f * s),
                        new PointF(x + 5.4f * s, y + 10.6f * s),
                        new PointF(x + 7.0f * s, y + 12.2f * s));
                }
                else if (kind == GlyphKind.Folder)
                {
                    g.DrawPolygon(pen, new[] {
                        new PointF(x + 1.8f * s, y + 3.2f * s),
                        new PointF(x + 5.4f * s, y + 3.2f * s),
                        new PointF(x + 6.6f * s, y + 4.6f * s),
                        new PointF(x + 12.2f * s, y + 4.6f * s),
                        new PointF(x + 12.2f * s, y + 11.2f * s),
                        new PointF(x + 1.8f * s, y + 11.2f * s)
                    });
                }
                else
                {
                    g.DrawPolygon(pen, new[] {
                        new PointF(x + 3.5f * s, y + 1.8f * s),
                        new PointF(x + 8.0f * s, y + 1.8f * s),
                        new PointF(x + 10.5f * s, y + 4.3f * s),
                        new PointF(x + 10.5f * s, y + 12.2f * s),
                        new PointF(x + 3.5f * s, y + 12.2f * s)
                    });
                    g.DrawLines(pen, new[] {
                        new PointF(x + 8.0f * s, y + 1.8f * s),
                        new PointF(x + 8.0f * s, y + 4.3f * s),
                        new PointF(x + 10.5f * s, y + 4.3f * s)
                    });
                }
            }
        }

        static void DrawCloseButton(Graphics g, RectangleF closeRect, double scale,
            bool isLight, bool isHovered, bool isPressed)
        {
            if (closeRect.IsEmpty) return;
            Color glyphColor;
            if (isHovered)
            {
                float radius = Math.Min(closeRect.Width * 0.5f, 4f * (float)scale);
                Color bgFill = isLight
                    ? Color.FromArgb(isPressed ? 24 : 16, 0, 0, 0)
                    : Color.FromArgb(isPressed ? 10 : 20, 255, 255, 255);
                using (var pillPath = CreateRoundedRect(closeRect, radius))
                using (var fill = new SolidBrush(bgFill))
                {
                    g.FillPath(fill, pillPath);
                }
                glyphColor = isLight ? Color.FromArgb(255, 0x0f, 0x17, 0x2a) : Color.White;
            }
            else
            {
                glyphColor = isLight
                    ? Color.FromArgb(255, 0x64, 0x74, 0x8b)
                    : Color.FromArgb(255, 0xa3, 0xac, 0xbe);
            }

            float crossSize = Math.Max(7f, Math.Min(10f * (float)scale, closeRect.Height * 0.58f));
            float s = crossSize / 10f;
            float cx = closeRect.X + (closeRect.Width - crossSize) * 0.5f;
            float cy = closeRect.Y + (closeRect.Height - crossSize) * 0.5f;
            using (var pen = new Pen(glyphColor, 1.1f * s))
            {
                pen.StartCap = LineCap.Round;
                pen.EndCap = LineCap.Round;
                g.DrawLine(pen, cx + 2f * s, cy + 2f * s, cx + 8f * s, cy + 8f * s);
                g.DrawLine(pen, cx + 8f * s, cy + 2f * s, cx + 2f * s, cy + 8f * s);
            }
        }

        internal static Bitmap RenderBarBitmap(int width, int height, double scale, BarStyle style,
            Window[] items, int hoverIndex, bool barFocused)
        {
            scale = NormalizeScale(scale);
            int barH, bottomGap;
            ComputeMetrics(Math.Max(1, height), scale, out barH, out bottomGap);
            float indLeft = 0f;
            float indWidth = 0f;
            if (items != null)
            {
                for (int i = 0; i < items.Length; ++i)
                {
                    if (items[i] != null && items[i].isStackActive)
                    {
                        RectangleF tr = TabRect(i, items.Length, Math.Max(1, width), barH);
                        indLeft = tr.Left;
                        indWidth = tr.Width;
                        break;
                    }
                }
            }
            return RenderBarBitmap(width, height, scale, style, items, hoverIndex, false, -1, false, indLeft, indWidth);
        }

        internal static Bitmap RenderBarBitmap(int width, int height, double scale, BarStyle style,
            Window[] items, int hoverIndex, bool hoverClose, int pressedIndex, bool pressedClose,
            float indicatorLeft, float indicatorWidth)
        {
            width = Math.Max(1, Math.Min(16384, width));
            height = Math.Max(1, Math.Min(512, height));
            scale = NormalizeScale(scale);

            int barH, bottomGap;
            ComputeMetrics(height, scale, out barH, out bottomGap);
            float outerRadius = style.CornerRadius > 0
                ? Math.Min(barH / 2f, 8f * (float)scale)
                : 0f;
            bool isLight = IsLightColor(style.Bg);

            var output = new Bitmap(width, height, PixelFormat.Format32bppPArgb);
            try
            {
                using (var hi = new Bitmap(width * 2, height * 2, PixelFormat.Format32bppPArgb))
                {
                    using (var g = Graphics.FromImage(hi))
                    {
                        g.Clear(Color.Transparent);
                        g.ScaleTransform(2f, 2f);
                        g.SmoothingMode = SmoothingMode.AntiAlias;
                        g.PixelOffsetMode = PixelOffsetMode.HighQuality;
                        g.CompositingQuality = CompositingQuality.Default;
                        g.TextRenderingHint = TextRenderingHint.AntiAlias;
                        g.InterpolationMode = InterpolationMode.Bilinear;

                        var outerRect = new RectangleF(0f, 0f, width, barH);
                        using (var outerPath = CreateRoundedRect(outerRect, outerRadius))
                        using (var bgBrush = new SolidBrush(WithAlpha(style.Bg, 255)))
                        {
                            g.FillPath(bgBrush, outerPath);
                        }

                        if (width > 2 && barH > 2)
                        {
                            var innerRect = new RectangleF(1f, 1f, width - 2f, barH - 2f);
                            float innerRadius = outerRadius > 0f ? Math.Max(0f, outerRadius - 1f) : 0f;
                            using (var innerPath = CreateRoundedRect(innerRect, innerRadius))
                            {
                                GraphicsState clipState = g.Save();
                                try
                                {
                                    g.SetClip(innerPath);

                                    if (indicatorWidth > 0f)
                                    {
                                        using (var indBrush = new SolidBrush(WithAlpha(style.ActiveBg, 255)))
                                        {
                                            g.FillRectangle(indBrush, indicatorLeft, 1f, indicatorWidth, barH - 2f);
                                        }
                                        if (style.HasExplicitIndicator)
                                        {
                                            float indH = Math.Max(1.5f, 2f * (float)scale);
                                            float inset = Math.Min(indicatorWidth * 0.25f, Math.Max(4f, 8f * (float)scale));
                                            float accentW = indicatorWidth - inset * 2f;
                                            if (accentW > 0f)
                                            {
                                                var accentRect = new RectangleF(indicatorLeft + inset, barH - 1f - indH, accentW, indH);
                                                using (var accentPath = CreateRoundedRect(accentRect, indH * 0.5f))
                                                using (var accentBrush = new SolidBrush(WithAlpha(style.Indicator, 255)))
                                                {
                                                    g.FillPath(accentBrush, accentPath);
                                                }
                                            }
                                        }
                                    }

                                    int count = items == null ? 0 : items.Length;
                                    if (count > 0)
                                    {
                                        bool defaultDarkText = !isLight && IsCloseColor(style.Text, 0xa3, 0xac, 0xbe, 4);
                                        bool defaultHoverBg = IsCloseColor(style.HoverBg, 0x19, 0x1d, 0x25, 4);

                                        Color activePrimary, activeSecondary;
                                        if (style.HasExplicitActiveText)
                                        {
                                            activePrimary = WithAlpha(style.ActiveText, 255);
                                            activeSecondary = Mix(activePrimary, style.Bg, 0.30f);
                                        }
                                        else if (defaultDarkText)
                                        {
                                            activePrimary = Color.FromArgb(255, 0xf0, 0xf3, 0xf8);
                                            activeSecondary = Color.FromArgb(255, 0x9a, 0xa3, 0xb5);
                                        }
                                        else if (isLight)
                                        {
                                            activePrimary = Mix(style.Text, Color.FromArgb(255, 0x0f, 0x17, 0x2a), 0.45f);
                                            activeSecondary = Mix(activePrimary, style.Bg, 0.38f);
                                        }
                                        else
                                        {
                                            activePrimary = Mix(style.Text, Color.White, 0.55f);
                                            activeSecondary = Mix(activePrimary, style.Bg, 0.32f);
                                        }

                                        Color inactivePrimary = WithAlpha(style.Text, 255);
                                        Color inactiveSecondary = defaultDarkText
                                            ? Color.FromArgb(255, 0x7d, 0x87, 0x9c)
                                            : Mix(style.Text, style.Bg, 0.26f);

                                        Color hoverPrimary = defaultDarkText
                                            ? Color.FromArgb(255, 0xc4, 0xcb, 0xd8)
                                            : Mix(inactivePrimary, activePrimary, 0.45f);
                                        Color hoverSecondary = defaultDarkText
                                            ? Color.FromArgb(255, 0x8c, 0x96, 0xaa)
                                            : Mix(inactiveSecondary, activeSecondary, 0.40f);

                                        Color pressedPrimary = defaultDarkText
                                            ? Color.FromArgb(255, 0x8f, 0x98, 0xab)
                                            : Mix(inactivePrimary, style.Bg, 0.16f);
                                        Color pressedSecondary = defaultDarkText
                                            ? Color.FromArgb(255, 0x70, 0x79, 0x8c)
                                            : Mix(inactiveSecondary, style.Bg, 0.18f);

                                        Color hoverFillColor;
                                        if (defaultHoverBg || style.HoverBg.A == 0)
                                        {
                                            hoverFillColor = isLight
                                                ? Color.FromArgb(13, 0, 0, 0)
                                                : Color.FromArgb(15, 255, 255, 255);
                                        }
                                        else
                                        {
                                            hoverFillColor = WithAlpha(style.HoverBg, isLight ? 140 : 110);
                                        }
                                        Color pressedFillColor = isLight
                                            ? Color.FromArgb(20, 0, 0, 0)
                                            : Color.FromArgb(10, 255, 255, 255);
                                        Color dividerColor = isLight
                                            ? Color.FromArgb(24, 0, 0, 0)
                                            : Color.FromArgb(20, 255, 255, 255);

                                        float iconSize = Math.Max(10f, Math.Min(14f * (float)scale, barH * 0.50f));
                                        float fontPx = Math.Max(10f, Math.Min(12.5f * (float)scale, barH * 0.56f));
                                        float iconGap = Math.Max(4f, 6f * (float)scale);
                                        float partGap = Math.Max(4f, 6f * (float)scale);
                                        float divInset = Math.Max(4f, Math.Min(barH * 0.28f, 8f * (float)scale));

                                        using (var font = new Font(FontFamilyName, fontPx, FontStyle.Regular, GraphicsUnit.Pixel))
                                        using (var measureFormat = new StringFormat(StringFormat.GenericTypographic))
                                        using (var drawFormat = new StringFormat(StringFormat.GenericTypographic))
                                        using (var dividerPen = new Pen(dividerColor, 1f))
                                        {
                                            measureFormat.FormatFlags = StringFormatFlags.NoWrap | StringFormatFlags.NoClip;
                                            drawFormat.Alignment = StringAlignment.Near;
                                            drawFormat.LineAlignment = StringAlignment.Center;
                                            drawFormat.FormatFlags = StringFormatFlags.NoWrap;
                                            drawFormat.Trimming = StringTrimming.EllipsisCharacter;

                                            for (int i = 0; i < count; ++i)
                                            {
                                                var item = items[i];
                                                if (item == null) continue;
                                                RectangleF tabRect = TabRect(i, count, width, barH);
                                                if (tabRect.Width <= 0f || tabRect.Height <= 0f) continue;

                                                bool isActive = item.isStackActive;
                                                bool isHovered = hoverIndex == i;
                                                bool isTabPressed = !isActive && pressedIndex == i && !pressedClose;

                                                if (!isActive)
                                                {
                                                    if (isTabPressed)
                                                    {
                                                        using (var pb = new SolidBrush(pressedFillColor))
                                                            g.FillRectangle(pb, tabRect);
                                                    }
                                                    else if (isHovered)
                                                    {
                                                        using (var hb = new SolidBrush(hoverFillColor))
                                                            g.FillRectangle(hb, tabRect);
                                                    }
                                                }

                                                if (i > 0)
                                                {
                                                    var prev = items[i - 1];
                                                    bool prevActive = prev != null && prev.isStackActive;
                                                    bool prevHovered = hoverIndex == i - 1;
                                                    if (!isActive && !prevActive && !isHovered && !prevHovered && barH > divInset * 2f + 1f)
                                                    {
                                                        float divX = tabRect.Left + 0.5f;
                                                        g.DrawLine(dividerPen, divX, divInset, divX, barH - divInset);
                                                    }
                                                }

                                                Color primaryColor, secondaryColor;
                                                if (isActive)
                                                {
                                                    primaryColor = activePrimary;
                                                    secondaryColor = activeSecondary;
                                                }
                                                else if (isTabPressed)
                                                {
                                                    primaryColor = pressedPrimary;
                                                    secondaryColor = pressedSecondary;
                                                }
                                                else if (isHovered)
                                                {
                                                    primaryColor = hoverPrimary;
                                                    secondaryColor = hoverSecondary;
                                                }
                                                else
                                                {
                                                    primaryColor = inactivePrimary;
                                                    secondaryColor = inactiveSecondary;
                                                }

                                                string primary, secondary;
                                                SplitTitle(item.title, item.processName, out primary, out secondary);

                                                float padX = Math.Max(14f, Math.Min(tabRect.Width * 0.14f, 26f * (float)scale));
                                                float availW = Math.Max(0f, tabRect.Width - padX * 2f);
                                                bool showIcon = tabRect.Width >= iconSize + 12f;
                                                float iconBlockW = showIcon ? iconSize + iconGap : 0f;
                                                float centerY = tabRect.Y + tabRect.Height * 0.5f;

                                                if (availW >= 4f)
                                                {
                                                    float primaryW = g.MeasureString(primary, font, new PointF(0f, 0f), measureFormat).Width;
                                                    float secondaryW = secondary.Length > 0
                                                        ? g.MeasureString(secondary, font, new PointF(0f, 0f), measureFormat).Width
                                                        : 0f;

                                                    bool drawSecondary = false;
                                                    float drawX;
                                                    float primaryDrawW;
                                                    float secondaryDrawW = 0f;

                                                    if (secondary.Length > 0)
                                                    {
                                                        float fullW = iconBlockW + primaryW + partGap + secondaryW;
                                                        if (fullW <= availW)
                                                        {
                                                            drawSecondary = true;
                                                            drawX = tabRect.Left + (tabRect.Width - fullW) * 0.5f;
                                                            primaryDrawW = primaryW + 2f;
                                                            secondaryDrawW = secondaryW + 2f;
                                                        }
                                                        else
                                                        {
                                                            float remSec = availW - iconBlockW - primaryW - partGap;
                                                            if (remSec >= 24f)
                                                            {
                                                                drawSecondary = true;
                                                                drawX = tabRect.Left + padX;
                                                                primaryDrawW = primaryW + 2f;
                                                                secondaryDrawW = Math.Max(0f, remSec);
                                                            }
                                                            else
                                                            {
                                                                float availPrim = Math.Max(0f, availW - iconBlockW);
                                                                if (primaryW <= availPrim)
                                                                {
                                                                    float soloW = iconBlockW + primaryW;
                                                                    drawX = tabRect.Left + (tabRect.Width - soloW) * 0.5f;
                                                                    primaryDrawW = primaryW + 2f;
                                                                }
                                                                else
                                                                {
                                                                    drawX = tabRect.Left + padX;
                                                                    primaryDrawW = availPrim;
                                                                }
                                                            }
                                                        }
                                                    }
                                                    else
                                                    {
                                                        float availPrim = Math.Max(0f, availW - iconBlockW);
                                                        if (primaryW <= availPrim)
                                                        {
                                                            float soloW = iconBlockW + primaryW;
                                                            drawX = tabRect.Left + (tabRect.Width - soloW) * 0.5f;
                                                            primaryDrawW = primaryW + 2f;
                                                        }
                                                        else
                                                        {
                                                            drawX = tabRect.Left + padX;
                                                            primaryDrawW = availPrim;
                                                        }
                                                    }

                                                    RectangleF closeRect = isHovered
                                                        ? CloseButtonRect(tabRect, scale)
                                                        : RectangleF.Empty;
                                                    float textMaxRight = !closeRect.IsEmpty
                                                        ? Math.Min(tabRect.Right - padX + 2f, closeRect.Left - 4f * (float)scale)
                                                        : tabRect.Right - padX + 2f;

                                                    if (showIcon)
                                                    {
                                                        DrawGlyph(g, ClassifyProcess(item.processName),
                                                            drawX, centerY - iconSize * 0.5f, iconSize, primaryColor);
                                                    }

                                                    float textX = drawX + iconBlockW;
                                                    if (primaryDrawW > 1f)
                                                    {
                                                        float clampedPrimW = Math.Min(primaryDrawW, Math.Max(0f, textMaxRight - textX));
                                                        if (clampedPrimW > 1f)
                                                        {
                                                            var pRect = new RectangleF(textX, tabRect.Y, clampedPrimW, tabRect.Height);
                                                            using (var pBrush = new SolidBrush(primaryColor))
                                                            {
                                                                g.DrawString(primary, font, pBrush, pRect, drawFormat);
                                                            }
                                                        }
                                                    }

                                                    if (drawSecondary && secondaryDrawW > 1f)
                                                    {
                                                        float secX = textX + primaryW + partGap;
                                                        float clampedSecW = Math.Min(secondaryDrawW, Math.Max(0f, textMaxRight - secX));
                                                        if (clampedSecW > 1f)
                                                        {
                                                            var sRect = new RectangleF(secX, tabRect.Y, clampedSecW, tabRect.Height);
                                                            using (var sBrush = new SolidBrush(secondaryColor))
                                                            {
                                                                g.DrawString(secondary, font, sBrush, sRect, drawFormat);
                                                            }
                                                        }
                                                    }
                                                }
                                                else if (showIcon)
                                                {
                                                    DrawGlyph(g, ClassifyProcess(item.processName),
                                                        tabRect.Left + (tabRect.Width - iconSize) * 0.5f,
                                                        centerY - iconSize * 0.5f, iconSize, primaryColor);
                                                }

                                                if (isHovered)
                                                {
                                                    RectangleF closeRect = CloseButtonRect(tabRect, scale);
                                                    DrawCloseButton(g, closeRect, scale, isLight,
                                                        hoverClose, pressedIndex == i && pressedClose);
                                                }
                                            }
                                        }
                                    }
                                }
                                finally { g.Restore(clipState); }
                            }
                        }

                        if (width > 1 && barH > 1)
                        {
                            var borderRect = new RectangleF(0.5f, 0.5f, width - 1f, barH - 1f);
                            float borderRadius = outerRadius > 0f ? Math.Max(0f, outerRadius - 0.5f) : 0f;
                            using (var borderPath = CreateRoundedRect(borderRect, borderRadius))
                            using (var borderPen = new Pen(StripLineColor(style.Bg, isLight), 1f))
                            {
                                g.DrawPath(borderPen, borderPath);
                            }
                        }
                    }

                    using (var og = Graphics.FromImage(output))
                    {
                        og.Clear(Color.Transparent);
                        og.CompositingMode = CompositingMode.SourceCopy;
                        og.CompositingQuality = CompositingQuality.Default;
                        og.InterpolationMode = InterpolationMode.Bilinear;
                        og.PixelOffsetMode = PixelOffsetMode.HighQuality;
                        using (var attrs = new ImageAttributes())
                        {
                            attrs.SetWrapMode(WrapMode.TileFlipXY);
                            og.DrawImage(hi, new Rectangle(0, 0, width, height),
                                0, 0, hi.Width, hi.Height, GraphicsUnit.Pixel, attrs);
                        }
                    }
                }
                return output;
            }
            catch
            {
                output.Dispose();
                throw;
            }
        }

        internal static Uri Endpoint(string config, string address = null)
        {
            if (address == null)
                address = new Document(ConfigStore.Read(config)).Get("bar_compat", "bind_addr", "127.0.0.1:6123");
            var endpoint = new Uri("ws://" + address + "/");
            IPAddress ip;
            if (!IPAddress.TryParse(endpoint.DnsSafeHost, out ip) || !IPAddress.IsLoopback(ip) ||
                endpoint.UserInfo.Length > 0 || endpoint.AbsolutePath != "/" || endpoint.Query.Length > 0)
                throw new InvalidDataException("Stack tabs require a loopback bar address.");
            return endpoint;
        }

        async void Start(object sender, EventArgs args)
        {
            Application.Idle -= Start;
            // Install a UI synchronization context even before an overlay is visible.
            if (SynchronizationContext.Current == null)
                SynchronizationContext.SetSynchronizationContext(new WindowsFormsSynchronizationContext());
            var offline = Stopwatch.StartNew();
            while (offline.Elapsed.TotalSeconds < 15)
            {
                using (var ws = new ClientWebSocket())
                {
                    socket = ws;
                    try
                    {
                        ws.Options.Proxy = null;
                        string token = Environment.GetEnvironmentVariable("MOTIONWM_BAR_TOKEN");
                        if (!String.IsNullOrEmpty(token))
                            ws.Options.SetRequestHeader("Authorization", "Bearer " + token);
                        using (var timeout = new CancellationTokenSource(2500))
                            await ws.ConnectAsync(Endpoint(path, address), timeout.Token);
                        requested = dirty = false;
                        await Send(ws, "sub -e all");
                        await Refresh(ws);
                        var buffer = new ArraySegment<byte>(new byte[8192]);
                        while (ws.State == WebSocketState.Open)
                        {
                            string raw;
                            using (var stream = new MemoryStream())
                            using (var timeout = new CancellationTokenSource())
                            {
                                if (requested) timeout.CancelAfter(4000);
                                WebSocketReceiveResult r;
                                do
                                {
                                    r = await ws.ReceiveAsync(buffer, timeout.Token);
                                    if (r.MessageType != WebSocketMessageType.Text || stream.Length + r.Count > json.MaxJsonLength)
                                        throw new InvalidDataException("Invalid bar message.");
                                    stream.Write(buffer.Array, 0, r.Count);
                                } while (!r.EndOfMessage);
                                raw = Encoding.UTF8.GetString(stream.GetBuffer(), 0, (int)stream.Length);
                            }
                            var msg = json.Deserialize<Message>(raw);
                            if (msg.messageType == "event_subscription")
                            {
                                if (requested) dirty = true;
                                else await Refresh(ws);
                            }
                            else if (msg.clientMessage != null && msg.clientMessage.StartsWith("query "))
                            {
                                if (!msg.success) throw new InvalidDataException("Unsupported bar query.");
                                if (msg.clientMessage == "query paused")
                                {
                                    var dict = msg.data as IDictionary<string, object>;
                                    object flag;
                                    if (dict != null && dict.TryGetValue("paused", out flag) && flag is bool)
                                        paused = (bool)flag;
                                    else if (msg.data is bool)
                                        paused = (bool)msg.data;
                                }
                                if (msg.clientMessage == "query appearance")
                                    theme = json.ConvertToType<Theme>(msg.data);
                                if (msg.clientMessage == "query monitors")
                                {
                                    Draw(json.ConvertToType<Snapshot>(msg.data));
                                    requested = false;
                                    offline.Stop();
                                    if (dirty) await Refresh(ws);
                                }
                            }
                        }
                    }
                    catch (Exception ex)
                    {
                        // Startup and restart may temporarily close the socket.
                        Debug.WriteLine(ex.Message);
                    }
                    finally
                    {
                        if (!offline.IsRunning) offline.Restart();
                        idleExit.Stop();
                        socket = null;
                        usedTabs.Clear();
                        RemoveUnused(tabs, usedTabs);
                    }
                }
                await Task.Delay(550);
            }
            ExitThread();
        }

        async Task Refresh(ClientWebSocket ws)
        {
            dirty = false;
            requested = true;
            await Send(ws, "query paused");
            await Send(ws, "query appearance");
            await Send(ws, "query monitors");
        }

        async Task Send(ClientWebSocket ws, string command)
        {
            await writer.WaitAsync();
            try
            {
                using (var timeout = new CancellationTokenSource(2500))
                    await ws.SendAsync(new ArraySegment<byte>(Encoding.UTF8.GetBytes(command)),
                        WebSocketMessageType.Text, true, timeout.Token);
            }
            finally { writer.Release(); }
        }

        async void Focus(string id)
        {
            var ws = socket;
            if (ws == null || String.IsNullOrEmpty(id) || !Regex.IsMatch(id, @"^win-[0-9]+\z")) return;
            try { await Send(ws, "command focus --window " + id); }
            catch (Exception ex) { Debug.WriteLine(ex.Message); }
        }

        async void CloseWindow(string id)
        {
            var ws = socket;
            if (ws == null || String.IsNullOrEmpty(id) || !Regex.IsMatch(id, @"^win-[0-9]+\z")) return;
            try { await Send(ws, "command close --window " + id); }
            catch (Exception ex) { Debug.WriteLine(ex.Message); }
        }

        static Color ParseColor(string hex, Color fallback)
        {
            if (String.IsNullOrWhiteSpace(hex)) return fallback;
            try { return ColorTranslator.FromHtml(hex); }
            catch (Exception) { return fallback; }
        }

        internal static long ParseWinId(string id)
        {
            long n;
            if (!String.IsNullOrEmpty(id) && id.StartsWith("win-", StringComparison.Ordinal) &&
                Int64.TryParse(id.Substring(4), NumberStyles.None, CultureInfo.InvariantCulture, out n))
                return n;
            return Int64.MaxValue;
        }

        static void RemoveUnused(Dictionary<string, Overlay> surfaces, HashSet<string> keep)
        {
            foreach (var key in surfaces.Keys.Where(k => !keep.Contains(k)).ToArray())
            {
                surfaces[key].Dispose();
                surfaces.Remove(key);
            }
        }

        Overlay Surface(string key)
        {
            Overlay overlay;
            if (!tabs.TryGetValue(key, out overlay) || overlay.IsDisposed)
            {
                overlay = new Overlay(Focus, CloseWindow);
                tabs[key] = overlay;
            }
            return overlay;
        }

        void Draw(Snapshot snapshot)
        {
            usedTabs.Clear();
            hasAnyStack = false;
            if (theme == null || snapshot == null || snapshot.monitors == null)
            {
                RemoveUnused(tabs, usedTabs);
                return;
            }
            if (theme.stackTabs)
            {
                foreach (var monitor in snapshot.monitors)
                foreach (var ws in monitor.children)
                foreach (var w in ws.children)
                {
                    if (w.stack != null && w.stack.Length > 1) { hasAnyStack = true; break; }
                }
            }
            if (!paused && theme.stackTabs)
            {
                Color bg = ParseColor(theme.stackBarBg, Color.FromArgb(0x0a, 0x0e, 0x16));
                Color activeBg = ParseColor(theme.stackBarActiveBg, Color.FromArgb(0x0e, 0x13, 0x1d));
                Color hoverBg = ParseColor(theme.stackBarHoverBg, Color.FromArgb(0x19, 0x1d, 0x25));
                Color text = ParseColor(theme.stackBarText, Color.FromArgb(0xa3, 0xac, 0xbe));
                Color activeText = ParseColor(theme.stackBarActiveText, text);
                bool hasExplicitActiveText = !String.IsNullOrWhiteSpace(theme.stackBarActiveText) &&
                    activeText.ToArgb() != text.ToArgb();
                foreach (var monitor in snapshot.monitors)
                foreach (var ws in monitor.children.Where(x => x.isDisplayed))
                {
                    var windows = ws.children.ToDictionary(w => w.id);
                    double scale = NormalizeScale(monitor.scaleFactor);
                    int radius = theme.stackBarRounded
                        ? Math.Max(0, (int)Math.Round(8.0 * scale))
                        : 0;
                    foreach (var w in ws.children)
                    {
                        if (!w.isVisible || !w.isStackActive || w.width <= 0 || w.height <= 0 ||
                            w.stackBarHeight <= 0 || w.stack == null || w.stack.Length <= 1 ||
                            (w.state != null && w.state.type == "fullscreen")) continue;
                        var h = new IntPtr(w.handle);
                        if (!Overlay.IsWindow(h)) continue;
                        try
                        {
                            string borderHex = w.hasFocus
                                ? (theme.stackedFocusedBorder ?? theme.focusedBorder)
                                : (theme.stackedUnfocusedBorder ?? theme.unfocusedBorder);
                            bool hasExplicitIndicator = !String.IsNullOrWhiteSpace(theme.stackBarIndicator);
                            Color indicator = ParseColor(theme.stackBarIndicator,
                                ParseColor(borderHex, Color.FromArgb(206, 184, 248)));
                            var style = new BarStyle
                            {
                                Bg = bg,
                                ActiveBg = activeBg,
                                HoverBg = hoverBg,
                                Text = text,
                                ActiveText = activeText,
                                Indicator = indicator,
                                CornerRadius = radius,
                                HasExplicitActiveText = hasExplicitActiveText,
                                HasExplicitIndicator = hasExplicitIndicator
                            };
                            // Keep tabs in a deterministic, non-shuffling order across both stacks
                            // and 3+ card Deck/VerticalDeck layouts by sorting numerically by ID.
                            var sortedIds = w.stack
                                .OrderBy(id => ParseWinId(id))
                                .ThenBy(id => id, StringComparer.Ordinal)
                                .ToArray();
                            string first = sortedIds[0];
                            if (usedTabs.Contains(first)) continue;
                            var items = sortedIds
                                .Where(id => windows.ContainsKey(id))
                                .Select(id => windows[id]).ToArray();
                            if (items.Length > 1)
                            {
                                Surface(first).Place(h,
                                    new Rectangle(w.x, w.y - w.stackBarHeight, w.width, w.stackBarHeight),
                                    scale, style, items, w.hasFocus);
                                usedTabs.Add(first);
                            }
                        }
                        catch (Exception ex)
                        {
                            // Never let one closing or protected window break tabs for others.
                            Debug.WriteLine(ex.Message);
                        }
                    }
                }
            }
            RemoveUnused(tabs, usedTabs);
            if (Idle) idleExit.Start();
            else idleExit.Stop();
        }

        sealed class Overlay : Form
        {
            const int WS_EX_LAYERED = 0x00080000;
            const int WS_EX_TOOLWINDOW = 0x00000080;
            const int WS_EX_NOACTIVATE = 0x08000000;
            const byte AC_SRC_OVER = 0;
            const byte AC_SRC_ALPHA = 1;
            const int ULW_ALPHA = 2;
            const int GWLP_HWNDPARENT = -8;
            const uint GW_HWNDPREV = 3;
            const uint SWP_NOSIZE = 0x0001;
            const uint SWP_NOMOVE = 0x0002;
            const uint SWP_NOACTIVATE = 0x0010;
            const double AnimDurationMs = 200.0;

            [StructLayout(LayoutKind.Sequential)]
            struct POINT
            {
                public int x;
                public int y;
                public POINT(int x, int y) { this.x = x; this.y = y; }
            }

            [StructLayout(LayoutKind.Sequential)]
            struct SIZE
            {
                public int cx;
                public int cy;
                public SIZE(int cx, int cy) { this.cx = cx; this.cy = cy; }
            }

            [StructLayout(LayoutKind.Sequential, Pack = 1)]
            struct BLENDFUNCTION
            {
                public byte BlendOp;
                public byte BlendFlags;
                public byte SourceConstantAlpha;
                public byte AlphaFormat;
            }

            sealed class OwnerHandle : IWin32Window { public IntPtr Handle { get; set; } }
            [DllImport("user32.dll")] internal static extern bool IsWindow(IntPtr hwnd);
            [DllImport("user32.dll")] static extern IntPtr GetWindow(IntPtr hWnd, uint uCmd);
            [DllImport("user32.dll", EntryPoint = "SetWindowLongPtrW", SetLastError = true)]
            static extern IntPtr SetWindowLongPtr(IntPtr hWnd, int nIndex, IntPtr dwNewLong);
            [DllImport("user32.dll", SetLastError = true)]
            static extern bool SetWindowPos(IntPtr hWnd, IntPtr hWndInsertAfter, int X, int Y,
                int cx, int cy, uint uFlags);
            [DllImport("user32.dll", SetLastError = true)]
            static extern bool UpdateLayeredWindow(IntPtr hwnd, IntPtr hdcDst, ref POINT pptDst,
                ref SIZE psize, IntPtr hdcSrc, ref POINT pprSrc, int crKey,
                ref BLENDFUNCTION pblend, int dwFlags);
            [DllImport("user32.dll", SetLastError = true)] static extern IntPtr GetDC(IntPtr hwnd);
            [DllImport("user32.dll")] static extern int ReleaseDC(IntPtr hwnd, IntPtr hdc);
            [DllImport("gdi32.dll", SetLastError = true)] static extern IntPtr CreateCompatibleDC(IntPtr hdc);
            [DllImport("gdi32.dll")] static extern bool DeleteDC(IntPtr hdc);
            [DllImport("gdi32.dll")] static extern IntPtr SelectObject(IntPtr hdc, IntPtr hgdiobj);
            [DllImport("gdi32.dll")] static extern bool DeleteObject(IntPtr hObject);

            readonly Action<string> focus;
            readonly Action<string> closeWindow;
            readonly System.Windows.Forms.Timer animTimer = new System.Windows.Forms.Timer { Interval = 16 };
            readonly Stopwatch animClock = new Stopwatch();
            Window[] items;
            BarStyle style;
            IntPtr ownerHwnd;
            double scale = 1.0;
            bool barFocused;
            int hover = -1;
            bool hoverClose;
            int pressedIndex = -1;
            bool pressedClose;
            string pressedId;

            float animStartLeft, animStartWidth;
            float animTargetLeft, animTargetWidth;
            float animCurrentLeft, animCurrentWidth;
            bool hasIndicator, animating;
            int prevActiveIndex = -1;
            int prevCount;
            Size prevSize = Size.Empty;

            internal Overlay(Action<string> onClick, Action<string> onClose)
            {
                focus = onClick;
                closeWindow = onClose;
                AutoScaleMode = AutoScaleMode.None;
                StartPosition = FormStartPosition.Manual;
                FormBorderStyle = FormBorderStyle.None;
                ShowInTaskbar = false;
                Cursor = Cursors.Default;
                animTimer.Tick += OnAnimTick;
            }

            protected override void Dispose(bool disposing)
            {
                if (disposing)
                {
                    animating = false;
                    animTimer.Stop();
                    animTimer.Tick -= OnAnimTick;
                    animTimer.Dispose();
                }
                base.Dispose(disposing);
            }

            protected override bool ShowWithoutActivation { get { return true; } }

            protected override CreateParams CreateParams
            {
                get
                {
                    var cp = base.CreateParams;
                    cp.ExStyle |= WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
                    return cp;
                }
            }

            protected override void WndProc(ref System.Windows.Forms.Message m)
            {
                if (m.Msg == 0x21) { m.Result = new IntPtr(3); return; } // MA_NOACTIVATE
                base.WndProc(ref m);
            }

            void OnAnimTick(object sender, EventArgs e)
            {
                if (IsDisposed || !Visible || !animating)
                {
                    animating = false;
                    animTimer.Stop();
                    animClock.Stop();
                    return;
                }
                double elapsed = animClock.Elapsed.TotalMilliseconds;
                if (elapsed >= AnimDurationMs)
                {
                    animCurrentLeft = animTargetLeft;
                    animCurrentWidth = animTargetWidth;
                    animating = false;
                    animTimer.Stop();
                    animClock.Stop();
                }
                else
                {
                    double eased = CubicBezierEase(elapsed / AnimDurationMs);
                    animCurrentLeft = (float)(animStartLeft + (animTargetLeft - animStartLeft) * eased);
                    animCurrentWidth = (float)(animStartWidth + (animTargetWidth - animStartWidth) * eased);
                }
                Repaint();
            }

            static int ActiveIndexOf(Window[] members)
            {
                if (members == null) return -1;
                for (int i = 0; i < members.Length; ++i)
                {
                    if (members[i] != null && members[i].isStackActive) return i;
                }
                return -1;
            }

            bool SameItems(Window[] members)
            {
                if (items == members) return true;
                if (items == null || members == null || items.Length != members.Length) return false;
                for (int i = 0; i < items.Length; ++i)
                {
                    var a = items[i];
                    var b = members[i];
                    if (a.id != b.id || a.handle != b.handle || a.title != b.title || a.hasFocus != b.hasFocus ||
                        a.isStackActive != b.isStackActive || a.processName != b.processName) return false;
                }
                return true;
            }

            internal void Place(IntPtr h, Rectangle bounds, double nextScale, BarStyle nextStyle,
                Window[] members, bool nextBarFocused)
            {
                nextScale = NormalizeScale(nextScale);
                if (Visible && ownerHwnd == h && Bounds == bounds && Math.Abs(scale - nextScale) < 0.001 &&
                    barFocused == nextBarFocused && style.Equals(nextStyle) && SameItems(members))
                    return;

                bool wasVisible = Visible;
                int count = members == null ? 0 : members.Length;
                int activeIndex = ActiveIndexOf(members);
                int barH, bottomGap;
                ComputeMetrics(bounds.Height, nextScale, out barH, out bottomGap);
                float targetLeft = 0f;
                float targetWidth = 0f;
                if (activeIndex >= 0 && count > 0)
                {
                    RectangleF targetRect = TabRect(activeIndex, count, bounds.Width, barH);
                    targetLeft = targetRect.Left;
                    targetWidth = targetRect.Width;
                }

                bool canSlide = wasVisible && prevSize == bounds.Size && prevCount == count &&
                                hasIndicator && activeIndex >= 0 && prevActiveIndex >= 0 &&
                                activeIndex != prevActiveIndex;
                bool keepSliding = animating && wasVisible && prevSize == bounds.Size && prevCount == count &&
                                   activeIndex == prevActiveIndex && activeIndex >= 0;

                if (canSlide)
                {
                    animStartLeft = animCurrentLeft;
                    animStartWidth = animCurrentWidth;
                    animTargetLeft = targetLeft;
                    animTargetWidth = targetWidth;
                    animating = true;
                    animClock.Restart();
                    animTimer.Start();
                }
                else if (!keepSliding)
                {
                    animating = false;
                    animTimer.Stop();
                    animClock.Reset();
                    animStartLeft = animTargetLeft = animCurrentLeft = targetLeft;
                    animStartWidth = animTargetWidth = animCurrentWidth = targetWidth;
                }

                hasIndicator = activeIndex >= 0 && targetWidth > 0f;
                prevActiveIndex = activeIndex;
                prevCount = count;
                prevSize = bounds.Size;

                scale = nextScale;
                barFocused = nextBarFocused;
                style = nextStyle;
                items = members;
                if (items == null || hover >= items.Length)
                {
                    hover = -1;
                    hoverClose = false;
                }
                if (pressedIndex >= 0 && (items == null || pressedIndex >= items.Length || items[pressedIndex].id != pressedId))
                {
                    pressedIndex = -1;
                    pressedClose = false;
                    pressedId = null;
                }

                if (Bounds != bounds) Bounds = bounds;
                if (!Visible)
                {
                    ownerHwnd = h;
                    Show(new OwnerHandle { Handle = h });
                }
                else if (ownerHwnd != h && IsHandleCreated)
                {
                    ownerHwnd = h;
                    SetWindowLongPtr(Handle, GWLP_HWNDPARENT, h);
                    IntPtr insertAfter = GetWindow(h, GW_HWNDPREV);
                    if (insertAfter == Handle) insertAfter = IntPtr.Zero;
                    SetWindowPos(Handle, insertAfter, 0, 0, 0, 0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                }
                Repaint(bounds);
            }

            void Repaint()
            {
                Repaint(Bounds);
            }

            void Repaint(Rectangle bounds)
            {
                if (IsDisposed || !IsHandleCreated || bounds.Width <= 0 || bounds.Height <= 0) return;
                using (var bmp = RenderBarBitmap(bounds.Width, bounds.Height, scale, style,
                    items, hover, hoverClose, pressedIndex, pressedClose,
                    animCurrentLeft, animCurrentWidth))
                {
                    IntPtr screenDc = IntPtr.Zero;
                    IntPtr memDc = IntPtr.Zero;
                    IntPtr hBitmap = IntPtr.Zero;
                    IntPtr oldBitmap = IntPtr.Zero;
                    try
                    {
                        screenDc = GetDC(IntPtr.Zero);
                        if (screenDc == IntPtr.Zero) return;
                        memDc = CreateCompatibleDC(screenDc);
                        if (memDc == IntPtr.Zero) return;
                        hBitmap = bmp.GetHbitmap(Color.FromArgb(0));
                        if (hBitmap == IntPtr.Zero) return;
                        oldBitmap = SelectObject(memDc, hBitmap);
                        var topPos = new POINT(bounds.Left, bounds.Top);
                        var size = new SIZE(bmp.Width, bmp.Height);
                        var srcPos = new POINT(0, 0);
                        var blend = new BLENDFUNCTION
                        {
                            BlendOp = AC_SRC_OVER,
                            BlendFlags = 0,
                            SourceConstantAlpha = 255,
                            AlphaFormat = AC_SRC_ALPHA
                        };
                        UpdateLayeredWindow(Handle, screenDc, ref topPos, ref size,
                            memDc, ref srcPos, 0, ref blend, ULW_ALPHA);
                    }
                    finally
                    {
                        if (oldBitmap != IntPtr.Zero && memDc != IntPtr.Zero) SelectObject(memDc, oldBitmap);
                        if (hBitmap != IntPtr.Zero) DeleteObject(hBitmap);
                        if (memDc != IntPtr.Zero) DeleteDC(memDc);
                        if (screenDc != IntPtr.Zero) ReleaseDC(IntPtr.Zero, screenDc);
                    }
                }
            }

            void HitTab(int x, int y, out int index, out bool onClose)
            {
                index = -1;
                onClose = false;
                if (items == null || items.Length == 0) return;
                int barH, bottomGap;
                ComputeMetrics(Height, scale, out barH, out bottomGap);
                if (y < 0 || y >= barH || x < 1 || x >= Width - 1) return;
                for (int i = 0; i < items.Length; ++i)
                {
                    RectangleF tr = TabRect(i, items.Length, Width, barH);
                    if (x < tr.Right || i == items.Length - 1)
                    {
                        index = i;
                        RectangleF cr = CloseButtonRect(tr, scale);
                        onClose = !cr.IsEmpty && cr.Contains(x, y);
                        return;
                    }
                }
            }

            protected override void OnMouseMove(MouseEventArgs e)
            {
                int nextHover;
                bool nextClose;
                HitTab(e.X, e.Y, out nextHover, out nextClose);
                if (nextHover != hover || nextClose != hoverClose)
                {
                    hover = nextHover;
                    hoverClose = nextClose;
                    Repaint();
                }
            }

            protected override void OnMouseDown(MouseEventArgs e)
            {
                if (e.Button != MouseButtons.Left || items == null || items.Length == 0) return;
                int idx;
                bool onClose;
                HitTab(e.X, e.Y, out idx, out onClose);
                pressedIndex = idx;
                pressedClose = idx >= 0 && onClose;
                pressedId = idx >= 0 ? items[idx].id : null;
                hover = idx;
                hoverClose = idx >= 0 && onClose;
                Repaint();
            }

            protected override void OnMouseUp(MouseEventArgs e)
            {
                if (e.Button != MouseButtons.Left) return;
                int wasPressed = pressedIndex;
                bool wasPressedClose = pressedClose;
                string wasPressedId = pressedId;
                pressedIndex = -1;
                pressedClose = false;
                pressedId = null;

                int idx;
                bool onClose;
                HitTab(e.X, e.Y, out idx, out onClose);
                hover = idx;
                hoverClose = idx >= 0 && onClose;
                Repaint();

                if (wasPressed >= 0 && idx == wasPressed && items != null &&
                    idx < items.Length && items[idx].id == wasPressedId)
                {
                    if (wasPressedClose && onClose) closeWindow(items[idx].id);
                    else if (!wasPressedClose) focus(items[idx].id);
                }
            }

            protected override void OnMouseLeave(EventArgs e)
            {
                bool clearPressed = (Control.MouseButtons & MouseButtons.Left) == 0 && pressedIndex != -1;
                if (hover != -1 || hoverClose || clearPressed)
                {
                    hover = -1;
                    hoverClose = false;
                    if (clearPressed)
                    {
                        pressedIndex = -1;
                        pressedClose = false;
                        pressedId = null;
                    }
                    Repaint();
                }
            }

            protected override void OnPaintBackground(PaintEventArgs e) { }
            protected override void OnPaint(PaintEventArgs e) { }
        }
    }
}
