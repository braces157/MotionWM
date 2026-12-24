using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.IO;
using System.Windows.Forms;

namespace MotionWM.Desktop
{
    sealed class Settings : Form
    {
        static readonly Color Ink = Color.FromArgb(15, 23, 42);
        static readonly Color Muted = Color.FromArgb(76, 93, 118);
        static readonly Color Accent = Color.FromArgb(0, 112, 198);
        static readonly Color Canvas = Color.FromArgb(242, 245, 250);
        static readonly string[] Pages = { "Layout", "Appearance", "Motion", "Input", "TOML editor" };
        static readonly string[] Subtitles = {
            "Choose how tiles share the screen. Existing workspace overrides take priority.",
            "Style window frames, stack tabs and transparency.",
            "Set transition timing. A duration of zero skips that animation.",
            "Customize focus, keyboard resizing and launcher placement.",
            "Edit rules, workspace names, bindings and every engine setting."
        };
        static readonly string[] Layouts = { "equal_columns", "rows", "grid", "vertical_stack", "horizontal_stack",
            "right_main_vertical_stack", "bottom_main_horizontal_stack", "dwindle", "scrolling" };
        static readonly string[] Curves = { "hyprland", "glide", "ease_out", "balanced", "smooth", "linear" };

        readonly string path;
        readonly Document document;
        readonly Button[] tabs = new Button[Pages.Length];
        readonly Panel scroll = new Panel { Dock = DockStyle.Fill, AutoScroll = true, BackColor = Canvas };
        readonly Label heading, description, status;
        readonly Button save, revert, check;
        readonly Font small, bold, title, mono, navIcon;
        readonly float ratio;
        int page = -1;
        string original;
        PictureBox preview;
        bool busy;

        int Px(int n) { return (int)Math.Round(n * ratio); }
        Padding Pad(int x, int y) { return new Padding(Px(x), Px(y), Px(x), Px(y)); }
        bool Dirty { get { return original != document.Text; } }

        public Settings(string config)
        {
            path = config;
            original = ConfigStore.Read(path);
            document = new Document(original);
            Icon = Icon.ExtractAssociatedIcon(Application.ExecutablePath);
            Text = "MotionWM Settings";
            AutoScaleMode = AutoScaleMode.None;
            StartPosition = FormStartPosition.CenterScreen;
            using (var g = CreateGraphics()) ratio = g.DpiX / 96f;

            Font = new Font("Segoe UI", 10f);
            small = new Font("Segoe UI", 9f);
            bold = new Font("Segoe UI Semibold", 10f);
            title = new Font("Segoe UI Semibold", 17f);
            mono = new Font("Consolas", 10f);
            navIcon = new Font("Segoe MDL2 Assets", 12f);
            BackColor = Canvas;
            Rectangle work = Screen.FromHandle(Handle).WorkingArea;
            MinimumSize = new Size(Math.Min(work.Width, Px(730)), Math.Min(work.Height, Px(500)));
            Size = new Size(Math.Min(work.Width, Px(932)), Math.Min(work.Height, Px(755)));

            var sidebar = new Panel { Dock = DockStyle.Left, BackColor = Ink, Width = Px(190) };
            var brand = new PictureBox { Dock = DockStyle.Top, Height = Px(90) };
            brand.Paint += delegate(object sender, PaintEventArgs e)
            {
                e.Graphics.DrawIcon(Icon, new Rectangle(Px(20), Px(27), Px(34), Px(34)));
                TextRenderer.DrawText(e.Graphics, "MotionWM", bold, new Point(Px(62), Px(34)), Color.White);
            };
            string[] icons = { "\uE8A9", "\uE790", "\uE916", "\uE765", "\uE943" };
            for (int i = Pages.Length - 1; i >= 0; i--)
            {
                int index = i;
                var tab = ButtonFor(Pages[i], Ink, Color.White);
                tab.Dock = DockStyle.Top;
                tab.Height = Px(47);
                tab.TextAlign = ContentAlignment.MiddleLeft;
                tab.Padding = new Padding(Px(55), 0, 0, 0);
                tab.FlatAppearance.MouseOverBackColor = Color.FromArgb(40, 56, 81);
                tab.Paint += delegate(object sender, PaintEventArgs e)
                {
                    TextRenderer.DrawText(e.Graphics, icons[index], navIcon,
                        new Rectangle(Px(20), 0, Px(25), tab.Height), tab.ForeColor,
                        TextFormatFlags.VerticalCenter | TextFormatFlags.HorizontalCenter);
                    if (page == index) e.Graphics.FillRectangle(Brushes.DeepSkyBlue, 0, Px(8), Px(3), tab.Height - Px(16));
                };
                tab.Click += delegate { Navigate(index); };
                sidebar.Controls.Add(tab);
                tabs[i] = tab;
            }
            sidebar.Controls.Add(brand);
            var footer = new Panel { Dock = DockStyle.Bottom, Height = Px(70), Padding = Pad(18, 16), BackColor = Color.White };
            status = LabelFor("", small, Muted, DockStyle.Fill);
            check = ButtonFor("Validate", Canvas, Ink);
            revert = ButtonFor("Reload file", Canvas, Ink);
            save = ButtonFor("Save && apply", Accent, Color.White);
            save.EnabledChanged += delegate
            {
                save.BackColor = save.Enabled ? Accent : Canvas;
            };
            check.Click += delegate { ValidateAndSave(false); };
            save.Click += delegate { ValidateAndSave(true); };
            revert.Click += delegate
            {
                if (!ConfirmDiscard()) return;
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
                b.Width = Px(b == save ? 124 : 100);
                footer.Controls.Add(b);
                footer.Controls.Add(new Panel { Width = Px(7), Dock = DockStyle.Right });
            }
            var header = new Panel { Dock = DockStyle.Top, Height = Px(90), Padding = new Padding(Px(26), Px(14), Px(12), Px(9)) };
            heading = LabelFor("", title, Ink, DockStyle.Top);
            heading.Height = Px(36);
            description = LabelFor("", small, Muted, DockStyle.Fill);
            header.Controls.Add(description);
            header.Controls.Add(heading);
            Controls.Add(scroll);
            Controls.Add(header);
            Controls.Add(footer);
            Controls.Add(sidebar);
            Navigate(document.CanEdit ? 0 : 4);
            FormClosing += delegate(object sender, FormClosingEventArgs e)
            {
                if (e.CloseReason == CloseReason.UserClosing && (busy || !ConfirmDiscard())) e.Cancel = true;
            };
        }

        protected override void Dispose(bool disposing)
        {
            if (disposing)
            {
                foreach (var f in new[] { small, bold, title, mono, navIcon }) if (f != null) f.Dispose();
            }
            base.Dispose(disposing);
        }

        protected override bool ProcessCmdKey(ref Message msg, Keys key)
        {
            if (!busy && key == (Keys.Control | Keys.S))
            {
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

        async void ValidateAndSave(bool apply)
        {
            busy = true;
            Enabled = false;
            status.Text = "Checking with MotionWM…";
            try
            {
                string response = await ConfigStore.Validate(path, original, document.Text, apply);
                if (!apply) status.Text = "Configuration valid";
                else
                {
                    original = document.Text;
                    save.Enabled = false;
                    status.Text = response == null ? "Saved and applied" : "Saved to disk";
                    if (response != null)
                        MessageBox.Show(this, "File saved. MotionWM could not confirm the update.\n\n" + response,
                            Text, MessageBoxButtons.OK, MessageBoxIcon.Warning);
                }
            }
            catch (Exception ex) { Changed(); Error(ex); }
            finally { Enabled = true; busy = false; }
        }

        Label LabelFor(string value, Font font, Color color, DockStyle dock)
        {
            return new Label { Text = value, Font = font, ForeColor = color, Dock = dock,
                AutoEllipsis = true, TextAlign = ContentAlignment.MiddleLeft, UseMnemonic = false };
        }

        Button ButtonFor(string value, Color background, Color text)
        {
            var b = new Button { FlatStyle = FlatStyle.Flat, Text = value, BackColor = background,
                ForeColor = text, Font = bold, Cursor = Cursors.Hand, UseVisualStyleBackColor = false };
            b.FlatAppearance.BorderSize = 0;
            return b;
        }

        void Changed()
        {
            save.Enabled = Dirty;
            status.Text = Dirty ? "Unsaved changes" : Path.GetFileName(path);
            if (preview != null) preview.Invalidate();
        }

        internal void Navigate(int index)
        {
            if (index != 4 && !document.CanEdit)
            {
                if (page != 4) Navigate(4);
                status.Text = "Use the TOML editor for this file";
                return;
            }
            page = index;
            for (int i = 0; i < tabs.Length; ++i)
            {
                tabs[i].BackColor = page == i ? Color.FromArgb(31, 54, 84) : Ink;
                tabs[i].ForeColor = page == i ? Color.FromArgb(127, 207, 255) : Color.FromArgb(214, 224, 240);
            }
            heading.Text = Pages[page];
            description.Text = Subtitles[page];
            scroll.SuspendLayout();
            scroll.AutoScrollPosition = Point.Empty;
            while (scroll.Controls.Count > 0) scroll.Controls[0].Dispose();
            scroll.Padding = new Padding(Px(26), 0, Px(26), Px(18));
            preview = null;
            switch (page)
            {
                case 0:
                    preview = new PictureBox { Height = Px(82), BackColor = Ink, Dock = DockStyle.Top };
                    preview.Paint += DrawLayout;
                    Append(preview);
                    Choice("layout", "default_mode", "Starting layout", Layouts, "equal_columns");
                    Number("layout", "scrolling_columns", "Visible columns in scrolling layout", 1, 8, 2);
                    Number("layout", "local_workspaces_per_monitor", "Starting workspaces per display", 1, 10, 4);
                    Number("layout", "max_workspaces_per_monitor", "Workspace limit per display", 1, 10, 10);
                    Toggle("layout", "persistent_empty_workspaces", "Keep empty workspaces", true);
                    Toggle("layout", "smart_gaps", "Remove gaps around a single tile", false);
                    Number("gaps", "inner_logical_px", "Space between tiles (px)", 0, 128, 12);
                    Number("gaps", "outer_logical_px", "Space around the layout (px)", 0, 128, 8);
                    break;
                case 1:
                    Swatch("appearance", "focused_border_hex", "Focused border", "#ceb8f8");
                    Swatch("appearance", "unfocused_border_hex", "Unfocused border", "#47434f");
                    Number("appearance", "border_width", "Border width (px, 0 uses Windows)", 0, 12, 0);
                    Number("appearance", "focused_opacity", "Focused opacity (%)", 10, 100, 100);
                    Number("appearance", "unfocused_opacity", "Unfocused opacity (%)", 10, 100, 100);
                    Toggle("appearance", "stack_tabs", "Show tabs for stacked windows", true);
                    Toggle("appearance", "rounded_corners", "Rounded corners", true);
                    Toggle("appearance", "hover_highlight", "Highlight the tile under the pointer", true);
                    Toggle("appearance", "hide_title_bars", "Hide title bars", false);
                    break;
                case 2:
                    Toggle("motion", "enabled", "Animate windows", true);
                    Choice("motion", "renderer", "Renderer", new[] { "hybrid", "legacy", "native" },
                        document.Get("motion", "compositor_slides", "false") == "true" ? "hybrid" : "legacy");
                    Choice("motion", "workspace_easing", "Workspace easing", Curves, "hyprland");
                    Choice("motion", "window_easing", "Window easing", Curves, "hyprland");
                    Number("motion", "workspace_switch_ms", "Switch workspace (ms)", 0, 2000, 240);
                    Number("motion", "move_and_follow_ms", "Move and follow (ms)", 0, 2000, 200);
                    Number("motion", "monitor_transfer_ms", "Move across displays (ms)", 0, 2000, 300);
                    Number("motion", "open_ms", "Open a window (ms)", 0, 2000, 230);
                    Number("motion", "small_adjustment_ms", "Resize (ms)", 0, 2000, 95);
                    Number("motion", "reflow_or_swap_ms", "Reflow or swap (ms)", 0, 2000, 260);
                    int reflow;
                    if (!Int32.TryParse(document.Get("motion", "reflow_or_swap_ms", "260"), out reflow)) reflow = 260;
                    Number("motion", "swap_ms", "Same-size swap (ms)", 0, 2000, reflow);
                    Toggle("motion", "gpu_surface_cache", "Cache GPU surfaces", true);
                    Toggle("motion", "adaptive_repaint_protection", "Adaptive repaint protection", true);
                    break;
                case 3:
                    Toggle("layout", "focus_follows_cursor", "Focus follows the pointer", false);
                    Toggle("layout", "mouse_follows_focus", "Move pointer to focused window", false);
                    Number("input", "resize_step_percent", "Keyboard resize step (%)", 1, 25, 2);
                    Toggle("input", "route_launcher_to_cursor_monitor", "Open launcher on pointer display", true);
                    var launcher = new TextBox { Text = document.Get("input", "bare_win_message", "Wincast_Toggle") };
                    launcher.TextChanged += delegate { Set("input", "bare_win_message", Quote(launcher.Text)); };
                    Row("Left Win launcher message", launcher, 205);
                    var edit = ButtonFor("Edit shortcuts in TOML", Accent, Color.White);
                    edit.Height = Px(45);
                    edit.Dock = DockStyle.Top;
                    edit.Click += delegate { Navigate(4); };
                    Append(edit);
                    break;
                case 4:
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
            }
            scroll.ResumeLayout(true);
            Changed();
        }

        void Append(Control item)
        {
            scroll.Controls.Add(item);
            item.BringToFront();
        }

        void Row(string label, Control field, int width)
        {
            field.AccessibleName = label;
            var row = new Panel { Height = Px(53), Dock = DockStyle.Top, BackColor = Color.White };
            var right = new Panel { Width = Px(width + 20), Dock = DockStyle.Right };
            field.Width = Px(width);
            field.Top = (row.Height - field.Height) / 2;
            right.Controls.Add(field);
            var caption = LabelFor(label, Font, Ink, DockStyle.Fill);
            caption.Padding = new Padding(Px(18), 0, 0, 0);
            row.Controls.Add(caption);
            row.Controls.Add(right);
            Append(row);
            Append(new Panel { Dock = DockStyle.Top, Height = 1 });
        }

        void Set(string section, string key, string raw)
        {
            document.Set(section, key, raw);
            Changed();
        }

        static string Quote(string s)
        {
            return "\"" + s.Replace("\\", "\\\\").Replace("\"", "\\\"")
                .Replace("\r", "\\r").Replace("\n", "\\n").Replace("\t", "\\t") + "\"";
        }

        void Number(string section, string key, string label, int low, int high, int fallback)
        {
            int number;
            if (!Int32.TryParse(document.Get(section, key, ""), out number)) number = fallback;
            var field = new NumericUpDown { Name = key, Minimum = low, Maximum = high,
                Value = Math.Min(high, Math.Max(low, number)), TextAlign = HorizontalAlignment.Center };
            field.ValueChanged += delegate { Set(section, key, ((int)field.Value).ToString()); };
            Row(label, field, 90);
        }

        void Choice(string section, string key, string label, string[] values, string fallback)
        {
            string value = document.Get(section, key, fallback);
            if (key == "default_mode" && value == "columns") value = "equal_columns";
            var field = new ComboBox { Name = key, DropDownStyle = ComboBoxStyle.DropDownList,
                DrawMode = DrawMode.OwnerDrawFixed, ItemHeight = Px(23) };
            foreach (var v in values)
                field.Items.Add(Char.ToUpperInvariant(v[0]) + v.Substring(1).Replace('_', ' '));
            field.SelectedIndex = Array.IndexOf(values, value);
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
                if (field.SelectedIndex >= 0) Set(section, key, Quote(values[field.SelectedIndex]));
            };
            Row(label, field, 205);
        }

        void Toggle(string section, string key, string label, bool fallback)
        {
            var field = new Switch { Name = key, Height = Px(29), Checked =
                document.Get(section, key, fallback ? "true" : "false") == "true" };
            field.CheckedChanged += delegate { Set(section, key, field.Checked ? "true" : "false"); };
            Row(label, field, 50);
        }

        void Swatch(string section, string key, string label, string fallback)
        {
            string raw = document.Get(section, key, fallback);
            var field = ButtonFor(raw, Canvas, Ink);
            field.Name = key;
            field.Height = Px(32);
            field.Padding = new Padding(Px(23), 0, 0, 0);
            Color selected;
            try { selected = ColorTranslator.FromHtml(raw); }
            catch (Exception) { selected = ColorTranslator.FromHtml(fallback); }
            field.Paint += delegate(object sender, PaintEventArgs e)
            {
                using (var brush = new SolidBrush(selected))
                    e.Graphics.FillRectangle(brush, Px(10), Px(7), Px(18), Px(18));
            };
            field.Click += delegate
            {
                using (var dialog = new ColorDialog { Color = selected, FullOpen = true })
                {
                    if (dialog.ShowDialog(this) != DialogResult.OK) return;
                    selected = dialog.Color;
                    field.Text = "#" + (selected.ToArgb() & 0xffffff).ToString("X6");
                    Set(section, key, Quote(field.Text));
                }
            };
            Row(label, field, 130);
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
            string mode = document.Get("layout", "default_mode", "equal_columns");
            int w = preview.Width, h = preview.Height;
            var a = new Rectangle(Px(16), Px(12), Px(142), h - Px(24));
            int gap = Px(3);
            Action<float, float, float, float, bool> tile = (x, y, width, height, focus) => {
                using (var brush = new SolidBrush(focus ? Color.FromArgb(91, 188, 255) : Color.FromArgb(91, 115, 149)))
                    e.Graphics.FillRectangle(brush, a.X + x * a.Width, a.Y + y * a.Height,
                        width * a.Width - gap, height * a.Height - gap);
            };
            if (mode == "rows")
                for (int i = 0; i < 3; i++) tile(0, i/3f, 1, 1/3f, i == 0);
            else if (mode == "grid")
                for (int i = 0; i < 4; i++) tile((i%2)/2f, (i/2)/2f, .5f, .5f, i == 0);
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
            TextRenderer.DrawText(e.Graphics, "Default for new workspaces", small, new Point(Px(178), Px(41)),
                Color.FromArgb(179, 204, 232));
        }
    }
}
