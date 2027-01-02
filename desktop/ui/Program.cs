using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Linq;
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
                                        form.EnsureOnScreen();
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
            @"(?m)^[ \t]*(?<field>[\w-]+|""(?:\\.|[^""\\\r\n])*""|'[^'\r\n]*')[ \t]*=[ \t]*(?<value>""(?:\\.|[^""\\\r\n])*""|'[^'\r\n]*'|[a-zA-Z0-9_+.-]+)[ \t]*(?:#[^\r\n]*)?\r?$");

        // Limit the form editor to sections we can safely locate and patch.
        // Quoted shortcuts under [bindings] and [modes.*] are unrelated.
        static readonly Regex FormSection = new Regex(@"^\[\s*(layout|gaps|appearance|input|switcher|motion|updates|app|scratchpad)\s*\]");
        // A style has a table of shortcuts, [niri.bindings]. Written in another way, they stay hidden from the forms.
        static readonly Regex StyleSection = new Regex(@"^\[\s*(hyprland|niri|tags)\s*\]");
        static readonly Regex SimpleKey = new Regex(@"^[\w-]+\s*=");
        static int UpdateBracketDepth(string line, int depth)
        {
            bool inBasic = false, inLiteral = false, escape = false;
            for (int i = 0; i < line.Length; i++)
            {
                char c = line[i];
                if (inBasic)
                {
                    if (escape) { escape = false; continue; }
                    if (c == '\\') escape = true;
                    else if (c == '"') inBasic = false;
                }
                else if (inLiteral)
                {
                    if (c == '\'') inLiteral = false;
                }
                else if (c == '#') break;
                else if (c == '"') inBasic = true;
                else if (c == '\'') inLiteral = true;
                else if (c == '[') depth++;
                else if (c == ']' && depth > 0) depth--;
            }
            return depth;
        }

        public bool CanEdit
        {
            get
            {
                if (Text.Contains("'''") || Text.Contains("\"\"\"")) return false;
                bool root = true, checkKeys = true, style = false;
                int bracketDepth = 0;
                foreach (string line in Text.Split('\n'))
                {
                    string s = line.TrimStart();
                    if (s.Length == 0 || s[0] == '#') continue;
                    if (bracketDepth > 0)
                    {
                        bracketDepth = UpdateBracketDepth(s, bracketDepth);
                        continue;
                    }
                    if (s[0] == '[')
                    {
                        root = false;
                        string header = s.Split('#')[0];
                        if (header.Contains("\"") || header.Contains("'")) return false;
                        checkKeys = FormSection.IsMatch(header);
                        style = StyleSection.IsMatch(header);
                    }
                    else if (style || checkKeys && !SimpleKey.IsMatch(s)) return false;
                    else if (checkKeys && Regex.IsMatch(s, @"^(window_easing|workspace_easing)\s*=\s*\[")) return false;
                    else if (root && Regex.IsMatch(s, @"^(imports|optional_imports|exec_once|layout|gaps|appearance|input|gestures|switcher|motion|updates|app|scratchpad|bar_compat|bindings|hyprland|niri|tags|tag_rules)\s*=")) return false;
                    else bracketDepth = UpdateBracketDepth(s, 0);
                }
                return bracketDepth == 0;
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

        IEnumerable<Match> Lines(string section)
        {
            Match head = Section(section);
            if (!head.Success) yield break;
            int start = head.Index + head.Length;
            Match next = Header.Match(Text, start);
            int end = next.Success ? next.Index : Text.Length;
            for (Match m = Scalar.Match(Text, start); m.Success && m.Index < end; m = m.NextMatch())
                yield return m;
        }

        /// The names in a list of shortcuts are keys, and one can write those in more than one way.
        Match Line(string section, string key)
        {
            bool keys = section.EndsWith("bindings");
            Func<string, string> same = name => keys ? Shortcuts.Same(name) : name;
            return Lines(section).FirstOrDefault(m => same(Plain(m.Groups["field"].Value)) == same(key));
        }

        Group Value(string section, string key)
        {
            Match line = Line(section, key);
            return line == null ? null : line.Groups["value"];
        }

        public string[] Names(string section)
        {
            return Lines(section).Select(m => Plain(m.Groups["field"].Value)).ToArray();
        }

        public void Remove(string section, string key)
        {
            Match line = Line(section, key);
            if (line == null) return;
            int end = line.Index + line.Length;
            if (end < Text.Length) end++;
            Text = Text.Remove(line.Index, end - line.Index);
        }

        static string Plain(string raw)
        {
            if (raw[0] == '\'') return raw.Substring(1, raw.Length - 2);
            if (raw[0] == '"')
                return Regex.Replace(raw.Substring(1, raw.Length - 2),
                    @"\\(?:u[0-9A-Fa-f]{4}|U[0-9A-Fa-f]{8}|.)", DecodeEscape);
            return raw;
        }

        public static string Quote(string s)
        {
            string escaped = s.Replace("\\", "\\\\").Replace("\"", "\\\"")
                .Replace("\r", "\\r").Replace("\n", "\\n").Replace("\t", "\\t");
            if (escaped.Contains("'''")) escaped = escaped.Replace("'", "\\u0027");
            return "\"" + escaped + "\"";
        }

        static string QuoteLiteralOrBasic(string s)
        {
            if (s.IndexOf('\'') < 0 && s.IndexOf('\r') < 0 && s.IndexOf('\n') < 0 && s.IndexOf('\t') < 0)
                return "'" + s + "'";
            return Quote(s);
        }

        static readonly Regex ArrayStart = new Regex(
            @"(?m)^[ \t]*(?<field>[\w-]+|""(?:\\.|[^""\\\r\n])*""|'[^'\r\n]*')[ \t]*=[ \t]*\[");

        // Locates a `key = [...]` value span (single-line or multi-line) within `section`,
        // matching both bare and quoted TOML keys while preserving original key spelling.
        bool FindArraySpan(string section, string key, out int valueStart, out int valueEnd)
        {
            valueStart = -1;
            valueEnd = -1;
            Match head = Section(section);
            if (!head.Success) return false;
            int secStart = head.Index + head.Length;
            Match next = Header.Match(Text, secStart);
            int secEnd = next.Success ? next.Index : Text.Length;
            Match matched = null;
            for (Match m = ArrayStart.Match(Text, secStart, secEnd - secStart); m.Success && m.Index < secEnd; m = m.NextMatch())
            {
                if (Plain(m.Groups["field"].Value) == key)
                {
                    matched = m;
                    break;
                }
            }
            if (matched == null) return false;
            int open = matched.Index + matched.Length - 1;
            char quote = '\0';
            bool escape = false;
            bool inComment = false;
            int depth = 0;
            for (int i = open; i < secEnd; i++)
            {
                char c = Text[i];
                if (inComment)
                {
                    if (c == '\n') inComment = false;
                    continue;
                }
                if (quote != '\0')
                {
                    if (quote == '"' && !escape && c == '\\') { escape = true; continue; }
                    if (!escape && c == quote) quote = '\0';
                    escape = false;
                    continue;
                }
                if (c == '#') { inComment = true; continue; }
                if (c == '\'' || c == '"') { quote = c; continue; }
                if (c == '[') depth++;
                else if (c == ']')
                {
                    depth--;
                    if (depth == 0)
                    {
                        valueStart = open;
                        valueEnd = i + 1;
                        return true;
                    }
                }
            }
            return false;
        }

        static readonly Regex ArrayItem = new Regex(@"""(?:\\.|[^""\\\r\n])*""|'[^'\r\n]*'");

        public string[] GetStringArray(string section, string key)
        {
            int start, end;
            if (!FindArraySpan(section, key, out start, out end)) return new string[0];
            string inner = Text.Substring(start + 1, end - start - 2);
            var list = new List<string>();
            int pos = 0;
            while (pos < inner.Length)
            {
                char c = inner[pos];
                if (c == '#')
                {
                    int nl = inner.IndexOf('\n', pos);
                    if (nl < 0) break;
                    pos = nl + 1;
                    continue;
                }
                if (c == '\'' || c == '"')
                {
                    Match item = ArrayItem.Match(inner, pos);
                    if (!item.Success || item.Index != pos) break;
                    list.Add(Plain(item.Value));
                    pos = item.Index + item.Length;
                    continue;
                }
                pos++;
            }
            return list.ToArray();
        }

        public string[] GetSizeArray(string section, string key)
        {
            int start, end;
            if (!FindArraySpan(section, key, out start, out end)) return new string[0];
            string inner = Text.Substring(start + 1, end - start - 2);
            var list = new List<string>();
            int pos = 0;
            while (pos < inner.Length)
            {
                char c = inner[pos];
                if (c == '#')
                {
                    int nl = inner.IndexOf('\n', pos);
                    if (nl < 0) break;
                    pos = nl + 1;
                    continue;
                }
                if (c == '\'' || c == '"')
                {
                    Match item = ArrayItem.Match(inner, pos);
                    if (!item.Success || item.Index != pos) break;
                    list.Add(Plain(item.Value));
                    pos = item.Index + item.Length;
                    continue;
                }
                if (c == ',' || char.IsWhiteSpace(c)) { pos++; continue; }
                int next = pos;
                while (next < inner.Length && inner[next] != ',' && inner[next] != '#' && !char.IsWhiteSpace(inner[next])) next++;
                list.Add(inner.Substring(pos, next - pos));
                pos = next;
            }
            return list.ToArray();
        }

        public void RemoveArray(string section, string key)
        {
            int start, end;
            if (!FindArraySpan(section, key, out start, out end)) return;
            int lineStart = Text.LastIndexOf('\n', start);
            lineStart = lineStart < 0 ? 0 : lineStart + 1;
            int lineEnd = end;
            while (lineEnd < Text.Length && (Text[lineEnd] == ' ' || Text[lineEnd] == '\t' || Text[lineEnd] == '\r')) lineEnd++;
            if (lineEnd < Text.Length && Text[lineEnd] == '#')
            {
                int nl = Text.IndexOf('\n', lineEnd);
                lineEnd = nl < 0 ? Text.Length : nl;
            }
            if (lineEnd < Text.Length && Text[lineEnd] == '\n') lineEnd++;
            Text = Text.Remove(lineStart, lineEnd - lineStart);
        }

        public void SetInlineStringArray(string section, string key, IList<string> values)
        {
            if (!CanEdit) throw new InvalidOperationException("Use the TOML editor for this configuration.");
            var parts = new List<string>();
            if (values != null)
            {
                for (int i = 0; i < values.Count; i++)
                    parts.Add(QuoteLiteralOrBasic(values[i]));
            }
            string raw = "[" + string.Join(", ", parts.ToArray()) + "]";
            int start, end;
            if (FindArraySpan(section, key, out start, out end))
            {
                Text = Text.Remove(start, end - start).Insert(start, raw);
                return;
            }
            Set(section, key, raw);
        }

        public void SetStringArray(string section, string key, IList<string> values)
        {
            if (!CanEdit) throw new InvalidOperationException("Use the TOML editor for this configuration.");
            string nl = Text.Contains("\r\n") ? "\r\n" : "\n";
            string raw;
            if (values == null || values.Count == 0) raw = "[]";
            else if (values.Count == 1) raw = "[" + QuoteLiteralOrBasic(values[0]) + "]";
            else
            {
                var sb = new StringBuilder();
                sb.Append("[").Append(nl);
                for (int i = 0; i < values.Count; i++)
                    sb.Append("    ").Append(QuoteLiteralOrBasic(values[i])).Append(",").Append(nl);
                sb.Append("]");
                raw = sb.ToString();
            }
            int start, end;
            if (FindArraySpan(section, key, out start, out end))
            {
                Text = Text.Remove(start, end - start).Insert(start, raw);
                return;
            }
            Set(section, key, raw);
        }

        public string Get(string section, string key, string fallback)
        {
            var value = Value(section, key);
            if (value == null) return fallback;
            string raw = value.Value;
            return raw[0] == '\'' || raw[0] == '"' ? Plain(raw) : raw.Replace("_", "");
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
            string assignment = (SimpleKey.IsMatch(key + "=") ? key : Quote(key)) + " = " + raw;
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

        public static async Task<string> ReloadApp()
        {
            string trayPath = Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "MotionWMTray.exe");
            if (!File.Exists(trayPath))
                throw new FileNotFoundException("Missing " + trayPath);
            var info = new ProcessStartInfo(trayPath, "--reload")
            {
                UseShellExecute = false,
                CreateNoWindow = true
            };
            using (var p = Process.Start(info))
            {
                await Task.Run(() => p.WaitForExit());
                if (p.ExitCode == 0) return null;
                if (p.ExitCode == 2)
                    throw new UnauthorizedAccessException("MotionWM is running as administrator. Use Reload app from the tray icon.");
                if (p.ExitCode == 4)
                    throw new OperationCanceledException("Administrator elevation was cancelled.");
                throw new InvalidOperationException("MotionWMTray.exe exited with code " + p.ExitCode + ".");
            }
        }

        public static async Task<string> Validate(string path, string oldText, string newText, bool save)
        {
            byte[] bytes = new UTF8Encoding(false, true).GetBytes(newText);
            string temp = path + "." + Guid.NewGuid().ToString("N") + ".tmp";
            try
            {
                File.WriteAllBytes(temp, bytes);
                string result = await Engine("config-check \"" + temp + "\" --root \"" + path + "\"");
                if (!save) return result;
            }
            finally { if (File.Exists(temp)) File.Delete(temp); }
            return await Save(path, oldText, bytes, Engine);
        }
    }
}
