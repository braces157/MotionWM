using System;
using System.ComponentModel;
using System.Diagnostics;
using System.IO;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Text;
using Microsoft.Win32;

namespace MotionWM.Desktop
{
    static class Startup
    {
        const int ErrFileNotFound = unchecked((int)0x80070002);
        const int ErrPathNotFound = unchecked((int)0x80070003);
        const int ErrAccessDenied = unchecked((int)0x80070005);
        const int ErrorCancelled = 1223;

        enum StartupTaskState { Missing, Disabled, Enabled }

        const string StartupApprovedSubKey = @"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\StartupFolder";
        const string StartupLinkName = "MotionWM.lnk";

        static readonly string StartMenuLink = Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.Programs), StartupLinkName);
        static readonly string StartupLink = Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.Startup,
                Environment.SpecialFolderOption.DoNotVerify), StartupLinkName);

        public static string AppVersion()
        {
            Version asm = Assembly.GetExecutingAssembly().GetName().Version;
            string formatted = FormatVersion(asm);
            if (formatted != null) return formatted;
            try
            {
                string trayPath = Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "MotionWMTray.exe");
                if (File.Exists(trayPath))
                {
                    string fileVer = FileVersionInfo.GetVersionInfo(trayPath).FileVersion;
                    Version parsed;
                    if (!String.IsNullOrEmpty(fileVer) && Version.TryParse(fileVer, out parsed))
                    {
                        formatted = FormatVersion(parsed);
                        if (formatted != null) return formatted;
                    }
                }
            }
            catch (Exception) { }
            return "dev";
        }

        internal static string FormatVersion(Version version)
        {
            if (version == null) return null;
            int build = version.Build < 0 ? 0 : version.Build;
            if (version.Major == 0 && version.Minor == 0 && build == 0) return null;
            return "v" + version.Major + "." + version.Minor + "." + build;
        }

        public static bool IsElevated()
        {
            try
            {
                using (WindowsIdentity identity = WindowsIdentity.GetCurrent())
                {
                    if (identity == null) return false;
                    return new WindowsPrincipal(identity).IsInRole(WindowsBuiltInRole.Administrator);
                }
            }
            catch (Exception)
            {
                return false;
            }
        }

        public static bool IsInstalledCopy()
        {
            try
            {
                return File.Exists(Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "unins000.exe"));
            }
            catch (Exception)
            {
                return false;
            }
        }

        public static bool IsStartupEnabled()
        {
            try
            {
                if (File.Exists(StartupLink) && IsStartupLinkApproved()) return true;
                return QueryStartupTaskState() == StartupTaskState.Enabled;
            }
            catch (Exception)
            {
                return false;
            }
        }

        internal static bool IsStartupApprovedEnabled(byte[] value)
        {
            if (value == null || value.Length == 0) return true;
            return (value[0] & 1) == 0;
        }

        static bool IsStartupLinkApproved()
        {
            try
            {
                using (RegistryKey key = Registry.CurrentUser.OpenSubKey(StartupApprovedSubKey, false))
                {
                    if (key == null) return true;
                    return IsStartupApprovedEnabled(key.GetValue(StartupLinkName) as byte[]);
                }
            }
            catch (Exception)
            {
                return true;
            }
        }

        static void ClearStartupLinkDisabledMark()
        {
            try
            {
                using (RegistryKey key = Registry.CurrentUser.OpenSubKey(StartupApprovedSubKey, true))
                {
                    if (key == null) return;
                    byte[] existing = key.GetValue(StartupLinkName) as byte[];
                    if (existing != null && !IsStartupApprovedEnabled(existing))
                        key.DeleteValue(StartupLinkName, false);
                }
            }
            catch (Exception) { }
        }

        public static void SetStartupEnabled(bool enable, bool wantAdmin)
        {
            bool linkExists = File.Exists(StartupLink);
            StartupTaskState taskState = QueryStartupTaskState();
            if (!enable)
            {
                if (taskState == StartupTaskState.Enabled)
                    SetStartupTaskEnabled(false);
                if (linkExists)
                    File.Delete(StartupLink);
                return;
            }

            string baseDir = AppDomain.CurrentDomain.BaseDirectory;
            string trayPath = Path.Combine(baseDir, "MotionWMTray.exe");
            if (!File.Exists(trayPath))
                throw new FileNotFoundException("Missing " + trayPath);

            if (wantAdmin)
            {
                InstallElevatedStartupTask(trayPath, baseDir);
                if (linkExists)
                    File.Delete(StartupLink);
            }
            else
            {
                bool createdLink = !linkExists;
                if (createdLink)
                    EnsureStartupLink(trayPath, baseDir);
                try
                {
                    if (taskState == StartupTaskState.Enabled)
                        SetStartupTaskEnabled(false);
                    ClearStartupLinkDisabledMark();
                }
                catch
                {
                    if (createdLink)
                    {
                        try { if (File.Exists(StartupLink)) File.Delete(StartupLink); }
                        catch (Exception) { }
                    }
                    throw;
                }
            }
        }

        public static bool ReadAlwaysRunAsAdmin(string configPath)
        {
            if (String.IsNullOrEmpty(configPath)) return false;
            bool result = false;
            bool topLevel = true;
            bool inApp = false;
            char multilineQuote = '\0';
            try
            {
                if (!File.Exists(configPath)) return false;
                foreach (string rawLine in File.ReadLines(configPath))
                {
                    string line = StripLineAndTrackMultiline(rawLine, ref multilineQuote).Trim();
                    if (line.Length == 0) continue;
                    if (line[0] == '[')
                    {
                        topLevel = false;
                        int close = line.IndexOf(']');
                        if (close != line.Length - 1)
                        {
                            inApp = false;
                            continue;
                        }
                        string inner = Unquote(line.Substring(1, close - 1).Trim());
                        inApp = String.Equals(inner, "app", StringComparison.OrdinalIgnoreCase);
                        continue;
                    }
                    int equals = FindUnquoted(line, '=');
                    if (equals < 0) continue;
                    string rawKey = line.Substring(0, equals).Trim();
                    string value = line.Substring(equals + 1).Trim();
                    if (inApp)
                    {
                        string key = Unquote(rawKey);
                        if (String.Equals(key, "always_run_as_admin", StringComparison.OrdinalIgnoreCase))
                            TryParseTomlBool(value, ref result);
                    }
                    else if (topLevel)
                    {
                        int dot = FindUnquoted(rawKey, '.');
                        if (dot >= 0)
                        {
                            string prefix = Unquote(rawKey.Substring(0, dot).Trim());
                            string suffix = Unquote(rawKey.Substring(dot + 1).Trim());
                            if (String.Equals(prefix, "app", StringComparison.OrdinalIgnoreCase) &&
                                String.Equals(suffix, "always_run_as_admin", StringComparison.OrdinalIgnoreCase))
                                TryParseTomlBool(value, ref result);
                        }
                        else if (String.Equals(Unquote(rawKey), "app", StringComparison.OrdinalIgnoreCase) &&
                            value.Length >= 2 && value[0] == '{' && value[value.Length - 1] == '}')
                        {
                            ParseAppInlineTable(value.Substring(1, value.Length - 2), ref result);
                        }
                    }
                }
            }
            catch (Exception)
            {
                return false;
            }
            return result;
        }

        static void TryParseTomlBool(string value, ref bool result)
        {
            if (String.Equals(value, "false", StringComparison.OrdinalIgnoreCase)) result = false;
            else if (String.Equals(value, "true", StringComparison.OrdinalIgnoreCase)) result = true;
        }

        static void ParseAppInlineTable(string body, ref bool result)
        {
            int start = 0;
            char quote = '\0';
            int depth = 0;
            for (int i = 0; i <= body.Length; ++i)
            {
                bool atEnd = i == body.Length;
                char c = atEnd ? ',' : body[i];
                if (!atEnd)
                {
                    if (quote == '\0')
                    {
                        if (c == '"' || c == '\'') quote = c;
                        else if (c == '{' || c == '[') ++depth;
                        else if ((c == '}' || c == ']') && depth > 0) --depth;
                    }
                    else if (quote == '"')
                    {
                        if (c == '\\') { ++i; continue; }
                        if (c == '"') quote = '\0';
                    }
                    else
                    {
                        if (c == '\'') quote = '\0';
                    }
                }
                if (atEnd || (c == ',' && quote == '\0' && depth == 0))
                {
                    string entry = body.Substring(start, i - start).Trim();
                    start = i + 1;
                    if (entry.Length == 0) continue;
                    int eq = FindUnquoted(entry, '=');
                    if (eq < 0) continue;
                    string key = Unquote(entry.Substring(0, eq).Trim());
                    if (String.Equals(key, "always_run_as_admin", StringComparison.OrdinalIgnoreCase))
                        TryParseTomlBool(entry.Substring(eq + 1).Trim(), ref result);
                }
            }
        }

        static string StripLineAndTrackMultiline(string line, ref char multilineQuote)
        {
            if (String.IsNullOrEmpty(line)) return "";
            var sb = new StringBuilder(line.Length);
            char quote = '\0';
            int i = 0;
            while (i < line.Length)
            {
                if (multilineQuote != '\0')
                {
                    if (multilineQuote == '"' && line[i] == '\\')
                    {
                        i += 2;
                        continue;
                    }
                    if (line[i] == multilineQuote)
                    {
                        int run = 0;
                        while (i + run < line.Length && line[i + run] == multilineQuote) ++run;
                        if (run >= 3)
                        {
                            i += run <= 5 ? run : 3;
                            multilineQuote = '\0';
                            continue;
                        }
                        i += run;
                        continue;
                    }
                    ++i;
                    continue;
                }
                char c = line[i];
                if (quote == '\0')
                {
                    if (c == '#') break;
                    if ((c == '"' || c == '\'') && i + 2 < line.Length && line[i + 1] == c && line[i + 2] == c)
                    {
                        multilineQuote = c;
                        i += 3;
                        continue;
                    }
                    if (c == '"' || c == '\'') quote = c;
                    sb.Append(c);
                    ++i;
                }
                else if (quote == '"')
                {
                    sb.Append(c);
                    if (c == '\\' && i + 1 < line.Length)
                    {
                        sb.Append(line[i + 1]);
                        i += 2;
                        continue;
                    }
                    if (c == '"') quote = '\0';
                    ++i;
                }
                else
                {
                    sb.Append(c);
                    if (c == '\'') quote = '\0';
                    ++i;
                }
            }
            return sb.ToString();
        }

        static int FindUnquoted(string line, char target)
        {
            char quote = '\0';
            for (int i = 0; i < line.Length; ++i)
            {
                char c = line[i];
                if (quote == '\0')
                {
                    if (c == target) return i;
                    if (c == '"' || c == '\'') quote = c;
                }
                else if (quote == '"')
                {
                    if (c == '\\') { ++i; continue; }
                    if (c == '"') quote = '\0';
                }
                else
                {
                    if (c == '\'') quote = '\0';
                }
            }
            return -1;
        }

        static string Unquote(string text)
        {
            if (text.Length >= 2)
            {
                char first = text[0];
                char last = text[text.Length - 1];
                if (first == '\'' && last == '\'')
                    return text.Substring(1, text.Length - 2);
                if (first == '"' && last == '"')
                    return DecodeBasicString(text.Substring(1, text.Length - 2));
            }
            return text;
        }

        static string DecodeBasicString(string inner)
        {
            if (inner.IndexOf('\\') < 0) return inner;
            var sb = new StringBuilder(inner.Length);
            for (int i = 0; i < inner.Length; ++i)
            {
                char c = inner[i];
                if (c != '\\' || i + 1 >= inner.Length)
                {
                    sb.Append(c);
                    continue;
                }
                char esc = inner[++i];
                switch (esc)
                {
                    case 'b': sb.Append('\b'); break;
                    case 't': sb.Append('\t'); break;
                    case 'n': sb.Append('\n'); break;
                    case 'f': sb.Append('\f'); break;
                    case 'r': sb.Append('\r'); break;
                    case '"': sb.Append('"'); break;
                    case '\\': sb.Append('\\'); break;
                    case 'u':
                    case 'U':
                        int digits = esc == 'u' ? 4 : 8;
                        int codePoint;
                        if (i + digits < inner.Length && TryParseHexCodePoint(inner, i + 1, digits, out codePoint))
                        {
                            sb.Append(Char.ConvertFromUtf32(codePoint));
                            i += digits;
                        }
                        else
                        {
                            sb.Append('\\').Append(esc);
                        }
                        break;
                    default:
                        sb.Append('\\').Append(esc);
                        break;
                }
            }
            return sb.ToString();
        }

        static bool TryParseHexCodePoint(string text, int start, int length, out int value)
        {
            value = 0;
            for (int i = 0; i < length; ++i)
            {
                char c = text[start + i];
                int digit;
                if (c >= '0' && c <= '9') digit = c - '0';
                else if (c >= 'a' && c <= 'f') digit = c - 'a' + 10;
                else if (c >= 'A' && c <= 'F') digit = c - 'A' + 10;
                else return false;
                value = (value << 4) | digit;
            }
            return value >= 0 && value <= 0x10FFFF && (value < 0xD800 || value > 0xDFFF);
        }

        static string CurrentUserSid()
        {
            using (var identity = WindowsIdentity.GetCurrent())
                return identity != null && identity.User != null ? identity.User.Value : "";
        }

        static string StartupTaskName()
        {
            return "MotionWM - " + CurrentUserSid();
        }

        static bool HasHResult(Exception ex, int hresult)
        {
            while (ex != null)
            {
                if (hresult == ErrFileNotFound && ex is FileNotFoundException) return true;
                if (hresult == ErrPathNotFound && ex is DirectoryNotFoundException) return true;
                if (hresult == ErrAccessDenied && ex is UnauthorizedAccessException) return true;
                if (Marshal.GetHRForException(ex) == hresult) return true;
                var com = ex as COMException;
                if (com != null && com.ErrorCode == hresult) return true;
                ex = ex.InnerException;
            }
            return false;
        }

        static string UnwrapMessage(Exception ex)
        {
            while (ex is TargetInvocationException && ex.InnerException != null)
                ex = ex.InnerException;
            return ex.Message;
        }

        static void ReleaseComObject(object obj)
        {
            if (obj != null && Marshal.IsComObject(obj))
                Marshal.FinalReleaseComObject(obj);
        }

        static StartupTaskState QueryStartupTaskState()
        {
            object service = null, folder = null, task = null;
            try
            {
                var type = Type.GetTypeFromProgID("Schedule.Service");
                if (type == null) return StartupTaskState.Missing;
                service = Activator.CreateInstance(type);
                type.InvokeMember("Connect", BindingFlags.InvokeMethod, null, service, null);
                folder = type.InvokeMember("GetFolder", BindingFlags.InvokeMethod, null, service, new object[] { "\\" });
                task = folder.GetType().InvokeMember("GetTask", BindingFlags.InvokeMethod, null, folder, new object[] { StartupTaskName() });
                var enabled = task.GetType().InvokeMember("Enabled", BindingFlags.GetProperty, null, task, null);
                return Convert.ToBoolean(enabled) ? StartupTaskState.Enabled : StartupTaskState.Disabled;
            }
            catch (Exception ex)
            {
                if (HasHResult(ex, ErrFileNotFound) || HasHResult(ex, ErrPathNotFound))
                    return StartupTaskState.Missing;
                throw new InvalidOperationException("Could not inspect startup task: " + UnwrapMessage(ex), ex);
            }
            finally
            {
                ReleaseComObject(task);
                ReleaseComObject(folder);
                ReleaseComObject(service);
            }
        }

        static void SetStartupTaskEnabled(bool enabled)
        {
            object service = null, folder = null, task = null;
            try
            {
                var type = Type.GetTypeFromProgID("Schedule.Service");
                if (type == null)
                    throw new InvalidOperationException("Task Scheduler is unavailable.");
                service = Activator.CreateInstance(type);
                type.InvokeMember("Connect", BindingFlags.InvokeMethod, null, service, null);
                folder = type.InvokeMember("GetFolder", BindingFlags.InvokeMethod, null, service, new object[] { "\\" });
                task = folder.GetType().InvokeMember("GetTask", BindingFlags.InvokeMethod, null, folder, new object[] { StartupTaskName() });
                task.GetType().InvokeMember("Enabled", BindingFlags.SetProperty, null, task, new object[] { enabled });
            }
            catch (Exception ex)
            {
                if (HasHResult(ex, ErrAccessDenied))
                {
                    RunElevatedSchtasksChange(enabled);
                    return;
                }
                throw new InvalidOperationException("Could not update startup task: " + UnwrapMessage(ex), ex);
            }
            finally
            {
                ReleaseComObject(task);
                ReleaseComObject(folder);
                ReleaseComObject(service);
            }
        }

        static void RunElevatedSchtasksChange(bool enabled)
        {
            string mode = enabled ? "/ENABLE" : "/DISABLE";
            var info = new ProcessStartInfo(
                Path.Combine(Environment.SystemDirectory, "schtasks.exe"),
                "/Change /TN \"\\" + StartupTaskName() + "\" " + mode)
            {
                UseShellExecute = true,
                Verb = "runas",
                WindowStyle = ProcessWindowStyle.Hidden
            };
            try
            {
                using (var process = Process.Start(info))
                {
                    if (process == null)
                        throw new InvalidOperationException("Could not start elevated schtasks.exe.");
                    process.WaitForExit();
                    if (process.ExitCode != 0)
                        throw new InvalidOperationException("schtasks.exe exited with code " + process.ExitCode + ".");
                }
            }
            catch (Win32Exception ex)
            {
                if (ex.NativeErrorCode == ErrorCancelled)
                    throw new OperationCanceledException("Administrator elevation was cancelled.");
                throw;
            }
        }

        static void InstallElevatedStartupTask(string trayPath, string workingDir)
        {
            string sid = CurrentUserSid();
            string args = "--install-startup-task";
            if (!String.IsNullOrEmpty(sid))
                args += " --expected-sid " + sid;
            bool elevated = IsElevated();
            var info = new ProcessStartInfo(trayPath, args)
            {
                WorkingDirectory = workingDir,
                UseShellExecute = !elevated,
                CreateNoWindow = elevated,
                WindowStyle = ProcessWindowStyle.Hidden
            };
            if (!elevated)
                info.Verb = "runas";
            try
            {
                using (var process = Process.Start(info))
                {
                    if (process == null)
                        throw new InvalidOperationException("Could not start MotionWMTray.exe.");
                    process.WaitForExit();
                    if (process.ExitCode != 0)
                        throw new InvalidOperationException("Could not register the elevated startup task (exit code " + process.ExitCode + ").");
                }
            }
            catch (Win32Exception ex)
            {
                if (ex.NativeErrorCode == ErrorCancelled)
                    throw new OperationCanceledException("Administrator elevation was cancelled.");
                throw;
            }
        }

        static void EnsureStartupLink(string trayPath, string workingDir)
        {
            Directory.CreateDirectory(Path.GetDirectoryName(StartupLink));
            if (File.Exists(StartMenuLink))
            {
                File.Copy(StartMenuLink, StartupLink, true);
                return;
            }
            const BindingFlags Call = BindingFlags.InvokeMethod, Set = BindingFlags.SetProperty;
            object shell = null, link = null;
            try
            {
                shell = Activator.CreateInstance(Type.GetTypeFromProgID("WScript.Shell"));
                link = shell.GetType().InvokeMember("CreateShortcut", Call, null, shell, new object[] { StartupLink });
                Type type = link.GetType();
                type.InvokeMember("TargetPath", Set, null, link, new object[] { trayPath });
                type.InvokeMember("WorkingDirectory", Set, null, link, new object[] { workingDir });
                type.InvokeMember("Save", Call, null, link, null);
            }
            finally
            {
                ReleaseComObject(link);
                ReleaseComObject(shell);
            }
        }
    }
}
