using System;
using System.Collections;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Net;
using System.Reflection;
using System.Security.Cryptography;
using System.Security.Principal;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using System.Web.Script.Serialization;

sealed class UpdateInfo
{
    public Version Version { get; set; }
    public string Tag { get; set; }
    public string ReleaseUrl { get; set; }
    public string InstallerUrl { get; set; }
    public string InstallerName { get; set; }
    public string ChecksumsUrl { get; set; }

    public bool HasInstaller
    {
        get { return !String.IsNullOrEmpty(InstallerUrl) && !String.IsNullOrEmpty(ChecksumsUrl); }
    }
}

enum UpdateCheckStatus { UpToDate, UpdateAvailable, Error }

sealed class UpdateCheckResult
{
    public UpdateCheckStatus Status { get; set; }
    public UpdateInfo Update { get; set; }
    public string ErrorMessage { get; set; }
}

sealed class VerifiedInstaller : IDisposable
{
    FileStream lockStream;

    public string ExePath { get; private set; }
    public string TempDirectory { get; private set; }

    public VerifiedInstaller(string exePath, string tempDirectory, FileStream lockStream)
    {
        ExePath = exePath;
        TempDirectory = tempDirectory;
        this.lockStream = lockStream;
    }

    public void ReleaseLock()
    {
        FileStream stream = Interlocked.Exchange(ref lockStream, null);
        if (stream == null) return;
        try { stream.Dispose(); }
        catch (Exception) { }
    }

    public void DeleteArtifacts()
    {
        ReleaseLock();
        if (!String.IsNullOrEmpty(TempDirectory))
            AutoUpdater.TryDeleteDirectory(TempDirectory);
    }

    public void Dispose()
    {
        ReleaseLock();
    }
}

static class AutoUpdater
{
    public const string ReleaseApiUrl = "https://api.github.com/repos/braces157/MotionWM/releases/latest";

    const int MaxRedirects = 5;
    const int MaxReleaseBytes = 512 * 1024;
    const int MaxChecksumsBytes = 64 * 1024;
    const int MaxInstallerBytes = 64 * 1024 * 1024;
    const int CheckTimeoutMs = 10000;
    const int ChecksumsTimeoutMs = 30000;
    const int InstallerTimeoutMs = 120000;
    const string InstallerSuffix = "-x64-setup.exe";
    const string ChecksumsName = "SHA256SUMS.txt";
    const string UpdateTempPrefix = "MotionWM-Update-";

    public static Version CurrentVersion()
    {
        Version version = Assembly.GetExecutingAssembly().GetName().Version;
        if (version == null) return new Version(0, 0, 0);
        return new Version(version.Major, version.Minor, version.Build < 0 ? 0 : version.Build);
    }

    public static Version ParseVersion(string raw)
    {
        if (String.IsNullOrEmpty(raw)) return null;
        string text = raw;
        if (text[0] == 'v' || text[0] == 'V') text = text.Substring(1);
        if (text.Length == 0) return null;
        string[] parts = text.Split('.');
        if (parts.Length != 3 && parts.Length != 4) return null;
        int[] values = new int[parts.Length];
        for (int i = 0; i < parts.Length; ++i)
        {
            string part = parts[i];
            if (part.Length == 0) return null;
            int value = 0;
            for (int j = 0; j < part.Length; ++j)
            {
                char c = part[j];
                if (c < '0' || c > '9') return null;
                if (value > (Int32.MaxValue - (c - '0')) / 10) return null;
                value = value * 10 + (c - '0');
            }
            values[i] = value;
        }
        return new Version(values[0], values[1], values[2]);
    }

    public static bool IsNewer(Version current, Version candidate)
    {
        if (current == null || candidate == null) return false;
        int currentBuild = current.Build < 0 ? 0 : current.Build;
        int candidateBuild = candidate.Build < 0 ? 0 : candidate.Build;
        if (candidate.Major != current.Major) return candidate.Major > current.Major;
        if (candidate.Minor != current.Minor) return candidate.Minor > current.Minor;
        return candidateBuild > currentBuild;
    }

    public static bool IsAllowedUrl(string rawUrl)
    {
        if (String.IsNullOrEmpty(rawUrl)) return false;
        for (int i = 0; i < rawUrl.Length; ++i)
        {
            char c = rawUrl[i];
            if (c == '\\' || Char.IsWhiteSpace(c) || Char.IsControl(c)) return false;
        }
        Uri uri;
        if (!Uri.TryCreate(rawUrl, UriKind.Absolute, out uri)) return false;
        if (!String.Equals(uri.Scheme, Uri.UriSchemeHttps, StringComparison.OrdinalIgnoreCase)) return false;
        if (uri.Port != 443) return false;
        if (uri.UserInfo.Length != 0) return false;
        string authority = AuthorityText(rawUrl);
        if (String.IsNullOrEmpty(authority) || authority.IndexOf('@') >= 0) return false;
        return IsAllowedHost(uri.Host);
    }

    static string AuthorityText(string rawUrl)
    {
        int scheme = rawUrl.IndexOf("://", StringComparison.Ordinal);
        if (scheme < 0) return null;
        int start = scheme + 3;
        int end = start;
        while (end < rawUrl.Length && rawUrl[end] != '/' && rawUrl[end] != '?' && rawUrl[end] != '#') ++end;
        return rawUrl.Substring(start, end - start);
    }

    static bool IsAllowedHost(string host)
    {
        return String.Equals(host, "api.github.com", StringComparison.OrdinalIgnoreCase)
            || String.Equals(host, "github.com", StringComparison.OrdinalIgnoreCase)
            || String.Equals(host, "objects.githubusercontent.com", StringComparison.OrdinalIgnoreCase)
            || String.Equals(host, "release-assets.githubusercontent.com", StringComparison.OrdinalIgnoreCase);
    }

    public static UpdateInfo ParseReleaseJson(string json, Version currentVersion)
    {
        string error;
        return ParseReleaseCore(json, currentVersion, out error);
    }

    static UpdateInfo ParseReleaseCore(string json, Version currentVersion, out string error)
    {
        error = null;
        if (String.IsNullOrEmpty(json))
        {
            error = "The update server returned an invalid response.";
            return null;
        }
        IDictionary<string, object> root;
        try
        {
            var serializer = new JavaScriptSerializer();
            root = serializer.DeserializeObject(json) as IDictionary<string, object>;
        }
        catch (Exception)
        {
            error = "The update server returned an invalid response.";
            return null;
        }
        if (root == null)
        {
            error = "The update server returned an invalid response.";
            return null;
        }
        if (Flag(root, "draft") || Flag(root, "prerelease")) return null;
        string tag = Text(root, "tag_name");
        Version version = ParseVersion(tag);
        if (version == null)
        {
            error = "The update server returned an invalid version.";
            return null;
        }
        if (!IsNewer(currentVersion, version)) return null;
        string releaseUrl = Text(root, "html_url");
        if (!IsAllowedUrl(releaseUrl))
        {
            error = "The update release contains a disallowed address.";
            return null;
        }
        string installerName = "MotionWM-" + version.Major + "." + version.Minor + "." + version.Build + InstallerSuffix;
        string installerUrl = null;
        string checksumsUrl = null;
        IList assets = AsList(Field(root, "assets"));
        if (assets != null)
        {
            foreach (object item in assets)
            {
                IDictionary<string, object> asset = item as IDictionary<string, object>;
                if (asset == null) continue;
                string name = Text(asset, "name");
                string url = Text(asset, "browser_download_url");
                if (String.Equals(name, installerName, StringComparison.Ordinal))
                {
                    if (!IsAllowedUrl(url))
                    {
                        error = "The update release contains a disallowed address.";
                        return null;
                    }
                    installerUrl = url;
                }
                else if (String.Equals(name, ChecksumsName, StringComparison.Ordinal))
                {
                    if (!IsAllowedUrl(url))
                    {
                        error = "The update release contains a disallowed address.";
                        return null;
                    }
                    checksumsUrl = url;
                }
            }
        }
        var info = new UpdateInfo();
        info.Version = version;
        info.Tag = tag;
        info.ReleaseUrl = releaseUrl;
        info.InstallerUrl = installerUrl;
        info.InstallerName = installerName;
        info.ChecksumsUrl = checksumsUrl;
        return info;
    }

    static object Field(IDictionary<string, object> map, string key)
    {
        object value;
        if (map != null && map.TryGetValue(key, out value)) return value;
        return null;
    }

    static bool Flag(IDictionary<string, object> map, string key)
    {
        object value = Field(map, key);
        return value is bool && (bool)value;
    }

    static string Text(IDictionary<string, object> map, string key)
    {
        return Field(map, key) as string;
    }

    static IList AsList(object value)
    {
        if (value is string) return null;
        return value as IList;
    }

    public static string ParseExpectedSha256(string sha256SumsText, string fileName)
    {
        if (String.IsNullOrEmpty(sha256SumsText) || String.IsNullOrEmpty(fileName)) return null;
        string[] lines = sha256SumsText.Split(new[] { '\r', '\n' }, StringSplitOptions.RemoveEmptyEntries);
        for (int i = 0; i < lines.Length; ++i)
        {
            string line = lines[i].Trim();
            if (line.Length == 0) continue;
            int split = 0;
            while (split < line.Length && !Char.IsWhiteSpace(line[split])) ++split;
            if (split == 0 || split >= line.Length) continue;
            string hash = line.Substring(0, split);
            if (!IsSha256Hex(hash)) continue;
            int start = split;
            while (start < line.Length && Char.IsWhiteSpace(line[start])) ++start;
            if (start < line.Length && line[start] == '*') ++start;
            string name = line.Substring(start);
            if (String.Equals(name, fileName, StringComparison.OrdinalIgnoreCase))
                return hash.ToLowerInvariant();
        }
        return null;
    }

    static bool IsSha256Hex(string text)
    {
        if (text == null || text.Length != 64) return false;
        for (int i = 0; i < text.Length; ++i)
        {
            char c = text[i];
            bool hex = (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f') || (c >= 'A' && c <= 'F');
            if (!hex) return false;
        }
        return true;
    }

    static int HexValue(char c)
    {
        if (c >= '0' && c <= '9') return c - '0';
        if (c >= 'a' && c <= 'f') return c - 'a' + 10;
        return c - 'A' + 10;
    }

    static byte[] ParseHexBytes(string text)
    {
        if (!IsSha256Hex(text)) return null;
        byte[] bytes = new byte[32];
        for (int i = 0; i < bytes.Length; ++i)
            bytes[i] = (byte)((HexValue(text[i * 2]) << 4) | HexValue(text[i * 2 + 1]));
        return bytes;
    }

    public static bool VerifyFileSha256(string filePath, string expectedLowerHex)
    {
        if (ParseHexBytes(expectedLowerHex) == null || String.IsNullOrEmpty(filePath)) return false;
        try
        {
            if (!File.Exists(filePath)) return false;
            using (var stream = new FileStream(filePath, FileMode.Open, FileAccess.Read, FileShare.Read))
                return VerifyStreamSha256(stream, expectedLowerHex);
        }
        catch (Exception)
        {
            return false;
        }
    }

    public static string ComputeSha256(Stream stream)
    {
        if (stream == null) return null;
        using (var sha = SHA256.Create())
        {
            byte[] hash = sha.ComputeHash(stream);
            const string digits = "0123456789abcdef";
            var text = new StringBuilder(hash.Length * 2);
            for (int i = 0; i < hash.Length; ++i)
            {
                text.Append(digits[hash[i] >> 4]);
                text.Append(digits[hash[i] & 0x0F]);
            }
            return text.ToString();
        }
    }

    public static bool VerifyStreamSha256(Stream stream, string expectedLowerHex)
    {
        byte[] expected = ParseHexBytes(expectedLowerHex);
        if (expected == null || stream == null) return false;
        try
        {
            using (var sha = SHA256.Create())
            {
                byte[] actual = sha.ComputeHash(stream);
                if (actual == null || actual.Length != expected.Length) return false;
                int diff = 0;
                for (int i = 0; i < expected.Length; ++i)
                    diff |= actual[i] ^ expected[i];
                return diff == 0;
            }
        }
        catch (Exception)
        {
            return false;
        }
    }

    public static bool IsInstalledCopy(string startupDir)
    {
        if (String.IsNullOrEmpty(startupDir)) return false;
        try { return File.Exists(Path.Combine(startupDir, "unins000.exe")); }
        catch (Exception) { return false; }
    }

    public static bool IsElevated()
    {
        try
        {
            using (WindowsIdentity identity = WindowsIdentity.GetCurrent())
            {
                if (identity == null) return false;
                var principal = new WindowsPrincipal(identity);
                return principal.IsInRole(WindowsBuiltInRole.Administrator);
            }
        }
        catch (Exception)
        {
            return false;
        }
    }

    public static bool CanAutoInstall(string startupDir, UpdateInfo update)
    {
        string localAppData = null;
        try { localAppData = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData); }
        catch (Exception) { }
        return CanAutoInstall(startupDir, update, IsElevated(), localAppData);
    }

    internal static bool CanAutoInstall(string startupDir, UpdateInfo update, bool elevated, string localAppData)
    {
        if (update == null || !update.HasInstaller || !IsInstalledCopy(startupDir)) return false;
        if (elevated && !IsUnderDirectory(startupDir, localAppData)) return false;
        return true;
    }

    internal static bool IsUnderDirectory(string childPath, string parentPath)
    {
        if (String.IsNullOrEmpty(childPath) || String.IsNullOrEmpty(parentPath)) return false;
        try
        {
            string child = Path.GetFullPath(childPath).TrimEnd(Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar);
            string parent = Path.GetFullPath(parentPath).TrimEnd(Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar);
            if (child.Length == 0 || parent.Length == 0) return false;
            if (String.Equals(child, parent, StringComparison.OrdinalIgnoreCase)) return true;
            return child.StartsWith(parent + Path.DirectorySeparatorChar, StringComparison.OrdinalIgnoreCase);
        }
        catch (Exception)
        {
            return false;
        }
    }

    public static bool IsSettingsWindowOpen()
    {
        return IsNamedMutexHeld(@"Local\MotionWM_Settings");
    }

    internal static bool IsNamedMutexHeld(string mutexName)
    {
        if (String.IsNullOrEmpty(mutexName)) return false;
        Mutex mutex;
        try
        {
            if (Mutex.TryOpenExisting(mutexName, out mutex))
            {
                mutex.Dispose();
                return true;
            }
            return false;
        }
        catch (UnauthorizedAccessException)
        {
            return true;
        }
        catch (Exception)
        {
            return false;
        }
    }

    public static void CleanupOldDownloads()
    {
        string root;
        try { root = Path.GetTempPath(); }
        catch (Exception) { return; }
        CleanupOldDownloadsIn(root, DateTime.UtcNow);
    }

    public static void CleanupOldDownloadsIn(string root, DateTime utcNow)
    {
        if (String.IsNullOrEmpty(root)) return;
        string[] directories;
        try
        {
            if (!Directory.Exists(root)) return;
            directories = Directory.GetDirectories(root);
        }
        catch (Exception)
        {
            return;
        }
        for (int i = 0; i < directories.Length; ++i)
        {
            string directory = directories[i];
            try
            {
                string name = Path.GetFileName(directory);
                if (String.IsNullOrEmpty(name)) continue;
                if (!name.StartsWith(UpdateTempPrefix, StringComparison.OrdinalIgnoreCase)) continue;
                DateTime written = Directory.GetLastWriteTimeUtc(directory);
                if (utcNow - written <= TimeSpan.FromHours(1)) continue;
                Directory.Delete(directory, true);
            }
            catch (Exception)
            {
                // Best effort: a running installer may still hold a file in the directory.
            }
        }
    }

    public static bool ReadCheckOnStartup(string configPath)
    {
        return ReadUpdatesBool(configPath, "check_on_startup", true);
    }

    public static bool ReadAutoInstall(string configPath)
    {
        return ReadUpdatesBool(configPath, "auto_install", true);
    }

    static bool ReadUpdatesBool(string configPath, string targetKey, bool defaultValue)
    {
        if (String.IsNullOrEmpty(configPath)) return defaultValue;
        bool result = defaultValue;
        bool topLevel = true;
        bool inUpdates = false;
        char multilineQuote = '\0';
        try
        {
            if (!File.Exists(configPath)) return defaultValue;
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
                        inUpdates = false;
                        continue;
                    }
                    string inner = Unquote(line.Substring(1, close - 1).Trim());
                    inUpdates = String.Equals(inner, "updates", StringComparison.OrdinalIgnoreCase);
                    continue;
                }
                int equals = FindUnquoted(line, '=');
                if (equals < 0) continue;
                string rawKey = line.Substring(0, equals).Trim();
                string value = line.Substring(equals + 1).Trim();
                if (inUpdates)
                {
                    string key = Unquote(rawKey);
                    if (String.Equals(key, targetKey, StringComparison.OrdinalIgnoreCase))
                        TryParseTomlBool(value, ref result);
                }
                else if (topLevel)
                {
                    int dot = FindUnquoted(rawKey, '.');
                    if (dot >= 0)
                    {
                        string prefix = Unquote(rawKey.Substring(0, dot).Trim());
                        string suffix = Unquote(rawKey.Substring(dot + 1).Trim());
                        if (String.Equals(prefix, "updates", StringComparison.OrdinalIgnoreCase) &&
                            String.Equals(suffix, targetKey, StringComparison.OrdinalIgnoreCase))
                            TryParseTomlBool(value, ref result);
                    }
                    else if (String.Equals(Unquote(rawKey), "updates", StringComparison.OrdinalIgnoreCase) &&
                        value.Length >= 2 && value[0] == '{' && value[value.Length - 1] == '}')
                    {
                        ParseUpdatesInlineTable(value.Substring(1, value.Length - 2), targetKey, ref result);
                    }
                }
            }
        }
        catch (Exception)
        {
            return defaultValue;
        }
        return result;
    }

    static void TryParseTomlBool(string value, ref bool result)
    {
        if (String.Equals(value, "false", StringComparison.OrdinalIgnoreCase)) result = false;
        else if (String.Equals(value, "true", StringComparison.OrdinalIgnoreCase)) result = true;
    }

    static void ParseUpdatesInlineTable(string body, string targetKey, ref bool result)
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
                if (String.Equals(key, targetKey, StringComparison.OrdinalIgnoreCase))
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

    public static Task<UpdateCheckResult> CheckAsync(Version currentVersion, CancellationToken ct)
    {
        return Task.Run<UpdateCheckResult>(delegate { return Check(currentVersion, ct); });
    }

    static UpdateCheckResult Check(Version currentVersion, CancellationToken ct)
    {
        try
        {
            if (currentVersion == null) return ErrorResult("The current version is unknown.");
            ct.ThrowIfCancellationRequested();
            EnableTls12();
            byte[] data = FetchBytes(ReleaseApiUrl, MaxReleaseBytes, CheckTimeoutMs,
                "MotionWM/" + VersionText(currentVersion), "application/vnd.github+json", ct);
            string error;
            UpdateInfo update = ParseReleaseCore(DecodeUtf8(data), currentVersion, out error);
            if (error != null) return ErrorResult(error);
            if (update == null) return new UpdateCheckResult { Status = UpdateCheckStatus.UpToDate };
            return new UpdateCheckResult { Status = UpdateCheckStatus.UpdateAvailable, Update = update };
        }
        catch (OperationCanceledException)
        {
            return ErrorResult("The update check was cancelled.");
        }
        catch (TimeoutException)
        {
            return ErrorResult("The update check timed out.");
        }
        catch (Exception ex)
        {
            return ErrorResult(CleanMessage(ex));
        }
    }

    static UpdateCheckResult ErrorResult(string message)
    {
        var result = new UpdateCheckResult();
        result.Status = UpdateCheckStatus.Error;
        result.ErrorMessage = message;
        return result;
    }

    static string CleanMessage(Exception ex)
    {
        if (ex is InvalidOperationException)
        {
            string message = ex.Message;
            if (!String.IsNullOrEmpty(message)) return message;
        }
        return "Could not check for updates.";
    }

    public static Task<VerifiedInstaller> DownloadAndVerifyInstallerAsync(UpdateInfo update, CancellationToken ct)
    {
        return Task.Run<VerifiedInstaller>(delegate { return DownloadAndVerify(update, ct); });
    }

    static VerifiedInstaller DownloadAndVerify(UpdateInfo update, CancellationToken ct)
    {
        if (update == null) throw new InvalidOperationException("The update information is missing.");
        if (!update.HasInstaller) throw new InvalidOperationException("The update release does not include an installer.");
        if (!IsAllowedUrl(update.ChecksumsUrl) || !IsAllowedUrl(update.InstallerUrl))
            throw new InvalidOperationException("The update download address is not allowed.");
        if (update.Version == null) throw new InvalidOperationException("The update information is missing.");
        string installerName = update.InstallerName;
        if (String.IsNullOrEmpty(installerName) || installerName == "." || installerName == ".."
            || installerName.IndexOf('/') >= 0 || installerName.IndexOf('\\') >= 0
            || installerName.IndexOf(':') >= 0
            || !String.Equals(Path.GetFileName(installerName), installerName, StringComparison.Ordinal))
            throw new InvalidOperationException("The update installer name is invalid.");
        ct.ThrowIfCancellationRequested();
        EnableTls12();
        string userAgent = "MotionWM/" + VersionText(update.Version);
        byte[] sums = FetchBytes(update.ChecksumsUrl, MaxChecksumsBytes, ChecksumsTimeoutMs, userAgent, "*/*", ct);
        string expected = ParseExpectedSha256(DecodeUtf8(sums), installerName);
        if (expected == null) throw new InvalidOperationException("The update checksum is missing.");
        string tempDir = Path.Combine(Path.GetTempPath(),
            UpdateTempPrefix + VersionText(update.Version) + "-" + Guid.NewGuid().ToString("N"));
        bool completed = false;
        FileStream lockStream = null;
        try
        {
            Directory.CreateDirectory(tempDir);
            if ((File.GetAttributes(tempDir) & FileAttributes.ReparsePoint) != 0)
                throw new InvalidOperationException("The update download directory is not safe.");
            string target = Path.Combine(tempDir, installerName);
            using (var file = new FileStream(target, FileMode.CreateNew, FileAccess.Write, FileShare.None))
                FetchToStream(update.InstallerUrl, file, MaxInstallerBytes, InstallerTimeoutMs, userAgent, "*/*", ct);
            ct.ThrowIfCancellationRequested();
            lockStream = new FileStream(target, FileMode.Open, FileAccess.Read, FileShare.Read);
            if (!VerifyStreamSha256(lockStream, expected))
                throw new InvalidOperationException("The update installer failed verification.");
            var verified = new VerifiedInstaller(target, tempDir, lockStream);
            completed = true;
            lockStream = null;
            return verified;
        }
        catch (Exception)
        {
            if (lockStream != null)
            {
                try { lockStream.Dispose(); }
                catch (Exception) { }
            }
            throw;
        }
        finally
        {
            if (!completed) TryDeleteDirectory(tempDir);
        }
    }

    public static Process LaunchInstaller(VerifiedInstaller installer)
    {
        if (installer == null)
            throw new ArgumentNullException("installer");
        if (String.IsNullOrEmpty(installer.ExePath))
            throw new ArgumentException("Missing installer path.", "installer");
        var info = new ProcessStartInfo(installer.ExePath, "/SILENT /NORESTART /RESTARTTRAY=1");
        info.UseShellExecute = false;
        Process process;
        try
        {
            process = Process.Start(info);
        }
        catch (Exception)
        {
            installer.DeleteArtifacts();
            throw;
        }
        if (process == null)
        {
            installer.DeleteArtifacts();
            throw new InvalidOperationException("Could not start the installer.");
        }
        // Windows now holds the running image lock, so the read lock can be released.
        installer.ReleaseLock();
        return process;
    }

    internal static void TryDeleteDirectory(string path)
    {
        try
        {
            if (Directory.Exists(path)) Directory.Delete(path, true);
        }
        catch (Exception) { }
    }

    static void EnableTls12()
    {
        // TLS 1.2 and TLS 1.3 only. Never keep SSL3, TLS 1.0 or TLS 1.1 enabled.
        try { ServicePointManager.SecurityProtocol = (SecurityProtocolType)3072 | (SecurityProtocolType)12288; }
        catch (Exception)
        {
            try { ServicePointManager.SecurityProtocol = (SecurityProtocolType)3072; }
            catch (Exception) { }
        }
    }

    static string VersionText(Version version)
    {
        if (version == null) return "0.0.0";
        int build = version.Build < 0 ? 0 : version.Build;
        return version.Major + "." + version.Minor + "." + build;
    }

    static string DecodeUtf8(byte[] bytes)
    {
        if (bytes == null || bytes.Length == 0) return "";
        int start = 0;
        if (bytes.Length >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF) start = 3;
        return Encoding.UTF8.GetString(bytes, start, bytes.Length - start);
    }

    static byte[] FetchBytes(string url, int maxBytes, int timeoutMs, string userAgent, string accept, CancellationToken ct)
    {
        using (var memory = new MemoryStream())
        {
            FetchToStream(url, memory, maxBytes, timeoutMs, userAgent, accept, ct);
            return memory.ToArray();
        }
    }

    static bool HandleRedirect(HttpWebResponse response, ref string current, ref int redirects)
    {
        int status = (int)response.StatusCode;
        if (status != 301 && status != 302 && status != 303 && status != 307 && status != 308)
            return false;
        string location = response.Headers["Location"];
        if (String.IsNullOrEmpty(location))
            throw new InvalidOperationException("The update server sent an incomplete redirect.");
        if (redirects >= MaxRedirects)
            throw new InvalidOperationException("The update server redirected too many times.");
        string next;
        try { next = new Uri(new Uri(current), location).AbsoluteUri; }
        catch (Exception) { throw new InvalidOperationException("The update server sent an invalid redirect."); }
        if (!IsAllowedUrl(next))
            throw new InvalidOperationException("The update server redirected to a disallowed address.");
        ++redirects;
        current = next;
        return true;
    }

    static void FetchToStream(string url, Stream destination, int maxBytes, int timeoutMs,
        string userAgent, string accept, CancellationToken ct)
    {
        if (destination == null) throw new ArgumentNullException("destination");
        if (!IsAllowedUrl(url)) throw new InvalidOperationException("The update download address is not allowed.");
        var clock = Stopwatch.StartNew();
        string current = url;
        int redirects = 0;
        while (true)
        {
            ct.ThrowIfCancellationRequested();
            int remaining = timeoutMs - (int)clock.ElapsedMilliseconds;
            if (remaining <= 0) throw new TimeoutException("The update request timed out.");
            var request = (HttpWebRequest)WebRequest.Create(current);
            request.Method = "GET";
            request.AllowAutoRedirect = false;
            request.Timeout = remaining;
            request.ReadWriteTimeout = remaining;
            request.UserAgent = userAgent;
            request.Accept = accept;
            request.KeepAlive = false;
            int timedOut = 0;
            var timer = new System.Threading.Timer(delegate
            {
                Interlocked.Exchange(ref timedOut, 1);
                try { request.Abort(); }
                catch (Exception) { }
            }, null, remaining, Timeout.Infinite);
            using (ct.Register(delegate
            {
                try { request.Abort(); }
                catch (Exception) { }
            }))
            {
                try
                {
                    using (var response = (HttpWebResponse)request.GetResponse())
                    {
                        if (HandleRedirect(response, ref current, ref redirects))
                            continue;
                        int status = (int)response.StatusCode;
                        if (status < 200 || status > 299)
                            throw new InvalidOperationException("The update server returned HTTP " + status + ".");
                        long contentLength = response.ContentLength;
                        if (contentLength > maxBytes)
                            throw new InvalidOperationException("The update response is too large.");
                        using (var stream = response.GetResponseStream())
                        {
                            if (stream == null) throw new InvalidOperationException("The update server returned no data.");
                            byte[] buffer = new byte[16384];
                            int total = 0;
                            while (true)
                            {
                                ct.ThrowIfCancellationRequested();
                                if (Thread.VolatileRead(ref timedOut) != 0 || clock.ElapsedMilliseconds >= timeoutMs)
                                    throw new TimeoutException("The update request timed out.");
                                int read = stream.Read(buffer, 0, buffer.Length);
                                if (read <= 0) break;
                                total += read;
                                if (total > maxBytes)
                                    throw new InvalidOperationException("The update response is too large.");
                                destination.Write(buffer, 0, read);
                            }
                        }
                        return;
                    }
                }
                catch (WebException ex)
                {
                    if (ct.IsCancellationRequested) throw new OperationCanceledException(ct);
                    if (Thread.VolatileRead(ref timedOut) != 0 || ex.Status == WebExceptionStatus.Timeout
                        || clock.ElapsedMilliseconds >= timeoutMs)
                        throw new TimeoutException("The update request timed out.");
                    var httpResponse = ex.Response as HttpWebResponse;
                    if (httpResponse != null)
                    {
                        using (httpResponse)
                        {
                            if (HandleRedirect(httpResponse, ref current, ref redirects))
                                continue;
                            int code = (int)httpResponse.StatusCode;
                            throw new InvalidOperationException("The update server returned HTTP " + code + ".");
                        }
                    }
                    throw new InvalidOperationException("Could not reach the update server.");
                }
                catch (IOException)
                {
                    if (ct.IsCancellationRequested) throw new OperationCanceledException(ct);
                    if (Thread.VolatileRead(ref timedOut) != 0 || clock.ElapsedMilliseconds >= timeoutMs)
                        throw new TimeoutException("The update request timed out.");
                    throw new InvalidOperationException("The update download was interrupted.");
                }
                finally
                {
                    timer.Dispose();
                }
            }
        }
    }
}
