using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Drawing2D;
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
        struct BarStyle : IEquatable<BarStyle>
        {
            public Color Bg, ActiveBg, HoverBg, Text, ActiveText, Indicator;
            public int CornerRadius;

            public bool Equals(BarStyle o)
            {
                return Bg == o.Bg && ActiveBg == o.ActiveBg && HoverBg == o.HoverBg &&
                    Text == o.Text && ActiveText == o.ActiveText && Indicator == o.Indicator &&
                    CornerRadius == o.CornerRadius;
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
        sealed class Window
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
        sealed class State { public string type { get; set; } }

        readonly string path, address;
        readonly JavaScriptSerializer json = new JavaScriptSerializer();
        readonly Dictionary<IntPtr, Overlay> tabs = new Dictionary<IntPtr, Overlay>();
        readonly HashSet<IntPtr> usedTabs = new HashSet<IntPtr>();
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
            if (disposing) idleExit.Dispose();
            base.Dispose(disposing);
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
            if (ws == null || !Regex.IsMatch(id, @"^win-[0-9]+\z")) return;
            try { await Send(ws, "command focus --window " + id); }
            catch (Exception ex) { Debug.WriteLine(ex.Message); }
        }

        static Color ParseColor(string hex, Color fallback)
        {
            if (String.IsNullOrWhiteSpace(hex)) return fallback;
            try { return ColorTranslator.FromHtml(hex); }
            catch (Exception) { return fallback; }
        }

        static void RemoveUnused(Dictionary<IntPtr, Overlay> surfaces, HashSet<IntPtr> keep)
        {
            foreach (var h in surfaces.Keys.Where(k => !keep.Contains(k)).ToArray())
            {
                surfaces[h].Dispose();
                surfaces.Remove(h);
            }
        }

        Overlay Surface(IntPtr h)
        {
            Overlay overlay;
            if (!tabs.TryGetValue(h, out overlay) || overlay.IsDisposed)
            {
                overlay = new Overlay(Focus);
                tabs[h] = overlay;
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
                Color bg = ParseColor(theme.stackBarBg, Color.FromArgb(15, 23, 42));
                Color activeBg = ParseColor(theme.stackBarActiveBg, Color.FromArgb(37, 53, 77));
                Color hoverBg = ParseColor(theme.stackBarHoverBg, Color.FromArgb(54, 70, 98));
                Color text = ParseColor(theme.stackBarText, Color.White);
                Color activeText = ParseColor(theme.stackBarActiveText, text);
                foreach (var monitor in snapshot.monitors)
                foreach (var ws in monitor.children.Where(x => x.isDisplayed))
                {
                    var windows = ws.children.ToDictionary(w => w.id);
                    int radius = theme.stackBarRounded
                        ? Math.Max(0, (int)Math.Round(6.0 * monitor.scaleFactor))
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
                                CornerRadius = radius
                            };
                            // The active member is first in the engine's cycle order. Keep tabs
                            // stable when selecting another member by using the lowest ID first.
                            string first = w.stack.OrderBy(id => id, StringComparer.Ordinal).First();
                            int start = Array.IndexOf(w.stack, first);
                            var items = w.stack.Skip(start).Concat(w.stack.Take(start))
                                .Where(id => windows.ContainsKey(id))
                                .Select(id => windows[id]).ToArray();
                            if (items.Length > 1)
                            {
                                Surface(h).Place(h,
                                    new Rectangle(w.x, w.y - w.stackBarHeight, w.width, w.stackBarHeight),
                                    style, items);
                                usedTabs.Add(h);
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
            sealed class OwnerHandle : IWin32Window { public IntPtr Handle { get; set; } }
            [DllImport("user32.dll")] internal static extern bool IsWindow(IntPtr hwnd);
            readonly Action<string> focus;
            Window[] items;
            BarStyle style;
            int hover = -1;
            Font tabFont;

            internal Overlay(Action<string> onClick)
            {
                focus = onClick;
                AutoScaleMode = AutoScaleMode.None;
                StartPosition = FormStartPosition.Manual;
                FormBorderStyle = FormBorderStyle.None;
                ShowInTaskbar = false;
                DoubleBuffered = true;
                Cursor = Cursors.Hand;
            }

            protected override bool ShowWithoutActivation { get { return true; } }

            protected override CreateParams CreateParams
            {
                get
                {
                    var cp = base.CreateParams;
                    cp.ExStyle |= 0x08000000 | 0x80; // WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW
                    return cp;
                }
            }

            protected override void WndProc(ref System.Windows.Forms.Message m)
            {
                if (m.Msg == 0x21) { m.Result = new IntPtr(3); return; } // MA_NOACTIVATE
                base.WndProc(ref m);
            }

            bool SameItems(Window[] members)
            {
                if (items == members) return true;
                if (items == null || members == null || items.Length != members.Length) return false;
                for (int i = 0; i < items.Length; ++i)
                {
                    var a = items[i];
                    var b = members[i];
                    if (a.id != b.id || a.title != b.title || a.hasFocus != b.hasFocus ||
                        a.isStackActive != b.isStackActive || a.processName != b.processName) return false;
                }
                return true;
            }

            void ApplyTopCorners(int radius)
            {
                var old = Region;
                if (radius <= 0 || Width <= 2 * radius || Height <= radius)
                {
                    Region = null;
                }
                else
                {
                    int d = radius * 2;
                    using (var path = new GraphicsPath())
                    {
                        path.AddArc(0, 0, d, d, 180, 90);
                        path.AddArc(Width - d, 0, d, d, 270, 90);
                        path.AddLine(Width, Height, 0, Height);
                        path.CloseFigure();
                        Region = new Region(path);
                    }
                }
                if (old != null) old.Dispose();
            }

            internal void Place(IntPtr h, Rectangle bounds, BarStyle nextStyle, Window[] members)
            {
                if (Visible && Bounds == bounds && style.Equals(nextStyle) && SameItems(members))
                    return;
                bool reshape = Size != bounds.Size || style.CornerRadius != nextStyle.CornerRadius;
                if (Bounds != bounds) Bounds = bounds;
                style = nextStyle;
                items = members;
                BackColor = style.Bg;
                if (reshape)
                    ApplyTopCorners(style.CornerRadius);
                if (reshape || tabFont == null)
                {
                    if (tabFont != null) tabFont.Dispose();
                    tabFont = new Font("Segoe UI Semibold", Math.Max(8, Height * .47f), GraphicsUnit.Pixel);
                }
                if (!Visible) Show(new OwnerHandle { Handle = h });
                Invalidate();
            }

            protected override void Dispose(bool disposing)
            {
                if (disposing)
                {
                    if (tabFont != null) tabFont.Dispose();
                    if (Region != null) { var r = Region; Region = null; r.Dispose(); }
                }
                base.Dispose(disposing);
            }

            int Hit(int x) { return Math.Max(0, Math.Min(items.Length - 1, x * items.Length / Math.Max(1, Width))); }

            protected override void OnMouseMove(MouseEventArgs e)
            {
                if (items != null && items.Length > 0 && Hit(e.X) != hover) { hover = Hit(e.X); Invalidate(); }
            }

            protected override void OnMouseLeave(EventArgs e) { hover = -1; Invalidate(); }

            protected override void OnMouseClick(MouseEventArgs e)
            {
                if (items != null && items.Length > 0 && e.Button == MouseButtons.Left) focus(items[Hit(e.X)].id);
            }

            protected override void OnPaint(PaintEventArgs e)
            {
                if (items == null || items.Length == 0) return;
                for (int i = 0; i < items.Length; ++i)
                {
                    int left = i * Width / items.Length, right = (i + 1) * Width / items.Length;
                    var cell = new Rectangle(left, 0, right - left - 1, Height);
                    var item = items[i];
                    if (cell.Width < 1) continue;
                    Color fill = hover == i ? style.HoverBg :
                        item.isStackActive ? style.ActiveBg : style.Bg;
                    using (var brush = new SolidBrush(fill)) e.Graphics.FillRectangle(brush, cell);
                    if (item.isStackActive)
                    {
                        int line = Math.Max(2, Height / 12);
                        using (var brush = new SolidBrush(style.Indicator))
                            e.Graphics.FillRectangle(brush, cell.Left, Height - line, cell.Width, line);
                    }
                    string text = String.IsNullOrWhiteSpace(item.title) ? item.processName : item.title;
                    Color fg = item.isStackActive ? style.ActiveText : style.Text;
                    TextRenderer.DrawText(e.Graphics, text, tabFont, cell, fg,
                        TextFormatFlags.NoPrefix | TextFormatFlags.EndEllipsis | TextFormatFlags.SingleLine |
                        TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter);
                }
            }
        }
    }
}
