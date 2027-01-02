using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.IO;
using System.Runtime.InteropServices;
using System.Threading.Tasks;
using System.Windows.Forms;

namespace MotionWM.Desktop
{
    sealed class Settings : Form
    {
        static readonly Color Ink = Color.FromArgb(15, 23, 42);
        static readonly Color Muted = Color.FromArgb(76, 93, 118);
        static readonly Color Accent = Color.FromArgb(0, 112, 198);
        static readonly Color Canvas = Color.FromArgb(242, 245, 250);
        static readonly string[] Pages = { "Layout", "Appearance", "Motion", "Input", "Shortcuts", "TOML editor", "About" };
        const int ShortcutPage = 4, TomlPage = 5, AboutPage = 6;
        static readonly string[] Subtitles = {
            "Choose how windows share the screen. Existing workspace overrides take priority.",
            "Style window frames, stack tabs and transparency.",
            "Set transition timing. A duration of zero skips that animation.",
            "Customize focus, keyboard resizing and launcher placement.",
            "Click a shortcut and press the new keys. Backspace removes it, Escape keeps it.",
            "Edit rules, workspace names, bindings and every engine setting.",
            "View version details, startup behavior, administrator launch, and automatic updates."
        };
        static readonly string[] Layouts = { "equal_columns", "rows", "grid", "vertical_stack", "horizontal_stack",
            "right_main_vertical_stack", "bottom_main_horizontal_stack", "dwindle", "scrolling", "deck",
            "center_tile", "spiral", "vertical_deck", "vertical_grid", "tgmix", "monocle" };
        static readonly string[] Styles = { "hyprland", "niri", "tags" };
        static readonly string[] Directions = { "auto", "right", "down" };
        static readonly string[] Curves = { "hyprland", "glide", "ease_out", "balanced", "smooth", "linear" };
        static readonly string[] AnimStyles = { "slide", "zoom", "fade", "popin", "none" };
        static readonly string[] Backdrops = { "none", "mica", "mica_alt", "acrylic", "legacy_blur" };
        static readonly string[] SwitcherScopes = { "all", "monitor", "workspace", "grouped" };
        static readonly string[] TabHints = {
            "Configure tiling style, default workspace layout, workspace counts, gaps, and bar margins.",
            "Customize window borders, opacity, rounded corners, stack tabs, taskbar visibility, and status bar access.",
            "Adjust animation renderer, easing curves, transition durations, and GPU caching.",
            "Configure pointer focus behavior, Win-drag actions, keyboard resize step, and launcher routing.",
            "View and customize keyboard shortcuts for Hyprland, Niri, and Tags styles.",
            "Edit the raw config.toml file directly for window rules, workspace overrides, modes, and advanced options.",
            "View MotionWM version, license, links, and configure autostart, administrator launch, and automatic updates."
        };
        static readonly Dictionary<string, string> Hints = new Dictionary<string, string> {
            { "layout.style", "Hyprland tiles windows on numbered workspaces. Niri arranges each workspace as a scrollable strip of columns. Tags uses dwm/MangoWM-style bitmask tags so you can view or assign multiple tags at once." },
            { "layout.scrolling_columns", "How many new columns fit across the display at once in scrolling or Niri mode (1\u20138)." },
            { "layout.scrolling_direction", "Direction the scrolling strip expands. Auto scrolls down on portrait displays and right on landscape displays." },
            { "layout.center_focused_column", "Keep the focused column centered on the display as you move along the strip." },
            { "layout.default_mode", "Default tiling layout for newly created workspaces. Existing workspace overrides still take priority." },
            { "layout.local_workspaces_per_monitor", "Number of workspaces created initially on each display (1\u201310)." },
            { "layout.max_workspaces_per_monitor", "Maximum number of workspaces allowed on each display (1\u201310)." },
            { "layout.persistent_empty_workspaces", "Keep empty workspaces open instead of closing them when their last window leaves." },
            { "layout.smart_gaps", "Hide inner and outer gaps when only a single tiled window is open on a workspace." },
            { "layout.deck_tabs", "Show clickable stack tabs above the card stack in Deck and Vertical Deck layouts." },
            { "layout.default_nmaster", "Default number of master windows in master-stack, center tile, and deck layouts (1\u20138)." },
            { "layout.default_mfact", "Default master pane size percentage in master-stack, center tile, spiral, and deck layouts (10\u201390%)." },
            { "layout.new_is_master", "Insert newly opened tiled windows into the master slot instead of after the focused window." },
            { "layout.swallow_enabled", "Opt-in terminal swallowing: hide a managed terminal while it spawns a GUI child window." },
            { "scratchpad.special_mode", "Tiling layout used inside the special overlay workspace." },
            { "scratchpad.special_width", "Width of the centered special overlay workspace (% or px; default 88%)." },
            { "scratchpad.special_height", "Height of the centered special overlay workspace (% or px; default 88%)." },
            { "scratchpad.auto_hide_on_focus_loss", "Automatically stash popped-out scratchpad windows when focus moves to another window." },
            { "gaps.inner_logical_px", "Space between adjacent tiled windows in logical pixels (scales with display DPI)." },
            { "gaps.outer_logical_px", "Margin between tiled windows and the edges of the display in logical pixels (scales with display DPI)." },
            { "gaps.reserved_top_logical_px", "Extra top screen margin in logical pixels for non-IPC bars. Connected bars like Zebar are reserved automatically." },
            { "gaps.reserved_bottom_logical_px", "Extra bottom screen margin in logical pixels for non-IPC bars. Connected bars like Zebar are reserved automatically." },
            { "gaps.reserved_left_logical_px", "Extra left screen margin in logical pixels for non-IPC bars. Connected bars like Zebar are reserved automatically." },
            { "gaps.reserved_right_logical_px", "Extra right screen margin in logical pixels for non-IPC bars. Connected bars like Zebar are reserved automatically." },
            { "appearance.borders_enabled", "Show colored borders around managed windows. Turn off to disable custom and DWM accent borders." },
            { "appearance.focused_border_enabled", "Show a border around the focused (or hovered) window. Turn off to hide the focused border." },
            { "appearance.unfocused_border_enabled", "Show a border around unfocused windows. Turn off to show borders only on the focused (or hovered) window." },
            { "appearance.focused_border_hex", "Border color for the currently focused window. Click to choose a hex color." },
            { "appearance.unfocused_border_hex", "Border color for unfocused managed windows. Click to choose a hex color." },
            { "appearance.border_width", "Custom border overlay thickness in logical pixels (1\u201312). Set to 0 to keep native Windows borders." },
            { "appearance.custom_border_radius", "Override the corner radius of custom border overlays instead of matching Windows' default corners." },
            { "appearance.border_radius", "Corner radius in logical pixels for custom border overlays (0\u201324)." },
            { "appearance.grouped_borders", "Use distinct focused and unfocused border colors for windows that belong to a stack." },
            { "appearance.stacked_focused_border_hex", "Border color for the focused window when it is part of a stack." },
            { "appearance.stacked_unfocused_border_hex", "Border color for unfocused windows that belong to a stack." },
            { "appearance.light_mode_borders", "Use alternate border colors automatically while Windows is set to Light app mode." },
            { "appearance.light_focused_border_hex", "Border color for the focused window in Windows light mode." },
            { "appearance.light_unfocused_border_hex", "Border color for unfocused windows in Windows light mode." },
            { "appearance.light_stacked_focused_border_hex", "Border color for a focused stacked window in Windows light mode." },
            { "appearance.light_stacked_unfocused_border_hex", "Border color for an unfocused stacked window in Windows light mode." },
            { "appearance.stack_bar_height", "Height of the clickable tab bar drawn above stacked windows in logical pixels (18\u201348)." },
            { "appearance.stack_bar_rounded", "Round the corners of the stacked window tab bar." },
            { "appearance.stack_bar_bg_hex", "Background color for inactive tabs on the stacked window tab bar." },
            { "appearance.stack_bar_active_bg_hex", "Background color for the currently active tab on the stacked window tab bar." },
            { "appearance.stack_bar_hover_bg_hex", "Background color when hovering over a tab on the stacked window tab bar." },
            { "appearance.stack_bar_text_hex", "Title text color for tabs on the stacked window tab bar." },
            { "appearance.shadows_enabled", "Render soft drop shadows beneath managed windows. Works independently of custom borders." },
            { "appearance.shadow_radius", "Drop shadow blur radius in logical pixels (4\u201364)." },
            { "appearance.shadow_offset_x", "Horizontal drop shadow offset in logical pixels (\u221232 to 32)." },
            { "appearance.shadow_offset_y", "Vertical drop shadow offset in logical pixels (\u221232 to 32)." },
            { "appearance.focused_shadow_hex", "Drop shadow tint color for the focused window." },
            { "appearance.focused_shadow_opacity", "Drop shadow opacity percentage for the focused window (0\u2013100%)." },
            { "appearance.unfocused_shadow_hex", "Drop shadow tint color for unfocused windows." },
            { "appearance.unfocused_shadow_opacity", "Drop shadow opacity percentage for unfocused windows (0\u2013100%)." },
            { "appearance.backdrop", "Optional Windows DWM frosted-glass backdrop (Acrylic, Mica, Mica Alt, or Legacy Blur). Renders real behind-window blur for translucent windows (opacity < 100%) and applies native DWM backdrop to app frames; restored automatically on exit." },
            { "appearance.focused_opacity", "Opacity percentage for the focused window (10\u2013100%). Lower values let the desktop show through." },
            { "appearance.unfocused_opacity", "Opacity percentage for unfocused windows (10\u2013100%). Lower values help highlight the active window." },
            { "appearance.stack_tabs", "Show a clickable tab bar above stacked windows to identify and switch between grouped apps." },
            { "appearance.rounded_corners", "Use Windows 11 rounded corners on managed windows instead of square corners." },
            { "appearance.hover_highlight", "Highlight the border of the tile currently under the mouse pointer." },
            { "appearance.hide_title_bars", "Remove standard Windows title bars from tiled windows to maximize screen space (floating windows keep theirs)." },
            { "appearance.hide_taskbar", "Hide the Windows taskbar across all displays while MotionWM runs (toggle anytime with Alt+Shift+B)." },
            { "appearance.hide_inactive_workspace_windows", "Hide windows on inactive workspaces (including minimized windows) from the Windows taskbar and Alt+Tab." },
            { "bar_compat.enabled", "Run the GlazeWM v3 compatible WebSocket server (127.0.0.1:6123) for external bars like Zebar, YASB, and Caelestia. Restart MotionWM after changing." },
            { "motion.enabled", "Enable smooth window and workspace transitions. Turn off for instant placement everywhere." },
            { "motion.follow_windows", "Skip animations when Windows 'Animation effects' is turned off in Accessibility settings." },
            { "motion.renderer", "Hybrid uses the DirectComposition GPU compositor; Legacy uses the older DWM overlay; Native disables transition overlays." },
            { "motion.workspace_easing", "Easing curve for workspace switches. Glide fades workspaces in place instead of sliding." },
            { "motion.window_easing", "Easing curve for window moves, swaps, and resizes. Glide crosses tiles directly." },
            { "motion.open_style", "Animation style when a new window opens: pop-in, zoom, fade, slide from edge, or none." },
            { "motion.close_style", "Animation style when a window closes: none (instant vanish), fade, zoom, pop-in, or slide." },
            { "motion.move_style", "Animation style for window reflows and moves: slide (default), fade, zoom, pop-in, or none." },
            { "motion.workspace_style", "Animation style for workspace switches: slide (default), fade, zoom, pop-in, or none." },
            { "motion.scratchpad_style", "Animation style when showing or hiding scratchpads and the special workspace: none (instant), pop-in, slide, zoom, or fade." },
            { "motion.zoom_start_percent", "Starting scale percentage for zoom and pop-in transitions (50\u201399%)." },
            { "motion.workspace_switch_ms", "Duration in milliseconds for switching workspaces (0 skips animation)." },
            { "motion.move_and_follow_ms", "Duration in milliseconds when moving a window to another workspace and following it (0 skips animation)." },
            { "motion.monitor_transfer_ms", "Duration in milliseconds when moving a window to another display (0 skips animation)." },
            { "motion.open_ms", "Duration in milliseconds for newly opened windows animating into place (0 skips animation)." },
            { "motion.close_ms", "Duration in milliseconds for window close animations when close style is not none (0\u20132000)." },
            { "motion.small_adjustment_ms", "Duration in milliseconds for incremental keyboard resizes, floating window moves, or drag returns (0 skips animation)." },
            { "motion.reflow_or_swap_ms", "Duration in milliseconds when tiles reflow after opening, closing, or changing layout (0 skips animation)." },
            { "motion.swap_ms", "Duration in milliseconds when swapping two tiles of the same size (0 skips animation)." },
            { "motion.border_ms", "Duration in milliseconds for fading the border color when focus changes (0 skips animation)." },
            { "motion.gpu_surface_cache", "Cache captured window textures in GPU memory across transitions for smoother animations." },
            { "motion.adaptive_repaint_protection", "Hold transition overlays briefly while an app finishes repainting after a resize to avoid visual flashes." },
            { "layout.focus_follows_cursor", "Automatically focus whichever managed window the mouse pointer moves over." },
            { "layout.mouse_follows_focus", "Move the mouse pointer to the center of a window whenever focus changes via keyboard." },
            { "input.drag_with_win", "Hold Left Win and drag anywhere inside a window: left mouse button moves it, right button resizes it." },
            { "input.resize_step_percent", "Percentage of the display added or removed on each keyboard resize step (1\u201325%)." },
            { "input.floating_move_step_percent", "Percentage of the display moved on each keyboard move step for floating windows (1\u2013100%; 100 snaps to the edge)." },
            { "input.tiled_resize_step", "Optional resize step for tiled windows, e.g. \"3%\", 2.5, or \"40px\". Leave blank to use Keyboard resize step (%)." },
            { "input.floating_resize_step", "Optional resize step for floating windows, e.g. \"5%\" or \"80px\". Leave blank to fall back to tiled resize step." },
            { "input.floating_move_step", "Optional keyboard move step for floating windows, e.g. \"5%\" or \"64px\". Leave blank to use Floating window move step (%)." },
            { "input.tiled_resize_presets", "Optional comma-separated preset list for tiled windows, e.g. 33%, 50%, 66% or 600px, 960px, 1280px." },
            { "input.floating_resize_presets", "Optional comma-separated preset list for floating windows, e.g. 40%, 60%, 80% or 640px, 960px, 1280px." },
            { "input.route_launcher_to_cursor_monitor", "Open your launcher on the display where the mouse pointer currently sits." },
            { "input.bare_win_message", "Registered Windows message sent on a bare Left Win tap when a compatible launcher (such as Wincast) is running." },
            { "input.jump_labels", "Unique ASCII alphanumeric characters assigned as EasyMotion jump-label keys (Alt+J and Overview)." },
            { "input.overview_jump_labels", "Overlay EasyMotion jump labels automatically on window panes while Overview (Win+O) is open." },
            { "input.jump_active_monitor_only", "Restrict desktop Jump Mode (Alt+J) labels to windows on the focused display only." },
            { "switcher.scope", "Which windows appear in the live App Switcher (Alt+W): all displays, current monitor, active workspace, or grouped by app." },
            { "switcher.replace_alt_tab", "Capture Alt+Tab and Alt+Shift+Tab with MotionWM's live App Switcher instead of the built-in Windows switcher." },
            { "switcher.show_minimized", "Include minimized windows as cards in the live App Switcher." },
            { "switcher.show_thumbnails", "Render live DWM window thumbnails inside App Switcher cards when Hybrid compositor is active." },
            { "switcher.max_visible_cards", "Maximum number of window cards shown side-by-side in the App Switcher strip (3\u201312)." },
            { "updates.check_on_startup", "Check GitHub Releases for a newer MotionWM version on startup and periodically while running." },
            { "updates.auto_install", "Automatically download, verify, and install newer releases on installed copies without prompting." },
            { "app.start_with_windows", "Launch MotionWM automatically when you sign in to Windows (applies immediately)." },
            { "app.always_run_as_admin", "Always open MotionWM with administrator privileges so it can manage and capture shortcuts in elevated windows (such as Task Manager). Reload the app after changing." }
        };

        const int WM_SETREDRAW = 0x000B, EM_SETCUEBANNER = 0x1501;
        const uint RDW_INVALIDATE = 0x0001, RDW_ERASE = 0x0004, RDW_ALLCHILDREN = 0x0080,
            RDW_UPDATENOW = 0x0100, RDW_FRAME = 0x0400;
        [DllImport("user32.dll")] static extern IntPtr SendMessage(IntPtr hwnd, int msg, IntPtr wParam, IntPtr lParam);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr SendMessage(IntPtr hwnd, int msg, IntPtr wParam, string lParam);
        [DllImport("user32.dll")] static extern bool RedrawWindow(IntPtr hwnd, IntPtr rect, IntPtr region, uint flags);

        readonly string path;
        readonly Document document;
        readonly Button[] tabs = new Button[Pages.Length];
        readonly Panel scroll = new BufferedPanel { Dock = DockStyle.Fill, AutoScroll = true, BackColor = Canvas };
        readonly Label heading, description, status;
        readonly Button save, revert, check, reloadApp;
        readonly ToolTip chromeTip, pageTip;
        readonly Font small, bold, title, mono, navIcon;
        readonly float ratio;
        List<Control> pending;
        int page = -1;
        string shownStyle;
        string original;
        PictureBox preview;
        Control shortcutStylePicker;
        bool busy;
        bool refreshPending;
        bool updatingStartup;
        internal Func<bool> StartupReader = Startup.IsStartupEnabled;
        internal Action<bool, bool> StartupWriter = Startup.SetStartupEnabled;

        int Px(int n) { return (int)Math.Round(n * ratio); }
        Padding Pad(int x, int y) { return new Padding(Px(x), Px(y), Px(x), Px(y)); }
        bool Dirty { get { return original != document.Text; } }

        protected override CreateParams CreateParams
        {
            get
            {
                var cp = base.CreateParams;
                cp.Style |= 0x02000000; // WS_CLIPCHILDREN
                return cp;
            }
        }

        static void SetRedraw(Control control, bool enabled)
        {
            if (control == null || !control.IsHandleCreated) return;
            SendMessage(control.Handle, WM_SETREDRAW, enabled ? new IntPtr(1) : IntPtr.Zero, IntPtr.Zero);
            if (enabled) RedrawWindow(control.Handle, IntPtr.Zero, IntPtr.Zero,
                RDW_ERASE | RDW_FRAME | RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_UPDATENOW);
        }

        static ToolTip CreateToolTip()
        {
            return new ToolTip { AutoPopDelay = 12000, InitialDelay = 450, ReshowDelay = 250, ShowAlways = true };
        }

        static void Hint(ToolTip target, Control control, string text)
        {
            if (target == null || control == null || String.IsNullOrEmpty(text)) return;
            target.SetToolTip(control, text);
            foreach (Control child in control.Controls) Hint(target, child, text);
        }

        static string TipFor(string section, string key)
        {
            string tip;
            return Hints.TryGetValue(section + "." + key, out tip) ? tip : null;
        }

        internal static Rectangle CenteredBounds(Rectangle work, Size desired, Size minimum)
        {
            int minW = Math.Min(work.Width, minimum.Width);
            int minH = Math.Min(work.Height, minimum.Height);
            int w = Math.Max(minW, Math.Min(work.Width, desired.Width));
            int h = Math.Max(minH, Math.Min(work.Height, desired.Height));
            int x = work.Left + Math.Max(0, (work.Width - w) / 2);
            int y = work.Top + Math.Max(0, (work.Height - h) / 2);
            return new Rectangle(x, y, w, h);
        }

        static Rectangle TargetWorkingArea()
        {
            Screen target = Screen.FromPoint(Cursor.Position);
            if (target == null || target.WorkingArea.IsEmpty) target = Screen.PrimaryScreen;
            return target.WorkingArea;
        }

        internal void EnsureOnScreen()
        {
            int minVisibleW = Math.Min(Width, Px(120));
            int minVisibleH = Math.Min(Height, Px(60));
            foreach (var screen in Screen.AllScreens)
            {
                Rectangle overlap = Rectangle.Intersect(Bounds, screen.WorkingArea);
                if (overlap.Width >= minVisibleW && overlap.Height >= minVisibleH) return;
            }
            Rectangle work = TargetWorkingArea();
            MinimumSize = new Size(Math.Min(work.Width, Px(530)), Math.Min(work.Height, Px(440)));
            Bounds = CenteredBounds(work, Size, MinimumSize);
        }

        public Settings(string config)
        {
            path = config;
            original = ConfigStore.Read(path);
            document = new Document(original);
            chromeTip = CreateToolTip();
            pageTip = CreateToolTip();
            Icon = Icon.ExtractAssociatedIcon(Application.ExecutablePath);
            Text = "MotionWM Settings";
            AutoScaleMode = AutoScaleMode.None;
            StartPosition = FormStartPosition.Manual;
            DoubleBuffered = true;
            using (var g = CreateGraphics()) ratio = g.DpiX / 96f;

            Font = new Font("Segoe UI", 10f);
            small = new Font("Segoe UI", 9f);
            bold = new Font("Segoe UI Semibold", 10f);
            title = new Font("Segoe UI Semibold", 17f);
            mono = new Font("Consolas", 10f);
            navIcon = new Font("Segoe MDL2 Assets", 12f);
            BackColor = Canvas;
            Rectangle work = TargetWorkingArea();
            MinimumSize = new Size(Math.Min(work.Width, Px(530)), Math.Min(work.Height, Px(440)));
            Bounds = CenteredBounds(work, new Size(Px(932), Px(809)), MinimumSize);

            var sidebar = new BufferedPanel { Dock = DockStyle.Left, BackColor = Ink, Width = Px(176) };
            var brand = new PictureBox { Dock = DockStyle.Top, Height = Px(90) };
            brand.Paint += delegate(object sender, PaintEventArgs e)
            {
                e.Graphics.DrawIcon(Icon, new Rectangle(Px(16), Px(27), Px(34), Px(34)));
                TextRenderer.DrawText(e.Graphics, "MotionWM", bold, new Point(Px(58), Px(34)), Color.White);
            };
            string[] icons = { "\uE8A9", "\uE790", "\uE916", "\uE765", "\uEDA7", "\uE943", "\uE946" };
            for (int i = Pages.Length - 1; i >= 0; i--)
            {
                int index = i;
                var tab = ButtonFor(Pages[i], Ink, Color.White);
                tab.Dock = DockStyle.Top;
                tab.Height = Px(47);
                tab.TextAlign = ContentAlignment.MiddleLeft;
                tab.Padding = new Padding(Px(50), 0, 0, 0);
                tab.FlatAppearance.MouseOverBackColor = Color.FromArgb(40, 56, 81);
                tab.Paint += delegate(object sender, PaintEventArgs e)
                {
                    TextRenderer.DrawText(e.Graphics, icons[index], navIcon,
                        new Rectangle(Px(16), 0, Px(25), tab.Height), tab.ForeColor,
                        TextFormatFlags.VerticalCenter | TextFormatFlags.HorizontalCenter);
                    if (page == index) e.Graphics.FillRectangle(Brushes.DeepSkyBlue, 0, Px(8), Px(3), tab.Height - Px(16));
                };
                tab.Click += delegate { if (!busy && index != page) Navigate(index); };
                Hint(chromeTip, tab, TabHints[i]);
                sidebar.Controls.Add(tab);
                tabs[i] = tab;
            }
            sidebar.Controls.Add(brand);
            var footer = new BufferedPanel { Dock = DockStyle.Bottom, Height = Px(70), Padding = Pad(14, 16), BackColor = Color.White };
            status = LabelFor("", small, Muted, DockStyle.Fill);
            check = ButtonFor("Validate", Canvas, Ink);
            check.Name = "validate";
            revert = ButtonFor("Reload file", Canvas, Ink);
            revert.Name = "reload";
            save = ButtonFor("Save && apply", Accent, Color.White);
            save.Name = "save";
            Hint(chromeTip, revert, "Discard unsaved edits and reload config.toml from disk.");
            Hint(chromeTip, check, "Validate the current settings with MotionWM without saving to disk.");
            Hint(chromeTip, save, "Validate, save config.toml, and live-reload MotionWM (Ctrl+S).");
            save.EnabledChanged += delegate
            {
                save.BackColor = save.Enabled ? Accent : Canvas;
            };
            check.Click += delegate { ValidateAndSave(false); };
            save.Click += delegate { ValidateAndSave(true); };
            revert.Click += delegate
            {
                if (busy || !ConfirmDiscard()) return;
                try
                {
                    original = document.Text = ConfigStore.Read(path);
                    Navigate(page);
                }
                catch (Exception ex) { Error(ex); }
            };
            footer.Controls.Add(status);
            foreach (var b in new[] { revert, check, save })
            {
                b.Dock = DockStyle.Right;
                b.Width = Px(b == save ? 116 : b == check ? 84 : 92);
                footer.Controls.Add(b);
                footer.Controls.Add(new Panel { Width = Px(7), Dock = DockStyle.Right });
            }
            var header = new BufferedPanel { Dock = DockStyle.Top, Height = Px(90), Padding = new Padding(Px(26), Px(14), Px(12), Px(9)) };
            heading = LabelFor("", title, Ink, DockStyle.Top);
            heading.Height = Px(36);
            description = LabelFor("", small, Muted, DockStyle.Fill);
            reloadApp = ButtonFor("Reload app", Color.White, Ink);
            reloadApp.Name = "reload_app";
            reloadApp.Width = Px(108);
            reloadApp.Height = Px(34);
            reloadApp.FlatAppearance.BorderSize = 1;
            reloadApp.FlatAppearance.BorderColor = Color.FromArgb(203, 213, 225);
            reloadApp.Anchor = AnchorStyles.Right;
            Hint(chromeTip, reloadApp, "Restart the MotionWM tray and tiling session cleanly.");
            reloadApp.Click += delegate { ReloadAppClick(); };
            var headerRight = new BufferedPanel { Dock = DockStyle.Right, Width = Px(124) };
            reloadApp.Left = headerRight.Width - reloadApp.Width;
            reloadApp.Top = (header.Height - header.Padding.Top - header.Padding.Bottom - reloadApp.Height) / 2;
            headerRight.Controls.Add(reloadApp);
            header.Controls.Add(description);
            header.Controls.Add(heading);
            header.Controls.Add(headerRight);
            Controls.Add(scroll);
            Controls.Add(header);
            Controls.Add(footer);
            Controls.Add(sidebar);
            Navigate(document.CanEdit ? 0 : TomlPage);
            FormClosing += delegate(object sender, FormClosingEventArgs e)
            {
                if (e.CloseReason == CloseReason.UserClosing && (busy || !ConfirmDiscard())) e.Cancel = true;
            };
        }

        protected override void Dispose(bool disposing)
        {
            if (disposing)
            {
                if (chromeTip != null) chromeTip.Dispose();
                if (pageTip != null) pageTip.Dispose();
                foreach (var f in new[] { small, bold, title, mono, navIcon }) if (f != null) f.Dispose();
            }
            base.Dispose(disposing);
        }

        protected override bool ProcessCmdKey(ref Message msg, Keys key)
        {
            if (!busy && key == (Keys.Control | Keys.S))
            {
                ValidateChildren();
                if (Dirty) ValidateAndSave(true);
                return true;
            }
            return base.ProcessCmdKey(ref msg, key);
        }

        bool ConfirmDiscard()
        {
            return !Dirty || MessageBox.Show(this, "Discard your unsaved edits?", Text,
                MessageBoxButtons.YesNo, MessageBoxIcon.Question, MessageBoxDefaultButton.Button2) == DialogResult.Yes;
        }

        void Error(Exception ex)
        {
            MessageBox.Show(this, ex.Message, Text, MessageBoxButtons.OK, MessageBoxIcon.Warning);
        }

        void SetBusy(bool value)
        {
            busy = value;
            save.Enabled = !value && Dirty;
            check.Enabled = !value;
            revert.Enabled = !value;
            reloadApp.Enabled = !value;
            if (shortcutStylePicker != null) shortcutStylePicker.Enabled = !value;
            Cursor = value ? Cursors.WaitCursor : Cursors.Default;
            if (!value && refreshPending)
            {
                refreshPending = false;
                Navigate(page);
            }
        }

        async void ReloadAppClick()
        {
            await ReloadAppWithPromptAsync(
                delegate
                {
                    return MessageBox.Show(this,
                        "Save and apply your unsaved changes before reloading MotionWM?\n\nChoose No to discard them and reload.",
                        Text, MessageBoxButtons.YesNoCancel, MessageBoxIcon.Question);
                },
                ConfigStore.Validate,
                ConfigStore.ReloadApp);
        }

        internal async Task ReloadAppWithPromptAsync(
            Func<DialogResult> confirmUnsaved,
            Func<string, string, string, bool, Task<string>> validator,
            Func<Task<string>> reloader)
        {
            if (busy) return;
            if (Dirty)
            {
                DialogResult answer = confirmUnsaved();
                if (answer == DialogResult.Cancel) return;
                if (answer == DialogResult.Yes)
                {
                    await ValidateAndSaveAsync(true, validator);
                    if (Dirty) return;
                }
                else if (answer == DialogResult.No)
                {
                    try
                    {
                        original = document.Text = ConfigStore.Read(path);
                        Navigate(page);
                    }
                    catch (Exception ex) { Error(ex); return; }
                }
                else return;
            }
            await ReloadAppAsync(reloader);
        }

        internal async Task ReloadAppAsync(Func<Task<string>> reloader)
        {
            if (busy) return;
            SetBusy(true);
            status.Text = "Reloading MotionWM\u2026";
            try
            {
                await reloader();
                status.Text = "Reload requested";
            }
            catch (Exception ex) { Changed(); Error(ex); }
            finally { SetBusy(false); }
        }

        async void ValidateAndSave(bool apply)
        {
            await ValidateAndSaveAsync(apply, ConfigStore.Validate);
        }

        internal async Task ValidateAndSaveAsync(bool apply, Func<string, string, string, bool, Task<string>> validator)
        {
            if (busy) return;
            ValidateChildren();
            if (apply && !Dirty) { Changed(); return; }
            string submitted = document.Text;
            string baseline = original;
            SetBusy(true);
            status.Text = "Checking with MotionWM\u2026";
            bool succeeded = false;
            try
            {
                string response = await validator(path, baseline, submitted, apply);
                succeeded = true;
                if (!apply) status.Text = "Configuration valid";
                else
                {
                    original = submitted;
                    status.Text = response == null ? "Saved and applied" : "Saved to disk";
                    if (response != null)
                        MessageBox.Show(this, "File saved. MotionWM could not confirm the update.\n\n" + response,
                            Text, MessageBoxButtons.OK, MessageBoxIcon.Warning);
                }
            }
            catch (Exception ex) { Changed(); Error(ex); }
            finally
            {
                SetBusy(false);
                if (succeeded && document.Text != submitted) Changed();
            }
        }

        Label LabelFor(string value, Font font, Color color, DockStyle dock)
        {
            return new Label { Text = value, Font = font, ForeColor = color, Dock = dock,
                AutoEllipsis = true, TextAlign = ContentAlignment.MiddleLeft, UseMnemonic = false };
        }

        Button ButtonFor(string value, Color background, Color text)
        {
            var b = new BufferedButton { FlatStyle = FlatStyle.Flat, Text = value, BackColor = background,
                ForeColor = text, Font = bold, Cursor = Cursors.Hand, UseVisualStyleBackColor = false };
            b.FlatAppearance.BorderSize = 0;
            return b;
        }

        void Changed()
        {
            bool dirty = Dirty;
            if (!busy && save.Enabled != dirty) save.Enabled = dirty;
            string nextStatus = dirty ? "Unsaved changes" : Path.GetFileName(path);
            if (status.Text != nextStatus) status.Text = nextStatus;
            if (preview != null) preview.Invalidate();
        }

        internal void Navigate(int index)
        {
            if (busy)
            {
                if (index == page) refreshPending = true;
                return;
            }
            if (index != TomlPage && index != AboutPage && !document.CanEdit)
            {
                if (page != TomlPage) Navigate(TomlPage);
                status.Text = "Use the TOML editor for this file";
                return;
            }
            bool samePage = page == index;
            Point savedScroll = samePage
                ? new Point(-scroll.AutoScrollPosition.X, -scroll.AutoScrollPosition.Y)
                : Point.Empty;
            page = index;
            for (int i = 0; i < tabs.Length; ++i)
            {
                Color nextBg = page == i ? Color.FromArgb(31, 54, 84) : Ink;
                Color nextFg = page == i ? Color.FromArgb(127, 207, 255) : Color.FromArgb(214, 224, 240);
                if (tabs[i].BackColor != nextBg) tabs[i].BackColor = nextBg;
                if (tabs[i].ForeColor != nextFg) tabs[i].ForeColor = nextFg;
            }
            heading.Text = Pages[page];
            description.Text = Subtitles[page];
            SetRedraw(scroll, false);
            scroll.SuspendLayout();
            try
            {
                scroll.AutoScrollPosition = Point.Empty;
                pageTip.RemoveAll();
                while (scroll.Controls.Count > 0) scroll.Controls[0].Dispose();
                scroll.Padding = new Padding(Px(26), 0, Px(26), Px(18));
                preview = null;
                shortcutStylePicker = null;
                pending = new List<Control>();
                switch (page)
                {
                case 0:
                    preview = new PictureBox { Height = Px(82), BackColor = Ink, Dock = DockStyle.Top };
                    preview.Paint += DrawLayout;
                    Hint(pageTip, preview, "Live preview of the selected layout mode.");
                    Append(preview);
                    Pick("layout", "style", "Style", Styles);
                    if (Scrolls)
                    {
                        Number("layout", "scrolling_columns", "New columns that fit on the display", 1, 8, 2);
                        Choice("layout", "scrolling_direction", "Direction of the columns", Directions, "auto");
                        Toggle("layout", "center_focused_column", "Keep the focused column in the middle", false);
                        Number("layout", "max_workspaces_per_monitor", "Workspace limit per display", 1, 10, 10);
                    }
                    else if (IsTags)
                    {
                        Choice("layout", "default_mode", "Starting layout", Layouts, "equal_columns");
                        Number("layout", "scrolling_columns", "Visible columns in scrolling layout", 1, 8, 2);
                        Choice("layout", "scrolling_direction", "Direction of scrolling columns", Directions, "auto");
                        Number("layout", "max_workspaces_per_monitor", "Tags per display", 1, 10, 10, delegate
                        {
                            int maxWs;
                            if (!Int32.TryParse(document.Get("layout", "max_workspaces_per_monitor", ""), out maxWs)) maxWs = 10;
                            int localWs;
                            if (!Int32.TryParse(document.Get("layout", "local_workspaces_per_monitor", ""), out localWs)) localWs = 4;
                            if (localWs > maxWs) Set("layout", "local_workspaces_per_monitor", maxWs.ToString());
                        });
                    }
                    else
                    {
                        Choice("layout", "default_mode", "Starting layout", Layouts, "equal_columns");
                        Number("layout", "scrolling_columns", "Visible columns in scrolling layout", 1, 8, 2);
                        Number("layout", "local_workspaces_per_monitor", "Starting workspaces per display", 1, 10, 4);
                        Number("layout", "max_workspaces_per_monitor", "Workspace limit per display", 1, 10, 10);
                        Toggle("layout", "persistent_empty_workspaces", "Keep empty workspaces", true);
                    }
                    Toggle("layout", "smart_gaps", "Remove gaps around a single tile", false);
                    Toggle("layout", "deck_tabs", "Show stack tabs in Deck layout", true);
                    if (!Scrolls)
                    {
                        Number("layout", "default_nmaster", "Master window count", 1, 8, 1);
                        Number("layout", "default_mfact", "Master pane size (%)", 10, 90, 50);
                        Toggle("layout", "new_is_master", "Open new windows in master slot", false);
                    }
                    Toggle("layout", "swallow_enabled", "Swallow parent terminal on child launch", false);
                    Choice("scratchpad", "special_mode", "Special workspace layout", Layouts, "equal_columns");
                    OptionalSizeAmount("scratchpad", "special_width", "Special workspace width (% or px)", () => "88%");
                    OptionalSizeAmount("scratchpad", "special_height", "Special workspace height (% or px)", () => "88%");
                    Toggle("scratchpad", "auto_hide_on_focus_loss", "Auto-hide scratchpads on focus loss", false);
                    Number("gaps", "inner_logical_px", "Space between tiles (px)", 0, 128, 12);
                    Number("gaps", "outer_logical_px", "Space around the layout (px)", 0, 128, 8);
                    Number("gaps", "reserved_top_logical_px", "Reserved top margin for bar (px)", 0, 512, 0);
                    Number("gaps", "reserved_bottom_logical_px", "Reserved bottom margin for bar (px)", 0, 512, 0);
                    Number("gaps", "reserved_left_logical_px", "Reserved left margin for bar (px)", 0, 512, 0);
                    Number("gaps", "reserved_right_logical_px", "Reserved right margin for bar (px)", 0, 512, 0);
                    break;
                case 1:
                    bool bordersOn = document.Get("appearance", "borders_enabled", "true") == "true";
                    bool focusedBorderOn = document.Get("appearance", "focused_border_enabled", "true") == "true";
                    bool unfocusedBorderOn = document.Get("appearance", "unfocused_border_enabled", "true") == "true";
                    bool customRadius = document.Get("appearance", "border_radius", "") != "";
                    bool groupedBorders = document.Get("appearance", "stacked_focused_border_hex", "\0") != "\0"
                        || document.Get("appearance", "stacked_unfocused_border_hex", "\0") != "\0"
                        || document.Get("appearance", "light_stacked_focused_border_hex", "\0") != "\0"
                        || document.Get("appearance", "light_stacked_unfocused_border_hex", "\0") != "\0";
                    bool lightBorders = document.Get("appearance", "light_focused_border_hex", "\0") != "\0"
                        || document.Get("appearance", "light_unfocused_border_hex", "\0") != "\0"
                        || document.Get("appearance", "light_stacked_focused_border_hex", "\0") != "\0"
                        || document.Get("appearance", "light_stacked_unfocused_border_hex", "\0") != "\0";
                    bool tabsOn = document.Get("appearance", "stack_tabs", "true") == "true";
                    bool shadowsOn = document.Get("appearance", "shadows_enabled", "false") == "true";
                    ToggleRefresh("appearance", "borders_enabled", "Show window borders", true);
                    if (bordersOn)
                    {
                        ToggleRefresh("appearance", "focused_border_enabled", "Show focused border", true);
                        if (focusedBorderOn)
                            Swatch("appearance", "focused_border_hex", "Focused border", "#ceb8f8");
                        ToggleRefresh("appearance", "unfocused_border_enabled", "Show unfocused border", true);
                        if (unfocusedBorderOn)
                            Swatch("appearance", "unfocused_border_hex", "Unfocused border", "#47434f");
                        if (focusedBorderOn || unfocusedBorderOn)
                            Number("appearance", "border_width", "Border width (px, 0 uses Windows)", 0, 12, 0);
                    }
                    Toggle("appearance", "rounded_corners", "Rounded corners", true);
                    if (bordersOn && (focusedBorderOn || unfocusedBorderOn))
                    {
                        OptionalToggle("custom_border_radius", "Custom border radius", customRadius, on =>
                        {
                            if (on)
                            {
                                string def = document.Get("appearance", "rounded_corners", "true") == "true" ? "8" : "0";
                                document.Set("appearance", "border_radius", def);
                            }
                            else document.Remove("appearance", "border_radius");
                        });
                        if (customRadius)
                            Number("appearance", "border_radius", "Border radius (px)", 0, 24, 8);
                        OptionalToggle("grouped_borders", "Different borders for stacked windows", groupedBorders, on =>
                        {
                            if (on)
                            {
                                document.Set("appearance", "stacked_focused_border_hex", Document.Quote("#f9e2af"));
                                document.Set("appearance", "stacked_unfocused_border_hex", Document.Quote("#585b70"));
                            }
                            else
                            {
                                document.Remove("appearance", "stacked_focused_border_hex");
                                document.Remove("appearance", "stacked_unfocused_border_hex");
                                document.Remove("appearance", "light_stacked_focused_border_hex");
                                document.Remove("appearance", "light_stacked_unfocused_border_hex");
                            }
                        });
                        string focusedFallback = document.Get("appearance", "focused_border_hex", "#ceb8f8");
                        string unfocusedFallback = document.Get("appearance", "unfocused_border_hex", "#47434f");
                        if (groupedBorders)
                        {
                            if (focusedBorderOn)
                                Swatch("appearance", "stacked_focused_border_hex", "Stacked focused border", focusedFallback);
                            if (unfocusedBorderOn)
                                Swatch("appearance", "stacked_unfocused_border_hex", "Stacked unfocused border", unfocusedFallback);
                        }
                        OptionalToggle("light_mode_borders", "Different borders in Windows light mode", lightBorders, on =>
                        {
                            if (on)
                            {
                                document.Set("appearance", "light_focused_border_hex", Document.Quote("#1e66f5"));
                                document.Set("appearance", "light_unfocused_border_hex", Document.Quote("#acb0be"));
                            }
                            else
                            {
                                document.Remove("appearance", "light_focused_border_hex");
                                document.Remove("appearance", "light_unfocused_border_hex");
                                document.Remove("appearance", "light_stacked_focused_border_hex");
                                document.Remove("appearance", "light_stacked_unfocused_border_hex");
                            }
                        });
                        if (lightBorders)
                        {
                            if (focusedBorderOn)
                                Swatch("appearance", "light_focused_border_hex", "Light mode focused border", focusedFallback);
                            if (unfocusedBorderOn)
                                Swatch("appearance", "light_unfocused_border_hex", "Light mode unfocused border", unfocusedFallback);
                            if (groupedBorders)
                            {
                                string lightFocused = document.Get("appearance", "light_focused_border_hex", focusedFallback);
                                string lightUnfocused = document.Get("appearance", "light_unfocused_border_hex", unfocusedFallback);
                                string lightStackedFocusedFallback = document.Get("appearance", "stacked_focused_border_hex", lightFocused);
                                string lightStackedUnfocusedFallback = document.Get("appearance", "stacked_unfocused_border_hex", lightUnfocused);
                                if (focusedBorderOn)
                                    Swatch("appearance", "light_stacked_focused_border_hex", "Light mode stacked focused", lightStackedFocusedFallback);
                                if (unfocusedBorderOn)
                                    Swatch("appearance", "light_stacked_unfocused_border_hex", "Light mode stacked unfocused", lightStackedUnfocusedFallback);
                            }
                        }
                    }
                    ToggleRefresh("appearance", "stack_tabs", "Show tabs for stacked windows", true);
                    if (tabsOn)
                    {
                        Number("appearance", "stack_bar_height", "Stacked bar height (px)", 18, 48, 26);
                        Toggle("appearance", "stack_bar_rounded", "Round stacked bar corners", true);
                        Swatch("appearance", "stack_bar_bg_hex", "Stacked bar background", "#0a0e16");
                        Swatch("appearance", "stack_bar_active_bg_hex", "Active tab background", "#0e131d");
                        Swatch("appearance", "stack_bar_hover_bg_hex", "Hover tab background", "#191d25");
                        Swatch("appearance", "stack_bar_text_hex", "Stacked bar text", "#a3acbe");
                    }
                    ToggleRefresh("appearance", "shadows_enabled", "Show drop shadows beneath windows", false);
                    if (shadowsOn)
                    {
                        Number("appearance", "shadow_radius", "Shadow blur radius (px)", 4, 64, 18);
                        Number("appearance", "shadow_offset_x", "Shadow horizontal offset (px)", -32, 32, 0);
                        Number("appearance", "shadow_offset_y", "Shadow vertical offset (px)", -32, 32, 6);
                        Swatch("appearance", "focused_shadow_hex", "Focused shadow color", "#000000");
                        Number("appearance", "focused_shadow_opacity", "Focused shadow opacity (%)", 0, 100, 45);
                        Swatch("appearance", "unfocused_shadow_hex", "Unfocused shadow color", "#000000");
                        Number("appearance", "unfocused_shadow_opacity", "Unfocused shadow opacity (%)", 0, 100, 25);
                    }
                    Choice("appearance", "backdrop", "Window backdrop blur", Backdrops, "none");
                    Number("appearance", "focused_opacity", "Focused opacity (%)", 10, 100, 100);
                    Number("appearance", "unfocused_opacity", "Unfocused opacity (%)", 10, 100, 100);
                    Toggle("appearance", "hover_highlight", "Highlight the tile under the pointer", true);
                    Toggle("appearance", "hide_title_bars", "Hide title bars", false);
                    Toggle("appearance", "hide_taskbar", "Hide Windows taskbar", false);
                    Toggle("appearance", "hide_inactive_workspace_windows", "Hide inactive workspace windows from taskbar and Alt+Tab", false);
                    Toggle("bar_compat", "enabled", "Status bar server (Zebar, YASB, Caelestia)", true);
                    TrustedBars();
                    break;
                case 2:
                    Toggle("motion", "enabled", "Animate windows", true);
                    Toggle("motion", "follow_windows", "Stand still while Windows has animations off", true);
                    Choice("motion", "renderer", "Renderer", new[] { "hybrid", "legacy", "native" },
                        document.Get("motion", "compositor_slides", "false") == "true" ? "hybrid" : "legacy");
                    Choice("motion", "workspace_easing", "Workspace easing", Curves, "hyprland");
                    Choice("motion", "window_easing", "Window easing", Curves, "hyprland");
                    Choice("motion", "open_style", "Open animation style", AnimStyles, "popin");
                    Choice("motion", "close_style", "Close animation style", AnimStyles, "none");
                    Choice("motion", "move_style", "Move / reflow animation style", AnimStyles, "slide");
                    Choice("motion", "workspace_style", "Workspace animation style", AnimStyles, "slide");
                    Choice("motion", "scratchpad_style", "Scratchpad animation style", AnimStyles, "none");
                    Number("motion", "zoom_start_percent", "Zoom / pop-in start size (%)", 50, 99, 87);
                    Number("motion", "workspace_switch_ms", "Switch workspace (ms)", 0, 2000, 165);
                    Number("motion", "move_and_follow_ms", "Move and follow (ms)", 0, 2000, 145);
                    Number("motion", "monitor_transfer_ms", "Move across displays (ms)", 0, 2000, 220);
                    Number("motion", "open_ms", "Open a window (ms)", 0, 2000, 170);
                    Number("motion", "close_ms", "Close a window (ms)", 0, 2000, 140);
                    Number("motion", "small_adjustment_ms", "Resize and floating move (ms)", 0, 2000, 75);
                    Number("motion", "reflow_or_swap_ms", "Reflow or swap (ms)", 0, 2000, 180);
                    int reflow;
                    if (!Int32.TryParse(document.Get("motion", "reflow_or_swap_ms", "180"), out reflow)) reflow = 180;
                    Number("motion", "swap_ms", "Same-size swap (ms)", 0, 2000, reflow);
                    Number("motion", "border_ms", "Border color (ms)", 0, 2000, 250);
                    Toggle("motion", "gpu_surface_cache", "Cache GPU surfaces", true);
                    Toggle("motion", "adaptive_repaint_protection", "Adaptive repaint protection", true);
                    break;
                case 3:
                    Toggle("layout", "focus_follows_cursor", "Focus follows the pointer", false);
                    Toggle("layout", "mouse_follows_focus", "Move pointer to focused window", false);
                    Toggle("input", "drag_with_win", "Hold Win and drag to move or resize windows", true);
                    Action refreshSizeCues = null;
                    Number("input", "resize_step_percent", "Keyboard resize step (%)", 1, 25, 2,
                        delegate { if (refreshSizeCues != null) refreshSizeCues(); });
                    Number("input", "floating_move_step_percent", "Floating window move step (%)", 1, 100, 5,
                        delegate { if (refreshSizeCues != null) refreshSizeCues(); });
                    var tiledStep = OptionalSizeAmount("input", "tiled_resize_step", "Tiled resize step (% or px)",
                        EffectiveTiledResizeStepCue, delegate { if (refreshSizeCues != null) refreshSizeCues(); });
                    var floatingStep = OptionalSizeAmount("input", "floating_resize_step", "Floating resize step (% or px)",
                        EffectiveFloatingResizeStepCue);
                    var floatingMove = OptionalSizeAmount("input", "floating_move_step", "Floating move step (% or px)",
                        EffectiveFloatingMoveStepCue);
                    refreshSizeCues = delegate
                    {
                        SetCue(tiledStep, EffectiveTiledResizeStepCue());
                        SetCue(floatingStep, EffectiveFloatingResizeStepCue());
                        SetCue(floatingMove, EffectiveFloatingMoveStepCue());
                    };
                    OptionalSizeList("input", "tiled_resize_presets", "Tiled resize presets",
                        EffectiveTiledPresetsCue());
                    OptionalSizeList("input", "floating_resize_presets", "Floating resize presets",
                        "33.33%, 50%, 66.67%, 83.33%");
                    Toggle("input", "route_launcher_to_cursor_monitor", "Open launcher on pointer display", true);
                    var launcher = new TextBox { Name = "bare_win_message", Text = document.Get("input", "bare_win_message", "Wincast_Toggle") };
                    launcher.TextChanged += delegate { Set("input", "bare_win_message", Document.Quote(launcher.Text)); };
                    Row("Left Win launcher message", launcher, 205, TipFor("input", "bare_win_message"));
                    var jumpLabels = new TextBox { Name = "jump_labels", Text = document.Get("input", "jump_labels", "asdfghjklqwertyuiop") };
                    jumpLabels.TextChanged += delegate { Set("input", "jump_labels", Document.Quote(jumpLabels.Text)); };
                    Row("Jump label keys", jumpLabels, 205, TipFor("input", "jump_labels"));
                    Toggle("input", "overview_jump_labels", "Show jump labels in Overview", true);
                    Toggle("input", "jump_active_monitor_only", "Jump labels on focused display only", false);
                    Choice("switcher", "scope", "App Switcher scope", SwitcherScopes, "all");
                    Toggle("switcher", "replace_alt_tab", "Replace Windows Alt+Tab with App Switcher", false);
                    Toggle("switcher", "show_minimized", "Show minimized windows in App Switcher", true);
                    Toggle("switcher", "show_thumbnails", "Show live thumbnails in App Switcher", true);
                    Number("switcher", "max_visible_cards", "Visible App Switcher cards", 3, 12, 7);
                    break;
                case ShortcutPage:
                    ShowShortcuts();
                    break;
                case TomlPage:
                    var editor = new TextBox { Text = document.Text.Replace("\r\n", "\n").Replace("\n", "\r\n"),
                        Name = "configuration", AccessibleName = path, Font = mono, Dock = DockStyle.Fill,
                        Multiline = true, ScrollBars = ScrollBars.Both, AcceptsReturn = true, AcceptsTab = true,
                        MaxLength = 0, BackColor = Ink, ForeColor = Color.FromArgb(226, 233, 244),
                        BorderStyle = BorderStyle.FixedSingle, WordWrap = false };
                    editor.TextChanged += delegate
                    {
                        document.Text = original.Contains("\r\n") ? editor.Text : editor.Text.Replace("\r\n", "\n");
                        Changed();
                    };
                    scroll.Controls.Add(editor);
                    break;
                case AboutPage:
                    ShowAbout();
                    break;
                }
                if (pending.Count > 0)
                {
                    pending.Reverse();
                    scroll.Controls.AddRange(pending.ToArray());
                }
                pending = null;
            }
            finally
            {
                scroll.ResumeLayout(true);
                if (samePage && (savedScroll.X != 0 || savedScroll.Y != 0))
                    scroll.AutoScrollPosition = savedScroll;
                SetRedraw(scroll, true);
            }
            Changed();
        }

        void ShowAbout()
        {
            const string repoUrl = "https://github.com/braces157/MotionWM";
            const string releasesUrl = "https://github.com/braces157/MotionWM/releases";

            var card = new BufferedPanel { Height = Px(108), Dock = DockStyle.Top, BackColor = Color.White };
            var iconBox = new PictureBox { Dock = DockStyle.Left, Width = Px(74) };
            iconBox.Paint += delegate(object sender, PaintEventArgs e)
            {
                if (Icon != null)
                    e.Graphics.DrawIcon(Icon, new Rectangle(Px(18), (iconBox.Height - Px(40)) / 2, Px(40), Px(40)));
            };

            var links = new BufferedPanel { Dock = DockStyle.Right, Width = Px(204) };
            var githubBtn = ButtonFor("GitHub", Canvas, Ink);
            githubBtn.Name = "open_github";
            githubBtn.Bounds = new Rectangle(Px(6), (card.Height - Px(34)) / 2, Px(86), Px(34));
            githubBtn.Click += delegate { OpenUrl(repoUrl); };
            Hint(pageTip, githubBtn, "Open the MotionWM repository on GitHub.");

            var releasesBtn = ButtonFor("Releases", Accent, Color.White);
            releasesBtn.Name = "open_releases";
            releasesBtn.Bounds = new Rectangle(Px(98), (card.Height - Px(34)) / 2, Px(92), Px(34));
            releasesBtn.Click += delegate { OpenUrl(releasesUrl); };
            Hint(pageTip, releasesBtn, "Open MotionWM releases and changelogs on GitHub.");
            links.Controls.Add(githubBtn);
            links.Controls.Add(releasesBtn);

            var details = new BufferedPanel { Dock = DockStyle.Fill, Padding = new Padding(0, Px(15), Px(8), Px(12)) };
            var versionLabel = LabelFor("MotionWM " + Startup.AppVersion(), title, Ink, DockStyle.Top);
            versionLabel.Name = "about_version";
            versionLabel.AutoEllipsis = true;
            versionLabel.Height = Px(34);
            var tagline = LabelFor("Standalone Windows 11 tiling window manager", small, Muted, DockStyle.Top);
            tagline.AutoEllipsis = true;
            tagline.Height = Px(22);
            string runtimeText = "GPL-3.0-only  \u00B7  " +
                (Startup.IsInstalledCopy() ? "Installed copy" : "Portable / dev") + "  \u00B7  " +
                (Startup.IsElevated() ? "Administrator" : "Standard user");
            var runtimeLabel = LabelFor(runtimeText, small, Muted, DockStyle.Top);
            runtimeLabel.Name = "about_runtime";
            runtimeLabel.AutoEllipsis = true;
            runtimeLabel.Height = Px(22);
            details.Controls.Add(runtimeLabel);
            details.Controls.Add(tagline);
            details.Controls.Add(versionLabel);

            card.Controls.Add(details);
            card.Controls.Add(iconBox);
            card.Controls.Add(links);
            Append(card);
            Append(new Panel { Dock = DockStyle.Top, Height = Px(12) });

            bool startupChecked = false;
            try { startupChecked = StartupReader != null && StartupReader(); }
            catch (Exception) { }
            var startSwitch = new Switch { Name = "start_with_windows", Height = Px(29), Checked = startupChecked };
            startSwitch.CheckedChanged += delegate
            {
                if (updatingStartup) return;
                bool next = startSwitch.Checked;
                if (document.CanEdit)
                {
                    bool savedAdmin = new Document(original).Get("app", "always_run_as_admin", "false") == "true";
                    bool editedAdmin = document.Get("app", "always_run_as_admin", "false") == "true";
                    if (savedAdmin != editedAdmin)
                    {
                        updatingStartup = true;
                        startSwitch.Checked = !next;
                        updatingStartup = false;
                        status.Text = "Save & apply first so Start with Windows matches your administrator setting.";
                        return;
                    }
                }
                bool wantAdmin = Startup.ReadAlwaysRunAsAdmin(path);
                try
                {
                    if (StartupWriter != null) StartupWriter(next, wantAdmin);
                    status.Text = next ? "Start with Windows enabled." : "Start with Windows disabled.";
                }
                catch (OperationCanceledException)
                {
                    updatingStartup = true;
                    startSwitch.Checked = !next;
                    updatingStartup = false;
                    status.Text = "Startup change cancelled.";
                }
                catch (Exception ex)
                {
                    updatingStartup = true;
                    startSwitch.Checked = !next;
                    updatingStartup = false;
                    Error(ex);
                }
            };
            Row("Start with Windows", startSwitch, 50, TipFor("app", "start_with_windows"));

            if (document.CanEdit)
            {
                Toggle("app", "always_run_as_admin", "Always open as administrator", false);
                Toggle("updates", "check_on_startup", "Check for updates automatically", true);
                Toggle("updates", "auto_install", "Install updates automatically", true);
            }
            else
            {
                var note = new BufferedPanel { Height = Px(44), Dock = DockStyle.Top, BackColor = Color.White,
                    Padding = new Padding(Px(18), 0, Px(18), 0) };
                var noteLabel = LabelFor("Edit [app] and [updates] in the TOML editor for this configuration.", small, Muted, DockStyle.Fill);
                noteLabel.Name = "about_toml_note";
                note.Controls.Add(noteLabel);
                Append(note);
                Append(new Panel { Dock = DockStyle.Top, Height = 1 });
            }

            Append(new Panel { Dock = DockStyle.Top, Height = Px(12) });

            var configRow = new BufferedPanel { Height = Px(53), Dock = DockStyle.Top, BackColor = Color.White };
            var openBtn = ButtonFor("Open folder", Canvas, Ink);
            openBtn.Name = "open_config_folder";
            openBtn.Width = Px(104);
            openBtn.Height = Px(32);
            openBtn.Top = (configRow.Height - openBtn.Height) / 2;
            openBtn.Click += delegate { OpenConfigFolder(); };
            var openWrap = new BufferedPanel { Width = Px(124), Dock = DockStyle.Right };
            openWrap.Controls.Add(openBtn);
            var cfgLabel = LabelFor("Config: " + path, small, Muted, DockStyle.Fill);
            cfgLabel.Name = "about_config_path";
            cfgLabel.AutoEllipsis = true;
            cfgLabel.Padding = new Padding(Px(18), 0, Px(12), 0);
            configRow.Controls.Add(cfgLabel);
            configRow.Controls.Add(openWrap);
            string cfgTip = "Active configuration file: " + path;
            pageTip.SetToolTip(configRow, cfgTip);
            pageTip.SetToolTip(cfgLabel, cfgTip);
            Hint(pageTip, openBtn, "Open the configuration folder in File Explorer.");
            Append(configRow);
            Append(new Panel { Dock = DockStyle.Top, Height = 1 });
        }

        void OpenUrl(string url)
        {
            try
            {
                var info = new ProcessStartInfo(url);
                info.UseShellExecute = true;
                Process.Start(info);
            }
            catch (Exception ex) { Error(ex); }
        }

        void OpenConfigFolder()
        {
            try
            {
                string explorer = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows), "explorer.exe");
                string dir = Path.GetDirectoryName(path);
                if (File.Exists(path))
                    Process.Start(explorer, "/select,\"" + path + "\"");
                else if (!String.IsNullOrEmpty(dir) && Directory.Exists(dir))
                    Process.Start(explorer, "\"" + dir + "\"");
            }
            catch (Exception ex) { Error(ex); }
        }

        void Append(Control item)
        {
            if (pending != null) pending.Add(item);
            else
            {
                scroll.Controls.Add(item);
                item.BringToFront();
            }
        }

        void Row(string label, Control field, int width, string tipText = null)
        {
            field.AccessibleName = label;
            var row = new BufferedPanel { Height = Px(53), Dock = DockStyle.Top, BackColor = Color.White };
            var right = new BufferedPanel { Width = Px(width + 20), Dock = DockStyle.Right };
            field.Width = Px(width);
            field.Top = (row.Height - field.Height) / 2;
            right.Controls.Add(field);
            var caption = LabelFor(label, Font, Ink, DockStyle.Fill);
            caption.Padding = new Padding(Px(18), 0, 0, 0);
            row.Controls.Add(caption);
            row.Controls.Add(right);
            if (!String.IsNullOrEmpty(tipText))
            {
                pageTip.SetToolTip(row, tipText);
                pageTip.SetToolTip(caption, tipText);
                Hint(pageTip, field, tipText);
            }
            Append(row);
            Append(new Panel { Dock = DockStyle.Top, Height = 1 });
        }

        void Set(string section, string key, string raw)
        {
            document.Set(section, key, raw);
            Changed();
        }

        void Number(string section, string key, string label, int low, int high, int fallback, Action onChange = null)
        {
            int number;
            if (!Int32.TryParse(document.Get(section, key, ""), out number)) number = fallback;
            int current = Math.Min(high, Math.Max(low, number));
            var field = new NumericUpDown { Name = key, Minimum = low, Maximum = high,
                Value = current, TextAlign = HorizontalAlignment.Center };
            Action<int> commit = delegate(int next)
            {
                if (next == current) return;
                current = next;
                Set(section, key, current.ToString());
                if (onChange != null) onChange();
            };
            field.ValueChanged += delegate { commit((int)field.Value); };
            field.TextChanged += delegate
            {
                int parsed;
                if (Int32.TryParse(field.Text.Trim(), out parsed))
                    commit(Math.Min(high, Math.Max(low, parsed)));
            };
            field.KeyDown += delegate(object sender, KeyEventArgs e)
            {
                if (e.KeyCode == Keys.Enter)
                {
                    e.SuppressKeyPress = true;
                    Validate();
                }
            };
            Row(label, field, 90, TipFor(section, key));
        }

        void Choice(string section, string key, string label, string[] values, string fallback)
        {
            string value = document.Get(section, key, fallback);
            if ((key == "default_mode" || key == "special_mode") && value == "columns") value = "equal_columns";
            if (Array.IndexOf(values, value) < 0 && value == "pop_in") value = "popin";
            string[] options = values;
            bool isEasing = key == "workspace_easing" || key == "window_easing";
            if (isEasing && !String.IsNullOrEmpty(value) && Array.IndexOf(values, value) < 0)
            {
                options = new string[values.Length + 1];
                Array.Copy(values, options, values.Length);
                options[values.Length] = value;
            }
            var field = new ComboBox { Name = key, DropDownStyle = ComboBoxStyle.DropDownList,
                DrawMode = DrawMode.OwnerDrawFixed, ItemHeight = Px(23) };
            foreach (var v in options)
            {
                bool customCurve = isEasing && Array.IndexOf(values, v) < 0;
                field.Items.Add(customCurve ? v : (v == "popin" ? "Pop-in" : Char.ToUpperInvariant(v[0]) + v.Substring(1).Replace('_', ' ')));
            }
            field.SelectedIndex = Array.IndexOf(options, value);
            field.DrawItem += delegate(object sender, DrawItemEventArgs e)
            {
                e.DrawBackground();
                if (e.Index < 0) return;
                TextRenderer.DrawText(e.Graphics, (string)field.Items[e.Index], Font, e.Bounds, e.ForeColor,
                    TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.EndEllipsis);
                e.DrawFocusRectangle();
            };
            field.SelectedIndexChanged += delegate
            {
                if (field.SelectedIndex >= 0) Set(section, key, Document.Quote(options[field.SelectedIndex]));
            };
            Row(label, field, 205, TipFor(section, key));
        }

        /// Whether every workspace is a strip of columns, like in Niri.
        bool Scrolls { get { return document.Get("layout", "style", Styles[0]) == Styles[1]; } }

        /// Whether workspaces use dwm/MangoWM-style multi-tag bitmask views.
        bool IsTags { get { return document.Get("layout", "style", Styles[0]) == Styles[2]; } }

        void Pick(string section, string key, string label, string[] values)
        {
            Pick(key, label, values, document.Get(section, key, values[0]),
                own => Set(section, key, Document.Quote(own)), TipFor(section, key));
        }

        /// A few buttons side by side. One of them is on, and the rest of the page depends on it.
        Control Pick(string name, string label, string[] values, string value, Action<string> choose, string tipText = null)
        {
            var field = new BufferedPanel { Name = name, Height = Px(33), BackColor = Canvas };
            int totalWidth = Px(205);
            for (int i = 0; i < values.Length; i++)
            {
                string own = values[i];
                int left = i * totalWidth / values.Length;
                int right = (i + 1) * totalWidth / values.Length;
                var option = new RadioButton { Name = own, Appearance = Appearance.Button, FlatStyle = FlatStyle.Flat,
                    Text = Char.ToUpperInvariant(own[0]) + own.Substring(1), Font = bold, Cursor = Cursors.Hand,
                    Padding = Padding.Empty, TextAlign = ContentAlignment.MiddleCenter, Checked = own == value,
                    Bounds = new Rectangle(left, 0, right - left, Px(33)) };
                option.FlatAppearance.BorderSize = 0;
                option.FlatAppearance.CheckedBackColor = Accent;
                option.ForeColor = option.Checked ? Color.White : Ink;
                option.CheckedChanged += delegate
                {
                    option.ForeColor = option.Checked ? Color.White : Ink;
                    if (!option.Checked) return;
                    choose(own);
                    if (IsHandleCreated) BeginInvoke((Action)delegate { Navigate(page); });
                };
                field.Controls.Add(option);
            }
            Row(label, field, 205, tipText);
            return field;
        }

        /// Each style has shortcuts of its own. The page begins with the style in use.
        void ShowShortcuts()
        {
            string currentStyle = document.Get("layout", "style", Styles[0]);
            if (Array.IndexOf(Styles, currentStyle) < 0) currentStyle = Styles[0];
            string style = shownStyle ?? currentStyle;
            shortcutStylePicker = Pick("shown_style", "Shortcuts for the style", Styles, style, own => shownStyle = own,
                "Choose which layout style's keyboard shortcuts to view and edit.");
            shortcutStylePicker.Enabled = !busy;
            var shortcuts = new Shortcuts(document, style);
            var fields = new Dictionary<Shortcuts.Entry, KeyField>();
            Action refresh = delegate
            {
                foreach (var pair in fields)
                {
                    pair.Value.Shown = pair.Key.Keys;
                    pair.Value.ForeColor = pair.Key.Keys == pair.Key.Usual ? Ink : Accent;
                }
            };
            foreach (var entry in shortcuts.Entries)
            {
                var own = entry;
                var field = new KeyField { Name = own.Usual, Height = Px(32), FlatStyle = FlatStyle.Flat, Font = bold,
                    BackColor = Canvas, Active = Accent, Cursor = Cursors.Hand, UseVisualStyleBackColor = false,
                    UseMnemonic = false };
                field.FlatAppearance.BorderSize = 0;
                field.Chosen += delegate(string keys)
                {
                    string lost = shortcuts.Give(own, keys);
                    refresh();
                    Changed();
                    if (lost != null) status.Text = "No shortcut any more: " + lost;
                };
                fields.Add(own, field);
                Row(own.Text, field, 205,
                    "Click to record a new shortcut. Press Backspace to unbind or Escape to cancel. Default: " + own.Usual.Replace("+", " + "));
            }
            refresh();
            var reset = ButtonFor("Use the usual shortcuts", Accent, Color.White);
            reset.Name = "reset_shortcuts";
            reset.Height = Px(45);
            reset.Dock = DockStyle.Top;
            reset.Click += delegate { shortcuts.Reset(); refresh(); Changed(); };
            Hint(pageTip, reset, "Restore all built-in shortcuts for this style to their defaults while keeping custom commands.");
            Append(reset);
        }

        void Toggle(string section, string key, string label, bool fallback)
        {
            var field = new Switch { Name = key, Height = Px(29), Checked =
                document.Get(section, key, fallback ? "true" : "false") == "true" };
            field.CheckedChanged += delegate { Set(section, key, field.Checked ? "true" : "false"); };
            Row(label, field, 50, TipFor(section, key));
        }

        void ToggleRefresh(string section, string key, string label, bool fallback)
        {
            var field = new Switch { Name = key, Height = Px(29), Checked =
                document.Get(section, key, fallback ? "true" : "false") == "true" };
            field.CheckedChanged += delegate
            {
                Set(section, key, field.Checked ? "true" : "false");
                if (IsHandleCreated) BeginInvoke((Action)delegate { Navigate(page); });
            };
            Row(label, field, 50, TipFor(section, key));
        }

        static void SetCue(TextBox field, string cue)
        {
            if (field == null || !field.IsHandleCreated) return;
            SendMessage(field.Handle, EM_SETCUEBANNER, new IntPtr(1), cue ?? "");
        }

        static string FormatEffectiveSizeCue(string raw)
        {
            if (raw == null) return null;
            string trimmed = raw.Trim();
            if (trimmed.Length == 0) return null;
            if (trimmed.Length >= 2 &&
                trimmed.EndsWith("px", StringComparison.OrdinalIgnoreCase))
            {
                string num = trimmed.Substring(0, trimmed.Length - 2).Trim();
                int px;
                if (num.Length > 0 && IsAllAsciiDigits(num) &&
                    Int32.TryParse(num, System.Globalization.NumberStyles.None,
                        System.Globalization.CultureInfo.InvariantCulture, out px) &&
                    px >= 1 && px <= 10000)
                    return px.ToString(System.Globalization.CultureInfo.InvariantCulture) + "px";
                return null;
            }
            string numPart = trimmed.EndsWith("%", StringComparison.Ordinal)
                ? trimmed.Substring(0, trimmed.Length - 1).Trim()
                : trimmed;
            double value;
            if (!TryParseTomlPositiveDouble(numPart, out value) || value > 100.0)
                return null;
            int bps = (int)Math.Round(value * 100.0, MidpointRounding.AwayFromZero);
            if (bps < 1) bps = 1;
            if (bps > 10000) bps = 10000;
            if (bps % 100 == 0)
                return (bps / 100).ToString(System.Globalization.CultureInfo.InvariantCulture) + "%";
            return (bps / 100.0).ToString("0.##", System.Globalization.CultureInfo.InvariantCulture) + "%";
        }

        static bool IsAllAsciiDigits(string s)
        {
            for (int i = 0; i < s.Length; i++)
                if (!IsAsciiDigit(s[i])) return false;
            return s.Length > 0;
        }

        string EffectiveTiledResizeStepCue()
        {
            int n;
            if (!Int32.TryParse(document.Get("input", "resize_step_percent", ""), out n)) n = 2;
            return Math.Min(25, Math.Max(1, n)) + "%";
        }

        string EffectiveFloatingResizeStepCue()
        {
            string tiled = FormatEffectiveSizeCue(document.Get("input", "tiled_resize_step", ""));
            return tiled ?? EffectiveTiledResizeStepCue();
        }

        string EffectiveFloatingMoveStepCue()
        {
            int n;
            if (!Int32.TryParse(document.Get("input", "floating_move_step_percent", ""), out n)) n = 5;
            return Math.Min(100, Math.Max(1, n)) + "%";
        }

        string EffectiveTiledPresetsCue()
        {
            bool scrolling = Scrolls || document.Get("layout", "default_mode", "equal_columns") == "scrolling";
            if (!scrolling) return "33.33%, 50%, 66.67%";
            string[] widths = document.GetSizeArray("layout", "column_widths");
            if (widths.Length == 0) return "33.33%, 50%, 66.67%, 83.33%, 100%";
            var formatted = new List<string>(widths.Length);
            foreach (string w in widths)
            {
                string cue = FormatEffectiveSizeCue(w);
                formatted.Add(cue ?? w);
            }
            return string.Join(", ", formatted);
        }

        TextBox OptionalSizeAmount(string section, string key, string label, Func<string> cue, Action onChange = null)
        {
            var field = new TextBox { Name = key, Text = document.Get(section, key, "") };
            field.HandleCreated += delegate { SetCue(field, cue()); };
            field.TextChanged += delegate
            {
                string trimmed = field.Text.Trim();
                if (trimmed.Length == 0) document.Remove(section, key);
                else document.Set(section, key, FormatSizeToken(trimmed));
                Changed();
                if (onChange != null) onChange();
            };
            Row(label, field, 205, TipFor(section, key));
            return field;
        }

        void OptionalSizeList(string section, string key, string label, string cue)
        {
            string shown = string.Join(", ", document.GetSizeArray(section, key));
            var field = new TextBox { Name = key, Text = shown };
            field.HandleCreated += delegate { SetCue(field, cue); };
            field.TextChanged += delegate
            {
                var tokens = new List<string>();
                foreach (string part in field.Text.Split(','))
                {
                    string item = part.Trim();
                    if (item.Length == 0) continue;
                    string normalized;
                    if (TryNormalizeTomlNumberToPercent(item, out normalized)) item = normalized;
                    tokens.Add(item);
                }
                if (tokens.Count == 0) document.RemoveArray(section, key);
                else document.SetInlineStringArray(section, key, tokens);
                Changed();
            };
            Row(label, field, 205, TipFor(section, key));
        }

        static bool IsAsciiDigit(char c) { return c >= '0' && c <= '9'; }

        static bool IsPlainPositiveDecimal(string token)
        {
            if (token.Length == 0 || !IsAsciiDigit(token[0]) || !IsAsciiDigit(token[token.Length - 1]))
                return false;
            bool dot = false;
            for (int i = 0; i < token.Length; i++)
            {
                char c = token[i];
                if (c == '.')
                {
                    if (dot) return false;
                    dot = true;
                }
                else if (!IsAsciiDigit(c)) return false;
            }
            return true;
        }

        static bool TryParseTomlPositiveDouble(string token, out double value)
        {
            value = 0.0;
            if (token.Length == 0) return false;
            string s = token[0] == '+' ? token.Substring(1) : token;
            if (s.Length == 0 || !IsAsciiDigit(s[0])) return false;
            var clean = new System.Text.StringBuilder(s.Length);
            bool prevDigit = false, prevUnderscore = false;
            for (int i = 0; i < s.Length; i++)
            {
                char c = s[i];
                if (IsAsciiDigit(c))
                {
                    clean.Append(c);
                    prevDigit = true;
                    prevUnderscore = false;
                }
                else if (c == '_')
                {
                    if (!prevDigit) return false;
                    prevDigit = false;
                    prevUnderscore = true;
                }
                else if (c == '.' || c == 'e' || c == 'E' || c == '+' || c == '-')
                {
                    if (prevUnderscore) return false;
                    clean.Append(c);
                    prevDigit = false;
                    prevUnderscore = false;
                }
                else return false;
            }
            if (prevUnderscore) return false;
            if (!double.TryParse(clean.ToString(),
                System.Globalization.NumberStyles.AllowDecimalPoint | System.Globalization.NumberStyles.AllowExponent,
                System.Globalization.CultureInfo.InvariantCulture, out value))
                return false;
            return !double.IsNaN(value) && !double.IsInfinity(value) && value > 0.0;
        }

        // Recognizes positive ASCII TOML numeric literals (including leading +, _ separators,
        // and scientific notation like 3.3e1) and normalizes them to decimal percentage strings.
        static bool TryNormalizeTomlNumberToPercent(string token, out string normalized)
        {
            normalized = null;
            double value;
            if (!TryParseTomlPositiveDouble(token, out value)) return false;
            normalized = value.ToString("R", System.Globalization.CultureInfo.InvariantCulture) + "%";
            return true;
        }

        static string FormatSizeToken(string token)
        {
            if (IsPlainPositiveDecimal(token)) return token;
            string normalized;
            if (TryNormalizeTomlNumberToPercent(token, out normalized)) return Document.Quote(normalized);
            return Document.Quote(token);
        }

        void OptionalToggle(string name, string label, bool initial, Action<bool> apply)
        {
            var field = new Switch { Name = name, Height = Px(29), Checked = initial };
            field.CheckedChanged += delegate
            {
                apply(field.Checked);
                Changed();
                if (IsHandleCreated) BeginInvoke((Action)delegate { Navigate(page); });
            };
            Row(label, field, 50, TipFor("appearance", name));
        }

        static string DetectZebarPath()
        {
            string[] candidates = {
                Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), @"glzr.io\Zebar\zebar.exe"),
                Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFilesX86), @"glzr.io\Zebar\zebar.exe"),
                Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), @"Programs\Zebar\zebar.exe")
            };
            for (int i = 0; i < candidates.Length; i++)
                if (!String.IsNullOrEmpty(candidates[i]) && File.Exists(candidates[i]))
                    return candidates[i];
            return null;
        }

        internal bool AddTrustedBar(string exePath)
        {
            if (String.IsNullOrWhiteSpace(exePath)) return false;
            string full = Path.GetFullPath(exePath.Trim());
            var list = new List<string>(document.GetStringArray("bar_compat", "trusted_clients"));
            for (int i = 0; i < list.Count; i++)
                if (String.Equals(list[i], full, StringComparison.OrdinalIgnoreCase))
                    return false;
            list.Add(full);
            document.SetStringArray("bar_compat", "trusted_clients", list);
            Changed();
            return true;
        }

        internal bool RemoveTrustedBarAt(int index)
        {
            var items = new List<string>(document.GetStringArray("bar_compat", "trusted_clients"));
            if (index < 0 || index >= items.Count) return false;
            items.RemoveAt(index);
            document.SetStringArray("bar_compat", "trusted_clients", items);
            Changed();
            return true;
        }

        void TrustedBars()
        {
            var card = new BufferedPanel { Height = Px(192), Dock = DockStyle.Top, BackColor = Color.White,
                Padding = new Padding(Px(18), Px(12), Px(18), Px(12)) };
            var header = LabelFor("Trusted status bar executables (restart MotionWM after changing)", Font, Ink, DockStyle.Top);
            header.Height = Px(26);
            var hint = LabelFor("Connected bars (like Zebar) are measured and reserved automatically per display. Use Layout reserved margins only for non-IPC bars.",
                small, Muted, DockStyle.Bottom);
            hint.Height = Px(22);

            var list = new ListBox { Name = "trusted_clients", AccessibleName = "Trusted status bars",
                Dock = DockStyle.Fill, Font = mono, BorderStyle = BorderStyle.FixedSingle,
                BackColor = Canvas, ForeColor = Ink, IntegralHeight = false };
            var actions = new BufferedPanel { Dock = DockStyle.Right, Width = Px(122), Padding = new Padding(Px(10), 0, 0, 0) };
            var addZebar = ButtonFor("Add Zebar", Accent, Color.White);
            addZebar.Name = "add_zebar";
            var browse = ButtonFor("Browse\u2026", Canvas, Ink);
            browse.Name = "browse_bar";
            var remove = ButtonFor("Remove", Canvas, Ink);
            remove.Name = "remove_bar";
            Hint(pageTip, header, "Executable paths allowed to connect to the status bar WebSocket server. Restart MotionWM after changing.");
            Hint(pageTip, list, "Trusted status bar executables granted access to MotionWM's WebSocket IPC. Restart MotionWM after changing.");
            Hint(pageTip, addZebar, "Auto-detect an installed Zebar executable and add it to the trusted list (or browse if installed elsewhere).");
            Hint(pageTip, browse, "Browse for any status bar executable (.exe) to grant WebSocket IPC access.");
            Hint(pageTip, remove, "Remove the selected executable from the trusted status bar list.");

            Action syncList = delegate
            {
                list.BeginUpdate();
                list.Items.Clear();
                foreach (string item in document.GetStringArray("bar_compat", "trusted_clients"))
                    list.Items.Add(item);
                list.EndUpdate();
                remove.Enabled = list.SelectedIndex >= 0;
            };
            list.SelectedIndexChanged += delegate { remove.Enabled = list.SelectedIndex >= 0; };

            Action<string> pickExe = delegate(string initialDir)
            {
                using (var dialog = new OpenFileDialog {
                    Title = "Select status bar executable",
                    Filter = "Executable files (*.exe)|*.exe|All files (*.*)|*.*",
                    CheckFileExists = true,
                    DereferenceLinks = true
                })
                {
                    if (!String.IsNullOrEmpty(initialDir) && Directory.Exists(initialDir))
                        dialog.InitialDirectory = initialDir;
                    if (dialog.ShowDialog(this) != DialogResult.OK) return;
                    if (AddTrustedBar(dialog.FileName)) syncList();
                    status.Text = "Save and restart MotionWM to trust this bar";
                }
            };

            addZebar.Click += delegate
            {
                string detected = DetectZebarPath();
                if (detected == null)
                {
                    pickExe(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles));
                    return;
                }
                bool added = AddTrustedBar(detected);
                syncList();
                status.Text = added
                    ? "Added Zebar — save and restart MotionWM"
                    : "Zebar is already in trusted bars";
            };
            browse.Click += delegate { pickExe(null); };
            remove.Click += delegate
            {
                if (RemoveTrustedBarAt(list.SelectedIndex)) syncList();
            };

            foreach (var b in new[] { remove, browse, addZebar })
            {
                b.Dock = DockStyle.Top;
                b.Height = Px(30);
                actions.Controls.Add(b);
                actions.Controls.Add(new Panel { Dock = DockStyle.Top, Height = Px(6) });
            }
            var body = new BufferedPanel { Dock = DockStyle.Fill, Padding = new Padding(0, Px(6), 0, Px(6)) };
            body.Controls.Add(list);
            body.Controls.Add(actions);
            card.Controls.Add(body);
            card.Controls.Add(header);
            card.Controls.Add(hint);
            syncList();
            Append(card);
            Append(new Panel { Dock = DockStyle.Top, Height = 1 });
        }

        void Swatch(string section, string key, string label, string fallback)
        {
            string raw = document.Get(section, key, fallback);
            bool disabled = section == "appearance" && key.EndsWith("_border_hex")
                && (raw.Trim().Length == 0 || string.Equals(raw.Trim(), "none", StringComparison.OrdinalIgnoreCase));
            var field = ButtonFor(disabled ? "none" : raw, Canvas, Ink);
            field.Name = key;
            field.Height = Px(32);
            field.Padding = new Padding(Px(23), 0, 0, 0);
            Color pickerStart;
            try { pickerStart = ColorTranslator.FromHtml(fallback); }
            catch (Exception) { pickerStart = Color.FromArgb(206, 184, 248); }
            Color selected;
            if (disabled) selected = Color.Transparent;
            else
            {
                try { selected = ColorTranslator.FromHtml(raw); }
                catch (Exception) { selected = pickerStart; }
                pickerStart = selected;
            }
            field.Paint += delegate(object sender, PaintEventArgs e)
            {
                using (var brush = new SolidBrush(selected))
                    e.Graphics.FillRectangle(brush, Px(10), Px(7), Px(18), Px(18));
            };
            field.Click += delegate
            {
                using (var dialog = new ColorDialog { Color = disabled ? pickerStart : selected, FullOpen = true })
                {
                    if (dialog.ShowDialog(this) != DialogResult.OK) return;
                    if (disabled && (dialog.Color.ToArgb() & 0xffffff) == (pickerStart.ToArgb() & 0xffffff)) return;
                    disabled = false;
                    selected = dialog.Color;
                    pickerStart = selected;
                    field.Text = "#" + (selected.ToArgb() & 0xffffff).ToString("X6");
                    Set(section, key, Document.Quote(field.Text));
                    if (section == "appearance" && key.EndsWith("_border_hex") && IsHandleCreated)
                        BeginInvoke((Action)delegate { Navigate(page); });
                }
            };
            Row(label, field, 130, TipFor(section, key));
        }

        sealed class BufferedPanel : Panel
        {
            public BufferedPanel()
            {
                DoubleBuffered = true;
                SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.UserPaint, true);
            }

            protected override CreateParams CreateParams
            {
                get
                {
                    var cp = base.CreateParams;
                    cp.Style |= 0x02000000; // WS_CLIPCHILDREN
                    return cp;
                }
            }
        }

        sealed class BufferedButton : Button
        {
            public BufferedButton()
            {
                DoubleBuffered = true;
                SetStyle(ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer, true);
            }
        }

        sealed class Switch : CheckBox
        {
            public Switch() { Cursor = Cursors.Hand; DoubleBuffered = true; }
            protected override void OnPaint(PaintEventArgs e)
            {
                // A check box paints no background of its own, which left black corners.
                e.Graphics.Clear(BackColor);
                e.Graphics.SmoothingMode = SmoothingMode.AntiAlias;
                int r = Height - 6;
                using (var brush = new SolidBrush(Checked ? Accent : Color.FromArgb(104, 119, 140)))
                {
                    e.Graphics.FillEllipse(brush, 3, 3, r, r);
                    e.Graphics.FillEllipse(brush, Width - r - 3, 3, r, r);
                    e.Graphics.FillRectangle(brush, 3 + r / 2, 3, Width - r - 6, r);
                }
                int pad = Math.Max(2, r / 8);
                e.Graphics.FillEllipse(Brushes.White, Checked ? Width - r - 3 + pad : 3 + pad,
                    3 + pad, r - 2 * pad, r - 2 * pad);
                if (Focused) ControlPaint.DrawFocusRectangle(e.Graphics, ClientRectangle);
            }
        }

        void DrawLayout(object sender, PaintEventArgs e)
        {
            string mode = Scrolls ? "niri" : document.Get("layout", "default_mode", "equal_columns");
            int w = preview.Width, h = preview.Height;
            var a = new Rectangle(Px(16), Px(12), Px(142), h - Px(24));
            int gap = Px(3);
            Action<float, float, float, float, bool> tile = (x, y, width, height, focus) => {
                using (var brush = new SolidBrush(focus ? Color.FromArgb(91, 188, 255) : Color.FromArgb(91, 115, 149)))
                    e.Graphics.FillRectangle(brush, a.X + x * a.Width, a.Y + y * a.Height,
                        width * a.Width - gap, height * a.Height - gap);
            };
            if (Scrolls)
            {
                // The display shows two of the columns, and the strip goes on beside it.
                Color[] colors = { Color.FromArgb(45, 58, 80), Color.FromArgb(91, 188, 255),
                    Color.FromArgb(91, 115, 149), Color.FromArgb(45, 58, 80) };
                for (int i = 0; i < 4; i++)
                    using (var brush = new SolidBrush(colors[i]))
                        e.Graphics.FillRectangle(brush, a.X + i * a.Width / 4f + gap / 2f, a.Y + Px(6),
                            a.Width / 4f - gap, a.Height - Px(12));
                using (var pen = new Pen(Color.FromArgb(179, 204, 232), Math.Max(1, Px(1))))
                    e.Graphics.DrawRectangle(pen, a.X + a.Width / 4f - gap / 2f, a.Y, a.Width / 2f + gap, a.Height);
            }
            else if (mode == "rows")
                for (int i = 0; i < 3; i++) tile(0, i/3f, 1, 1/3f, i == 0);
            else if (mode == "grid" || mode == "vertical_grid" || mode == "tgmix")
                for (int i = 0; i < 4; i++) tile((i%2)/2f, (i/2)/2f, .5f, .5f, i == 0);
            else if (mode == "center_tile")
            {
                tile(0, 0, .25f, 1, false);
                tile(.25f, 0, .5f, 1, true);
                tile(.75f, 0, .25f, 1, false);
            }
            else if (mode == "spiral")
            {
                tile(0, 0, .5f, 1, true);
                tile(.5f, 0, .5f, .5f, false);
                tile(.75f, .5f, .25f, .5f, false);
                tile(.5f, .5f, .25f, .5f, false);
            }
            else if (mode == "deck")
            {
                tile(0, 0, .5f, 1, true);
                int peek = Math.Max(3, Px(4));
                float dx = a.X + a.Width * .5f + gap / 2f;
                float dw = a.Width * .5f - gap - peek * 2;
                float dh = a.Height - gap - peek * 2;
                using (var back = new SolidBrush(Color.FromArgb(45, 58, 80)))
                using (var mid = new SolidBrush(Color.FromArgb(91, 115, 149)))
                using (var edge = new Pen(Ink, Math.Max(1, Px(1))))
                {
                    e.Graphics.FillRectangle(back, dx + peek * 2, a.Y, dw, dh);
                    e.Graphics.FillRectangle(mid, dx + peek, a.Y + peek, dw, dh);
                    e.Graphics.DrawRectangle(edge, dx + peek, a.Y + peek, dw, dh);
                    e.Graphics.FillRectangle(mid, dx, a.Y + peek * 2, dw, dh);
                    e.Graphics.DrawRectangle(edge, dx, a.Y + peek * 2, dw, dh);
                }
            }
            else if (mode == "vertical_deck")
            {
                tile(0, 0, 1, .5f, true);
                int peek = Math.Max(3, Px(4));
                float dy = a.Y + a.Height * .5f + gap / 2f;
                float dw = a.Width - gap - peek * 2;
                float dh = a.Height * .5f - gap - peek * 2;
                using (var back = new SolidBrush(Color.FromArgb(45, 58, 80)))
                using (var mid = new SolidBrush(Color.FromArgb(91, 115, 149)))
                using (var edge = new Pen(Ink, Math.Max(1, Px(1))))
                {
                    e.Graphics.FillRectangle(back, a.X + peek * 2, dy, dw, dh);
                    e.Graphics.FillRectangle(mid, a.X + peek, dy + peek, dw, dh);
                    e.Graphics.DrawRectangle(edge, a.X + peek, dy + peek, dw, dh);
                    e.Graphics.FillRectangle(mid, a.X, dy + peek * 2, dw, dh);
                    e.Graphics.DrawRectangle(edge, a.X, dy + peek * 2, dw, dh);
                }
            }
            else if (mode == "monocle")
            {
                int peek = Math.Max(3, Px(4));
                float fw = a.Width - gap - peek * 2;
                float fh = a.Height - gap - peek * 2;
                using (var back = new SolidBrush(Color.FromArgb(45, 58, 80)))
                using (var mid = new SolidBrush(Color.FromArgb(91, 115, 149)))
                using (var focus = new SolidBrush(Color.FromArgb(91, 188, 255)))
                using (var edge = new Pen(Ink, Math.Max(1, Px(1))))
                {
                    e.Graphics.FillRectangle(back, a.X + peek * 2, a.Y, fw, fh);
                    e.Graphics.FillRectangle(mid, a.X + peek, a.Y + peek, fw, fh);
                    e.Graphics.DrawRectangle(edge, a.X + peek, a.Y + peek, fw, fh);
                    e.Graphics.FillRectangle(focus, a.X, a.Y + peek * 2, fw, fh);
                    e.Graphics.DrawRectangle(edge, a.X, a.Y + peek * 2, fw, fh);
                }
            }
            else if (mode.EndsWith("horizontal_stack"))
            {
                bool bottom = mode.StartsWith("bottom");
                tile(0, bottom ? .5f : 0, 1, .5f, true);
                for (int i = 0; i < 2; ++i) tile(i/2f, bottom ? 0 : .5f, .5f, .5f, false);
            }
            else if (mode.EndsWith("vertical_stack") || mode == "dwindle")
            {
                bool right = mode.StartsWith("right");
                tile(right ? .5f : 0, 0, .5f, 1, true);
                for (int i = 0; i < 2; ++i) tile(right ? 0 : .5f, i/2f, .5f, .5f, false);
            }
            else
            {
                int count;
                if (mode != "scrolling" || !Int32.TryParse(document.Get("layout", "scrolling_columns", "2"), out count))
                    count = 3;
                count = Math.Min(8, Math.Max(count, 1));
                for (int i = 0; i < count; i++) tile(i/(float)count, 0, 1f/count, 1, i == 0);
            }
            string name = mode.Replace('_', ' ');
            if (name.Length == 0) name = "Layout";
            TextRenderer.DrawText(e.Graphics, Char.ToUpperInvariant(name[0]) + name.Substring(1), bold,
                new Rectangle(Px(178), Px(13), w - Px(188), Px(25)), Color.White, TextFormatFlags.VerticalCenter);
            string about = Scrolls ? "Columns keep their width, and the display scrolls along them"
                : "Default for new workspaces";
            TextRenderer.DrawText(e.Graphics, about, small, new Rectangle(Px(178), Px(41), w - Px(188), Px(25)),
                Color.FromArgb(179, 204, 232), TextFormatFlags.EndEllipsis);
        }
    }
}
