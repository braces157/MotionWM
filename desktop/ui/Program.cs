using System;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;
using System.Threading.Tasks;
using System.Windows.Forms;

namespace MotionWM.Desktop
{
    static class Program
    {
        [DllImport("user32.dll")] static extern bool SetProcessDpiAwarenessContext(IntPtr mode);

        [STAThread]
        static void Main(string[] args)
        {
            // Bar geometry comes from DWM in physical pixels. The framework settings
            // form uses system DPI so Windows can scale it between unlike displays.
            SetProcessDpiAwarenessContext(new IntPtr(Array.IndexOf(args, "--bars") >= 0 ? -4 : -2));
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);
            bool bars = false;
            string path = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData),
                @"MotionWM\config.toml");
            for (int i = 0; i < args.Length; ++i)
            {
                if (args[i] == "--bars") bars = true;
                else if (args[i] == "--config" && i + 1 < args.Length) path = args[++i];
                else return;
            }

            bool first;
            using (var mutex = new Mutex(true, bars ? @"Local\MotionWM_StackBars" : @"Local\MotionWM_Settings", out first))
            {
                if (bars)
                {
                    if (first) using (var context = new Bars(path)) Application.Run(context);
                    return;
                }
                using (var show = new EventWaitHandle(false, EventResetMode.AutoReset, @"Local\MotionWM_ShowSettings"))
                {
                    if (!first) { show.Set(); return; }
                    try
                    {
                        using (var form = new Settings(Path.GetFullPath(path)))
                        {
                            var handle = form.Handle;
                            var wait = ThreadPool.RegisterWaitForSingleObject(show, delegate
                            {
                                try
                                {
                                    form.BeginInvoke((Action)delegate
                                    {
                                        if (form.WindowState == FormWindowState.Minimized)
                                            form.WindowState = FormWindowState.Normal;
                                        form.Activate();
                                    });
                                }
                                catch (InvalidOperationException) { /* Closing during another launch. */ }
                            }, null, Timeout.Infinite, false);
                            try { Application.Run(form); }
                            finally { wait.Unregister(null); }
                        }
                    }
                    catch (Exception ex) { MessageBox.Show(ex.Message, "MotionWM settings", MessageBoxButtons.OK, MessageBoxIcon.Error); }
                }
            }
        }
    }

    // Only replace the scalar selected by a control. Rules, array tables, spacing and
    // inline comments stay intact. The installed engine owns full TOML validation.
    sealed class Document
    {
        public string Text;
        public Document(string text) { Text = text; }
        static readonly Regex Header = new Regex(@"(?m)^[ \t]*\[{1,2}[^\r\n]+");
        static readonly Regex Scalar = new Regex(
            @"(?m)^[ \t]*(?<field>[\w-]+)[ \t]*=[ \t]*(?<value>""(?:\\.|[^""\\\r\n])*""|'[^'\r\n]*'|[a-zA-Z0-9_+.-]+)[ \t]*(?:#[^\r\n]*)?\r?$");

        public bool CanEdit { get { return !Text.Contains("'''") && !Text.Contains("\"\"\""); } }

        Match Section(string name)
        {
            return Regex.Match(Text, @"(?m)^[ \t]*\[[ \t]*" + Regex.Escape(name) + @"[ \t]*\][ \t]*(?:#[^\r\n]*)?\r?$");
        }

        Group Value(string section, string key)
        {
            Match head = Section(section);
            if (!head.Success) return null;
            int start = head.Index + head.Length;
            Match next = Header.Match(Text, start);
            int end = next.Success ? next.Index : Text.Length;
            for (Match m = Scalar.Match(Text, start); m.Success && m.Index < end; m = m.NextMatch())
                if (m.Groups["field"].Value == key) return m.Groups["value"];
            return null;
        }

        public string Get(string section, string key, string fallback)
        {
            var value = Value(section, key);
            if (value == null) return fallback;
            string raw = value.Value;
            if (raw[0] == '"' || raw[0] == '\'') return raw.Substring(1, raw.Length - 2);
            return raw.Replace("_", "");
        }

        public void Set(string section, string key, string raw)
        {
            if (!CanEdit) throw new InvalidOperationException("Use the TOML editor for files with multiline strings.");
            var value = Value(section, key);
            if (value != null)
            {
                Text = Text.Remove(value.Index, value.Length).Insert(value.Index, raw);
                return;
            }
            string nl = Text.Contains("\r\n") ? "\r\n" : "\n";
            string assignment = key + " = " + raw;
            Match head = Section(section);
            if (!head.Success)
                Text += (Text.Length > 0 ? nl : "") + "[" + section + "]" + nl + assignment + nl;
            else
            {
                int end = head.Index + head.Length;
                if (Text[end - 1] == '\r') end--;
                Text = Text.Insert(end, nl + assignment);
            }
        }
    }

    static class ConfigStore
    {
        public static string Read(string path)
        {
            return File.ReadAllText(path, new UTF8Encoding(false, true));
        }

        static async Task<string> Engine(string args)
        {
            var info = new ProcessStartInfo(Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "motionwm.exe"), args) {
                UseShellExecute = false, CreateNoWindow = true,
                RedirectStandardOutput = true, RedirectStandardError = true,
                StandardOutputEncoding = Encoding.UTF8, StandardErrorEncoding = Encoding.UTF8
            };
            using (var p = Process.Start(info))
            {
                var output = p.StandardOutput.ReadToEndAsync();
                var errors = p.StandardError.ReadToEndAsync();
                if (!await Task.Run(() => p.WaitForExit(10000)))
                {
                    p.Kill();
                    throw new TimeoutException("The engine did not respond within 10 seconds.");
                }
                string message = ((await errors) + (await output)).Trim();
                if (p.ExitCode != 0) throw new InvalidDataException(message);
                return message;
            }
        }

        public static async Task<string> Validate(string path, string oldText, string newText, bool save)
        {
            string temp = path + "." + Guid.NewGuid().ToString("N") + ".tmp";
            try
            {
                File.WriteAllText(temp, newText, new UTF8Encoding(false));
                string result = await Engine("config-check \"" + temp + "\"");
                if (!save) return result;
                if (Read(path) != oldText)
                    throw new IOException("This configuration changed on disk. Reload it before saving.");
                File.Replace(temp, path, path + ".bak");
            }
            finally { if (File.Exists(temp)) File.Delete(temp); }

            try { await Engine("reload"); return null; }
            catch (Exception ex) { return ex.Message; }
        }
    }
}
