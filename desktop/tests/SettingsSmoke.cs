using System;
using System.IO;
using System.Reflection;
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
            string temp = path + ".race.tmp";
            File.WriteAllText(temp, original);
            File.WriteAllText(path, "concurrent");
            conflict = false;
            try { ConfigStore.ReplaceChecked(temp, path, original); }
            catch (IOException) { conflict = true; }
            Check(conflict && File.ReadAllText(temp + ".bak") == "concurrent", "preserve and report late edits");
            File.Delete(temp + ".bak");
        }
    }
}
