using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Security.Principal;
using System.Text;
using System.Threading;

enum LaunchStatus { Started, Cancelled, Failed }

sealed class LaunchResult
{
    public LaunchStatus Status { get; set; }
    public string ErrorMessage { get; set; }
}

sealed class TrayLaunchOptions
{
    public bool Exit { get; set; }
    public bool Reload { get; set; }
    public int WaitPid { get; set; }
    public bool ElevatedRelaunch { get; set; }
    public bool SyncStartup { get; set; }
    public bool InstallStartupTask { get; set; }
    public string ExpectedSid { get; set; }
    public string HandoffEvent { get; set; }
}

static class AppLifecycle
{
    public const string StartSignal = @"Local\MotionWMTray.Start";
    public const string ExitSignal = @"Local\MotionWMTray.Exit";
    public const string ReloadSignal = @"Local\MotionWMTray.Reload";
    public const string TrayManagedTaskSource = "MotionWMTray";
    public const int ExitCodeAccessDenied = 2;
    public const int ExitCodeAccountMismatch = 3;
    public const int ExitCodeCancelled = 4;

    const int ErrorCancelled = 1223;
    const uint ProcessQueryInformation = 0x0400;
    const uint TokenAssignPrimary = 0x0001;
    const uint TokenDuplicate = 0x0002;
    const uint TokenQuery = 0x0008;
    const uint TokenAdjustDefault = 0x0080;
    const uint TokenAdjustSessionId = 0x0100;
    const int SecurityImpersonation = 2;
    const int TokenPrimary = 1;

    const int TaskCreateOrUpdate = 6;
    const int TaskLogonInteractiveToken = 3;
    const int TaskRunLevelHighest = 1;
    const int TaskTriggerLogon = 9;
    const int TaskActionExec = 0;
    const int TaskInstancesIgnoreNew = 2;

    sealed class TextLine
    {
        public string Text;
        public string Newline;

        public TextLine(string text, string newline)
        {
            Text = text;
            Newline = newline;
        }
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct STARTUPINFO
    {
        public int cb;
        public string lpReserved;
        public string lpDesktop;
        public string lpTitle;
        public int dwX;
        public int dwY;
        public int dwXSize;
        public int dwYSize;
        public int dwXCountChars;
        public int dwYCountChars;
        public int dwFillAttribute;
        public int dwFlags;
        public short wShowWindow;
        public short cbReserved2;
        public IntPtr lpReserved2;
        public IntPtr hStdInput;
        public IntPtr hStdOutput;
        public IntPtr hStdError;
    }

    [StructLayout(LayoutKind.Sequential)]
    struct PROCESS_INFORMATION
    {
        public IntPtr hProcess;
        public IntPtr hThread;
        public uint dwProcessId;
        public uint dwThreadId;
    }

    [DllImport("user32.dll")]
    static extern IntPtr GetShellWindow();

    [DllImport("user32.dll", SetLastError = true)]
    static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint processId);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern IntPtr OpenProcess(uint desiredAccess, bool inheritHandle, uint processId);

    [DllImport("advapi32.dll", SetLastError = true)]
    static extern bool OpenProcessToken(IntPtr processHandle, uint desiredAccess, out IntPtr tokenHandle);

    [DllImport("advapi32.dll", SetLastError = true)]
    static extern bool DuplicateTokenEx(
        IntPtr existingToken,
        uint desiredAccess,
        IntPtr tokenAttributes,
        int impersonationLevel,
        int tokenType,
        out IntPtr newToken);

    [DllImport("advapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool CreateProcessWithTokenW(
        IntPtr token,
        uint logonFlags,
        string applicationName,
        StringBuilder commandLine,
        uint creationFlags,
        IntPtr environment,
        string currentDirectory,
        ref STARTUPINFO startupInfo,
        out PROCESS_INFORMATION processInformation);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool CloseHandle(IntPtr handle);

    public static bool ReadAlwaysRunAsAdmin(string configPath)
    {
        if (String.IsNullOrEmpty(configPath)) return false;
        try
        {
            if (!File.Exists(configPath)) return false;
            return ReadAlwaysRunAsAdminText(File.ReadAllText(configPath, Encoding.UTF8));
        }
        catch (Exception)
        {
            return false;
        }
    }

    public static bool ReadAlwaysRunAsAdminText(string tomlText)
    {
        if (String.IsNullOrEmpty(tomlText)) return false;
        if (tomlText[0] == '\uFEFF') tomlText = tomlText.Substring(1);
        bool result = false;
        bool topLevel = true;
        bool inApp = false;
        List<TextLine> lines = SplitLines(tomlText);
        for (int i = 0; i < lines.Count; ++i)
        {
            string line = StripComment(lines[i].Text).Trim();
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
        return result;
    }

    public static bool CanSafelyEditAdmin(string tomlText)
    {
        string reason;
        return CanSafelyEditAdmin(tomlText, out reason);
    }

    static bool CanSafelyEditAdmin(string tomlText, out string reason)
    {
        reason = null;
        if (String.IsNullOrEmpty(tomlText)) return true;
        string source = tomlText[0] == '\uFEFF' ? tomlText.Substring(1) : tomlText;
        if (source.IndexOf("'''", StringComparison.Ordinal) >= 0 ||
            source.IndexOf("\"\"\"", StringComparison.Ordinal) >= 0)
        {
            reason = "This configuration uses multiline strings. Edit [app].always_run_as_admin in config.toml directly.";
            return false;
        }

        List<TextLine> lines = SplitLines(source);
        bool topLevel = true;
        bool inApp = false;
        int appTables = 0;
        bool hasDottedApp = false;
        bool hasInlineApp = false;
        int bracketDepth = 0;

        for (int i = 0; i < lines.Count; ++i)
        {
            string line = StripComment(lines[i].Text).Trim();
            if (line.Length == 0) continue;
            if (bracketDepth > 0)
            {
                bracketDepth = UpdateBracketDepth(line, bracketDepth);
                continue;
            }
            if (line[0] == '[')
            {
                topLevel = false;
                if (line.IndexOf('"') >= 0 || line.IndexOf('\'') >= 0)
                {
                    reason = "This configuration uses quoted table headers. Edit [app].always_run_as_admin in config.toml directly.";
                    return false;
                }
                int close = line.IndexOf(']');
                if (close != line.Length - 1)
                {
                    inApp = false;
                    continue;
                }
                string inner = line.Substring(1, close - 1).Trim();
                inApp = String.Equals(inner, "app", StringComparison.OrdinalIgnoreCase);
                if (inApp) ++appTables;
                continue;
            }
            int equals = FindUnquoted(line, '=');
            if (equals < 0)
            {
                bracketDepth = UpdateBracketDepth(line, 0);
                continue;
            }
            string rawKey = line.Substring(0, equals).Trim();
            string rawValue = line.Substring(equals + 1).Trim();
            if ((inApp || topLevel) && HasEscapedQuotedKey(rawKey))
            {
                reason = "This configuration uses escaped quoted keys. Edit [app].always_run_as_admin in config.toml directly.";
                return false;
            }
            if (topLevel)
            {
                int dot = FindUnquoted(rawKey, '.');
                if (dot >= 0)
                {
                    string prefix = Unquote(rawKey.Substring(0, dot).Trim());
                    if (String.Equals(prefix, "app", StringComparison.OrdinalIgnoreCase))
                        hasDottedApp = true;
                }
                else if (String.Equals(Unquote(rawKey), "app", StringComparison.OrdinalIgnoreCase))
                {
                    if (rawValue.Length < 2 || rawValue[0] != '{' || rawValue[rawValue.Length - 1] != '}')
                    {
                        reason = "This configuration defines [app] in an unsupported form. Edit [app].always_run_as_admin in config.toml directly.";
                        return false;
                    }
                    hasInlineApp = true;
                }
            }
            bracketDepth = UpdateBracketDepth(rawValue, 0);
        }

        if (bracketDepth != 0)
        {
            reason = "This configuration has an unclosed array or inline table. Edit [app].always_run_as_admin in config.toml directly.";
            return false;
        }
        int forms = (appTables > 0 ? 1 : 0) + (hasDottedApp ? 1 : 0) + (hasInlineApp ? 1 : 0);
        if (appTables > 1 || forms > 1)
        {
            reason = "This configuration defines [app] in multiple places. Edit [app].always_run_as_admin in config.toml directly.";
            return false;
        }
        return true;
    }

    static bool HasEscapedQuotedKey(string rawKey)
    {
        bool inDouble = false;
        for (int i = 0; i < rawKey.Length; ++i)
        {
            char c = rawKey[i];
            if (!inDouble)
            {
                if (c == '"') inDouble = true;
            }
            else
            {
                if (c == '\\') return true;
                if (c == '"') inDouble = false;
            }
        }
        return false;
    }

    static int UpdateBracketDepth(string line, int depth)
    {
        bool inBasic = false, inLiteral = false, escape = false;
        for (int i = 0; i < line.Length; ++i)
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
            else if (c == '[') ++depth;
            else if (c == ']' && depth > 0) --depth;
        }
        return depth;
    }

    public static string SetAlwaysRunAsAdminText(string tomlText, bool value)
    {
        string reason;
        if (!CanSafelyEditAdmin(tomlText, out reason))
            throw new InvalidOperationException(reason);

        string boolLit = value ? "true" : "false";
        string source = tomlText ?? "";
        string defaultNl = source.IndexOf("\r\n", StringComparison.Ordinal) >= 0 ? "\r\n" : "\n";
        if (source.Length == 0)
            return "[app]" + defaultNl + "always_run_as_admin = " + boolLit + defaultNl;

        string bom = "";
        if (source[0] == '\uFEFF')
        {
            bom = "\uFEFF";
            source = source.Substring(1);
            if (source.Length == 0)
                return bom + "[app]" + defaultNl + "always_run_as_admin = " + boolLit + defaultNl;
        }

        List<TextLine> lines = SplitLines(source);
        bool topLevel = true;
        bool inApp = false;
        int appHeaderIdx = -1;
        var appKeyIndices = new List<int>();
        var dottedKeyIndices = new List<int>();
        var inlineTableIndices = new List<int>();

        for (int i = 0; i < lines.Count; ++i)
        {
            string line = StripComment(lines[i].Text).Trim();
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
                if (inApp && appHeaderIdx < 0)
                    appHeaderIdx = i;
                continue;
            }
            int equals = FindUnquoted(line, '=');
            if (equals < 0) continue;
            string rawKey = line.Substring(0, equals).Trim();
            string rawValue = line.Substring(equals + 1).Trim();
            if (inApp)
            {
                if (String.Equals(Unquote(rawKey), "always_run_as_admin", StringComparison.OrdinalIgnoreCase))
                    appKeyIndices.Add(i);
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
                        dottedKeyIndices.Add(i);
                }
                else if (String.Equals(Unquote(rawKey), "app", StringComparison.OrdinalIgnoreCase) &&
                    rawValue.Length >= 2 && rawValue[0] == '{' && rawValue[rawValue.Length - 1] == '}')
                {
                    inlineTableIndices.Add(i);
                }
            }
        }

        if (appHeaderIdx >= 0)
        {
            if (appKeyIndices.Count > 0)
            {
                for (int i = 0; i < appKeyIndices.Count; ++i)
                {
                    int idx = appKeyIndices[i];
                    lines[idx].Text = ReplaceAssignmentValue(lines[idx].Text, boolLit);
                }
            }
            else
            {
                string headerNl = lines[appHeaderIdx].Newline;
                if (headerNl.Length == 0)
                {
                    lines[appHeaderIdx].Newline = defaultNl;
                    headerNl = defaultNl;
                }
                lines.Insert(appHeaderIdx + 1, new TextLine("always_run_as_admin = " + boolLit, headerNl));
            }
        }
        else if (dottedKeyIndices.Count > 0)
        {
            for (int i = 0; i < dottedKeyIndices.Count; ++i)
            {
                int idx = dottedKeyIndices[i];
                lines[idx].Text = ReplaceAssignmentValue(lines[idx].Text, boolLit);
            }
        }
        else if (inlineTableIndices.Count > 0)
        {
            for (int i = 0; i < inlineTableIndices.Count; ++i)
            {
                int idx = inlineTableIndices[i];
                lines[idx].Text = UpdateInlineTableLine(lines[idx].Text, boolLit);
            }
        }
        else
        {
            TextLine last = lines[lines.Count - 1];
            bool endsWithNewline = last.Newline.Length > 0;
            bool endsWithBlankLine = endsWithNewline && last.Text.Trim().Length == 0;
            if (!endsWithNewline)
                last.Newline = defaultNl;
            if (!endsWithBlankLine)
                lines.Add(new TextLine("", defaultNl));
            lines.Add(new TextLine("[app]", defaultNl));
            lines.Add(new TextLine("always_run_as_admin = " + boolLit, defaultNl));
        }

        var output = new StringBuilder(source.Length + 64);
        output.Append(bom);
        for (int i = 0; i < lines.Count; ++i)
        {
            output.Append(lines[i].Text);
            output.Append(lines[i].Newline);
        }
        return output.ToString();
    }

    public static void WriteAlwaysRunAsAdmin(string configPath, bool value)
    {
        WriteAlwaysRunAsAdmin(configPath, value, null);
    }

    public static void WriteAlwaysRunAsAdmin(string configPath, bool value, string enginePath)
    {
        if (String.IsNullOrWhiteSpace(configPath))
            throw new ArgumentException("Config path must not be empty.", "configPath");
        string fullPath = Path.GetFullPath(configPath);
        string dir = Path.GetDirectoryName(fullPath);
        if (!String.IsNullOrEmpty(dir) && !Directory.Exists(dir))
            Directory.CreateDirectory(dir);
        string existing = File.Exists(fullPath) ? File.ReadAllText(fullPath, Encoding.UTF8) : "";
        string updated = SetAlwaysRunAsAdminText(existing, value);
        string tempPath = fullPath + "." + Guid.NewGuid().ToString("N") + ".tmp";
        var utf8NoBom = new UTF8Encoding(false);
        try
        {
            File.WriteAllText(tempPath, updated, utf8NoBom);
            if (!String.IsNullOrEmpty(enginePath) && File.Exists(enginePath))
                ValidateConfigWithEngine(enginePath, tempPath, fullPath);
            if (File.Exists(fullPath))
                File.Replace(tempPath, fullPath, null);
            else
                File.Move(tempPath, fullPath);
        }
        finally
        {
            try
            {
                if (File.Exists(tempPath)) File.Delete(tempPath);
            }
            catch (Exception) { }
        }
    }

    static void ValidateConfigWithEngine(string enginePath, string configPath, string rootPath)
    {
        var info = new ProcessStartInfo(
            enginePath,
            "config-check \"" + configPath + "\" --root \"" + rootPath + "\"");
        info.UseShellExecute = false;
        info.CreateNoWindow = true;
        info.RedirectStandardOutput = true;
        info.RedirectStandardError = true;
        info.StandardOutputEncoding = Encoding.UTF8;
        info.StandardErrorEncoding = Encoding.UTF8;
        using (Process p = Process.Start(info))
        {
            if (p == null)
                throw new InvalidOperationException("Could not start motionwm.exe to validate configuration.");
            var output = new StringBuilder();
            var error = new StringBuilder();
            p.OutputDataReceived += delegate(object s, DataReceivedEventArgs e)
            {
                if (e.Data != null) lock (output) { if (output.Length < 4096) output.AppendLine(e.Data); }
            };
            p.ErrorDataReceived += delegate(object s, DataReceivedEventArgs e)
            {
                if (e.Data != null) lock (error) { if (error.Length < 4096) error.AppendLine(e.Data); }
            };
            p.BeginOutputReadLine();
            p.BeginErrorReadLine();
            if (!p.WaitForExit(10000))
            {
                try { p.Kill(); }
                catch (Exception) { }
                throw new TimeoutException("motionwm.exe config-check timed out.");
            }
            p.WaitForExit();
            if (p.ExitCode != 0)
            {
                string detail = (error.ToString() + output.ToString()).Trim();
                throw new InvalidOperationException(
                    String.IsNullOrEmpty(detail) ? "Updated configuration failed validation." : detail);
            }
        }
    }

    public static TrayLaunchOptions ParseArgs(string[] args)
    {
        var options = new TrayLaunchOptions();
        if (args == null) return options;
        for (int i = 0; i < args.Length; ++i)
        {
            string arg = args[i];
            if (String.IsNullOrEmpty(arg)) continue;
            if (String.Equals(arg, "--exit", StringComparison.Ordinal))
            {
                options.Exit = true;
            }
            else if (String.Equals(arg, "--reload", StringComparison.Ordinal))
            {
                options.Reload = true;
            }
            else if (String.Equals(arg, "--wait-pid", StringComparison.Ordinal))
            {
                if (i + 1 < args.Length)
                {
                    string next = args[i + 1];
                    int pid;
                    if (!String.IsNullOrEmpty(next) &&
                        Int32.TryParse(next, NumberStyles.Integer, CultureInfo.InvariantCulture, out pid))
                    {
                        if (pid > 0) options.WaitPid = pid;
                        ++i;
                    }
                    else if (next != null && !next.StartsWith("--", StringComparison.Ordinal))
                    {
                        ++i;
                    }
                }
            }
            else if (String.Equals(arg, "--elevated-relaunch", StringComparison.Ordinal))
            {
                options.ElevatedRelaunch = true;
            }
            else if (String.Equals(arg, "--sync-startup", StringComparison.Ordinal))
            {
                options.SyncStartup = true;
            }
            else if (String.Equals(arg, "--install-startup-task", StringComparison.Ordinal))
            {
                options.InstallStartupTask = true;
            }
            else if (String.Equals(arg, "--expected-sid", StringComparison.Ordinal))
            {
                if (i + 1 < args.Length)
                {
                    string next = args[i + 1];
                    if (next != null && !next.StartsWith("--", StringComparison.Ordinal))
                    {
                        if (next.Length > 0) options.ExpectedSid = next;
                        ++i;
                    }
                }
            }
            else if (String.Equals(arg, "--handoff-event", StringComparison.Ordinal))
            {
                if (i + 1 < args.Length)
                {
                    string next = args[i + 1];
                    if (next != null && !next.StartsWith("--", StringComparison.Ordinal))
                    {
                        if (next.Length > 0) options.HandoffEvent = next;
                        ++i;
                    }
                }
            }
        }
        return options;
    }

    public static string BuildRelaunchArgs(int waitPid, bool elevatedRelaunch, bool syncStartup)
    {
        return BuildRelaunchArgs(waitPid, elevatedRelaunch, syncStartup, null, null);
    }

    public static string BuildRelaunchArgs(
        int waitPid,
        bool elevatedRelaunch,
        bool syncStartup,
        string expectedSid,
        string handoffEvent)
    {
        var parts = new List<string>();
        if (waitPid > 0)
            parts.Add("--wait-pid " + waitPid.ToString(CultureInfo.InvariantCulture));
        if (elevatedRelaunch)
            parts.Add("--elevated-relaunch");
        if (syncStartup)
            parts.Add("--sync-startup");
        if (!String.IsNullOrEmpty(expectedSid))
            parts.Add("--expected-sid \"" + expectedSid + "\"");
        if (!String.IsNullOrEmpty(handoffEvent))
            parts.Add("--handoff-event \"" + handoffEvent + "\"");
        return String.Join(" ", parts.ToArray());
    }

    public static string CurrentUserSid()
    {
        using (WindowsIdentity identity = WindowsIdentity.GetCurrent())
            return identity != null && identity.User != null ? identity.User.Value : null;
    }

    public static bool MatchesExpectedSid(string expectedSid)
    {
        if (String.IsNullOrEmpty(expectedSid)) return true;
        string actual = CurrentUserSid();
        return !String.IsNullOrEmpty(actual) &&
            String.Equals(actual, expectedSid, StringComparison.OrdinalIgnoreCase);
    }

    public static bool SignalHandoffEvent(string eventName)
    {
        if (String.IsNullOrEmpty(eventName)) return false;
        try
        {
            EventWaitHandle handle;
            if (!EventWaitHandle.TryOpenExisting(eventName, out handle)) return false;
            using (handle) handle.Set();
            return true;
        }
        catch (Exception)
        {
            return false;
        }
    }

    public static LaunchResult LaunchElevatedWithHandoff(
        string exePath,
        string workingDir,
        int waitPid,
        bool syncStartup,
        string expectedSid,
        int handoffTimeoutMs)
    {
        if (String.IsNullOrEmpty(exePath) || !File.Exists(exePath))
            return FailedResult("Executable not found: " + (exePath ?? ""));

        string handoffName = @"Local\MotionWMTray.Handoff." + Guid.NewGuid().ToString("N");
        string arguments = BuildRelaunchArgs(waitPid, true, syncStartup, expectedSid, handoffName);
        int timeout = handoffTimeoutMs > 0 ? handoffTimeoutMs : 5000;

        using (var handoff = new EventWaitHandle(false, EventResetMode.ManualReset, handoffName))
        {
            try
            {
                var info = new ProcessStartInfo(exePath, arguments);
                if (!String.IsNullOrEmpty(workingDir))
                    info.WorkingDirectory = workingDir;
                info.UseShellExecute = true;
                info.Verb = "runas";
                using (Process process = Process.Start(info))
                {
                    if (process == null)
                        return FailedResult("Could not start elevated process.");

                    var deadline = Stopwatch.StartNew();
                    while (deadline.ElapsedMilliseconds < timeout)
                    {
                        if (handoff.WaitOne(50))
                            return StartedResult();
                        if (process.HasExited)
                        {
                            if (handoff.WaitOne(0))
                                return StartedResult();
                            if (process.ExitCode == ExitCodeAccountMismatch)
                                return FailedResult("Elevation switched Windows accounts. Sign in as an administrator account to run MotionWM elevated.");
                            return FailedResult("Elevated MotionWM exited before handoff (code " + process.ExitCode + ").");
                        }
                    }
                    if (handoff.WaitOne(0))
                        return StartedResult();
                    return FailedResult("Timed out waiting for elevated MotionWM to confirm account handoff.");
                }
            }
            catch (Win32Exception ex)
            {
                if (ex.NativeErrorCode == ErrorCancelled)
                    return CancelledResult("Administrator elevation was cancelled.");
                return FailedResult(ex.Message);
            }
            catch (Exception ex)
            {
                return FailedResult(ex.Message);
            }
        }
    }

    public static void WaitForProcessExit(int pid, int timeoutMs)
    {
        if (pid <= 0 || timeoutMs <= 0) return;
        try
        {
            using (Process proc = Process.GetProcessById(pid))
            {
                proc.WaitForExit(timeoutMs);
            }
        }
        catch (ArgumentException) { }
        catch (InvalidOperationException) { }
        catch (Win32Exception) { }
    }

    public static LaunchResult LaunchTrayProcess(string exePath, string workingDir, string arguments, bool wantAdmin, bool currentlyElevated)
    {
        if (String.IsNullOrEmpty(exePath) || !File.Exists(exePath))
            return FailedResult("Executable not found: " + (exePath ?? ""));

        if (wantAdmin && !currentlyElevated)
            return LaunchElevated(exePath, workingDir, arguments);
        if (!wantAdmin && currentlyElevated)
            return LaunchUnelevatedViaShell(exePath, workingDir, arguments);
        return LaunchDirect(exePath, workingDir, arguments);
    }

    static LaunchResult LaunchElevated(string exePath, string workingDir, string arguments)
    {
        try
        {
            var info = new ProcessStartInfo(exePath, arguments ?? "");
            if (!String.IsNullOrEmpty(workingDir))
                info.WorkingDirectory = workingDir;
            info.UseShellExecute = true;
            info.Verb = "runas";
            using (Process process = Process.Start(info))
            {
                if (process == null)
                    return FailedResult("Could not start elevated process.");
            }
            return StartedResult();
        }
        catch (Win32Exception ex)
        {
            if (ex.NativeErrorCode == ErrorCancelled)
                return CancelledResult("Administrator elevation was cancelled.");
            return FailedResult(ex.Message);
        }
        catch (Exception ex)
        {
            return FailedResult(ex.Message);
        }
    }

    static LaunchResult LaunchDirect(string exePath, string workingDir, string arguments)
    {
        try
        {
            var info = new ProcessStartInfo(exePath, arguments ?? "");
            if (!String.IsNullOrEmpty(workingDir))
                info.WorkingDirectory = workingDir;
            info.UseShellExecute = false;
            using (Process process = Process.Start(info))
            {
                if (process == null)
                    return FailedResult("Could not start process.");
            }
            return StartedResult();
        }
        catch (Exception ex)
        {
            return FailedResult(ex.Message);
        }
    }

    static LaunchResult LaunchUnelevatedViaShell(string exePath, string workingDir, string arguments)
    {
        IntPtr shellProcess = IntPtr.Zero;
        IntPtr shellToken = IntPtr.Zero;
        IntPtr primaryToken = IntPtr.Zero;
        var pi = new PROCESS_INFORMATION();
        try
        {
            IntPtr shellWindow = GetShellWindow();
            if (shellWindow == IntPtr.Zero)
                return FailedResult("Could not find the Windows shell window to drop administrator privileges.");

            uint shellPid = 0;
            GetWindowThreadProcessId(shellWindow, out shellPid);
            if (shellPid == 0)
                return FailedResult("Could not determine the Windows shell process ID.");

            shellProcess = OpenProcess(ProcessQueryInformation, false, shellPid);
            if (shellProcess == IntPtr.Zero)
                return FailedResult(LastWin32Message("OpenProcess"));

            if (!OpenProcessToken(shellProcess, TokenDuplicate, out shellToken))
                return FailedResult(LastWin32Message("OpenProcessToken"));

            uint duplicateAccess = TokenAssignPrimary | TokenDuplicate | TokenQuery | TokenAdjustDefault | TokenAdjustSessionId;
            if (!DuplicateTokenEx(shellToken, duplicateAccess, IntPtr.Zero, SecurityImpersonation, TokenPrimary, out primaryToken))
                return FailedResult(LastWin32Message("DuplicateTokenEx"));

            string command = "\"" + exePath + "\"" + (String.IsNullOrEmpty(arguments) ? "" : " " + arguments);
            var cmdLine = new StringBuilder(command);
            var si = new STARTUPINFO();
            si.cb = Marshal.SizeOf(typeof(STARTUPINFO));
            string currentDir = String.IsNullOrEmpty(workingDir) ? null : workingDir;

            if (!CreateProcessWithTokenW(primaryToken, 0, exePath, cmdLine, 0, IntPtr.Zero, currentDir, ref si, out pi))
                return FailedResult(LastWin32Message("CreateProcessWithTokenW"));

            return StartedResult();
        }
        catch (Exception ex)
        {
            return FailedResult(ex.Message);
        }
        finally
        {
            if (pi.hThread != IntPtr.Zero) CloseHandle(pi.hThread);
            if (pi.hProcess != IntPtr.Zero) CloseHandle(pi.hProcess);
            if (primaryToken != IntPtr.Zero) CloseHandle(primaryToken);
            if (shellToken != IntPtr.Zero) CloseHandle(shellToken);
            if (shellProcess != IntPtr.Zero) CloseHandle(shellProcess);
        }
    }

    public static void RegisterElevatedStartupTask(string taskName, string exePath, string workingDir, string expectedUserSid)
    {
        if (String.IsNullOrWhiteSpace(taskName))
            throw new ArgumentException("Task name must not be empty.", "taskName");
        if (String.IsNullOrWhiteSpace(exePath))
            throw new ArgumentException("Executable path must not be empty.", "exePath");

        string userId;
        using (WindowsIdentity identity = WindowsIdentity.GetCurrent())
        {
            if (identity == null || identity.User == null)
                throw new InvalidOperationException("Could not determine the current Windows account.");
            if (!String.IsNullOrEmpty(expectedUserSid) &&
                !String.Equals(identity.User.Value, expectedUserSid, StringComparison.OrdinalIgnoreCase))
            {
                throw new InvalidOperationException(
                    "Elevation switched Windows accounts (expected SID " + expectedUserSid +
                    ", running as " + identity.Name + " / " + identity.User.Value + ").");
            }
            userId = identity.Name;
        }

        object service = null;
        object folder = null;
        object def = null;
        object regInfo = null;
        object principal = null;
        object settings = null;
        object triggers = null;
        object trigger = null;
        object actions = null;
        object action = null;
        object registered = null;
        try
        {
            Type type = Type.GetTypeFromProgID("Schedule.Service");
            if (type == null)
                throw new InvalidOperationException("Task Scheduler is unavailable.");
            service = Activator.CreateInstance(type);
            type.InvokeMember("Connect", BindingFlags.InvokeMethod, null, service, null);
            folder = type.InvokeMember("GetFolder", BindingFlags.InvokeMethod, null, service, new object[] { "\\" });
            def = type.InvokeMember("NewTask", BindingFlags.InvokeMethod, null, service, new object[] { 0 });

            Type defType = def.GetType();
            regInfo = defType.InvokeMember("RegistrationInfo", BindingFlags.GetProperty, null, def, null);
            Type regInfoType = regInfo.GetType();
            regInfoType.InvokeMember("Description", BindingFlags.SetProperty, null, regInfo,
                new object[] { "Start MotionWM elevated when this user signs in." });
            regInfoType.InvokeMember("Source", BindingFlags.SetProperty, null, regInfo,
                new object[] { TrayManagedTaskSource });

            principal = defType.InvokeMember("Principal", BindingFlags.GetProperty, null, def, null);
            Type principalType = principal.GetType();
            principalType.InvokeMember("UserId", BindingFlags.SetProperty, null, principal, new object[] { userId });
            principalType.InvokeMember("LogonType", BindingFlags.SetProperty, null, principal, new object[] { TaskLogonInteractiveToken });
            principalType.InvokeMember("RunLevel", BindingFlags.SetProperty, null, principal, new object[] { TaskRunLevelHighest });

            settings = defType.InvokeMember("Settings", BindingFlags.GetProperty, null, def, null);
            Type settingsType = settings.GetType();
            settingsType.InvokeMember("DisallowStartIfOnBatteries", BindingFlags.SetProperty, null, settings, new object[] { false });
            settingsType.InvokeMember("StopIfGoingOnBatteries", BindingFlags.SetProperty, null, settings, new object[] { false });
            settingsType.InvokeMember("StartWhenAvailable", BindingFlags.SetProperty, null, settings, new object[] { true });
            settingsType.InvokeMember("ExecutionTimeLimit", BindingFlags.SetProperty, null, settings, new object[] { "PT0S" });
            settingsType.InvokeMember("MultipleInstances", BindingFlags.SetProperty, null, settings, new object[] { TaskInstancesIgnoreNew });

            triggers = defType.InvokeMember("Triggers", BindingFlags.GetProperty, null, def, null);
            trigger = triggers.GetType().InvokeMember("Create", BindingFlags.InvokeMethod, null, triggers, new object[] { TaskTriggerLogon });
            trigger.GetType().InvokeMember("UserId", BindingFlags.SetProperty, null, trigger, new object[] { userId });

            actions = defType.InvokeMember("Actions", BindingFlags.GetProperty, null, def, null);
            action = actions.GetType().InvokeMember("Create", BindingFlags.InvokeMethod, null, actions, new object[] { TaskActionExec });
            Type actionType = action.GetType();
            actionType.InvokeMember("Path", BindingFlags.SetProperty, null, action, new object[] { exePath });
            if (!String.IsNullOrEmpty(workingDir))
                actionType.InvokeMember("WorkingDirectory", BindingFlags.SetProperty, null, action, new object[] { workingDir });

            registered = folder.GetType().InvokeMember("RegisterTaskDefinition", BindingFlags.InvokeMethod, null, folder,
                new object[] { taskName, def, TaskCreateOrUpdate, null, null, TaskLogonInteractiveToken, null });
        }
        finally
        {
            ReleaseComObject(registered);
            ReleaseComObject(action);
            ReleaseComObject(actions);
            ReleaseComObject(trigger);
            ReleaseComObject(triggers);
            ReleaseComObject(settings);
            ReleaseComObject(principal);
            ReleaseComObject(regInfo);
            ReleaseComObject(def);
            ReleaseComObject(folder);
            ReleaseComObject(service);
        }
    }

    public static bool IsTrayManagedStartupTask(string taskName)
    {
        if (String.IsNullOrWhiteSpace(taskName)) return false;
        object service = null;
        object folder = null;
        object task = null;
        object def = null;
        object regInfo = null;
        try
        {
            Type type = Type.GetTypeFromProgID("Schedule.Service");
            if (type == null) return false;
            service = Activator.CreateInstance(type);
            type.InvokeMember("Connect", BindingFlags.InvokeMethod, null, service, null);
            folder = type.InvokeMember("GetFolder", BindingFlags.InvokeMethod, null, service, new object[] { "\\" });
            task = folder.GetType().InvokeMember("GetTask", BindingFlags.InvokeMethod, null, folder, new object[] { taskName });
            def = task.GetType().InvokeMember("Definition", BindingFlags.GetProperty, null, task, null);
            regInfo = def.GetType().InvokeMember("RegistrationInfo", BindingFlags.GetProperty, null, def, null);
            string source = regInfo.GetType().InvokeMember("Source", BindingFlags.GetProperty, null, regInfo, null) as string;
            return String.Equals(source, TrayManagedTaskSource, StringComparison.Ordinal);
        }
        catch (Exception)
        {
            return false;
        }
        finally
        {
            ReleaseComObject(regInfo);
            ReleaseComObject(def);
            ReleaseComObject(task);
            ReleaseComObject(folder);
            ReleaseComObject(service);
        }
    }

    public static LaunchResult RunElevatedStartupTaskInstall(string exePath, string workingDir, string expectedUserSid)
    {
        if (String.IsNullOrEmpty(exePath) || !File.Exists(exePath))
            return FailedResult("Executable not found: " + (exePath ?? ""));

        string args = String.IsNullOrEmpty(expectedUserSid)
            ? "--install-startup-task"
            : "--install-startup-task --expected-sid \"" + expectedUserSid + "\"";
        try
        {
            var info = new ProcessStartInfo(exePath, args);
            if (!String.IsNullOrEmpty(workingDir))
                info.WorkingDirectory = workingDir;
            info.UseShellExecute = true;
            info.Verb = "runas";
            info.WindowStyle = ProcessWindowStyle.Hidden;
            using (Process process = Process.Start(info))
            {
                if (process == null)
                    return FailedResult("Could not start elevated startup task installer.");
                process.WaitForExit();
                if (process.ExitCode == 0)
                    return StartedResult();
                return FailedResult("Elevated startup task installer exited with code " + process.ExitCode + ".");
            }
        }
        catch (Win32Exception ex)
        {
            if (ex.NativeErrorCode == ErrorCancelled)
                return CancelledResult("Administrator elevation was cancelled.");
            return FailedResult(ex.Message);
        }
        catch (Exception ex)
        {
            return FailedResult(ex.Message);
        }
    }

    static LaunchResult StartedResult()
    {
        var result = new LaunchResult();
        result.Status = LaunchStatus.Started;
        return result;
    }

    static LaunchResult CancelledResult(string message)
    {
        var result = new LaunchResult();
        result.Status = LaunchStatus.Cancelled;
        result.ErrorMessage = message;
        return result;
    }

    static LaunchResult FailedResult(string message)
    {
        var result = new LaunchResult();
        result.Status = LaunchStatus.Failed;
        result.ErrorMessage = message;
        return result;
    }

    static string LastWin32Message(string callName)
    {
        int error = Marshal.GetLastWin32Error();
        return callName + " failed: " + new Win32Exception(error).Message;
    }

    static void ReleaseComObject(object obj)
    {
        if (obj != null && Marshal.IsComObject(obj))
            Marshal.FinalReleaseComObject(obj);
    }

    static List<TextLine> SplitLines(string text)
    {
        var lines = new List<TextLine>();
        int start = 0;
        int i = 0;
        while (i < text.Length)
        {
            char c = text[i];
            if (c == '\r')
            {
                string nl = (i + 1 < text.Length && text[i + 1] == '\n') ? "\r\n" : "\r";
                lines.Add(new TextLine(text.Substring(start, i - start), nl));
                i += nl.Length;
                start = i;
            }
            else if (c == '\n')
            {
                lines.Add(new TextLine(text.Substring(start, i - start), "\n"));
                ++i;
                start = i;
            }
            else
            {
                ++i;
            }
        }
        if (start < text.Length)
            lines.Add(new TextLine(text.Substring(start), ""));
        return lines;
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

    static string ReplaceAssignmentValue(string rawLine, string boolLit)
    {
        int commentStart = FindCommentIndex(rawLine);
        string code = rawLine.Substring(0, commentStart);
        int eq = FindUnquoted(code, '=');
        if (eq < 0) return rawLine;
        int valStart = eq + 1;
        while (valStart < code.Length && Char.IsWhiteSpace(code[valStart])) ++valStart;
        int valEnd = code.Length;
        while (valEnd > valStart && Char.IsWhiteSpace(code[valEnd - 1])) --valEnd;
        return rawLine.Substring(0, valStart) + boolLit + rawLine.Substring(valEnd);
    }

    static string UpdateInlineTableLine(string rawLine, string boolLit)
    {
        int commentStart = FindCommentIndex(rawLine);
        string code = rawLine.Substring(0, commentStart);
        int eq = FindUnquoted(code, '=');
        if (eq < 0) return rawLine;
        int braceOpen = eq + 1;
        while (braceOpen < code.Length && Char.IsWhiteSpace(code[braceOpen])) ++braceOpen;
        if (braceOpen >= code.Length || code[braceOpen] != '{') return rawLine;
        int braceClose = code.Length - 1;
        while (braceClose > braceOpen && Char.IsWhiteSpace(code[braceClose])) --braceClose;
        if (braceClose <= braceOpen || code[braceClose] != '}') return rawLine;

        string body = code.Substring(braceOpen + 1, braceClose - braceOpen - 1);
        string updatedBody = UpdateInlineTableBody(body, boolLit);
        return rawLine.Substring(0, braceOpen + 1) + updatedBody + rawLine.Substring(braceClose);
    }

    static string UpdateInlineTableBody(string body, string boolLit)
    {
        int start = 0;
        char quote = '\0';
        int depth = 0;
        var matchedRanges = new List<int[]>();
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
                int entryStart = start;
                int entryEnd = i;
                start = i + 1;
                string entry = body.Substring(entryStart, entryEnd - entryStart);
                int innerEq = FindUnquoted(entry, '=');
                if (innerEq < 0) continue;
                string key = Unquote(entry.Substring(0, innerEq).Trim());
                if (String.Equals(key, "always_run_as_admin", StringComparison.OrdinalIgnoreCase))
                    matchedRanges.Add(new int[] { entryStart, entryEnd });
            }
        }

        if (matchedRanges.Count > 0)
        {
            string result = body;
            for (int i = matchedRanges.Count - 1; i >= 0; --i)
            {
                int entryStart = matchedRanges[i][0];
                int entryEnd = matchedRanges[i][1];
                string entry = result.Substring(entryStart, entryEnd - entryStart);
                string replaced = ReplaceAssignmentValue(entry, boolLit);
                result = result.Substring(0, entryStart) + replaced + result.Substring(entryEnd);
            }
            return result;
        }

        if (body.Trim().Length == 0)
            return " always_run_as_admin = " + boolLit + " ";

        int lastNonWs = body.Length - 1;
        while (lastNonWs >= 0 && Char.IsWhiteSpace(body[lastNonWs])) --lastNonWs;
        string insertion = body[lastNonWs] == ','
            ? " always_run_as_admin = " + boolLit
            : ", always_run_as_admin = " + boolLit;
        return body.Substring(0, lastNonWs + 1) + insertion + body.Substring(lastNonWs + 1);
    }

    static int FindCommentIndex(string line)
    {
        if (line == null) return 0;
        char quote = '\0';
        for (int i = 0; i < line.Length; ++i)
        {
            char c = line[i];
            if (quote == '\0')
            {
                if (c == '#') return i;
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
        return line.Length;
    }

    static string StripComment(string line)
    {
        if (line == null) return "";
        int index = FindCommentIndex(line);
        return index >= line.Length ? line : line.Substring(0, index);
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
            if ((first == '"' && last == '"') || (first == '\'' && last == '\''))
                return text.Substring(1, text.Length - 2);
        }
        return text;
    }
}
