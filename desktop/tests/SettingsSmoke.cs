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

    [STAThread]
    public static void Main(string[] args)
    {
        Application.EnableVisualStyles();
        string path = args[0], original = File.ReadAllText(path);
        Check(!new Document("[layout]\n\"smart_gaps\" = true").CanEdit &&
            !new Document("layout.smart_gaps = true").CanEdit &&
            !new Document("['layout']\nsmart_gaps = true").CanEdit &&
            new Document("[bindings]\n'Alt+T' = 'launch wt'").CanEdit, "guard unsupported TOML keys");
        var escaped = new Document("[input]\nbare_win_message = \"a\\\\b\\\"c\\u0021\"");
        Check(escaped.Get("input", "bare_win_message", "") == "a\\b\"c!", "decode escaped TOML strings");
        using (var f = new Settings(path))
        {
            var field = typeof(Settings).GetField("document", BindingFlags.Instance | BindingFlags.NonPublic);
            var doc = (Document)field.GetValue(f);
            for (int i = 0; i < 5; i++) f.Navigate(i);
            Check(doc.Text == original, "opening all five pages is read-only");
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
            f.Navigate(1);
            Find<NumericUpDown>(f, "border_width").Value = 3;
            f.Navigate(2);
            Find<NumericUpDown>(f, "workspace_switch_ms").Value = 177;
            f.Navigate(3);
            Find<CheckBox>(f, "mouse_follows_focus").Checked = true;
            Find<NumericUpDown>(f, "resize_step_percent").Value = 4;
            Check(doc.Get("appearance","border_width","") == "3" &&
                doc.Get("motion","workspace_switch_ms","") == "177" &&
                doc.Get("layout","mouse_follows_focus","") == "true" &&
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
