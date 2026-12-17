using System;
using System.Diagnostics;
using System.IO;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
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
            string endpoint = null;
            string path = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData),
                @"MotionWM\config.toml");
            for (int i = 0; i < args.Length; ++i)
            {
                if (args[i] == "--bars") bars = true;
                else if (args[i] == "--endpoint" && i + 1 < args.Length) endpoint = args[++i];
                else if (args[i] == "--config" && i + 1 < args.Length) path = args[++i];
                else return;
            }

            bool first;
            using (var mutex = new Mutex(true, bars ? @"Local\MotionWM_StackBars" + Environment.GetEnvironmentVariable("MOTIONWM_BAR_PID") : @"Local\MotionWM_Settings", out first))
            {
                if (bars)
                {
                    if (first) using (var context = new Bars(path, endpoint)) Application.Run(context);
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

        // Limit the form editor to sections we can safely locate and patch.
        // Quoted shortcuts under [bindings] and [modes.*] are unrelated.
        static readonly Regex FormSection = new Regex(@"^\[\s*(layout|gaps|appearance|input|motion)\s*\]");
        static readonly Regex SimpleKey = new Regex(@"^[\w-]+\s*=");
        public bool CanEdit
        {
            get
            {
                if (Text.Contains("'''") || Text.Contains("\"\"\"")) return false;
                bool checkKeys = true;
                foreach (string line in Text.Split('\n'))
                {
                    string s = line.TrimStart();
                    if (s.Length == 0 || s[0] == '#') continue;
                    if (s[0] == '[')
                    {
                        string header = s.Split('#')[0];
                        if (header.Contains("\"") || header.Contains("'")) return false;
                        checkKeys = FormSection.IsMatch(header);
                    }
                    else if (checkKeys && !SimpleKey.IsMatch(s)) return false;
                    else if (checkKeys && Regex.IsMatch(s, @"^(layout|gaps|appearance|input|motion)\s*=")) return false;
                }
                return true;
            }
        }

        static string DecodeEscape(Match match)
        {
            string code = match.Value.Substring(1);
            if (code.Length > 1)
                return Char.ConvertFromUtf32(Convert.ToInt32(code.Substring(1), 16));
            int index = "btnfr".IndexOf(code[0]);
            return index < 0 ? code : "\b\t\n\f\r"[index].ToString();
        }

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
            if (raw[0] == '\'') return raw.Substring(1, raw.Length - 2);
            if (raw[0] == '"')
                return Regex.Replace(raw.Substring(1, raw.Length - 2),
                    @"\\(?:u[0-9A-Fa-f]{4}|U[0-9A-Fa-f]{8}|.)", DecodeEscape);
            return raw.Replace("_", "");
        }

        public void Set(string section, string key, string raw)
        {
            if (!CanEdit) throw new InvalidOperationException("Use the TOML editor for this configuration.");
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

        static void WriteBytes(FileStream file, byte[] bytes)
        {
            file.Position = 0;
            file.Write(bytes, 0, bytes.Length);
            file.SetLength(bytes.Length);
            file.Flush(true);
        }

        static void Backup(string path, byte[] original)
        {
            string temp = path + "." + Guid.NewGuid().ToString("N") + ".tmp";
            try
            {
                using (var file = new FileStream(temp, FileMode.CreateNew, FileAccess.Write, FileShare.None))
                    WriteBytes(file, original);
                if (File.Exists(path)) File.Replace(temp, path, null);
                else File.Move(temp, path);
            }
            finally { if (File.Exists(temp)) File.Delete(temp); }
        }

        internal static async Task<string> Save(string path, string oldText, byte[] bytes, Func<string, Task<string>> reload)
        {
            path = Path.GetFullPath(path);
            string digest;
            using (var sha = SHA256.Create())
                digest = BitConverter.ToString(sha.ComputeHash(bytes)).Replace("-", "").ToLowerInvariant();

            // Keep the same handle from comparison through acknowledgement. The
            // engine can read the revision, but writers and renames must wait.
            using (var file = new FileStream(path, FileMode.Open, FileAccess.ReadWrite, FileShare.Read))
            {
                byte[] original;
                using (var snapshot = new MemoryStream())
                {
                    file.CopyTo(snapshot);
                    original = snapshot.ToArray();
                    snapshot.Position = 0;
                    using (var reader = new StreamReader(snapshot, new UTF8Encoding(false, true)))
                        if (reader.ReadToEnd() != oldText)
                            throw new IOException("This configuration changed on disk. Reload it before saving.");
                }
                Backup(path + ".bak", original);
                // Block shared readers from seeing a partially written revision.
                file.Lock(0, Int64.MaxValue);
                try
                {
                    WriteBytes(file, bytes);
                }
                catch (IOException)
                {
                    try { WriteBytes(file, original); }
                    catch (IOException ex)
                    {
                        throw new IOException("Unable to restore the configuration. Recover it from " + path + ".bak", ex);
                    }
                    throw;
                }
                finally { file.Unlock(0, Int64.MaxValue); }

                try { await reload("reload --expect \"" + path + "\" " + digest); return null; }
                catch (Exception ex) { return ex.Message; }
            }
        }

        public static async Task<string> Validate(string path, string oldText, string newText, bool save)
        {
            byte[] bytes = new UTF8Encoding(false, true).GetBytes(newText);
            string temp = path + "." + Guid.NewGuid().ToString("N") + ".tmp";
            try
            {
                File.WriteAllBytes(temp, bytes);
                string result = await Engine("config-check \"" + temp + "\"");
                if (!save) return result;
            }
            finally { if (File.Exists(temp)) File.Delete(temp); }
            return await Save(path, oldText, bytes, Engine);
        }
    }
}
