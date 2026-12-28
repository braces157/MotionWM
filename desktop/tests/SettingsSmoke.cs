using System;
using System.IO;
using System.Reflection;
using System.Text;
using System.Threading.Tasks;
using System.Windows.Forms;
using MotionWM.Desktop;

static class SettingsSmoke
{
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
            !new Document("bindings = { \"Win+O\" = \"close\" }").CanEdit &&
            new Document("[niri]\n[niri.bindings]\n\"Win+O\" = \"close\"").CanEdit &&
            new Document("[bindings]\n'Alt+T' = 'launch wt'").CanEdit, "guard unsupported TOML keys");
        var escaped = new Document("[input]\nbare_win_message = \"a\\\\b\\\"c\\u0021\"");
        Check(escaped.Get("input", "bare_win_message", "") == "a\\b\"c!", "decode escaped TOML strings");
        ShortcutLists();
        using (var f = new Settings(path))
        {
            var field = typeof(Settings).GetField("document", BindingFlags.Instance | BindingFlags.NonPublic);
            var doc = (Document)field.GetValue(f);
            for (int i = 0; i < 6; i++) f.Navigate(i);
            Check(doc.Text == original, "opening all six pages is read-only");
            f.Navigate(0);
            Find<CheckBox>(f, "smart_gaps").Checked = true;
            Find<NumericUpDown>(f, "scrolling_columns").Value = 3;
            Find<NumericUpDown>(f, "inner_logical_px").Value = 19;
            var layout = Find<ComboBox>(f, "default_mode");
            layout.SelectedIndex = layout.FindStringExact("Scrolling");
            Check(doc.Get("layout","default_mode","") == "scrolling" &&
                doc.Get("layout","smart_gaps","") == "true" &&
                doc.Get("layout","scrolling_columns","") == "3" &&
                doc.Get("gaps","inner_logical_px","") == "19", "layout and gap controls edit separate sections");
            Find<RadioButton>(f, "niri").Checked = true;
            f.Navigate(0);
            Check(doc.Get("layout","style","") == "niri" && Find<RadioButton>(f, "niri").Checked &&
                f.Controls.Find("default_mode", true).Length == 0, "the style of Niri replaces the starting layout");
            Find<CheckBox>(f, "center_focused_column").Checked = true;
            var direction = Find<ComboBox>(f, "scrolling_direction");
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
            f.Navigate(1);
            Find<NumericUpDown>(f, "border_width").Value = 3;
            Find<CheckBox>(f, "custom_border_radius").Checked = true;
            f.Navigate(1);
            Find<NumericUpDown>(f, "border_radius").Value = 10;
            Find<CheckBox>(f, "grouped_borders").Checked = true;
            Find<CheckBox>(f, "light_mode_borders").Checked = true;
            Find<NumericUpDown>(f, "stack_bar_height").Value = 30;
            Find<CheckBox>(f, "stack_bar_rounded").Checked = false;
            Find<CheckBox>(f, "hide_taskbar").Checked = true;
            f.Navigate(2);
            Find<NumericUpDown>(f, "workspace_switch_ms").Value = 177;
            f.Navigate(3);
            Find<CheckBox>(f, "mouse_follows_focus").Checked = true;
            Find<CheckBox>(f, "drag_with_win").Checked = false;
            Find<NumericUpDown>(f, "resize_step_percent").Value = 4;
            Check(doc.Get("appearance","border_width","") == "3" &&
                doc.Get("appearance","border_radius","") == "10" &&
                doc.Get("appearance","stacked_focused_border_hex","") == "#f9e2af" &&
                doc.Get("appearance","light_focused_border_hex","") == "#1e66f5" &&
                doc.Get("appearance","stack_bar_height","") == "30" &&
                doc.Get("appearance","stack_bar_rounded","") == "false" &&
                doc.Get("appearance","hide_taskbar","") == "true" &&
                doc.Get("motion","workspace_switch_ms","") == "177" &&
                doc.Get("layout","mouse_follows_focus","") == "true" &&
                doc.Get("input","drag_with_win","") == "false" &&
                doc.Get("input","resize_step_percent","") == "4", "appearance, motion and input controls edit the expected fields");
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
        }
    }
}
